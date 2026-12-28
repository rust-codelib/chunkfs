//! Reproducible, chunking-only comparison of the Gear chunker with FastCDC,
//! Rabin and AE (benchmark reference) baselines, with CSV output.
//!
//! AE here is `examples/support/ae.rs`, a benchmark-only scalar reference
//! implementation of Asymmetric Extremum chunking (Zhang et al., INFOCOM
//! 2015); the production AE chunker is a separate task (specs/01-ae.md).
//!
//! Every algorithm is calibrated per (dataset, target mean mu) so that the
//! measured mean chunk size is the same across the algorithms of a row:
//! dedup ratios and throughput are compared at an equal actual chunk size,
//! not at equal requested parameters. Gear's mask depth is a power-of-two
//! target (`d = log2(avg)`, expected length about `min + 2^d`) and Rabin's
//! cut probability is fixed inside `cdc-chunkers`, so their parameter grids
//! differ; the calibrated parameters are recorded in the CSV.
use std::collections::HashSet;
use std::hint::black_box;
use std::io;
use std::path::Path;
use std::time::Instant;

use chunkfs::bench::generator::{DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters};
use chunkfs::chunkers::{ChunkerConfig, FastChunker, GearChunker, RabinChunker, SizeParams};
use chunkfs::{Chunker, KB, MB};
use serde::Serialize;

#[path = "support/ae.rs"]
mod ae;

#[derive(Serialize)]
struct Row {
    dataset: String,
    algorithm: String,
    seed: u64,
    bytes: usize,
    min_size: usize,
    target_avg: usize,
    max_size: usize,
    horizon: usize,
    samples: usize,
    median_seconds: f64,
    mib_per_second: f64,
    chunk_count: usize,
    min_chunk: usize,
    max_chunk: usize,
    mean_chunk: f64,
    sd_chunk: f64,
    dedup_ratio: f64,
}

/// The algorithms compared; each provides a parameter grid whose measured
/// mean is calibrated onto the target.
#[derive(Clone, Copy)]
enum Algo {
    Gear,
    FastCdc,
    Rabin,
    Ae,
}

impl Algo {
    fn name(self) -> &'static str {
        match self {
            Algo::Gear => "gear",
            Algo::FastCdc => "fastcdc",
            Algo::Rabin => "rabin",
            Algo::Ae => "ae",
        }
    }

    /// Candidate parameter sets for the target mean `mu`: `(sizes, horizon)`;
    /// the horizon is only used by AE.
    fn candidates(self, mu: usize) -> Vec<(SizeParams, usize)> {
        let mut out = Vec::new();
        match self {
            // d = floor(log2(avg)) and the expected length is about
            // min + 2^d, so (min, avg) = (mu/2, mu/2) targets mu directly;
            // the other entries cover data where the mask under- or
            // over-fires, and max = mu entries cover cap-dominated inputs.
            Algo::Gear => {
                for (min, avg, max) in [
                    (mu / 2, mu / 2, 8 * mu),
                    (mu / 2, 3 * mu / 4, 8 * mu),
                    (mu / 4, 3 * mu / 4, 8 * mu),
                    (mu / 8, mu, 8 * mu),
                    (mu / 4, mu, 8 * mu),
                    (mu / 2, mu / 2, mu),
                    (mu / 4, 3 * mu / 4, mu),
                    (mu / 8, mu, 2 * mu),
                    (mu / 4, mu, 2 * mu),
                    (mu / 8, mu, 3 * mu / 2),
                    (mu / 4, mu, 3 * mu / 2),
                    (mu / 2, mu, 3 * mu / 2),
                    (3 * mu / 10, mu, 3 * mu / 2),
                ] {
                    out.push((SizeParams { min, avg, max }, 0));
                }
            }
            // FastCDC derives its masks from avg; larger avg compensates the
            // overshoot on high-entropy data, max = mu covers cap-dominated
            // inputs.
            Algo::FastCdc => {
                for avg in [
                    mu / 2,
                    5 * mu / 8,
                    3 * mu / 4,
                    7 * mu / 8,
                    mu,
                    9 * mu / 8,
                    5 * mu / 4,
                    3 * mu / 2,
                    2 * mu,
                ] {
                    out.push((
                        SizeParams {
                            min: mu / 4,
                            avg,
                            max: 8 * mu,
                        },
                        0,
                    ));
                }
                for (avg, max) in [(mu / 2, mu), (3 * mu / 4, mu), (mu, 2 * mu)] {
                    out.push((
                        SizeParams {
                            min: mu / 4,
                            avg,
                            max,
                        },
                        0,
                    ));
                }
                for avg in [3 * mu / 4, 7 * mu / 8, mu, 9 * mu / 8, 5 * mu / 4] {
                    out.push((
                        SizeParams {
                            min: mu / 8,
                            avg,
                            max: 8 * mu,
                        },
                        0,
                    ));
                }
            }
            // The cut probability of cdc-chunkers' Rabin is fixed (its
            // natural scan after min is ~16 KiB); only min/max shape the
            // distribution, so the grid varies them.
            Algo::Rabin => {
                for min in [mu / 8, mu / 4, mu / 2, 3 * mu / 4, 7 * mu / 8] {
                    for max in [mu, 2 * mu, 8 * mu] {
                        out.push((SizeParams { min, avg: mu, max }, 0));
                    }
                }
            }
            // AE: the running maximum saturates a few hundred bytes after
            // the cut and the cut lands `h` bytes later, so the measured mean
            // is about h + 300 — a ladder of fractions of mu brackets the
            // horizon that hits the target (the saturation distance depends
            // on the data), plus one cap-dominated max = mu fallback.
            Algo::Ae => {
                let min = mu / 4;
                for &numerator in &[8, 12, 14, 15, 16, 17, 20] {
                    out.push((
                        SizeParams {
                            min,
                            avg: mu,
                            max: 8 * mu,
                        },
                        (mu * numerator / 16).max(1),
                    ));
                }
                out.push((
                    SizeParams {
                        min,
                        avg: mu,
                        max: mu,
                    },
                    (3 * mu / 4).max(1),
                ));
            }
        }
        out
    }

    fn build(self, sizes: SizeParams, horizon: usize) -> Box<dyn Chunker> {
        match self {
            Algo::Gear => Box::new(GearChunker::new(ChunkerConfig::try_from(sizes).unwrap())),
            Algo::FastCdc => Box::new(FastChunker::new(sizes)),
            Algo::Rabin => Box::new(RabinChunker::new(sizes)),
            Algo::Ae => Box::new(ae::AeReference::with_horizon(sizes, horizon)),
        }
    }
}

