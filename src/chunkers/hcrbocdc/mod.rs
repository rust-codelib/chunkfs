//! HcrboCDC: historical chunk reuse and four-stage boundary selection.

mod reuse_index;

use super::{ChunkerConfig, GearChunker};
use crate::{Chunk, Chunker};
use reuse_index::{ChunkId, Entry, Fingerprint, ReuseIndex};
use sha2::{Digest, Sha256};

/// Switch to the next mask at each threshold (in bytes).
/// The paper leaves the thresholds and normalization coefficients unspecified.
#[derive(Debug, Clone, Copy)]
pub struct MaskSchedule {
    pub thresholds: [usize; 3],
    pub masks: [u64; 4],
}

impl MaskSchedule {
    fn experimental(avg: usize) -> Self {
        let bits = avg.ilog2() as i32;
        Self {
            thresholds: [avg / 2, avg, avg.saturating_mul(2)],
            masks: [2, 1, -1, -2].map(|delta| (1u64 << (bits + delta).clamp(1, 63)) - 1),
        }
    }

    fn mask(&self, length: usize) -> u64 {
        self.masks[self
            .thresholds
            .partition_point(|&threshold| length >= threshold)]
    }
}

/// Per-version work, including repeated scans of provisional buffer tails.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HcrboStats {
    /// Confirmed historical jumps, including a verified final chunk at EOF.
    pub reused_boundaries: usize,
    /// Bytes processed by the fallback boundary search, excluding jump checks.
    pub scanned_bytes: u64,
    /// Bytes supplied to SHA-256, including failed candidate checks.
    pub hashed_bytes: u64,
}

/// HcrboCDC chunker with boundary history from the preceding file version.
#[derive(Debug)]
pub struct HcrboChunker {
    sizes: ChunkerConfig,
    gear: [u64; 256],
    schedule: MaskSchedule,
    history: ReuseIndex,
    current: ReuseIndex,
    confirmed_bytes: usize,
    anchor: Option<ChunkId>,
    tail: Option<(Entry, bool)>,
    stats: HcrboStats,
    last_stats: HcrboStats,
}

impl HcrboChunker {
    /// Create a fresh file history using validated sizes and the default mask schedule.
    pub fn new(sizes: ChunkerConfig) -> Self {
        Self::with_schedule(sizes, MaskSchedule::experimental(sizes.avg()))
    }

    /// The thresholds should be in ascending order.
    pub fn with_schedule(sizes: ChunkerConfig, schedule: MaskSchedule) -> Self {
        Self {
            sizes,
            gear: *GearChunker::default().gear_table(),
            schedule,
            history: ReuseIndex::new(),
            current: ReuseIndex::new(),
            confirmed_bytes: 0,
            anchor: None,
            tail: None,
            stats: HcrboStats::default(),
            last_stats: HcrboStats::default(),
        }
    }

    /// Counters for the last completed version, or zeroes before the first one.
    pub fn last_version_stats(&self) -> HcrboStats {
        self.last_stats
    }

    fn update(&self, fp: Fingerprint, byte: u8) -> Fingerprint {
        (fp << 1).wrapping_add(self.gear[byte as usize])
    }

    // After 64 shifts all earlier contributions have fallen out of the register.
    fn fingerprint(&self, data: &[u8]) -> Fingerprint {
        data[data.len().saturating_sub(64)..]
            .iter()
            .fold(0, |fp, &byte| self.update(fp, byte))
    }

    fn scan(&self, data: &[u8]) -> (usize, Fingerprint) {
        let mut fp = 0;
        for (i, &byte) in data.iter().take(self.sizes.max()).enumerate() {
            fp = self.update(fp, byte);
            let length = i + 1;
            if length == self.sizes.max()
                || (length >= self.sizes.min() && fp & self.schedule.mask(length) == 0)
            {
                return (length, fp);
            }
        }
        (data.len(), fp)
    }

