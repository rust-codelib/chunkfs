#![cfg(feature = "chunkers")]

use chunkfs::chunkers::{ChunkerConfig, RamChunker};
use chunkfs::{Chunk, Chunker};
use rand::{RngCore, SeedableRng};

/// Sizes and the window for them: max(avg - 256, avg / 2, min - 1), computed by hand.
const CASES: [((usize, usize, usize), usize); 8] = [
    ((2048, 8192, 65536), 7936),
    ((128, 1024, 1500), 768),
    ((300, 512, 4096), 299),
    ((64, 256, 1024), 128),
    ((1, 300, 310), 150),
    ((256, 256, 1024), 255),
    ((64, 64, 64), 63),
    ((1, 1, 1), 0),
];

fn chunker((min, avg, max): (usize, usize, usize)) -> RamChunker {
    RamChunker::new(ChunkerConfig::new(min, avg, max).unwrap())
}

fn random(size: usize, seed: u64) -> Vec<u8> {
    let mut bytes = vec![0; size];
    rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
    bytes
}

fn from_lengths(lengths: impl IntoIterator<Item = usize>) -> Vec<Chunk> {
    let mut offset = 0;
    let to_chunk = |length: usize| {
        offset += length;
        Chunk::new(offset - length, length)
    };
    lengths.into_iter().map(to_chunk).collect()
}

fn inputs(size: usize) -> [(&'static str, Vec<u8>); 4] {
    [
        ("random", random(size, 3)),
        (
            "small alphabet",
            random(size, 4).iter().map(|b| b % 4).collect(),
        ),
        ("zeros", vec![0; size]),
        ("repeated", random(1000, 5).repeat(size / 1000)),
    ]
}

fn assert_coverage(data: &[u8], chunks: &[Chunk], case: &str) {
    let mut offset = 0;
    for chunk in chunks {
        assert_eq!(chunk.offset(), offset, "{case}: gap or overlap");
        assert!(chunk.length() > 0, "{case}: empty chunk at {offset}");
        offset += chunk.length();
    }
    assert_eq!(offset, data.len(), "{case}: input is not covered");
}

/// Algorithm 2 of the RAM paper (DOI 10.1016/j.future.2017.02.013) with a chunk length limit.
fn reference(data: &[u8], window: usize, max: usize) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut max_value = 0;
    for (i, &byte) in data.iter().enumerate() {
        let length = i + 1 - start;
        if (length > window && byte >= max_value) || length == max {
            chunks.push(Chunk::new(start, length));
            start = i + 1;
            max_value = 0;
        } else if length <= window && byte > max_value {
            max_value = byte;
        }
    }
    if start < data.len() {
        chunks.push(Chunk::new(start, data.len() - start));
    }
    chunks
}

#[test]
fn empty_input_has_no_chunks_and_short_input_is_one_chunk() {
    for (sizes, window) in CASES {
        let mut chunker = chunker(sizes);
        let chunks = chunker.chunk_data(&[], vec![]);
        assert!(chunks.is_empty(), "sizes={sizes:?}: {chunks:?}");
        for length in [1, window.max(1), window + 1] {
            assert_eq!(
                chunker.chunk_data(&random(length, 1), vec![]),
                vec![Chunk::new(0, length)],
                "sizes={sizes:?}, length={length}"
            );
        }
    }
}

#[test]
fn zeros_are_cut_right_after_the_window() {
    for (sizes, window) in CASES {
        let data = vec![0u8; 5 * (window + 1) + window / 2];
        let expected = from_lengths(data.chunks(window + 1).map(<[u8]>::len));
        let chunks = chunker(sizes).chunk_data(&data, vec![]);
        assert_eq!(chunks, expected, "sizes={sizes:?}");
    }
}

#[test]
fn unmatched_window_maximum_forces_cuts_at_exactly_max() {
    for (sizes, window) in CASES {
        let max = sizes.2;
        for position in [0, window.saturating_sub(1)] {
            let mut data = random(4 * max + max / 2, 2);
            data.iter_mut().for_each(|byte| *byte /= 2);
            for block in data.chunks_mut(max) {
                if let Some(byte) = block.get_mut(position) {
                    *byte = 255;
                }
            }
            let expected = from_lengths(data.chunks(max).map(<[u8]>::len));
            let chunks = chunker(sizes).chunk_data(&data, vec![]);
            assert_eq!(chunks, expected, "sizes={sizes:?}, position={position}");
        }
    }
}

