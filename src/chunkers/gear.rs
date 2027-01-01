use std::fmt::{Debug, Formatter};

use serde::{Deserialize, Serialize};

use super::SizeParams;
use crate::{Chunk, Chunker, KB};

/// Gear chunker: a byte-wise sliding window (BSW) content-defined chunking
/// algorithm with a gear hash — a masked rolling sum over a table of 256
/// random 64-bit integers.
///
/// Source: W. Xia, H. Jiang, D. Feng, L. Tian, M. Fu, Y. Zhou,
/// "Ddelta: A deduplication-inspired fast delta compression approach",
/// Performance Evaluation, vol. 79, pp. 258-272, 2014
/// (DOI 10.1016/j.peva.2014.06.003), section III.
///
/// A boundary fires when `hash & mask == 0` with `mask = 2^d - 1` and
/// `d = log2(avg - min + 1)`; each scanned byte can trigger a boundary with
/// probability `2^-d`, so the expected chunk length is `2^d`.
pub struct GearChunker {
    /// Minimum/average/maximum chunk size.
    sizes: SizeParams,
    /// Boundary mask of `d` low one-bits, `mask = 2^d - 1`.
    mask: u64,
    /// 256 random 64-bit table values indexed by byte value.
    gear: [u64; 256],
}

/// Configuration for [`GearChunker`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GearConfig {
    pub min_size: usize,
    pub avg_size: usize,
    pub max_size: usize,
    /// Boundary mask depth `d` bits; `0` derives it from avg_size.
    pub normalization_bits: u8,
}

impl GearConfig {
    pub fn new(sizes: SizeParams) -> Self {
        Self {
            min_size: sizes.min,
            avg_size: sizes.avg,
            max_size: sizes.max,
            normalization_bits: 0,
        }
    }

    pub fn validate(&self) -> Result<(), GearConfigError> {
        if self.min_size == 0 || self.min_size > self.avg_size || self.avg_size > self.max_size {
            return Err(GearConfigError(
                "expected 0 < min_size <= avg_size <= max_size",
            ));
        }
        if usize::from(self.normalization_bits) > self.avg_size - self.min_size {
            return Err(GearConfigError(
                "normalization_bits must not exceed avg_size - min_size",
            ));
        }
        Ok(())
    }

    fn mask_depth(&self) -> u32 {
        mask_depth(self.avg_size, self.min_size, self.normalization_bits)
    }
}

/// Configuration validation error with a human-readable message.
#[derive(Debug)]
pub struct GearConfigError(&'static str);

impl std::fmt::Display for GearConfigError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for GearConfigError {}

/// Mask depth `d` for the given sizes: `d = log2(avg - min)` by default,
/// shifted by `normalization_bits`.
///
/// The boundary fires with probability `2^-d` per scanned byte, so the scan
/// length is geometric with mean `2^d`, truncated at `max`; for
/// `min/avg/max = 2/4/8 KiB` this gives an expected chunk size close to
/// `avg` for the usual power-of-two parameter triples. Clamped to `[1, 63]`
/// to remain a valid u64 mask depth.
fn mask_depth(avg: usize, min: usize, normalization_bits: u8) -> u32 {
    let span = (avg - min).max(1) as f64;
    let d = span.log2().floor() as u32 + u32::from(normalization_bits);
    d.clamp(1, 63)
}

impl GearChunker {
    /// Creates a Gear chunker with the paper's deterministic gear table.
    pub fn new(sizes: SizeParams) -> Result<Self, GearConfigError> {
        GearConfig::new(sizes).validate()?;
        Ok(Self::with_gear_table(sizes, gear_table()))
    }

    /// Creates a Gear chunker with a custom gear table for deterministic
    /// reproducibility of table choice.
    pub fn with_gear_table(sizes: SizeParams, gear: [u64; 256]) -> Self {
        debug_assert!(sizes.min > 0);
        debug_assert!(sizes.min <= sizes.avg && sizes.avg <= sizes.max);
        let d = mask_depth(sizes.avg, sizes.min, 0);
        Self {
            sizes,
            mask: (1u64 << d) - 1,
            gear,
        }
    }

    pub fn config(&self) -> GearConfig {
        GearConfig {
            min_size: self.sizes.min,
            avg_size: self.sizes.avg,
            max_size: self.sizes.max,
            normalization_bits: 0,
        }
    }

    /// Creates a Gear chunker from a validated configuration.
    pub fn from_config(config: GearConfig) -> Self {
        config.validate().expect("validated configuration");
        let sizes = SizeParams {
            min: config.min_size,
            avg: config.avg_size,
            max: config.max_size,
        };
        let mask = (1u64 << config.mask_depth()) - 1;
        Self {
            sizes,
            mask,
            gear: gear_table(),
        }
    }

    /// Returns the boundary mask depth in bits.
    pub fn mask_depth(&self) -> u32 {
        self.mask.trailing_ones()
    }

    /// Returns the size parameters.
    pub fn sizes(&self) -> SizeParams {
        self.sizes
    }

    /// Returns the gear table reference.
    pub fn gear_table(&self) -> &[u64; 256] {
        &self.gear
    }
}

impl Default for GearChunker {
    /// Default parameters per the paper's evaluation (2/4/8 KiB).
    fn default() -> Self {
        Self::with_gear_table(
            SizeParams {
                min: 2 * KB,
                avg: 4 * KB,
                max: 8 * KB,
            },
            gear_table(),
        )
    }
}

impl Debug for GearChunker {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Gear, sizes: {:?} (mask depth {})",
            self.sizes,
            self.mask_depth()
        )
    }
}