/// Single untimed pass: the mean chunk length on `data`.
fn mean_of(mut chunker: Box<dyn Chunker>, data: &[u8]) -> f64 {
    let chunks = chunker.chunk_data(data, Vec::new());
    data.len() as f64 / chunks.len() as f64
}

/// Picks the candidate whose measured mean is closest to the target.
/// Among candidates already within 3% of the target, prefers the one with
/// the largest `max`: cap-dominated configs (max ~ target) reach the target
/// by cutting almost every chunk at `max` — degenerating toward fixed-size
/// cutting — so the content-defined configuration wins whenever it also
/// lands on the target.
fn calibrate(algo: Algo, data: &[u8], mu: usize) -> (SizeParams, usize, f64) {
    let mut closest: Option<(SizeParams, usize, f64)> = None;
    let mut within_tolerance: Vec<(usize, f64, SizeParams, usize, f64)> = Vec::new();
    for (sizes, horizon) in algo.candidates(mu) {
        let mean = mean_of(algo.build(sizes, horizon), data);
        let deviation = (mean - mu as f64).abs();
        if deviation <= 0.03 * mu as f64 {
            within_tolerance.push((sizes.max, deviation, sizes, horizon, mean));
        }
        let closer = closest
            .as_ref()
            .is_none_or(|&(_, _, m)| deviation < (m - mu as f64).abs());
        if closer {
            closest = Some((sizes, horizon, mean));
        }
    }
    if let Some(best) = within_tolerance
        .iter_mut()
        .min_by(|a, b| b.0.cmp(&a.0).then(a.1.partial_cmp(&b.1).unwrap()))
    {
        return (best.2, best.3, best.4);
    }
    refine(algo, data, mu, closest.expect("non-empty candidate grid"))
}

