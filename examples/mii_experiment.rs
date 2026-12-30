//! Incremental synchronization experiment for [`MiiChunker`] using `chunkfs::bench::generator`
//! (Issue #11) and `chunkfs::bench::incremental` (Issue #12).
//!
//! Generates two reproducible version chains (`single-256KiB` v0..v20 and `multi-2MiB` v0..v10)
//! via [`SeededGenerator`] + [`IncrementalScenario`], evaluates every algorithm through
//! [`chunkfs::bench::incremental::measure`], and writes `experiments/mii/results.csv`.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use chunkfs::bench::generator::{
    DatasetGenerator, DatasetKind, Edit, SeededGenerator, SeededParameters,
};
use chunkfs::bench::incremental::{measure, IncrementalScenario, Version};
use chunkfs::chunkers::seq::{Config as SeqConfig, OperationMode};
use chunkfs::chunkers::{
    ChunkerConfig, FastChunker, MiiChunker, QuickCdcConfig, QuickChunker, RabinChunker, SeqChunker,
    SizeParams,
};
use chunkfs::{Chunk, ChunkerRef, KB, MB};

const THROUGHPUT_REPEATS: usize = 5;
const OUTPUT_CSV: &str = "experiments/mii/results.csv";

struct ChunkerSpec {
    name: &'static str,
    family: &'static str,
    factory: fn() -> ChunkerRef,
}

/// Registered algorithms calibrated around ~8 KiB empirical mean chunk size
/// (plus `MII-pure-h7` with `min=1`, equivalent to unbounded minimum for `h=7`, to isolate
/// `min`-skipping effects).
///
/// Extensible to upcoming chunkers (`Gear`, `PCI`) once merged into `chunkfs::chunkers`.
fn chunker_specs() -> Vec<ChunkerSpec> {
    fn mii_pure() -> ChunkerRef {
        // For h = 7 >= 2, min = 1 is mathematically identical to min = 0 since any triggered
        // interval has length >= 7 > 1.
        let sizes = ChunkerConfig::new(1, 5482, 32 * KB).expect("valid MII-pure config");
        MiiChunker::with_interval_len(sizes, 7)
            .expect("valid MII threshold")
            .into()
    }

    fn mii_bounded() -> ChunkerRef {
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).expect("valid MII-bounded config");
        MiiChunker::new(sizes).into()
    }

    fn rabin_matched() -> ChunkerRef {
        // Note: cdc-chunkers::rabin uses a fixed internal mask (~15.4-15.7 KiB empirical avg)
        // regardless of `sizes.avg`, so chunk-normalized metrics (`AffCnt`, `Aff/Avg`) should be
        // compared alongside raw `AffBytes`.
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).expect("valid Rabin config");
        RabinChunker::new(SizeParams::from(sizes)).into()
    }

    fn fast_matched() -> ChunkerRef {
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).expect("valid FastCDC config");
        FastChunker::new(SizeParams::from(sizes)).into()
    }

    fn quick_matched() -> ChunkerRef {
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).expect("valid QuickCDC config");
        QuickChunker::new(QuickCdcConfig::new(sizes))
            .expect("valid QuickCDC config")
            .into()
    }

    fn seq_matched() -> ChunkerRef {
        // SeqCDC ignores `avg` and triggers after `min`, so min=5KiB calibrates Avg near ~8 KiB.
        let sizes = ChunkerConfig::new(5 * KB, 8 * KB, 32 * KB).expect("valid SeqCDC config");
        SeqChunker::new(
            OperationMode::Increasing,
            SizeParams::from(sizes),
            SeqConfig::default(),
        )
        .into()
    }

    vec![
        ChunkerSpec {
            name: "MII-pure-h7",
            family: "MII",
            factory: mii_pure,
        },
        ChunkerSpec {
            name: "MII-bounded-h7",
            family: "MII",
            factory: mii_bounded,
        },
        ChunkerSpec {
            name: "RabinCDC",
            family: "BSW",
            factory: rabin_matched,
        },
        ChunkerSpec {
            name: "FastCDC",
            family: "BSW",
            factory: fast_matched,
        },
        ChunkerSpec {
            name: "QuickCDC",
            family: "BSW",
            factory: quick_matched,
        },
        ChunkerSpec {
            name: "SeqCDC-cal",
            family: "Extrema",
            factory: seq_matched,
        },
    ]
}

