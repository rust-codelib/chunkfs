use std::fmt::{Debug, Formatter};

use cdc_chunkers::SizeParams;

use crate::{Chunk, Chunker, KB};

/// State machine tracking a Minimal Incremental Interval (MII) over a byte stream.
///
/// According to Zhang et al. (2019), an incremental interval is a contiguous
/// sequence of bytes in strictly increasing order (`B[i-h+1] < ... < B[i]`).
/// When the run length reaches `threshold` (`h`), a cut-point is signaled.
pub mod state_machine {
    /// Internal state of the MII interval detector.
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum IntervalState {
        /// No byte has been observed since creation or the last reset.
        Idle,
        /// Tracking a strictly increasing run ending at `prev` of length `run_len`.
        Tracking { prev: u8, run_len: usize },
    }

    /// Outcome produced by feeding one byte into [`IntervalStateMachine::step`].
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum IntervalEvent {
        /// First byte observed from [`IntervalState::Idle`]; starts a run of length 1
        /// (when `threshold > 1`).
        Started,
        /// Strictly increasing order held (`byte > prev`); run extended to `len < threshold`.
        Extended { len: usize },
        /// Strictly increasing order broke (`byte <= prev`); new run of length 1 started
        /// at `byte` (when `threshold > 1`).
        Reset,
        /// Current run reached `threshold`, signaling a candidate MII boundary after this byte.
        ThresholdReached,
    }

    /// Deterministic state machine for detecting strictly increasing byte runs of length `h`.
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub struct IntervalStateMachine {
        threshold: usize,
        state: IntervalState,
    }

    impl IntervalStateMachine {
        /// Creates a new state machine with interval length `threshold`.
        ///
        /// A `threshold` of `0` is clamped to `1` so every byte can immediately form
        /// a minimal interval without stalling or underflowing.
        pub fn new(threshold: usize) -> Self {
            Self {
                threshold: threshold.max(1),
                state: IntervalState::Idle,
            }
        }

        /// Returns the configured interval length threshold `h` (always `>= 1`).
        pub fn threshold(&self) -> usize {
            self.threshold
        }

        /// Returns the current state of the detector.
        pub fn state(&self) -> IntervalState {
            self.state
        }

        /// Returns the current strictly increasing run length (`0` when [`IntervalState::Idle`]).
        pub fn run_len(&self) -> usize {
            match self.state {
                IntervalState::Idle => 0,
                IntervalState::Tracking { run_len, .. } => run_len,
            }
        }

        /// Resets the state machine to [`IntervalState::Idle`] for the next chunk.
        pub fn reset(&mut self) {
            self.state = IntervalState::Idle;
        }

        /// Feeds the next `byte` into the state machine and returns the resulting transition event.
        #[inline]
        pub fn step(&mut self, byte: u8) -> IntervalEvent {
            match self.state {
                IntervalState::Idle => {
                    self.state = IntervalState::Tracking {
                        prev: byte,
                        run_len: 1,
                    };
                    if self.threshold == 1 {
                        IntervalEvent::ThresholdReached
                    } else {
                        IntervalEvent::Started
                    }
                }
                IntervalState::Tracking { prev, run_len } => {
                    if byte > prev {
                        let next_len = run_len + 1;
                        self.state = IntervalState::Tracking {
                            prev: byte,
                            run_len: next_len,
                        };
                        if next_len >= self.threshold {
                            IntervalEvent::ThresholdReached
                        } else {
                            IntervalEvent::Extended { len: next_len }
                        }
                    } else {
                        self.state = IntervalState::Tracking {
                            prev: byte,
                            run_len: 1,
                        };
                        if self.threshold == 1 {
                            IntervalEvent::ThresholdReached
                        } else {
                            IntervalEvent::Reset
                        }
                    }
                }
            }
        }
    }
}

use state_machine::{IntervalEvent, IntervalStateMachine};

/// Maximum `h` searched when deriving the threshold from [`SizeParams`].
///
/// At `h = 12`, `1 / P(12) ≈ 6.2e8` bytes (~590 MiB), far exceeding practical chunk sizes.
const MAX_DERIVED_THRESHOLD: usize = 12;

/// Probability that `h` i.i.d. uniform bytes in `0..=255` form a strictly increasing sequence:
/// `P(h) = C(256, h) / 256^h = prod_{k=0..h} (256 - k) / (256 * (k + 1))`.
pub fn strictly_increasing_probability(h: usize) -> f64 {
    if h == 0 {
        return 1.0;
    }
    if h > 256 {
        return 0.0;
    }
    let mut p = 1.0_f64;
    for k in 0..h {
        p *= (256 - k) as f64 / (256.0 * (k + 1) as f64);
    }
    p
}

