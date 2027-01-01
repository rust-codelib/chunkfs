#![cfg(feature = "chunkers")]

use chunkfs::chunkers::{ChunkerConfig, HcrboChunker};
use chunkfs::{Chunk, Chunker};

fn chunk_version(chunker: &mut dyn Chunker, data: &[u8]) -> Vec<Chunk> {
    let chunks = chunker.chunk_data(data, Vec::new());
    chunker.finish_version();
    chunks
}

#[test]
fn empty_version_clears_history_through_the_shared_interface() {
    let mut cdc = HcrboChunker::new(ChunkerConfig::new(64, 256, 2048).unwrap());
    let data = [1; 1024];
    let chunks = chunk_version(&mut cdc, &data);
    assert_eq!(chunk_version(&mut cdc, &data), chunks);
    assert_eq!(cdc.last_version_stats().reused_boundaries, chunks.len());

    assert!(chunk_version(&mut cdc, &[]).is_empty());
    assert_eq!(chunk_version(&mut cdc, &data), chunks);
    assert_eq!(cdc.last_version_stats().reused_boundaries, 0);
    assert_eq!(cdc.last_version_stats().scanned_bytes, data.len() as u64);
}

#[cfg(feature = "bench")]
#[test]
fn incremental_history_is_promoted_after_each_complete_version() {
    use chunkfs::bench::generator::{
        DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters,
    };
    use chunkfs::bench::incremental::{chunk_version, measure, IncrementalScenario};

    let dir = tempfile::tempdir().unwrap();
    let base = SeededGenerator::new(42)
        .generate(SeededParameters::new(
            dir.path().join("v0"),
            65536,
            DatasetKind::Random,
        ))
        .unwrap();
    let versions = IncrementalScenario {
        steps: 4,
        seed: 42,
        edit_percentage: 1,
        edit_count: 3,
    }
    .generate(base, dir.path())
    .unwrap();
    let mut cdc = HcrboChunker::new(ChunkerConfig::new(64, 256, 2048).unwrap());
    let mut stats = Vec::new();
    let rows = measure(&versions, "HcrboCDC", |data| {
        let chunks = chunk_version(&mut cdc, data);
        stats.push(cdc.last_version_stats());
        chunks
    })
    .unwrap();
    assert_eq!(stats[0].reused_boundaries, 0);
    assert_eq!(stats[0].scanned_bytes, 65536);
    assert_eq!(rows.len(), 4);
    for row in rows {
        let work = stats[row.to_version];
        assert!(work.reused_boundaries > 0 && work.reused_boundaries < row.new_chunks);
        assert!(work.scanned_bytes > 0 && work.scanned_bytes < row.new_bytes as u64);
        assert!(work.hashed_bytes >= row.new_bytes as u64);
        assert!(row.boundary_match_adjusted.unwrap() > 0.0);
    }
}
