use std::fmt::{Debug, Formatter};

use super::ChunkerConfig;
use crate::{Chunk, Chunker, KB};

/// Gear chunker: a byte-wise sliding window (BSW) content-defined chunking
/// algorithm with a gear hash — a masked rolling sum over a table of 256
/// random 32-bit integers.
///
/// Source: W. Xia, H. Jiang, D. Feng, L. Tian, M. Fu, Y. Zhou,
/// "Ddelta: A deduplication-inspired fast delta compression approach",
/// Performance Evaluation, vol. 79, pp. 258-272, 2014
/// (DOI 10.1016/j.peva.2014.06.003), section III.
///
/// The rolling hash is `hash = (hash << 1) + gear[byte]` over a `u32`, and a
/// boundary fires when the `d` most significant bits of the hash are all zero
/// (the paper contrasts these high-bit masks with the low-bit masks of
/// Rabin-style fingerprinting). The paper sets `d = log2(M)` for a target
/// mean chunk size `M`; here `d = floor(log2(avg))` — rounded down explicitly,
/// so that `2^d <= avg` — clamped to `1..=31`. Every scanned byte triggers the
/// boundary with probability `2^-d`; the first candidate cut is at exactly
/// `min` bytes after the previous cut, so the expected chunk length is about
/// `min + 2^d`.
pub struct GearChunker {
    /// Minimum/average/maximum chunk size.
    sizes: ChunkerConfig,
    /// Boundary mask of the `d` most significant one-bits, `!(u32::MAX >> d)`.
    mask: u32,
    /// 256 random 32-bit table values indexed by byte value.
    gear: [u32; 256],
}

/// Width of the gear hash in bits; a byte's contribution to the rolling hash
/// is shifted out after this many further bytes.
const HASH_BITS: usize = 32;

/// Mask depth `d = floor(log2(avg))`, clamped to `1..=31`.
///
/// `floor(log2(avg))` is the index of the highest set bit of `avg`, computed
/// in integers (`avg >= 1` is guaranteed by [`ChunkerConfig`]). The depth is
/// capped below the hash width so that the mask always leaves at least one
/// free bit: at `d = 32` the boundary would degenerate to `hash == 0` and
/// `1 << d` would not fit a `u32`.
fn mask_depth(avg: usize) -> u32 {
    debug_assert!(avg > 0);
    (usize::BITS - 1 - avg.leading_zeros()).clamp(1, u32::BITS - 1)
}

impl GearChunker {
    /// Creates a Gear chunker with the paper's deterministic gear table.
    ///
    /// The sizes arrive validated — [`ChunkerConfig`] guarantees
    /// `0 < min <= avg <= max` on construction and deserialization — and the
    /// mask depth derived from `avg` always fits the 32-bit hash, so
    /// construction cannot fail.
    pub fn new(sizes: ChunkerConfig) -> Self {
        Self::with_gear_table(sizes, gear_table())
    }

    /// Creates a Gear chunker with a custom gear table, for deterministic
    /// reproducibility of the table choice.
    pub fn with_gear_table(sizes: ChunkerConfig, gear: [u32; 256]) -> Self {
        let depth = mask_depth(sizes.avg());
        Self {
            sizes,
            mask: !(u32::MAX >> depth),
            gear,
        }
    }

    /// Returns the boundary mask depth in bits.
    pub fn mask_depth(&self) -> u32 {
        self.mask.leading_ones()
    }

    /// Returns the size configuration.
    pub fn sizes(&self) -> ChunkerConfig {
        self.sizes
    }

    /// Returns the gear table reference.
    pub fn gear_table(&self) -> &[u32; 256] {
        &self.gear
    }
}

