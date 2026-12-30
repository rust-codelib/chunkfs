//! RAM (Rapid Asymmetric Maximum) chunker.
use std::fmt::{Debug, Formatter};

use super::ChunkerConfig;
use crate::{Chunk, Chunker, KB};

/// Number of byte values. The maximum of a large window of random bytes is almost always 255, and
/// the next such byte is this far away on average.
const BYTE_VALUES: usize = 256;

/// Chunker that utilizes RAM (Rapid Asymmetric Maximum), a hashless CDC algorithm.
///
/// It takes the maximum byte of a fixed window at the start of the chunk and cuts right after the
/// first later byte that is not less than it. A chunk that reaches the maximum size is cut there.
///
/// Source: R. N. S. Widodo, H. Lim, M. Atiquzzaman, "A new content-defined chunking algorithm for
/// data deduplication in cloud storage", Future Generation Computer Systems, vol. 71,
/// pp. 145-156, 2017, DOI 10.1016/j.future.2017.02.013. Algorithm 2 with the chunk size limit that
/// the paper calls RAML. The paper sets the limit to four windows, here it is `max`.
///
/// # Window size
///
/// The paper tunes the window by hand. Here it is derived from the sizes as
/// `max(avg - 256, avg / 2, min - 1)`:
/// - `avg - 256` gives the target average on random data for `avg` of at least 1 KB;
///   arXiv:2409.06066 (section IV-B) proposes this approximation for the related AE algorithm and
///   averages of at least 2 KB;
/// - `avg / 2` is a rough fallback for `avg < 512`;
/// - `min - 1` enforces the minimum size, which the paper does not have.
///
/// # Limitations
///
/// - Every chunk but the last is longer than the window, so `min` has an effect only when it is
///   above the window: with sizes of 2/8/64 KB chunks are at least 7937 bytes long.
/// - The average size is met only on random data and only for `avg` of at least 1 KB. Below that it
///   drifts away from `avg`: 458 bytes for `avg = 512` and 283 bytes for `avg = 256`.
/// - On equal bytes the first byte after the window already matches, so every chunk but the last is
///   exactly `window + 1` bytes long. These cuts do not survive a byte shift.
/// - On low-entropy data a large byte in the window may have no match later. Such chunks are cut at
///   `max` regardless of the content, and these cuts do not survive a byte shift.
pub struct RamChunker {
    sizes: ChunkerConfig,
    window: usize,
}

impl RamChunker {
    /// Creates a chunker with the window derived from `sizes`, see [Window size](Self#window-size).
    ///
    /// Any [`ChunkerConfig`] is accepted: it guarantees `0 < min <= avg <= max`.
    pub fn new(sizes: ChunkerConfig) -> Self {
        // `0 < min <= avg <= max` keeps `min - 1` from underflowing and every term below `max`, so
        // `min - 1 <= window <= max - 1` and `window + 1` cannot overflow.
        let window = sizes
            .avg()
            .saturating_sub(BYTE_VALUES)
            .max(sizes.avg() / 2)
            .max(sizes.min() - 1);
        Self { sizes, window }
    }
}

impl Default for RamChunker {
    fn default() -> Self {
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 64 * KB).expect("default sizes are ordered");
        Self::new(sizes)
    }
}

impl Debug for RamChunker {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "RAM, sizes: {:?}, window: {}", self.sizes, self.window)
    }
}

impl Chunker for RamChunker {
    fn chunk_data(&mut self, data: &[u8], empty: Vec<Chunk>) -> Vec<Chunk> {
        let mut chunks = empty;
        let mut offset = 0;
        while offset < data.len() {
            let length = chunk_length(&data[offset..], self.window, self.sizes.max());
            chunks.push(Chunk::new(offset, length));
            offset += length;
        }
        chunks
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        data.len() / (self.window + 1) + 1
    }
}

/// Length of the chunk at the start of `data`, including the byte that ends it.
fn chunk_length(data: &[u8], window: usize, max: usize) -> usize {
    let limit = data.len().min(max);
    if limit <= window {
        return limit;
    }
    let (window_bytes, rest) = data[..limit].split_at(window);
    let maximum = window_bytes.iter().copied().max().unwrap_or(0);
    rest.iter()
        .position(|&byte| byte >= maximum)
        .map_or(limit, |index| window + index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunker(min: usize, avg: usize, max: usize) -> RamChunker {
        RamChunker::new(ChunkerConfig::new(min, avg, max).unwrap())
    }

    #[test]
    fn window_follows_average_and_minimum() {
        for ((min, avg, max), window) in [
            ((2048, 8192, 65536), 7936),
            ((8192, 8192, 65536), 8191),
            ((1, 512, 1024), 256),
            ((1, 300, 1024), 150),
            ((1, 1, 1), 0),
        ] {
            assert_eq!(chunker(min, avg, max).window, window, "{min}/{avg}/{max}");
        }
    }

    #[test]
    fn cut_byte_is_the_first_one_not_less_than_the_window_maximum() {
        let data = [12, 80, 45, 33, 20, 7, 61, 95, 1, 2];
        assert_eq!(chunk_length(&data, 4, 100), 8);
        let equal = [12, 80, 45, 33, 20, 80, 95];
        assert_eq!(chunk_length(&equal, 4, 100), 6);
        let adjacent = [12, 80, 45, 33, 81, 95];
        assert_eq!(chunk_length(&adjacent, 4, 100), 5);
    }

    #[test]
    fn chunk_without_a_match_ends_at_the_limit_or_the_end_of_data() {
        let data = [9, 1, 1, 1, 1, 1, 1, 1];
        assert_eq!(chunk_length(&data, 2, 5), 5);
        assert_eq!(chunk_length(&data, 2, 100), 8);
        assert_eq!(chunk_length(&data[..1], 2, 100), 1);
    }

    #[test]
    fn estimate_is_an_upper_bound() {
        let mut chunker = chunker(1, 300, 1024);
        for size in [0, 1, 150, 151, 152, 10_000] {
            let data = vec![0; size];
            let count = chunker.chunk_data(&data, vec![]).len();
            assert!(chunker.estimate_chunk_count(&data) >= count, "{size}");
        }
    }
}