fn chunk_cold(spec: &ChunkerSpec, data: &[u8]) -> (Vec<Chunk>, f64) {
    let chunker = (spec.factory)();
    let cap = chunker.lock().unwrap().estimate_chunk_count(data);
    let chunks = chunker
        .lock()
        .unwrap()
        .chunk_data(data, Vec::with_capacity(cap));

    // Measure cold single-pass chunking throughput (excluding factory & Vec allocation)
    // so stateful chunkers like QuickCDC do not benefit from cross-repeat cache hits.
    let mut total_secs = 0.0_f64;
    for _ in 0..THROUGHPUT_REPEATS {
        let fresh = (spec.factory)();
        let mut guard = fresh.lock().unwrap();
        let empty = Vec::with_capacity(cap);
        let start = Instant::now();
        let out = guard.chunk_data(data, empty);
        total_secs += start.elapsed().as_secs_f64();
        std::hint::black_box(out);
    }
    let total_mib = (data.len() * THROUGHPUT_REPEATS) as f64 / MB as f64;
    let throughput_mbs = total_mib / total_secs.max(1e-9);
    (chunks, throughput_mbs)
}

fn chunk_stats(chunks: &[Chunk]) -> (f64, f64) {
    if chunks.is_empty() {
        return (0.0, 0.0);
    }
    let n = chunks.len() as f64;
    let sum: usize = chunks.iter().map(Chunk::length).sum();
    let avg = sum as f64 / n;
    let var = chunks
        .iter()
        .map(|c| {
            let d = c.length() as f64 - avg;
            d * d
        })
        .sum::<f64>()
        / n;
    (avg, var.sqrt())
}

fn interior_boundaries(chunks: &[Chunk]) -> Vec<usize> {
    chunks.iter().skip(1).map(Chunk::offset).collect()
}

/// Symmetric Jaccard similarity over interior boundaries strictly outside all edited spans
/// `[edit.offset, edit.offset + edit.removed]` (and corresponding spans in `v(i+1)`).
///
/// Complements `chunkfs::bench::incremental::Transition::boundary_match_adjusted` (recall-only,
/// retaining right endpoints) by also penalizing spurious new boundaries outside edited spans.
fn compute_boundary_jaccard(prev_bounds: &[usize], next_bounds: &[usize], edits: &[Edit]) -> f64 {
    let mut cum_delta = 0isize;
    let mut next_edit_ranges = Vec::with_capacity(edits.len());
    for e in edits {
        let next_start = (e.offset as isize + cum_delta) as usize;
        let next_end = next_start + e.inserted;
        next_edit_ranges.push((next_start, next_end));
        cum_delta += e.inserted as isize - e.removed as isize;
    }

    let eligible_next: HashSet<usize> = next_bounds
        .iter()
        .copied()
        .filter(|&b| !next_edit_ranges.iter().any(|&(ns, ne)| b >= ns && b <= ne))
        .collect();

    let mut eligible_prev_count = 0usize;
    let mut preserved = 0usize;

    for &b in prev_bounds {
        if edits
            .iter()
            .any(|e| b >= e.offset && b <= e.offset + e.removed)
        {
            continue;
        }

        eligible_prev_count += 1;
        let shift: isize = edits
            .iter()
            .filter(|e| e.offset + e.removed < b)
            .map(|e| e.inserted as isize - e.removed as isize)
            .sum();
        let mapped = (b as isize + shift) as usize;
        if eligible_next.contains(&mapped) {
            preserved += 1;
        }
    }

    let union = eligible_prev_count + eligible_next.len() - preserved;
    if union == 0 {
        1.0
    } else {
        preserved as f64 / union as f64
    }
}