impl Default for GearChunker {
    /// The sizes of the paper's deduplication evaluation: 2/8/64 KiB.
    fn default() -> Self {
        Self::new(ChunkerConfig::new(2 * KB, 8 * KB, 64 * KB).expect("ordered default sizes"))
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

        let min = self.sizes.min();
        let max = self.sizes.max();
        let mask = self.mask;
        let gear = &self.gear;

        let mut offset = 0;

        'outer: while offset < data.len() {
            // `max` may be `usize::MAX` ("no upper bound"): saturate instead of
            // overflowing, which would wrap `soft_end` below `offset` and make
            // the loop cut empty chunks forever (or panic on the overflow check
            // in a debug build).
            let soft_end = offset.saturating_add(max).min(data.len());
            let scan_start = offset.saturating_add(min);

            if scan_start > data.len() {
                // Tail shorter than min: one final chunk covering the rest.
                chunks.push(Chunk::new(offset, data.len() - offset));
                break;
            }

            // The hash shifts left by one bit per byte, so a byte's
            // contribution is fully gone after `HASH_BITS` further bytes: only
            // the last 32 bytes of the skipped prefix can influence the hash at
            // the first scan position. Folding fewer bytes keeps the boundaries
            // identical to folding the whole prefix (checked against the paper
            // reference in the tests).
            //
            // The first checked position is `scan_start - 1`, the last byte of
            // the skipped prefix: the boundary at exactly `min` bytes after the
            // previous cut is a candidate, like in the paper reference and in
            // QuickCDC (`scan_start >= 1` because `ChunkerConfig` guarantees
            // `min >= 1`).
            let fold_start = scan_start.saturating_sub(HASH_BITS).max(offset);
            let mut hash = 0u32;
            for &byte in &data[fold_start..scan_start - 1] {
                hash = (hash << 1).wrapping_add(gear[byte as usize]);
            }
            let mut pos = scan_start - 1;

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
        data.len() / self.sizes.min() + 1
    }
}