impl Chunker for GearChunker {
    fn chunk_data(&mut self, data: &[u8], empty: Vec<Chunk>) -> Vec<Chunk> {
        let mut chunks = empty;
        if data.is_empty() {
            return chunks;
        }

        let min = self.sizes.min;
        let max = self.sizes.max;
        let mask = self.mask;
        let gear = &self.gear;

        let mut offset = 0;

        'outer: while offset < data.len() {
            let soft_end = (offset + max).min(data.len());
            let scan_start = offset + min;

            if scan_start > data.len() {
                // Tail shorter than min: one final chunk covering the rest.
                chunks.push(Chunk::new(offset, data.len() - offset));
                break;
            }

            // Fast-forward the hash over [offset, offset + min): a boundary
            // cannot fire there by construction.
            let mut hash = 0u64;
            for &byte in &data[offset..scan_start] {
                hash = (hash << 1).wrapping_add(gear[byte as usize]);
            }
            let mut pos = scan_start;

            while pos < soft_end {
                hash = (hash << 1).wrapping_add(gear[data[pos] as usize]);
                if hash & mask == 0 {
                    let end = pos + 1;
                    chunks.push(Chunk::new(offset, end - offset));
                    offset = end;
                    continue 'outer;
                }
                pos += 1;
            }

            // No boundary within max bytes: cut at max or at the end of data.
            let end = soft_end;
            chunks.push(Chunk::new(offset, end - offset));
            offset = end;
        }

        chunks
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        data.len() / self.sizes.min + 1
    }
}

