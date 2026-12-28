#![cfg(feature = "chunkers")]

use chunkfs::chunkers::{ChunkerConfig, GearChunker};
use chunkfs::{Chunk, Chunker, KB, MB};
use rand::{RngCore, SeedableRng};

fn sizes(min: usize, avg: usize, max: usize) -> ChunkerConfig {
    ChunkerConfig::new(min, avg, max).unwrap()
}

fn random(size: usize, seed: u64) -> Vec<u8> {
    let mut bytes = vec![0; size];
    rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
    bytes
}

fn assert_coverage(data: &[u8], chunks: &[Chunk], sizes: ChunkerConfig) {
    let mut offset = 0;
    for (index, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.offset(), offset);
        assert!(chunk.length() > 0);
        assert!(chunk.length() <= sizes.max());
        if index + 1 < chunks.len() {
            assert!(chunk.length() >= sizes.min());
        }
        offset += chunk.length();
    }
    assert_eq!(offset, data.len());
}

/// The profile the paper reference is written for: the default 2/8/64 KiB,
/// so `d = log2(8 KiB) = 13`.
const MIN: usize = 2 * KB;
const MAX: usize = 64 * KB;
/// The 13 most significant bits of a 32-bit word, as a constant.
const MASK: u32 = 0xFFF8_0000;

/// Reference written straight from the paper for the default profile: a
/// 32-bit rolling hash `hash = (hash << 1) + gear[byte]` folded over the whole
/// chunk prefix, a boundary when the masked high bits are all zero, scanning
/// only after `min` bytes, a cut at `max` otherwise. The mask is a constant —
/// nothing is derived from the chunker's own mask arithmetic — so only the
/// table is shared with the chunker (the boundaries depend on its values).
fn paper_reference(data: &[u8], gear: &[u32; 256]) -> Vec<Chunk> {
    let mut result = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let limit = (offset + MAX).min(data.len());
        let mut hash = 0u32;
        let mut cut = limit;
        for position in offset..limit {
            hash = (hash << 1).wrapping_add(gear[data[position] as usize]);
            if position + 1 - offset >= MIN && hash & MASK == 0 {
                cut = position + 1;
                break;
            }
        }
        result.push(Chunk::new(offset, cut - offset));
        offset = cut;
    }
    result
}

#[test]
fn chunking_matches_the_paper_reference() {
    let data = random(256 * KB, 1);
    let mut chunker = GearChunker::default();
    assert_eq!(
        chunker.chunk_data(&data, vec![]),
        paper_reference(&data, chunker.gear_table())
    );

    // The same with a table of the test's own: the reference is independent
    // of the production table as well.
    let mut rng = rand::rngs::StdRng::seed_from_u64(5);
    let table: [u32; 256] = std::array::from_fn(|_| rng.next_u32());
    let mut chunker = GearChunker::with_gear_table(sizes(MIN, 8 * KB, MAX), table);
    assert_eq!(
        chunker.chunk_data(&data, vec![]),
        paper_reference(&data, &table)
    );
}

#[test]
fn chunks_cover_input_and_respect_bounds() {
    for seed in 0..3 {
        let data = random(100_000, seed);
        let sizes = sizes(2048, 8192, 65536);
        let mut chunker = GearChunker::new(sizes);
        let chunks = chunker.chunk_data(&data, vec![]);
        assert_coverage(&data, &chunks, sizes);
    }
}

#[test]
fn invalid_sizes_are_rejected_by_the_shared_config() {
    // Gear has no parameters of its own; the size bounds are the ones every
    // chunker shares.
    for (min, avg, max) in [(0, 256, 1024), (256, 64, 1024), (64, 256, 32)] {
        assert!(ChunkerConfig::new(min, avg, max).is_err());
    }
}

#[test]
fn segmented_feed_with_rest_carry_matches_the_whole_buffer() {
    // `StorageWriter::write` feeds `rest + segment` and keeps the last chunk
    // of every call as the next `rest`; chunking 2 MiB that way must give the
    // boundaries of chunking the whole buffer at once, covering every byte
    // exactly once.
    let data = random(2 * MB + 123, 9);
    let whole = GearChunker::default().chunk_data(&data, vec![]);

    let mut chunker = GearChunker::default();
    let mut rest: Vec<u8> = Vec::new();
    let mut rest_start = 0;
    let mut committed = Vec::new();
    for segment in data.chunks(MB) {
        let mut buffer = rest;
        buffer.extend_from_slice(segment);
        let mut chunks = chunker.chunk_data(&buffer, vec![]);
        let tail = chunks.pop().expect("non-empty buffer yields chunks");
        for chunk in chunks {
            committed.push(Chunk::new(rest_start + chunk.offset(), chunk.length()));
        }
        rest_start += tail.offset();
        rest = buffer[tail.range()].to_vec();
    }
    committed.push(Chunk::new(rest_start, rest.len()));

    assert_eq!(committed, whole);
    assert_coverage(&data, &committed, GearChunker::default().sizes());
}