    fn expected(&self) -> Option<(ChunkId, Chunk)> {
        if self.confirmed_bytes == 0 {
            let first = self.history.first()?;
            return Some((first, self.history.get(first).chunk));
        }
        self.history
            .predict_next(self.anchor?, self.confirmed_bytes)
    }

    fn cut(&mut self, data: &[u8]) -> (Entry, Option<ChunkId>, bool) {
        let mut candidate_hash = None;
        if let Some((id, chunk)) = self.expected() {
            let expected = self.history.get(id);
            let length = chunk.length();
            if data.len() < length {
                // Wait for the rest of the candidate before accepting any boundary.
                return (self.entry(data, self.fingerprint(data)), None, false);
            }
            let candidate = &data[..length];
            if (length >= self.sizes.min() || length == data.len())
                && self.fingerprint(candidate) == expected.fp
            {
                self.stats.hashed_bytes += length as u64;
                let hash = Sha256::digest(candidate).into();
                if hash == expected.hash {
                    return (Entry { chunk, ..*expected }, Some(id), true);
                }
                candidate_hash = Some((length, hash));
            }
        }

        // A failed jump consumes nothing. Scan from the last confirmed boundary.
        let (length, fp) = self.scan(data);
        self.stats.scanned_bytes += length as u64;
        let hash = candidate_hash
            .filter(|(size, _)| *size == length)
            .map(|(_, hash)| hash)
            .unwrap_or_else(|| {
                self.stats.hashed_bytes += length as u64;
                Sha256::digest(&data[..length]).into()
            });
        let matched = self.history.matches(fp, &hash).next();
        (
            Entry {
                chunk: Chunk::new(self.confirmed_bytes, length),
                fp,
                hash,
            },
            matched,
            false,
        )
    }

    fn entry(&mut self, data: &[u8], fp: Fingerprint) -> Entry {
        self.stats.hashed_bytes += data.len() as u64;
        Entry {
            chunk: Chunk::new(self.confirmed_bytes, data.len()),
            fp,
            hash: Sha256::digest(data).into(),
        }
    }
}

impl Chunker for HcrboChunker {
    fn finish_version(&mut self) {
        if let Some((tail, reused)) = self.tail.take() {
            self.stats.reused_boundaries += usize::from(reused);
            self.current.push(tail);
        }
        self.history = std::mem::take(&mut self.current);
        self.confirmed_bytes = 0;
        self.anchor = None;
        self.last_stats = std::mem::take(&mut self.stats);
    }

