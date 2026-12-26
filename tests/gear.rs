#![cfg(feature = "chunkers")]

use chunkfs::chunkers::{GearChunker, SizeParams};
use chunkfs::{Chunk, Chunker};
use rand::{RngCore, SeedableRng};

fn random(size: usize, seed: u64) -> Vec<u8> {
    let mut bytes = vec![0; size];
    rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
    bytes
}

fn assert_coverage(data: &[u8], chunks: &[Chunk], sizes: SizeParams) {
    let mut offset = 0;
    for (index, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.offset(), offset);
        assert!(chunk.length() > 0);
        assert!(chunk.length() <= sizes.max);
        if index + 1 < chunks.len() {
            assert!(chunk.length() >= sizes.min);
        }
        offset += chunk.length();
    }
    assert_eq!(offset, data.len());
}

/// An independent bitwise reference without the fast-forward optimization.
fn reference(data: &[u8], sizes: SizeParams) -> Vec<Chunk> {
    let gear = *GearChunker::default().gear_table();
    let span = (sizes.avg - sizes.min).max(1);
    let depth = (span as f64).log2().floor() as u32;
    let mask = (1u64 << depth) - 1;
    let mut result = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let limit = sizes.max.min(data.len() - offset);
        if data.len() - offset <= sizes.min {
            // Tail shorter than or equal to min: one final chunk.
            result.push(Chunk::new(offset, data.len() - offset));
            break;
        }
        let mut hash = 0u64;
        for &byte in &data[offset..offset + sizes.min] {
            hash = (hash << 1).wrapping_add(gear[byte as usize]);
        }
        let mut cut = limit;
        for position in sizes.min..limit {
            hash = (hash << 1).wrapping_add(gear[data[offset + position] as usize]);
            if hash & mask == 0 {
                cut = position + 1;
                break;
            }
        }
        result.push(Chunk::new(offset, cut));
        offset += cut;
    }
    result
}

#[test]
fn chunking_matches_independent_reference_for_plain_masks() {
    let sizes = SizeParams {
        min: 64,
        avg: 256,
        max: 1024,
    };
    for seed in 0..3 {
        let data = random(8192, seed);
        let mut chunker = GearChunker::new(sizes).unwrap();
        assert_eq!(chunker.chunk_data(&data, vec![]), reference(&data, sizes));
    }
}

#[test]
fn chunks_cover_input_and_respect_bounds() {
    for seed in 0..3 {
        let data = random(100_000, seed);
        let sizes = SizeParams {
            min: 2048,
            avg: 8192,
            max: 65536,
        };
        let mut chunker = GearChunker::new(sizes).unwrap();
        let chunks = chunker.chunk_data(&data, vec![]);
        assert_coverage(&data, &chunks, sizes);
    }
}

#[test]
fn invalid_parameters_are_rejected() {
    for (min, avg, max) in [(0, 256, 1024), (256, 64, 1024), (64, 256, 32)] {
        assert!(GearChunker::new(SizeParams { min, avg, max }).is_err());
    }
}