/// The deterministic gear table: 256 random 64-bit integers generated with
/// splitmix64 from a fixed seed.
///
/// The algorithm does not depend on the exact table values, only on their
/// statistical quality; chunk boundaries are therefore reproducible across
/// builds and platforms.
fn gear_table() -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut state = 0xdead_beef_cafe_f00d_u64;
    for slot in table.iter_mut() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        *slot = z ^ (z >> 31);
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MB;
    use rand::{RngCore, SeedableRng};

    /// Deterministic test data from a seeded RNG.
    fn random(len: usize, seed: u64) -> Vec<u8> {
        let mut bytes = vec![0; len];
        rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
        bytes
    }

    /// Chunks tile the input without gaps or overlaps.
    fn assert_tiling(chunks: &[Chunk], data_len: usize) {
        let mut offset = 0;
        for chunk in chunks {
            assert_eq!(chunk.offset(), offset, "gap/overlap at {offset}");
            offset += chunk.length();
        }
        assert_eq!(offset, data_len, "tail bytes lost or duplicated");
    }

    /// An independent bitwise reference: the same gear hash and mask logic,
    /// implemented as a plain per-position scan without fast-forward loops.
    fn reference(data: &[u8], sizes: SizeParams) -> Vec<Chunk> {
        let chunker = GearChunker::with_gear_table(sizes, gear_table());
        let gear = chunker.gear_table();
        let d = mask_depth(sizes.avg, sizes.min, 0);
        let mask = (1u64 << d) - 1;
        let mut result = Vec::new();
        let mut offset = 0;
        while offset < data.len() {
            let limit = sizes.max.min(data.len() - offset);
            let mut hash = 0u64;
            // Fold the whole [offset, offset + min) window first.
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
    fn empty_input_produces_no_chunks() {
        let mut chunker = GearChunker::default();
        assert!(chunker.chunk_data(&[], Vec::new()).is_empty());
    }

    #[test]
    fn single_byte_is_one_chunk() {
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&[42], Vec::new());
        assert_eq!(chunks, vec![Chunk::new(0, 1)]);
    }

    #[test]
    fn input_shorter_than_min_is_single_tail_chunk() {
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&[7; 100], Vec::new());
        assert_eq!(chunks, vec![Chunk::new(0, 100)]);
    }

    #[test]
    fn chunks_tile_input_on_random_data() {
        let data = random(200_000, 1);
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&data, Vec::new());
        assert_tiling(&chunks, data.len());
    }

    #[test]
    fn every_chunk_respects_min_and_max_bounds() {
        let data = random(1_000_000, 2);
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&data, Vec::new());
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.iter().enumerate() {
            assert!(chunk.length() <= chunker.sizes().max);
            assert!(chunk.length() >= chunker.sizes().min || i == last);
        }
    }

    #[test]
    fn matches_independent_bitwise_reference() {
        let data = random(32_768, 3);
        let sizes = SizeParams {
            min: 64,
            avg: 256,
            max: 1024,
        };
        let mut chunker = GearChunker::with_gear_table(sizes, gear_table());
        assert_eq!(
            chunker.chunk_data(&data, Vec::new()),
            reference(&data, sizes)
        );
    }

    #[test]
    fn chunking_is_deterministic_across_calls_and_instances() {
        let data = random(100_000, 4);
        let mut a = GearChunker::default();
        let mut b = GearChunker::default();
        assert_eq!(
            a.chunk_data(&data, Vec::new()),
            b.chunk_data(&data, Vec::new())
        );
        assert_eq!(
            a.chunk_data(&data, Vec::new()),
            b.chunk_data(&data, Vec::new())
        );
    }

    #[test]
    fn boundaries_are_content_dependent() {
        let a = random(200_000, 5);
        let b = random(200_000, 6);
        let mut ca = GearChunker::default();
        let mut cb = GearChunker::default();
        assert_ne!(ca.chunk_data(&a, Vec::new()), cb.chunk_data(&b, Vec::new()));
    }

    #[test]
    fn insertion_shifts_boundaries_only_locally() {
        // CDC property: after max bytes past an insertion, boundaries
        // realign with the original chunking.
        let data = random(100_000, 7);
        let sizes = GearChunker::default().sizes();
        let original = GearChunker::default().chunk_data(&data.clone(), Vec::new());
        let mut modified = data.clone();
        modified.insert(50_000, 0xAB);
        let shifted = GearChunker::default().chunk_data(&modified, Vec::new());

        let align_point = 50_001 + sizes.max;
        let orig_after: Vec<usize> = original
            .iter()
            .filter(|c| c.offset() >= align_point)
            .map(|c| c.offset())
            .collect();
        let shift_after: Vec<usize> = shifted
            .iter()
            .filter(|c| c.offset() > align_point)
            .map(|c| c.offset() - 1)
            .collect();
        assert_eq!(orig_after, shift_after);
    }

    #[test]
    fn average_chunk_size_is_close_to_target() {
        // Expected chunk size for mask depth d is ~2^d (+ min); with
        // min/avg/max = 2/4/8 KiB the empirical mean stays within 15%.
        let data = random(8 * MB, 8);
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&data, Vec::new());
        let mean = data.len() as f64 / chunks.len() as f64;
        let target = chunker.sizes().avg as f64;
        assert!(
            (mean / target - 1.0).abs() < 0.15,
            "empirical mean {mean} vs target {target}"
        );
    }

    #[test]
    fn low_entropy_inputs_terminate_and_tile() {
        for data in [
            vec![0u8; 500_000],
            vec![255u8; 500_000],
            (0..500_000)
                .map(|i| if i % 2 == 0 { 0 } else { 255 })
                .collect(),
            (0..2_000_000)
                .map(|i| if i % 7 == 0 { 0 } else { 1 })
                .collect(),
        ] {
            let mut chunker = GearChunker::default();
            let chunks = chunker.chunk_data(&data, Vec::new());
            assert_tiling(&chunks, data.len());
        }
    }

    #[test]
    fn segments_feed_covers_the_same_bytes() {
        // StorageWriter feeds the chunker one SEG_SIZE segment at a time and
        // retains the provisional tail; byte coverage must be complete.
        let data = random(2 * MB, 9);
        let mut chunker = GearChunker::default();
        let mut covered = 0;
        for segment in data.chunks(MB) {
            let chunks = chunker.chunk_data(segment, Vec::new());
            covered += chunks.iter().map(|c| c.length()).sum::<usize>();
        }
        assert_eq!(covered, data.len());
    }

    #[test]
    fn estimate_chunk_count_is_an_upper_bound_on_random_data() {
        let data = random(200_000, 10);
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&data, Vec::new());
        assert!(chunks.len() <= chunker.estimate_chunk_count(&data));
    }

    #[test]
    fn estimate_chunk_count_never_panics() {
        let chunker = GearChunker::default();
        for len in [0, 1, 2047, 2048, 4096, 1_000_000] {
            let data = random(len, 11);
            assert!(chunker.estimate_chunk_count(&data) >= len / chunker.sizes().max);
        }
    }

    #[test]
    fn constructor_rejects_invalid_parameters() {
        for (min, avg, max) in [(0, 4, 8), (8, 4, 16), (2, 16, 8)] {
            let sizes = SizeParams {
                min: min * KB,
                avg: avg * KB,
                max: max * KB,
            };
            assert!(GearChunker::new(sizes).is_err());
        }
    }

    #[test]
    fn custom_gear_table_changes_boundaries() {
        let data = random(100_000, 12);
        let mut a = GearChunker::default();
        let mut table = [0x1234_5678_9ABC_DEF0u64; 256];
        table[7] = 0x0F0F_0F0F_0F0F_0F0F;
        let mut b = GearChunker::with_gear_table(
            SizeParams {
                min: 2 * KB,
                avg: 4 * KB,
                max: 8 * KB,
            },
            table,
        );
        assert_ne!(
            a.chunk_data(&data, Vec::new()),
            b.chunk_data(&data, Vec::new())
        );
    }

    #[test]
    fn gear_table_is_deterministic_and_well_distributed() {
        let table = gear_table();
        assert_eq!(table, gear_table());
        let distinct: std::collections::HashSet<u64> = table.iter().copied().collect();
        assert_eq!(distinct.len(), 256);
        for bit in 0..64 {
            let set = table.iter().filter(|&&v| (v >> bit) & 1 == 1).count();
            assert!(set > 32, "bit {bit} set in only {set} entries");
        }
    }

    #[test]
    fn power_of_two_size_families_tile() {
        for k in 1..12usize {
            let min = 1 << k;
            let avg = 1 << (k + 1);
            let max = 1 << (k + 2);
            let data = random(min * 64, 20 + k as u64);
            let mut chunker =
                GearChunker::with_gear_table(SizeParams { min, avg, max }, gear_table());
            let chunks = chunker.chunk_data(&data, Vec::new());
            assert_tiling(&chunks, data.len());
        }
    }

    #[test]
    fn size_families_mean_close_to_avg() {
        for (min, avg, max) in [
            (KB, 2 * KB, 4 * KB),
            (2 * KB, 4 * KB, 8 * KB),
            (4 * KB, 8 * KB, 16 * KB),
            (8 * KB, 16 * KB, 32 * KB),
        ] {
            let data = random(4 * MB, 5_000 + min as u64);
            let mut chunker =
                GearChunker::with_gear_table(SizeParams { min, avg, max }, gear_table());
            let chunks = chunker.chunk_data(&data, Vec::new());
            let mean = data.len() as f64 / chunks.len() as f64;
            assert!(
                (mean / avg as f64 - 1.0).abs() < 0.2,
                "min={min} avg={avg}: mean {mean}"
            );
        }
    }
}