fn describe_edits(edits: &[Edit]) -> &'static str {
    if edits.len() > 1 {
        return "multi";
    }
    match edits.first() {
        None => "none",
        Some(e) if e.removed == 0 => "insert",
        Some(e) if e.inserted == 0 => "delete",
        Some(_) => "replace",
    }
}

struct VersionRun {
    chunks: Vec<Chunk>,
    avg_chunk_size: f64,
    chunk_size_sd: f64,
    throughput_mbs: f64,
}

struct Row {
    regime: &'static str,
    algorithm: &'static str,
    family: &'static str,
    transition: String,
    edit_kind: &'static str,
    edit_count: usize,
    edited_bytes: usize,
    chunk_count: usize,
    avg_chunk_size: f64,
    chunk_size_sd: f64,
    throughput_mbs: f64,
    boundary_match_absolute: f64,
    boundary_match_adjusted: f64,
    boundary_jaccard: f64,
    affected_chunks_count: usize,
    affected_bytes: usize,
    change_amplification: f64,
    affected_chunks_per_edit: f64,
}

struct RegimeConfig {
    name: &'static str,
    base_size: usize,
    base_seed: u64,
    scenario: IncrementalScenario,
}

fn run_regime(cfg: &RegimeConfig, specs: &[ChunkerSpec], rows: &mut Vec<Row>) -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let base_path = dir.path().join("v0");
    let base = SeededGenerator::new(cfg.base_seed).generate(SeededParameters::new(
        &base_path,
        cfg.base_size,
        DatasetKind::Random,
    ))?;
    let versions: Vec<Version> = cfg.scenario.generate(base, dir.path())?;
    let payloads: Vec<Vec<u8>> = versions
        .iter()
        .map(|v| fs::read(&v.dataset.path))
        .collect::<io::Result<_>>()?;

    for spec in specs {
        let mut runs: Vec<VersionRun> = Vec::with_capacity(versions.len());
        let transitions = measure(&versions, spec.name, |data| {
            let (chunks, throughput_mbs) = chunk_cold(spec, data);
            let (avg_chunk_size, chunk_size_sd) = chunk_stats(&chunks);
            runs.push(VersionRun {
                chunks: chunks.clone(),
                avg_chunk_size,
                chunk_size_sd,
                throughput_mbs,
            });
            chunks
        })?;

        for (idx, t) in transitions.iter().enumerate() {
            let prev_data = &payloads[idx];
            let next_data = &payloads[idx + 1];
            let prev_run = &runs[idx];
            let next_run = &runs[idx + 1];
            let edits = &versions[idx + 1].edits;

            let prev_bounds = interior_boundaries(&prev_run.chunks);
            let next_bounds = interior_boundaries(&next_run.chunks);
            let boundary_jaccard = compute_boundary_jaccard(&prev_bounds, &next_bounds, edits);

            let old_contents: HashSet<&[u8]> = prev_run
                .chunks
                .iter()
                .map(|c| &prev_data[c.range()])
                .collect();
            let mut affected_chunks_count = 0usize;
            let mut affected_bytes_check = 0usize;
            for c in &next_run.chunks {
                if !old_contents.contains(&next_data[c.range()]) {
                    affected_chunks_count += 1;
                    affected_bytes_check += c.length();
                }
            }
            assert_eq!(
                affected_bytes_check, t.affected_bytes,
                "affected_bytes mismatch with chunkfs::bench::incremental::measure"
            );

            let affected_chunks_per_edit = if next_run.avg_chunk_size > 0.0 {
                t.affected_bytes as f64 / next_run.avg_chunk_size
            } else {
                0.0
            };

            rows.push(Row {
                regime: cfg.name,
                algorithm: spec.name,
                family: spec.family,
                transition: format!("v{}->v{}", t.from_version, t.to_version),
                edit_kind: describe_edits(edits),
                edit_count: t.edit_count,
                edited_bytes: t.edited_bytes,
                chunk_count: t.new_chunks,
                avg_chunk_size: next_run.avg_chunk_size,
                chunk_size_sd: next_run.chunk_size_sd,
                throughput_mbs: next_run.throughput_mbs,
                boundary_match_absolute: t.boundary_match_absolute.unwrap_or(1.0),
                boundary_match_adjusted: t.boundary_match_adjusted.unwrap_or(1.0),
                boundary_jaccard,
                affected_chunks_count,
                affected_bytes: t.affected_bytes,
                change_amplification: t.change_amplification.unwrap_or(0.0),
                affected_chunks_per_edit,
            });
        }
    }

    Ok(())
}