    fn chunk_data(&mut self, data: &[u8], mut chunks: Vec<Chunk>) -> Vec<Chunk> {
        let mut offset = 0;
        while offset < data.len() {
            let (entry, matched, reused) = self.cut(&data[offset..]);
            let length = entry.chunk.length();
            chunks.push(Chunk::new(offset, length));
            offset += length;
            if offset == data.len() {
                self.tail = Some((entry, reused));
            } else {
                self.stats.reused_boundaries += usize::from(reused);
                self.current.push(entry);
                self.confirmed_bytes += length;
                self.anchor = matched;
            }
        }
        chunks
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        data.len().div_ceil(self.sizes.avg())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunker() -> HcrboChunker {
        HcrboChunker::new(ChunkerConfig::new(32, 128, 512).unwrap())
    }

    fn version(chunker: &mut HcrboChunker, data: &[u8], step: usize) -> Vec<Chunk> {
        let mut result = Vec::new();
        let mut covered = 0;
        let mut start = 0;
        for end in (step..data.len()).step_by(step).chain([data.len()]) {
            let mut chunks = chunker.chunk_data(&data[start..end], Vec::new());
            if end < data.len() {
                chunks.pop().unwrap();
            }
            for chunk in chunks {
                assert_eq!(start + chunk.offset(), covered);
                covered += chunk.length();
                result.push(Chunk::new(start + chunk.offset(), chunk.length()));
            }
            start = covered;
        }
        assert_eq!(start, data.len());
        chunker.finish_version();
        result
    }

    #[test]
    fn counters_reset_and_only_count_confirmed_jumps() {
        let mut cdc = chunker();
        let data = [42; 1024];
        let chunks = cdc.chunk_data(&data, Vec::new());
        cdc.finish_version();
        let initial = cdc.last_version_stats();
        assert_eq!(initial.scanned_bytes, 1024);
        assert_eq!(initial.hashed_bytes, 1024);
        assert_eq!(initial.reused_boundaries, 0);

        // The writer resubmits the provisional chunk even if its jump succeeded.
        let first = &data[chunks[0].range()];
        cdc.chunk_data(first, Vec::new());
        assert_eq!(cdc.chunk_data(&data, Vec::new()), chunks);
        cdc.finish_version();
        let repeat = cdc.last_version_stats();
        assert_eq!(repeat.reused_boundaries, chunks.len());
        assert_eq!(repeat.scanned_bytes, 0);
        assert_eq!(repeat.hashed_bytes, (data.len() + first.len()) as u64);
        cdc.finish_version();
        assert_eq!(cdc.last_version_stats(), HcrboStats::default());
    }

    #[test]
    fn suffix_fingerprint_agrees_with_full_gear_scan() {
        let cdc = chunker();
        let data: Vec<u8> = (0..=255).collect();
        let mut fp = 0;
        for (i, &byte) in data.iter().enumerate() {
            fp = cdc.update(fp, byte);
            assert_eq!(cdc.fingerprint(&data[..=i]), fp);
        }
    }

    #[test]
    fn repeated_chunks_follow_the_predicted_occurrence() {
        let mut cdc = chunker();
        let data = vec![7; 160];
        let mut start = 0;
        for length in [40, 50, 40, 30] {
            let bytes = &data[start..start + length];
            cdc.history.push(Entry {
                chunk: Chunk::new(start, length),
                fp: cdc.fingerprint(bytes),
                hash: Sha256::digest(bytes).into(),
            });
            start += length;
        }
        let chunks = version(&mut cdc, &data, 11);
        assert_eq!(
            chunks.iter().map(Chunk::length).collect::<Vec<_>>(),
            [40, 50, 40, 30]
        );
    }

    #[test]
    fn edits_and_version_changes_are_independent_of_buffer_size() {
        use rand::{RngCore, SeedableRng};
        let mut data = vec![0; 8192];
        rand::rngs::StdRng::seed_from_u64(42).fill_bytes(&mut data);
        let mut whole = chunker();
        let mut streamed = chunker();
        for edit in 0..5 {
            match edit {
                1 => {
                    data.insert(70, 5);
                }
                2 => {
                    data.drain(1000..1015);
                }
                3 => data.clear(),
                4 => data.resize(1024, 42),
                _ => {}
            }
            let expected = version(&mut whole, &data, 8192);
            assert_eq!(version(&mut streamed, &data, 23), expected);
            for chunk in expected {
                let bytes = &data[chunk.range()];
                let hash = Sha256::digest(bytes).into();
                assert!(streamed
                    .history
                    .matches(streamed.fingerprint(bytes), &hash)
                    .next()
                    .is_some());
            }
        }
    }

    #[test]
    fn changed_prefix_with_identical_gear_suffix_falls_back_to_scanning() {
        let mut cdc = chunker();
        let mut data = vec![0; 512];
        let old = cdc.entry(&data, cdc.fingerprint(&data));
        cdc.history.push(old);
        data[0] = 1;
        assert_eq!(cdc.fingerprint(&data), old.fp);
        cdc.schedule.masks = [0; 4];
        let (entry, matched, _) = cdc.cut(&data);
        assert_eq!(entry.chunk, Chunk::new(0, cdc.sizes.min()));
        assert_eq!(matched, None);
    }

    #[test]
    fn appended_data_reopens_short_final_chunk() {
        let mut cdc = chunker();
        version(&mut cdc, &[1; 8], 8);
        let chunks = version(&mut cdc, &[1; 100], 8);
        assert!(chunks[0].length() >= 32);
    }
}