/// Unbounded expected chunk size `μ_raw(h)` on i.i.d. uniform bytes from arXiv:2409.06066:
///
/// `μ_raw(h) ≈ 256^h / C(256, h) + (h - 1)`
///
/// For `h = 5, 6, 7, 8`, this yields approximately `129`, `769`, `5481`, and `45036` bytes.
pub fn raw_expected_chunk_size(h: usize) -> f64 {
    let h = h.max(1);
    let p = strictly_increasing_probability(h);
    if p <= 0.0 {
        f64::INFINITY
    } else {
        1.0 / p + (h - 1) as f64
    }
}

/// Predicts mean chunk size for MII with threshold `h` and normalized `(min, max)` bounds.
///
/// Uses `arXiv:2409.06066`'s `P(h) = C(256, h) / 256^h` combined with the effective lower bound
/// `max(min, h)` (capped at `max`) and truncated waiting-time expectation over `span = max - base`:
///
/// `μ(h, min, max) ≈ base + (1 - p) * (1 - (1 - p)^span) / p`
pub fn predicted_mean_chunk_size(h: usize, min: usize, max: usize) -> f64 {
    let max_eff = max.max(min).max(1);
    let min_eff = min.min(max_eff);
    let h = h.max(1);
    let base = min_eff.max(h).min(max_eff);
    let span = max_eff.saturating_sub(base);
    if span == 0 {
        return base as f64;
    }

    let p = strictly_increasing_probability(h);
    if p <= 0.0 {
        return max_eff as f64;
    }
    if p >= 1.0 {
        return base as f64;
    }

    let expected_extra = (1.0 - p) * (1.0 - (1.0 - p).powf(span as f64)) / p;
    base as f64 + expected_extra
}

/// Derives the minimal incremental interval length `h` whose predicted mean chunk size
/// best matches `sizes.avg` under `sizes.min` and `sizes.max`.
pub fn derive_threshold(sizes: SizeParams) -> usize {
    let (min, max) = normalize_bounds(sizes);
    let target = sizes.avg.clamp(min.max(1), max) as f64;

    let mut best_h = 2;
    let mut best_err = f64::INFINITY;
    for h in 1..=MAX_DERIVED_THRESHOLD {
        let predicted = predicted_mean_chunk_size(h, min, max);
        let err = (predicted - target).abs();
        if err < best_err {
            best_err = err;
            best_h = h;
        }
    }
    best_h
}

fn normalize_bounds(sizes: SizeParams) -> (usize, usize) {
    let min = sizes.min;
    let max = sizes.max.max(min).max(1);
    (min, max)
}

/// Minimal Incremental Interval (MII) content-defined chunker.
///
/// Reference: C. Zhang et al., "MII: A novel content defined chunking algorithm for
/// finding incremental data in data synchronization", IEEE Access, vol. 7, pp. 86932–86945,
/// 2019 (DOI `10.1109/access.2019.2926195`), and survey `arXiv:2409.06066`.
///
/// # Bounds & Normalization
/// - `sizes.max` is normalized to `sizes.max.max(sizes.min).max(1)` so `min <= max` and
///   `max >= 1` always hold (preventing zero-length chunks or infinite loops).
/// - `threshold` (`h`) is clamped to `>= 1`.
/// - Scanning starts at `offset + min.saturating_sub(h)` so a strictly increasing run of
///   length `h` ending at `min` can trigger right at `min` without shifting the effective
///   minimum chunk size to `min + h`.
pub struct MiiChunker {
    sizes: SizeParams,
    min: usize,
    max: usize,
    threshold: usize,
}

impl MiiChunker {
    /// Creates an `MiiChunker` deriving `h` automatically from `sizes`.
    pub fn new(sizes: SizeParams) -> Self {
        let threshold = derive_threshold(sizes);
        Self::with_interval_len(sizes, threshold)
    }

    /// Creates an `MiiChunker` with an explicit minimal incremental interval length `h`.
    ///
    /// `h == 0` is clamped to `1`, and `sizes` bounds are normalized so `min <= max` and `max >= 1`.
    pub fn with_interval_len(sizes: SizeParams, threshold: usize) -> Self {
        let (min, max) = normalize_bounds(sizes);
        Self {
            sizes,
            min,
            max,
            threshold: threshold.max(1),
        }
    }