fn main() -> io::Result<()> {
    let regimes = [
        RegimeConfig {
            name: "single-256KiB",
            base_size: 256 * KB,
            base_seed: 0x2026_0019,
            scenario: IncrementalScenario {
                steps: 20,
                seed: 0x2026_1019,
                edit_count: 1,
                edit_percentage: 1,
            },
        },
        RegimeConfig {
            name: "multi-2MiB",
            base_size: 2 * MB,
            base_seed: 0x2026_0020,
            scenario: IncrementalScenario {
                steps: 10,
                seed: 0x2026_1020,
                edit_count: 8,
                edit_percentage: 1,
            },
        },
    ];

    let specs = chunker_specs();
    let mut rows = Vec::new();
    for cfg in &regimes {
        run_regime(cfg, &specs, &mut rows)?;
    }

    let out_path = Path::new(OUTPUT_CSV);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = BufWriter::new(File::create(out_path)?);
    writeln!(
        writer,
        "regime,algorithm,family,transition,edit_kind,edit_count,edited_bytes,chunk_count,avg_chunk_size,chunk_size_sd,throughput_mbs,boundary_match_absolute,boundary_match_adjusted,boundary_jaccard,affected_chunks_count,affected_bytes,change_amplification,affected_chunks_per_edit"
    )?;
    for r in &rows {
        writeln!(
            writer,
            "{},{},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.6},{:.6},{:.6},{},{},{:.2},{:.4}",
            r.regime,
            r.algorithm,
            r.family,
            r.transition,
            r.edit_kind,
            r.edit_count,
            r.edited_bytes,
            r.chunk_count,
            r.avg_chunk_size,
            r.chunk_size_sd,
            r.throughput_mbs,
            r.boundary_match_absolute,
            r.boundary_match_adjusted,
            r.boundary_jaccard,
            r.affected_chunks_count,
            r.affected_bytes,
            r.change_amplification,
            r.affected_chunks_per_edit,
        )?;
    }
    writer.flush()?;

    for cfg in &regimes {
        println!("\n=== Regime: {} ===", cfg.name);
        println!(
            "{:<16} {:<7} {:>8} {:>8} {:>8} {:>9} {:>9} {:>9} {:>8} {:>10} {:>8} {:>9}",
            "Algorithm",
            "Family",
            "Avg(B)",
            "SD(B)",
            "MiB/s",
            "BndAbs",
            "BndAdj",
            "BndJac",
            "AffCnt",
            "AffBytes",
            "ChgAmp",
            "Aff/Avg"
        );
        for spec in &specs {
            let alg_rows: Vec<&Row> = rows
                .iter()
                .filter(|r| r.regime == cfg.name && r.algorithm == spec.name)
                .collect();
            let n = alg_rows.len() as f64;
            let mean = |f: fn(&Row) -> f64| alg_rows.iter().map(|r| f(r)).sum::<f64>() / n;
            println!(
                "{:<16} {:<7} {:>8.1} {:>8.1} {:>8.1} {:>9.5} {:>9.5} {:>9.5} {:>8.2} {:>10.1} {:>8.2} {:>9.3}",
                spec.name,
                spec.family,
                mean(|r| r.avg_chunk_size),
                mean(|r| r.chunk_size_sd),
                mean(|r| r.throughput_mbs),
                mean(|r| r.boundary_match_absolute),
                mean(|r| r.boundary_match_adjusted),
                mean(|r| r.boundary_jaccard),
                mean(|r| r.affected_chunks_count as f64),
                mean(|r| r.affected_bytes as f64),
                mean(|r| r.change_amplification),
                mean(|r| r.affected_chunks_per_edit),
            );
        }
    }
    println!("\nSaved CSV report to {OUTPUT_CSV}");

    Ok(())
}