/// Up to four corrective rounds for the best grid candidate: nudges the
/// algorithm's main knob (min for Gear and Rabin, avg for FastCDC, the
/// horizon for AE) so the measured mean lands on the target. Needed because
/// the seeded datasets concentrate their duplicates in copies of one 16 KiB
/// block, which distorts the mask statistics of large-target rows (issue
/// #34); the refinement keeps the comparison at an equal actual mean.
fn refine(
    algo: Algo,
    data: &[u8],
    mu: usize,
    best: (SizeParams, usize, f64),
) -> (SizeParams, usize, f64) {
    let (mut sizes, mut horizon, mut mean) = best;
    for _ in 0..4 {
        if (mean - mu as f64).abs() <= 0.03 * mu as f64 {
            break;
        }
        let proposals: Vec<(SizeParams, usize)> = match algo {
            Algo::Gear | Algo::Rabin => {
                // mean ~ min + scan: shift min by the scan overshoot; the
                // +-offset variants probe neighbouring scan phases, because
                // the duplicate-block structure of the datasets makes the
                // effective boundary rate phase-dependent (issue #34).
                let scan = (mean - sizes.min as f64).max(1.0);
                let base = mu.saturating_sub(scan.round() as usize).max(1);
                let mut mins = vec![base];
                for offset in [1024, 2048, 4096, 8192] {
                    mins.push(base + offset);
                    mins.push(base.saturating_sub(offset).max(1));
                }
                mins.into_iter()
                    .filter(|&min| min >= 1 && min <= sizes.max)
                    // `ChunkerConfig::try_from` in `build` requires
                    // min <= avg <= max, so a `min` past the starting
                    // candidate's `avg` (possible when the candidate has
                    // min == avg and the measured mean asks for a larger
                    // skip) raises `avg` along with `min` to stay valid.
                    // Gear's mask depth follows `avg`, so every proposal
                    // is still judged by its measured mean alone.
                    .map(|min| {
                        (
                            SizeParams {
                                min,
                                avg: sizes.avg.max(min),
                                ..sizes
                            },
                            horizon,
                        )
                    })
                    .collect()
            }
            Algo::FastCdc => {
                let avg = ((sizes.avg as f64) * mu as f64 / mean).round() as usize;
                let mut avgs = vec![avg];
                for offset in [256, 512, 1024, 2048] {
                    avgs.push(avg + offset);
                    avgs.push(avg.saturating_sub(offset));
                }
                avgs.into_iter()
                    .filter(|&avg| avg > sizes.min && avg < sizes.max)
                    .map(|avg| (SizeParams { avg, ..sizes }, horizon))
                    .collect()
            }
            Algo::Ae => {
                // mean ~ h + saturation distance: shift the horizon by the
                // remaining gap, probing a few neighbours either side.
                let base = (horizon as f64 + (mu as f64 - mean)).round() as usize;
                let mut horizons = vec![base];
                for offset in [64, 256, 1024] {
                    horizons.push(base + offset);
                    horizons.push(base.saturating_sub(offset).max(1));
                }
                horizons
                    .into_iter()
                    .filter(|&h| h <= sizes.max)
                    .map(|horizon| (sizes, horizon))
                    .collect()
            }
        };
        let mut improved = false;
        for (next_sizes, next_horizon) in proposals {
            let m = mean_of(algo.build(next_sizes, next_horizon), data);
            if (m - mu as f64).abs() < (mean - mu as f64).abs() {
                sizes = next_sizes;
                horizon = next_horizon;
                mean = m;
                improved = true;
            }
        }
        if !improved {
            break;
        }
    }
    (sizes, horizon, mean)
}

fn measure(
    dataset: &str,
    seed: u64,
    samples: usize,
    algo: Algo,
    data: &[u8],
    sizes: SizeParams,
    horizon: usize,
) -> Row {
    let mut times = Vec::new();
    let mut chunks = Vec::new();
    for _ in 0..samples {
        let mut chunker = algo.build(sizes, horizon);
        let empty = Vec::with_capacity(chunker.estimate_chunk_count(data));
        let start = Instant::now();
        let current = black_box(chunker.chunk_data(black_box(data), empty));
        times.push(start.elapsed().as_secs_f64());
        if !chunks.is_empty() {
            assert_eq!(current, chunks, "nondeterministic boundaries");
        }
        chunks = current;
    }
    times.sort_by(f64::total_cmp);
    let median = times[times.len() / 2];
    let mut position = 0;
    let mut unique = HashSet::new();
    let mut unique_bytes = 0;
    for (index, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.offset(), position);
        assert!(chunk.length() > 0 && chunk.length() <= sizes.max);
        if index + 1 < chunks.len() {
            assert!(chunk.length() >= sizes.min);
        }
        position += chunk.length();
        if unique.insert(&data[chunk.range()]) {
            unique_bytes += chunk.length();
        }
    }
    assert_eq!(position, data.len());
    let mean = data.len() as f64 / chunks.len() as f64;
    let variance = chunks
        .iter()
        .map(|chunk| (chunk.length() as f64 - mean).powi(2))
        .sum::<f64>()
        / chunks.len() as f64;
    Row {
        dataset: dataset.to_owned(),
        algorithm: algo.name().to_owned(),
        seed,
        bytes: data.len(),
        min_size: sizes.min,
        target_avg: sizes.avg,
        max_size: sizes.max,
        horizon,
        samples,
        median_seconds: median,
        mib_per_second: data.len() as f64 / (1024.0 * 1024.0) / median,
        chunk_count: chunks.len(),
        min_chunk: chunks.iter().map(|c| c.length()).min().unwrap(),
        max_chunk: chunks.iter().map(|c| c.length()).max().unwrap(),
        mean_chunk: mean,
        sd_chunk: variance.sqrt(),
        dedup_ratio: data.len() as f64 / unique_bytes as f64,
    }
}

