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
