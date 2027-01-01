//! Compare complete backup chains. See benchmarks/hcrbocdc.md for measurement definitions.
use chunkfs::bench::generator::{DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters};
use chunkfs::bench::incremental::{chunk_version, measure, IncrementalScenario, Version};
use chunkfs::chunkers::{ChunkerConfig, FastChunker, GearChunker, HcrboChunker, HcrboStats};
use chunkfs::{Chunker, MB};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::time::Instant;

const SAMPLES: usize = 7;

#[derive(Serialize)]
struct Row {
    algorithm: &'static str,
    from_version: usize,
    to_version: usize,
    bytes: usize,
    edited_bytes: usize,
    chunks: usize,
    boundary_match_absolute: Option<f64>,
    boundary_match_absolute_outside_edits: Option<f64>,
    boundary_match_adjusted: Option<f64>,
    affected_bytes: usize,
    change_amplification: Option<f64>,
    reused_boundaries: Option<usize>,
    reused_fraction: Option<f64>,
    scanned_bytes: Option<u64>,
    skipped_scan_bytes: Option<u64>,
    sha256_bytes: Option<u64>,
    median_ns: u128,
    mib_per_second: f64,
    dedup_ratio: f64,
}

fn compare<C: Chunker>(
    versions: &[Version],
    name: &'static str,
    make: impl Fn() -> C,
    stats_of: impl Fn(&C) -> Option<HcrboStats>,
    writer: &mut csv::Writer<impl io::Write>,
) -> io::Result<()> {
    // Replay the entire chain so every timed version sees precisely its predecessor.
    let mut times = vec![Vec::with_capacity(SAMPLES); versions.len()];
    let mut stats = Vec::new();
    let mut history = HashSet::<[u8; 32]>::new();
    let mut logical = 0u64;
    let mut unique = 0u64;
    let mut cdc = make();
    let mut version = 0;
    let rows = measure(versions, name, |data| {
        let start = Instant::now();
        let chunks = chunk_version(&mut cdc, data);
        let counters = stats_of(&cdc);
        times[version].push(start.elapsed().as_nanos());
        version += 1;

        // Exact chunk identity by SHA-256, outside the chunking timer.
        logical += data.len() as u64;
        for chunk in &chunks {
            if history.insert(Sha256::digest(&data[chunk.range()]).into()) {
                unique += chunk.length() as u64;
            }
        }
        stats.push((counters, logical as f64 / unique as f64));
        chunks
    })?;
    for _ in 1..SAMPLES {
        let mut cdc = make();
        for (i, version) in versions.iter().enumerate() {
            let data = std::fs::read(&version.dataset.path)?;
            let start = Instant::now();
            let chunks = chunk_version(&mut cdc, &data);
            let counters = stats_of(&cdc);
            times[i].push(start.elapsed().as_nanos());
            assert_eq!(counters, stats[i].0);
            std::hint::black_box(chunks);
        }
    }

    for row in rows {
        let i = row.to_version;
        let (work, dedup_ratio) = stats[i];
        times[i].sort_unstable();
        let median_ns = times[i][SAMPLES / 2];
        writer.serialize(Row {
            algorithm: name,
            from_version: row.from_version,
            to_version: i,
            bytes: row.new_bytes,
            edited_bytes: row.edited_bytes,
            chunks: row.new_chunks,
            boundary_match_absolute: row.boundary_match_absolute,
            boundary_match_absolute_outside_edits: row.boundary_match_absolute_outside_edits,
            boundary_match_adjusted: row.boundary_match_adjusted,
            affected_bytes: row.affected_bytes,
            change_amplification: row.change_amplification,
            reused_boundaries: work.map(|s| s.reused_boundaries),
            reused_fraction: work.map(|s| s.reused_boundaries as f64 / row.new_chunks as f64),
            scanned_bytes: work.map(|s| s.scanned_bytes),
            skipped_scan_bytes: work.map(|s| row.new_bytes as u64 - s.scanned_bytes),
            sha256_bytes: work.map(|s| s.hashed_bytes),
            median_ns,
            mib_per_second: row.new_bytes as f64 / MB as f64 * 1e9 / median_ns as f64,
            dedup_ratio,
        })?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sizes = ChunkerConfig::new(2048, 8192, 65536).unwrap();
    let dir = tempfile::tempdir()?;
    let base = SeededGenerator::new(42).generate(SeededParameters::new(
        dir.path().join("v0"),
        16 * MB,
        DatasetKind::Random,
    ))?;
    let versions = IncrementalScenario {
        steps: 10,
        seed: 42,
        edit_count: 4,
        edit_percentage: 1,
    }
    .generate(base, dir.path())?;
    let mut writer = csv::Writer::from_writer(io::stdout().lock());
    compare(
        &versions,
        "HcrboCDC",
        || HcrboChunker::new(sizes),
        |c| Some(c.last_version_stats()),
        &mut writer,
    )?;
    compare(
        &versions,
        "Gear",
        || GearChunker::new(sizes.into()).unwrap(),
        |_| None,
        &mut writer,
    )?;
    compare(
        &versions,
        "FastCDC",
        || FastChunker::new(sizes.into()),
        |_| None,
        &mut writer,
    )?;
    writer.flush()?;
    Ok(())
}