#[test]
fn random_data_is_covered_by_chunks_within_the_limits() {
    for (sizes, window) in CASES {
        let (min, _, max) = sizes;
        for seed in 0..3 {
            let case = format!("sizes={sizes:?}, seed={seed}");
            let data = random(200_003, seed);
            let chunks = chunker(sizes).chunk_data(&data, vec![]);
            assert_coverage(&data, &chunks, &case);
            let (last, full) = chunks.split_last().unwrap();
            assert!(last.length() <= max, "{case}: last {last:?}");
            for chunk in full {
                let allowed = min.max(window + 1)..=max;
                assert!(allowed.contains(&chunk.length()), "{case}: {chunk:?}");
            }
        }
    }
}

#[test]
fn boundaries_match_the_byte_by_byte_reference() {
    let inputs = inputs(100_003);
    for (sizes, window) in CASES {
        for (name, data) in &inputs {
            assert_eq!(
                chunker(sizes).chunk_data(data, vec![]),
                reference(data, window, sizes.2),
                "sizes={sizes:?}, data={name}"
            );
        }
    }
}

#[test]
fn mean_chunk_length_on_random_data_matches_the_documented_one() {
    let data = random(8 * 1024 * 1024, 6);

    // `window + E[256 / (256 - m)]`, where `m` is the maximum of `window` random bytes. It is close
    // to `avg` only from 1 KB on.
    for (avg, expected) in [
        (256, 283.2),
        (512, 457.9),
        (1024, 1017.6),
        (2048, 2047.9),
        (4096, 4096.0),
        (8192, 8192.0),
    ] {
        let chunks = chunker((avg / 4, avg, avg * 8)).chunk_data(&data, vec![]);
        let (last, full) = chunks.split_last().unwrap();
        let mean = (data.len() - last.length()) as f64 / full.len() as f64;
        let deviation = (mean / expected - 1.0).abs();
        assert!(deviation <= 0.01, "avg={avg}, mean={mean:.1}");
    }
}

/// Chunks data the way StorageWriter does: the last chunk is prepended to the next segment.
fn segmented(data: &[u8], mut chunker: RamChunker, segment_size: usize) -> Vec<Chunk> {
    let mut result = Vec::new();
    let mut rest = Vec::new();
    let mut committed = 0;
    for segment in data.chunks(segment_size) {
        rest.extend_from_slice(segment);
        let mut chunks = chunker.chunk_data(&rest, vec![]);
        let tail = chunks.pop().unwrap();
        for chunk in chunks {
            result.push(Chunk::new(committed + chunk.offset(), chunk.length()));
        }
        committed += tail.offset();
        rest = rest[tail.range()].to_vec();
    }
    if !rest.is_empty() {
        result.push(Chunk::new(committed, rest.len()));
    }
    result
}

#[test]
fn segmented_input_has_the_same_boundaries_as_the_whole_buffer() {
    let inputs = inputs(8193);
    for sizes in [(64, 256, 1024), (256, 256, 300), (1, 1, 1)] {
        for (name, data) in &inputs {
            let expected = chunker(sizes).chunk_data(data, vec![]);
            for segment in [1, 3, 128, 129, 1000, 4096] {
                assert_eq!(
                    segmented(data, chunker(sizes), segment),
                    expected,
                    "sizes={sizes:?}, data={name}, segment={segment}"
                );
            }
        }
    }
}

#[test]
fn unlimited_max_covers_the_input_without_overflow() {
    let sizes = (64, 256, usize::MAX);
    let data = random(100_003, 10);
    let chunks = chunker(sizes).chunk_data(&data, vec![]);
    assert_coverage(&data, &chunks, "random");

    let mut data = vec![0; 129 + 5000];
    data[129] = 255;
    let chunks = chunker(sizes).chunk_data(&data, vec![]);
    assert_eq!(chunks, from_lengths([129, 5000]), "no cut after 255");
}

#[test]
#[cfg(feature = "hashers")]
fn filesystem_round_trip_keeps_data_across_segments() {
    use chunkfs::hashers::Sha256Hasher;
    use chunkfs::{create_cdc_filesystem, MB};
    use std::collections::HashMap;

    let data = random(MB + 17, 11).repeat(2);
    let mut fs = create_cdc_filesystem(HashMap::new(), Sha256Hasher::default());
    let mut file = fs.create_file("ram", RamChunker::default()).unwrap();
    fs.write_from_stream(&mut file, data.as_slice()).unwrap();
    fs.close_file(file).unwrap();
    let file = fs.open_file_readonly("ram").unwrap();
    assert!(
        fs.read_file_complete(&file).unwrap() == data,
        "data differs"
    );
}