/// The deterministic gear table: 256 random 32-bit integers generated with
/// splitmix64 (truncated to 32 bits) from a fixed seed.
///
/// The algorithm does not depend on the exact table values, only on their
/// statistical quality; chunk boundaries are therefore reproducible across
/// builds and platforms.
fn gear_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut state = 0xdead_beef_cafe_f00d_u64;
    for slot in table.iter_mut() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        *slot = (z ^ (z >> 31)) as u32;
    }
    table
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::MB;
    use rand::{RngCore, SeedableRng};

    /// Deterministic test data from a seeded RNG.
    fn random(len: usize, seed: u64) -> Vec<u8> {
        let mut bytes = vec![0; len];
        rand::rngs::StdRng::seed_from_u64(seed).fill_bytes(&mut bytes);
        bytes
    }

    /// Deterministic random gear table for tests that must not share the
    /// production table.
    fn random_table(seed: u64) -> [u32; 256] {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        std::array::from_fn(|_| rng.next_u32())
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

    /// Validated sizes for tests.
    fn sizes(min: usize, avg: usize, max: usize) -> ChunkerConfig {
        ChunkerConfig::new(min, avg, max).unwrap()
    }

    /// The profile the paper reference below is written for: the default
    /// 2/8/64 KiB, so `d = log2(8 KiB) = 13`.
    const DEFAULT_MIN: usize = 2 * KB;
    const DEFAULT_MAX: usize = 64 * KB;
    /// The 13 most significant bits of a 32-bit word, written as a constant.
    const DEFAULT_MASK: u32 = 0xFFF8_0000;

    /// Reference written straight from the paper for the default profile: a
    /// 32-bit rolling hash `hash = (hash << 1) + gear[byte]` folded over the
    /// whole chunk prefix, a boundary when the masked high bits are all zero,
    /// scanning only after `min` bytes, cut at `max` otherwise. The mask is a
    /// constant — it is not derived through `mask_depth` — so a wrong mask
    /// depth, hash width, bit order or fold in the chunker shows up as
    /// different boundaries. Only the table is shared with the chunker,
    /// because the boundaries depend on its values.
    fn paper_reference(data: &[u8], gear: &[u32; 256]) -> Vec<Chunk> {
        let mut result = Vec::new();
        let mut offset = 0;
        while offset < data.len() {
            let limit = (offset + DEFAULT_MAX).min(data.len());
            let mut hash = 0u32;
            let mut cut = limit;
            for position in offset..limit {
                hash = (hash << 1).wrapping_add(gear[data[position] as usize]);
                if position + 1 - offset >= DEFAULT_MIN && hash & DEFAULT_MASK == 0 {
                    cut = position + 1;
                    break;
                }
            }
            result.push(Chunk::new(offset, cut - offset));
            offset = cut;
        }
        result
    }

    /// The way `StorageWriter::write` calls the chunker: every call gets
    /// `rest + segment`, the last chunk of every call is kept as the next
    /// `rest`. Returns the committed chunks in absolute offsets plus the final
    /// rest, which storage flushes at end of file.
    fn storage_style_feed(data: &[u8]) -> Vec<Chunk> {
        let mut chunker = GearChunker::default();
        let mut rest: Vec<u8> = Vec::new();
        let mut rest_start = 0;
        let mut committed = Vec::new();
        for segment in data.chunks(MB) {
            let mut buffer = rest;
            buffer.extend_from_slice(segment);
            let mut chunks = chunker.chunk_data(&buffer, Vec::new());
            let tail = chunks.pop().expect("non-empty buffer yields chunks");
            for chunk in chunks {
                committed.push(Chunk::new(rest_start + chunk.offset(), chunk.length()));
            }
            rest_start += tail.offset();
            rest = buffer[tail.range()].to_vec();
        }
        committed.push(Chunk::new(rest_start, rest.len()));
        committed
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
            assert!(chunk.length() <= chunker.sizes().max());
            assert!(chunk.length() >= chunker.sizes().min() || i == last);
        }
    }

    #[test]
    fn default_profile_matches_the_paper_reference() {
        // The reference folds the whole prefix, so this also proves that the
        // chunker's 32-byte fold of the skipped prefix keeps the boundaries.
        let data = random(512 * KB, 3);
        let mut chunker = GearChunker::default();
        assert_eq!(
            chunker.chunk_data(&data, Vec::new()),
            paper_reference(&data, chunker.gear_table())
        );
    }

    #[test]
    fn custom_table_matches_the_paper_reference() {
        let data = random(512 * KB, 30);
        let table = random_table(99);
        let mut chunker =
            GearChunker::with_gear_table(sizes(DEFAULT_MIN, 8 * KB, DEFAULT_MAX), table);
        assert_eq!(
            chunker.chunk_data(&data, Vec::new()),
            paper_reference(&data, &table)
        );
    }

    /// A reference for small size profiles: the paper's scheme with an
    /// explicit mask constant per profile (`d = floor(log2(avg))` top bits,
    /// written out — nothing is derived from the chunker's mask arithmetic),
    /// folding the whole prefix.
    fn small_sizes_reference(
        data: &[u8],
        sizes: ChunkerConfig,
        mask: u32,
        gear: &[u32; 256],
    ) -> Vec<Chunk> {
        let mut result = Vec::new();
        let mut offset = 0;
        while offset < data.len() {
            let limit = offset.saturating_add(sizes.max()).min(data.len());
            let mut hash = 0u32;
            let mut cut = limit;
            for position in offset..limit {
                hash = (hash << 1).wrapping_add(gear[data[position] as usize]);
                if position + 1 - offset >= sizes.min() && hash & mask == 0 {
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
    fn small_size_profiles_match_the_reference() {
        // Review of #36: the scan used to start at `min + 1`, missing the
        // boundary at exactly `min`. On small profiles that boundary fires
        // often (d = 2, 3, 6 for avg = 4, 8, 64), so 64 KiB of random data
        // diverged from the reference before the fix.
        let data = random(64 * KB, 40);
        for (min, avg, max, mask) in [
            (1usize, 4usize, 16usize, 0xC000_0000_u32),
            (8, 8, 64, 0xE000_0000),
            (33, 64, 100, 0xFC00_0000),
        ] {
            let table = gear_table();
            let config = sizes(min, avg, max);
            let mut chunker = GearChunker::with_gear_table(config, table);
            assert_eq!(
                chunker.chunk_data(&data, Vec::new()),
                small_sizes_reference(&data, config, mask, &table),
                "profile {min}/{avg}/{max}"
            );
        }
    }

    #[test]
    fn golden_boundaries_are_stable() {
        // Regression guard against an accidental change of the table, the
        // mask or the scan: the boundaries of one fixed input are frozen.
        let data = random(64 * KB, 2024);
        let boundaries: Vec<usize> = GearChunker::default()
            .chunk_data(&data, Vec::new())
            .iter()
            .map(|chunk| chunk.offset())
            .collect();
        assert_eq!(
            boundaries,
            [0, 3406, 8566, 25415, 28780, 43150, 51311, 56680, 60896]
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
    fn insertion_realigns_nearly_all_boundaries_after_max_bytes() {
        // CDC property, probabilistic rather than an invariant: after `max`
        // bytes past an insertion, nearly all boundaries coincide with the
        // original chunking again. Because the scan skips `min` bytes without
        // hashing, a boundary can stay shifted for longer than `max`, so the
        // share of realigned boundaries — not equality — is checked, on
        // several seeds.
        let max = GearChunker::default().sizes().max();
        let insert_at = 400_000;
        for seed in 0..8u64 {
            let data = random(1 << 20, seed);
            let original = GearChunker::default().chunk_data(&data, Vec::new());
            let mut modified = data.clone();
            modified.insert(insert_at, 0xAB);
            let shifted = GearChunker::default().chunk_data(&modified, Vec::new());

            let align_point = insert_at + 1 + max;
            let original_after: HashSet<usize> = original
                .iter()
                .filter(|chunk| chunk.offset() >= align_point)
                .map(|chunk| chunk.offset())
                .collect();
            let shifted_after: HashSet<usize> = shifted
                .iter()
                .filter(|chunk| chunk.offset() > align_point)
                .map(|chunk| chunk.offset() - 1)
                .collect();
            let realigned = original_after.intersection(&shifted_after).count();
            let share = realigned as f64 / original_after.len() as f64;
            eprintln!(
                "seed {seed}: {realigned}/{} boundaries realigned",
                original_after.len()
            );
            assert!(
                share >= 0.9,
                "seed {seed}: only {share:.3} of the boundaries realigned"
            );
        }
    }

    #[test]
    fn average_chunk_size_is_close_to_target() {
        // The mask depth is d = log2(avg), so the expected chunk length is
        // about min + 2^d; with the paper defaults 2/8/64 KiB that is
        // 2048 + 8192 = 10240 and the empirical mean stays within 15%.
        let data = random(8 * MB, 8);
        let mut chunker = GearChunker::default();
        let chunks = chunker.chunk_data(&data, Vec::new());
        let mean = data.len() as f64 / chunks.len() as f64;
        let target = (chunker.sizes().min() + (1usize << chunker.mask_depth())) as f64;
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
    fn storage_style_feed_matches_the_whole_buffer_chunking() {
        // Chunking 2 MiB in 1 MiB calls the way storage does it — the last
        // chunk of a call is re-cut together with the next segment — yields
        // exactly the boundaries of chunking the whole buffer at once, and
        // every byte ends up in exactly one chunk.
        let data = random(2 * MB + 123, 9);
        let whole = GearChunker::default().chunk_data(&data, Vec::new());
        let fed = storage_style_feed(&data);
        assert_eq!(fed, whole);
        assert_tiling(&fed, data.len());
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
            assert!(chunker.estimate_chunk_count(&data) >= len / chunker.sizes().max());
        }
    }

    #[test]
    fn constructors_accept_every_valid_configuration() {
        // The sizes are validated by `ChunkerConfig`; Gear has no parameters
        // of its own, so there is nothing else that could fail.
        for (min, avg, max) in [(1, 1, 1), (1, 1, usize::MAX), (2 * KB, 8 * KB, 64 * KB)] {
            let config = ChunkerConfig::new(min, avg, max).unwrap();
            assert_eq!(GearChunker::new(config).sizes(), config);
            assert_eq!(
                GearChunker::with_gear_table(config, gear_table()).sizes(),
                config
            );
        }
    }

    #[test]
    fn unlimited_max_size_terminates_and_tiles() {
        // `max = usize::MAX` is a valid "no upper bound"; the position
        // arithmetic must saturate instead of wrapping around in release
        // builds (where the loop would cut empty chunks forever) or tripping
        // the overflow check in debug builds.
        let data = random(200_000, 21);
        let mut chunker = GearChunker::new(sizes(64, 256, usize::MAX));
        let chunks = chunker.chunk_data(&data, Vec::new());
        assert_tiling(&chunks, data.len());
        assert!(chunks.len() > 1);
    }

    #[test]
    fn mask_depth_is_floor_log2_of_avg_within_the_hash_width() {
        for (avg, depth) in [
            (1, 1),
            (2, 1),
            (3, 1),
            (4, 2),
            (5, 2),
            (7, 2),
            (8, 3),
            (8 * KB, 13),
            (1 << 31, 31),
            (1 << 32, 31),
            (usize::MAX, 31),
        ] {
            assert_eq!(mask_depth(avg), depth, "avg {avg}");
        }
    }

    #[test]
    fn mask_holds_the_top_mask_depth_bits() {
        for avg in [1, 3, 4, 5, 8 * KB, 1 << 31, usize::MAX] {
            let chunker = GearChunker::new(ChunkerConfig::new(1, avg, usize::MAX).unwrap());
            let depth = chunker.mask_depth();
            assert_eq!(depth, mask_depth(avg));
            assert_eq!(chunker.mask, !(u32::MAX >> depth));
        }
    }

    #[test]
    fn custom_gear_table_changes_boundaries() {
        let data = random(100_000, 12);
        let mut a = GearChunker::default();
        let mut b = GearChunker::with_gear_table(sizes(2 * KB, 8 * KB, 64 * KB), random_table(12));
        assert_ne!(
            a.chunk_data(&data, Vec::new()),
            b.chunk_data(&data, Vec::new())
        );
    }

    #[test]
    fn with_gear_table_keeps_the_custom_table_and_sizes() {
        let table = [0x0F0F_0F0F_u32; 256];
        let config = sizes(2 * KB, 8 * KB, 64 * KB);
        let chunker = GearChunker::with_gear_table(config, table);
        assert_eq!(chunker.gear_table(), &table);
        assert_eq!(chunker.sizes(), config);
    }

    #[test]
    fn gear_table_is_deterministic_and_well_distributed() {
        let table = gear_table();
        assert_eq!(table, gear_table());
        let distinct: HashSet<u32> = table.iter().copied().collect();
        assert_eq!(distinct.len(), 256);
        for bit in 0..32 {
            let set = table.iter().filter(|&&v| (v >> bit) & 1 == 1).count();
            assert!(set > 64, "bit {bit} set in only {set} entries");
        }
    }

    #[test]
    fn size_families_tile() {
        // min = avg = max = 1 is the smallest valid profile; the rest are the
        // usual power-of-two families.
        let mut families = vec![(1usize, 1usize, 1usize)];
        for k in 1..12usize {
            families.push((1 << k, 1 << (k + 1), 1 << (k + 2)));
        }
        for (index, (min, avg, max)) in families.into_iter().enumerate() {
            let data = random((min * 64).max(4 * KB), 20 + index as u64);
            let mut chunker = GearChunker::with_gear_table(sizes(min, avg, max), gear_table());
            let chunks = chunker.chunk_data(&data, Vec::new());
            assert_tiling(&chunks, data.len());
        }
    }

    #[test]
    fn size_families_mean_close_to_min_plus_mask_target() {
        // d = log2(avg), so the expected mean is about min + 2^d.
        for (min, avg, max) in [
            (512, 2 * KB, 16 * KB),
            (KB, 4 * KB, 32 * KB),
            (2 * KB, 8 * KB, 64 * KB),
            (4 * KB, 16 * KB, 128 * KB),
        ] {
            let data = random(8 * MB, 5_000 + min as u64);
            let mut chunker = GearChunker::with_gear_table(sizes(min, avg, max), gear_table());
            let chunks = chunker.chunk_data(&data, Vec::new());
            let mean = data.len() as f64 / chunks.len() as f64;
            let target = (min + (1usize << chunker.mask_depth())) as f64;
            assert!(
                (mean / target - 1.0).abs() < 0.2,
                "min={min} avg={avg}: mean {mean} vs {target}"
            );
        }
    }
}