fn synthetic(dir: &Path, name: &str, size: usize, kind: DatasetKind, seed: u64) -> Vec<u8> {
    let mut params = SeededParameters::new(dir.join(name), size, kind);
    params.dedup_percentage = 50;
    params.block_size = 16 * KB;
    let dataset = SeededGenerator::new(seed).generate(params).unwrap();
    std::fs::read(dataset.path).unwrap()
}

fn run(csv: &Path, synthetic_bytes: usize, seed: u64, samples: usize) -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let datasets = [
        (
            "random",
            synthetic(
                dir.path(),
                "random",
                synthetic_bytes,
                DatasetKind::Random,
                seed,
            ),
        ),
        (
            "repetitive",
            synthetic(
                dir.path(),
                "repetitive",
                synthetic_bytes,
                DatasetKind::Repetitive,
                seed,
            ),
        ),
        (
            "incremental",
            synthetic(
                dir.path(),
                "incremental",
                synthetic_bytes,
                DatasetKind::Incremental {
                    source: dir.path().join("random"),
                    edit_percentage: 7,
                },
                seed,
            ),
        ),
    ];
    let mut rows = Vec::new();
    for (dataset, data) in &datasets {
        for mu in [4 * KB, 8 * KB, 16 * KB, 64 * KB] {
            for algo in [Algo::Gear, Algo::FastCdc, Algo::Rabin, Algo::Ae] {
                let (sizes, horizon, mean) = calibrate(algo, data, mu);
                println!(
                    "calibrated {:>8} {:>11} mu={:>5}: min={} avg={} max={} h={} -> mean {:.0} ({:+.1}%)",
                    dataset,
                    algo.name(),
                    mu,
                    sizes.min,
                    sizes.avg,
                    sizes.max,
                    horizon,
                    mean,
                    100.0 * (mean / mu as f64 - 1.0)
                );
                rows.push(measure(dataset, seed, samples, algo, data, sizes, horizon));
            }
        }
    }
    let mut writer = csv::Writer::from_path(csv)?;
    for row in &rows {
        writer.serialize(row)?;
    }
    writer.flush()?;
    println!("wrote {} rows to {}", rows.len(), csv.display());
    Ok(())
}

/// `--gear-only <iterations>`: chunk one fixed 8 MiB seeded random buffer
/// `iterations` times with Gear and nothing else — the tight loop measured by
/// `scripts/instr-per-byte.sh` (0 iterations = setup-only baseline). Prints
/// the buffer size so the script can divide the instruction count.
fn gear_only(iterations: usize) {
    let dir = tempfile::tempdir().unwrap();
    let data = synthetic(dir.path(), "random", 8 * MB, DatasetKind::Random, 42);
    let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 64 * KB).unwrap();
    let mut chunker = GearChunker::new(sizes);
    // Output vectors are allocated before the loop, as in `measure`, so the
    // counted passes contain chunking only.
    let empties: Vec<Vec<chunkfs::Chunk>> = (0..iterations)
        .map(|_| Vec::with_capacity(chunker.estimate_chunk_count(&data)))
        .collect();
    let mut chunked = 0;
    for empty in empties {
        let chunks = black_box(chunker.chunk_data(black_box(&data), empty));
        chunked += chunks.iter().map(|chunk| chunk.length()).sum::<usize>();
    }
    println!(
        "gear-only: bytes={} iterations={} chunked_bytes={}",
        data.len(),
        iterations,
        chunked
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--gear-only" {
        gear_only(args[2].parse().unwrap());
        return;
    }
    if args.len() != 5 {
        eprintln!(
            "usage: gear-compare <csv> <synthetic-bytes> <seed> <samples>\n       gear-compare --gear-only <iterations>   # instr/byte loop"
        );
        std::process::exit(1);
    }
    let csv = Path::new(&args[1]).to_path_buf();
    let synthetic_bytes: usize = args[2].parse().unwrap();
    let seed: u64 = args[3].parse().unwrap();
    let samples: usize = args[4].parse().unwrap();
    if let Err(error) = run(&csv, synthetic_bytes, seed, samples) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