    /// Returns the configured [`SizeParams`].
    pub fn size_params(&self) -> SizeParams {
        self.sizes
    }

    /// Returns the effective minimal incremental interval length `h`.
    pub fn threshold(&self) -> usize {
        self.threshold
    }
}

impl Default for MiiChunker {
    fn default() -> Self {
        // With min = 2 KiB, avg = 8 KiB, max = 32 KiB, derive_threshold selects h = 7
        // (predicted mean ≈ 7.5 KiB on uniform random bytes).
        Self::new(SizeParams {
            min: 2 * KB,
            avg: 8 * KB,
            max: 32 * KB,
        })
    }
}

impl Debug for MiiChunker {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "MII, sizes: {:?}, h: {}", self.sizes, self.threshold)
    }
}

impl Chunker for MiiChunker {
    fn chunk_data(&mut self, data: &[u8], empty: Vec<Chunk>) -> Vec<Chunk> {
        let mut chunks = empty;
        if data.is_empty() {
            return chunks;
        }

        let mut machine = IntervalStateMachine::new(self.threshold);
        let mut offset = 0;

        while offset < data.len() {
            let remaining = data.len() - offset;
            if remaining <= self.min {
                chunks.push(Chunk::new(offset, remaining));
                break;
            }

            machine.reset();
            let scan_start = offset.saturating_add(self.min.saturating_sub(self.threshold));
            let scan_end = offset.saturating_add(self.max).min(data.len());
            let mut cut_end = scan_end;

            for (idx, &byte) in data[scan_start..scan_end].iter().enumerate() {
                let pos = scan_start + idx;
                if machine.step(byte) == IntervalEvent::ThresholdReached
                    && (pos + 1 - offset) >= self.min
                {
                    cut_end = pos + 1;
                    break;
                }
            }

            debug_assert!(cut_end > offset);
            chunks.push(Chunk::new(offset, cut_end - offset));
            offset = cut_end;
        }

        chunks
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let denom = self.sizes.avg.max(self.min).max(1);
        data.len() / denom + 1
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use cdc_chunkers::SizeParams;

    use super::state_machine::{IntervalEvent, IntervalState, IntervalStateMachine};
    use super::{derive_threshold, predicted_mean_chunk_size, raw_expected_chunk_size, MiiChunker};
    use crate::hashers::Sha256Hasher;
    use crate::{create_cdc_filesystem, Chunker, MB};

    #[test]
    fn state_machine_transitions_and_reset() {
        let mut sm = IntervalStateMachine::new(3);
        assert_eq!(sm.threshold(), 3);
        assert_eq!(sm.state(), IntervalState::Idle);
        assert_eq!(sm.run_len(), 0);

        // Idle -> Tracking(1)
        assert_eq!(sm.step(10), IntervalEvent::Started);
        assert_eq!(
            sm.state(),
            IntervalState::Tracking {
                prev: 10,
                run_len: 1
            }
        );

        // Strictly increasing -> Extended(2)
        assert_eq!(sm.step(20), IntervalEvent::Extended { len: 2 });
        assert_eq!(sm.run_len(), 2);

        // Equal byte breaks strict increase -> Reset to run_len = 1
        assert_eq!(sm.step(20), IntervalEvent::Reset);
        assert_eq!(
            sm.state(),
            IntervalState::Tracking {
                prev: 20,
                run_len: 1
            }
        );

        // Decreasing byte breaks strict increase -> Reset to run_len = 1
        assert_eq!(sm.step(5), IntervalEvent::Reset);
        assert_eq!(
            sm.state(),
            IntervalState::Tracking {
                prev: 5,
                run_len: 1
            }
        );

        // 5 < 6 < 7 triggers ThresholdReached at the 3rd byte
        assert_eq!(sm.step(6), IntervalEvent::Extended { len: 2 });
        assert_eq!(sm.step(7), IntervalEvent::ThresholdReached);
        assert_eq!(sm.run_len(), 3);

        // Further strictly increasing bytes remain at >= threshold
        assert_eq!(sm.step(8), IntervalEvent::ThresholdReached);
        assert_eq!(sm.run_len(), 4);

        // Manual reset returns to Idle
        sm.reset();
        assert_eq!(sm.state(), IntervalState::Idle);
        assert_eq!(sm.run_len(), 0);
        assert_eq!(sm.step(1), IntervalEvent::Started);
    }

    #[test]
    fn state_machine_threshold_zero_and_one() {
        let mut sm0 = IntervalStateMachine::new(0);
        assert_eq!(sm0.threshold(), 1);
        assert_eq!(sm0.step(42), IntervalEvent::ThresholdReached);
        assert_eq!(sm0.step(42), IntervalEvent::ThresholdReached);
        assert_eq!(sm0.step(43), IntervalEvent::ThresholdReached);

        let mut sm1 = IntervalStateMachine::new(1);
        assert_eq!(sm1.step(10), IntervalEvent::ThresholdReached);
        assert_eq!(sm1.step(5), IntervalEvent::ThresholdReached);
    }

    #[test]
    fn expected_mean_formula_matches_literature_orders() {
        let mu5 = raw_expected_chunk_size(5);
        let mu6 = raw_expected_chunk_size(6);
        let mu7 = raw_expected_chunk_size(7);
        let mu8 = raw_expected_chunk_size(8);

        assert!((mu5 - 129.0).abs() < 2.0, "mu5 = {mu5}");
        assert!((mu6 - 769.0).abs() < 2.0, "mu6 = {mu6}");
        assert!((mu7 - 5483.0).abs() < 3.0, "mu7 = {mu7}");
        assert!((mu8 - 45036.0).abs() < 5.0, "mu8 = {mu8}");

        let p_mean = predicted_mean_chunk_size(7, 2048, 32768);
        assert!(p_mean > 6500.0 && p_mean < 8500.0, "p_mean = {p_mean}");

        assert_eq!(
            derive_threshold(SizeParams {
                min: 2048,
                avg: 8192,
                max: 32768
            }),
            7
        );
        assert_eq!(
            derive_threshold(SizeParams {
                min: 0,
                avg: 770,
                max: 65536
            }),
            6
        );
    }

    #[test]
    fn exact_cut_positions_and_min_warmup() {
        // min = 6, max = 20, h = 3.
        // Warmup starts at offset + (6 - 3) = 3, so bytes [3, 4, 5] = [10, 20, 30]
        // must trigger an exact cut at length 6 (right at `min`).
        let data = vec![99, 98, 97, 10, 20, 30, 5, 4, 3, 2];
        let mut chunker = MiiChunker::with_interval_len(
            SizeParams {
                min: 6,
                avg: 10,
                max: 20,
            },
            3,
        );
        let chunks = chunker.chunk_data(&data, Vec::new());
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].range(), 0..6);
        assert_eq!(chunks[1].range(), 6..10);
    }

    #[test]
    fn enforces_min_and_max_bounds() {
        // Monotonically decreasing bytes never trigger an MII cut -> always cuts at `max`.
        let data: Vec<u8> = (0..250).map(|i| (255 - (i % 200)) as u8).collect();
        let mut chunker = MiiChunker::with_interval_len(
            SizeParams {
                min: 16,
                avg: 32,
                max: 64,
            },
            4,
        );
        let chunks = chunker.chunk_data(&data, Vec::new());
        assert_eq!(chunks.len(), 4);
        assert_eq!(chunks[0].length(), 64);
        assert_eq!(chunks[1].length(), 64);
        assert_eq!(chunks[2].length(), 64);
        assert_eq!(chunks[3].length(), 58); // tail < max

        // Monotonically increasing bytes always trigger at `min` (for h <= min).
        let inc: Vec<u8> = (0..100).collect();
        let chunks_inc = chunker.chunk_data(&inc, Vec::new());
        for c in &chunks_inc[..chunks_inc.len() - 1] {
            assert_eq!(c.length(), 16);
        }
        assert_eq!(chunks_inc.iter().map(|c| c.length()).sum::<usize>(), 100);
    }

    #[test]
    fn handles_empty_short_and_degenerate_params() {
        let mut chunker = MiiChunker::default();
        assert!(chunker.chunk_data(&[], Vec::new()).is_empty());

        let one = chunker.chunk_data(&[7], Vec::new());
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].range(), 0..1);

        let short = vec![1, 2, 3, 4, 5];
        let short_chunks = chunker.chunk_data(&short, Vec::new());
        assert_eq!(short_chunks.len(), 1);
        assert_eq!(short_chunks[0].range(), 0..5);

        // min == max behaves like fixed-size chunking without panics.
        let mut fixed_like = MiiChunker::with_interval_len(
            SizeParams {
                min: 10,
                avg: 10,
                max: 10,
            },
            4,
        );
        let buf: Vec<u8> = (0..25).collect();
        let fixed_chunks = fixed_like.chunk_data(&buf, Vec::new());
        assert_eq!(fixed_chunks.len(), 3);
        assert_eq!(fixed_chunks[0].range(), 0..10);
        assert_eq!(fixed_chunks[1].range(), 10..20);
        assert_eq!(fixed_chunks[2].range(), 20..25);

        // Degenerate zero/inverted bounds and h = 0 never panic or emit empty chunks.
        let mut degen = MiiChunker::with_interval_len(
            SizeParams {
                min: 0,
                avg: 0,
                max: 0,
            },
            0,
        );
        assert_eq!(degen.estimate_chunk_count(&buf), 26);
        assert_eq!(degen.estimate_chunk_count(&[]), 0);
        let degen_chunks = degen.chunk_data(&buf, Vec::new());
        assert_eq!(degen_chunks.len(), 25);
        assert!(degen_chunks.iter().all(|c| c.length() == 1));

        let mut inverted = MiiChunker::with_interval_len(
            SizeParams {
                min: 12,
                avg: 8,
                max: 4,
            },
            3,
        );
        let inv_chunks = inverted.chunk_data(&buf, Vec::new());
        assert_eq!(inv_chunks.len(), 3);
        assert_eq!(inv_chunks[0].range(), 0..12);
        assert_eq!(inv_chunks[1].range(), 12..24);
        assert_eq!(inv_chunks[2].range(), 24..25);
    }

    #[test]
    fn partitions_contiguously_and_round_trips_filesystem() {
        // Deterministic pseudo-random 2.5 MiB payload crossing SEG_SIZE (1 MiB) boundaries.
        let total_len = 2 * MB + 512 * 1024 + 137;
        let mut payload = Vec::with_capacity(total_len);
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..total_len {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let val = state.wrapping_mul(0x2545_f491_4f6c_dd1d);
            payload.push((val >> 56) as u8);
        }

        let mut chunker = MiiChunker::default();
        let chunks = chunker.chunk_data(&payload, Vec::new());
        assert!(!chunks.is_empty());
        let mut expected_offset = 0;
        for c in &chunks {
            assert_eq!(c.offset(), expected_offset);
            assert!(c.length() > 0);
            expected_offset += c.length();
        }
        assert_eq!(expected_offset, payload.len());

        // Round-trip through ChunkFS FileSystem.
        let mut fs = create_cdc_filesystem(HashMap::default(), Sha256Hasher::default());
        let mut handle = fs.create_file("mii-test", MiiChunker::default()).unwrap();
        fs.write_to_file(&mut handle, &payload).unwrap();
        fs.close_file(handle).unwrap();

        let ro = fs.open_file_readonly("mii-test").unwrap();
        let restored = fs.read_file_complete(&ro).unwrap();
        assert_eq!(restored, payload);
    }

    #[test]
    fn max_usize_max_and_repeated_calls_and_tiny_fs_round_trip() {
        // max == usize::MAX must not overflow `offset + self.max` when offset > 0.
        let mut unbounded = MiiChunker::with_interval_len(
            SizeParams {
                min: 4,
                avg: 8,
                max: usize::MAX,
            },
            3,
        );
        let sample = vec![
            50, 40, 10, 20, 30, // cut at 5
            90, 80, 1, 2, 3, // cut at 10
            70, 60, 50,
        ];
        let first = unbounded.chunk_data(&sample, Vec::new());
        let second = unbounded.chunk_data(&sample, Vec::new());
        assert_eq!(first, second);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].range(), 0..5);
        assert_eq!(first[1].range(), 5..10);
        assert_eq!(first[2].range(), 10..13);

        // Repeated calls on default chunker produce identical boundaries (no leaked state).
        let buf: Vec<u8> = (0..16_384).map(|i| ((i * 37 + 13) % 256) as u8).collect();
        let mut mii = MiiChunker::default();
        assert_eq!(
            mii.chunk_data(&buf, Vec::new()),
            mii.chunk_data(&buf, Vec::new())
        );

        // Tiny file (< min = 2048) round-trips through FileSystem without StorageWriter data loss.
        let tiny = b"mii-tiny10".to_vec();
        let mut fs = create_cdc_filesystem(HashMap::default(), Sha256Hasher::default());
        let mut handle = fs.create_file("tiny-mii", MiiChunker::default()).unwrap();
        fs.write_to_file(&mut handle, &tiny).unwrap();
        fs.close_file(handle).unwrap();

        let ro = fs.open_file_readonly("tiny-mii").unwrap();
        assert_eq!(fs.read_file_complete(&ro).unwrap(), tiny);
    }
}
