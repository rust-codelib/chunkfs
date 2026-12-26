//! Reproducible, chunking-only comparison of the Gear chunker with FastCDC,
//! Rabin and AE (benchmark reference) baselines, with CSV output.
//!
//! AE here is `examples/support/ae.rs`, a benchmark-only scalar reference
//! implementation of Asymmetric Extremum chunking (Zhang et al., INFOCOM
//! 2015); the production AE chunker is a separate task (specs/01-ae.md).
use std::collections::HashSet;
use std::hint::black_box;
use std::io;
use std::path::Path;
use std::time::Instant;

use chunkfs::bench::generator::{DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters};
use chunkfs::chunkers::{FastChunker, GearChunker, RabinChunker, SizeParams};
use chunkfs::{Chunker, KB};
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

struct Case<'a> {
    dataset: &'a str,
    data: &'a [u8],
    sizes: SizeParams,
    seed: u64,
    samples: usize,
}

fn measure<C: Chunker>(case: &Case<'_>, name: &str, factory: impl Fn() -> C) -> Row {
    let mut times = Vec::new();
    let mut chunks = Vec::new();
    for _ in 0..case.samples {
        let mut chunker = factory();
        let empty = Vec::with_capacity(chunker.estimate_chunk_count(case.data));
        let start = Instant::now();
        let current = black_box(chunker.chunk_data(black_box(case.data), empty));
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
        assert!(chunk.length() > 0 && chunk.length() <= case.sizes.max);
        if index + 1 < chunks.len() {
            assert!(chunk.length() >= case.sizes.min);
        }
        position += chunk.length();
        if unique.insert(&case.data[chunk.range()]) {
            unique_bytes += chunk.length();
        }
    }
    assert_eq!(position, case.data.len());
    let mean = case.data.len() as f64 / chunks.len() as f64;
    let variance = chunks
        .iter()
        .map(|chunk| (chunk.length() as f64 - mean).powi(2))
        .sum::<f64>()
        / chunks.len() as f64;
    Row {
        dataset: case.dataset.to_owned(),
        algorithm: name.to_owned(),
        seed: case.seed,
        bytes: case.data.len(),
        min_size: case.sizes.min,
        target_avg: case.sizes.avg,
        max_size: case.sizes.max,
        samples: case.samples,
        median_seconds: median,
        mib_per_second: case.data.len() as f64 / (1024.0 * 1024.0) / median,
        chunk_count: chunks.len(),
        min_chunk: chunks.iter().map(|c| c.length()).min().unwrap(),
        max_chunk: chunks.iter().map(|c| c.length()).max().unwrap(),
        mean_chunk: mean,
        sd_chunk: variance.sqrt(),
        dedup_ratio: case.data.len() as f64 / unique_bytes as f64,
    }
}

fn sizes_for(avg: usize) -> SizeParams {
    SizeParams {
        min: avg / 4,
        avg,
        max: avg * 8,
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
        for avg in [4 * KB, 8 * KB, 16 * KB, 64 * KB] {
            let sizes = sizes_for(avg);
            let case = Case {
                dataset,
                data,
                sizes,
                seed,
                samples,
            };
            rows.push(measure(&case, "gear", || GearChunker::new(sizes).unwrap()));
            rows.push(measure(&case, "fastcdc", || FastChunker::new(sizes)));
            rows.push(measure(&case, "rabin", || RabinChunker::new(sizes)));
            rows.push(measure(&case, "ae", || ae::AeReference::new(sizes)));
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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("usage: gear-compare <csv> <synthetic-bytes> <seed> <samples>");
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
