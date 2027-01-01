use std::fmt::{self, Debug, Formatter};

use serde::{Deserialize, Serialize};

use super::ChunkerConfig;
use crate::{Chunk, Chunker, KB};

/// State machine tracking a Minimal Incremental Interval (MII) over a byte stream.
///
/// According to Zhang et al. (2019, DOI `10.1109/access.2019.2926195`) and the survey
/// `arXiv:2409.06066v3` (Sec. IV-D, Eq. (2), Table XI), an incremental interval of length `h`
/// (denoted `w` in the survey) is a contiguous run of `h` bytes in strictly increasing order:
/// `B[i-h+1] < B[i-h+2] < ... < B[i]` (i.e., `h - 1` consecutive strict increases `B[k] > B[k-1]`).
/// When the run length reaches `threshold` (`h`), a cut-point is signaled right after byte `B[i]`
/// (making `B[i]` the inclusive last byte of the chunk).
///
/// Note on notation in `arXiv:2409.06066v3`: Appendix A Algorithm 4 initializes a transition
/// counter `c <- 0` and checks `c == w` (which counts `w` transitions = `w + 1` bytes), whereas
/// Sec. IV-D Eq. (2) and Table XI (`w = 6 -> 770 B / 887 B RAND`, `w = 7 -> 5482 B / 6238 B RAND`)
/// count `w` bytes (`w - 1` transitions). This implementation follows Sec. IV-D Eq. (2) and
/// Table XI so `h = 6` and `h = 7` reproduce the survey's published RAND chunk-size distributions.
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
        /// A `threshold` of `0` is clamped to `1` so direct callers of the state machine
        /// cannot stall or underflow. Higher-level chunker construction validates `1..=256`
        /// explicitly via [`super::MiiConfig`].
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

/// Maximum `h` searched when deriving the threshold from [`ChunkerConfig`].
///
/// At `h = 12`, `1 / P(12) ≈ 6.2e8` bytes (~590 MiB), far exceeding practical chunk sizes.
const MAX_DERIVED_THRESHOLD: usize = 12;

/// Maximum possible length of a strictly increasing sequence of `u8` values (`0..=255`).
pub const MAX_INTERVAL_THRESHOLD: usize = 256;

/// Error returned when an [`MiiConfig`] has an invalid algorithm-specific parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MiiConfigError(&'static str);

impl fmt::Display for MiiConfigError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for MiiConfigError {}

/// MII chunker parameters.
///
/// `sizes` is valid by construction (`0 < min <= avg <= max`, enforced by [`ChunkerConfig`]);
/// [`MiiConfig::validate`] checks the algorithm-specific threshold `h` (`1..=256`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MiiConfig {
    /// Validated chunk size bounds (`0 < min <= avg <= max`).
    pub sizes: ChunkerConfig,
    /// Minimal incremental interval length `h` in bytes (`1..=256`).
    pub threshold: usize,
}

impl MiiConfig {
    /// Creates an `MiiConfig` deriving `threshold` (`h`) automatically from `sizes`.
    pub fn new(sizes: ChunkerConfig) -> Self {
        Self {
            sizes,
            threshold: derive_threshold(sizes),
        }
    }

    /// Creates an `MiiConfig` with an explicit minimal incremental interval length `h`.
    ///
    /// # Errors
    /// Returns [`MiiConfigError`] if `threshold` is `0` or exceeds `256` (the maximum
    /// length of a strictly increasing sequence of distinct `u8` byte values).
    pub fn with_threshold(sizes: ChunkerConfig, threshold: usize) -> Result<Self, MiiConfigError> {
        let config = Self { sizes, threshold };
        config.validate()?;
        Ok(config)
    }

    /// Validates MII-specific parameters (`threshold` in `1..=256`).
    pub fn validate(&self) -> Result<(), MiiConfigError> {
        if !(1..=MAX_INTERVAL_THRESHOLD).contains(&self.threshold) {
            return Err(MiiConfigError(
                "MII threshold h must be in 1..=256 (distinct u8 byte values)",
            ));
        }
        Ok(())
    }
}

impl Default for MiiConfig {
    fn default() -> Self {
        // With min = 2 KiB, avg = 8 KiB, max = 32 KiB, derive_threshold selects h = 7
        // (predicted mean ≈ 7.33 KiB (7501.7 B) on uniform random bytes).
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).expect("default sizes are ordered");
        Self::new(sizes)
    }
}

/// Probability that `h` i.i.d. uniform bytes in `0..=255` form a strictly increasing sequence:
/// `P(h) = C(256, h) / 256^h = prod_{k=0..h} (256 - k) / (256 * (k + 1))`.
pub fn strictly_increasing_probability(h: usize) -> f64 {
    if h == 0 {
        return 1.0;
    }
    if h > MAX_INTERVAL_THRESHOLD {
        return 0.0;
    }
    let mut p = 1.0_f64;
    for k in 0..h {
        p *= (256 - k) as f64 / (256.0 * (k + 1) as f64);
    }
    p
}

/// Unbounded expected chunk size `μ_eq2(h)` on i.i.d. uniform bytes from
/// `arXiv:2409.06066v3` Sec. IV-D Equation (2):
///
/// `μ(h) = (C(256, h) / 256^h)^(-1) + h`
///
/// For `h = 5, 6, 7, 8`, Equation (2) yields approximately `130`, `770`, `5482`, and `45037` bytes.
/// As noted in `arXiv:2409.06066v3` Sec. IV-D & Table XI, Equation (2) under-predicts empirical
/// uniform-random (`RAND`) chunk sizes by ~13–15% (`887 B` vs `770 B` at `h = 6`, `6238 B` vs
/// `5482 B` at `h = 7`) because overlapping windows have dependent non-match probabilities.
pub fn raw_expected_chunk_size(h: usize) -> f64 {
    let h = h.max(1);
    let p = strictly_increasing_probability(h);
    if p <= 0.0 {
        f64::INFINITY
    } else {
        1.0 / p + h as f64
    }
}

/// Predicts mean chunk size for MII with threshold `h` under validated [`ChunkerConfig`] bounds.
///
/// Uses `arXiv:2409.06066v3`'s `P(h) = C(256, h) / 256^h` combined with the effective lower bound
/// `max(min, h)` (capped at `max`) and truncated waiting-time expectation over `span = max - base`:
///
/// `μ(h, sizes) ≈ base + (1 - p) * (1 - (1 - p)^span) / p`
pub fn predicted_mean_chunk_size(h: usize, sizes: ChunkerConfig) -> f64 {
    let min = sizes.min();
    let max = sizes.max();
    let h = h.max(1);
    let base = min.max(h).min(max);
    let span = max.saturating_sub(base);
    if span == 0 {
        return base as f64;
    }

    let p = strictly_increasing_probability(h);
    if p <= 0.0 {
        return max as f64;
    }
    if p >= 1.0 {
        return base as f64;
    }

    // Compute `1 - (1 - p)^span = -expm1(span * ln_1p(-p))` to avoid
    // catastrophic cancellation when `p` is tiny (e.g. `h >= 16`).
    let exponent = (span as f64) * (-p).ln_1p();
    let expected_extra = (1.0 - p) * (-exponent.exp_m1()) / p;
    (base as f64 + expected_extra).clamp(base as f64, max as f64)
}

/// Derives the minimal incremental interval length `h` whose predicted mean chunk size
/// best matches `sizes.avg()` under `sizes.min()` and `sizes.max()`.
pub fn derive_threshold(sizes: ChunkerConfig) -> usize {
    let target = sizes.avg() as f64;

    let mut best_h = 1;
    let mut best_err = (predicted_mean_chunk_size(1, sizes) - target).abs();
    for h in 2..=MAX_DERIVED_THRESHOLD {
        let predicted = predicted_mean_chunk_size(h, sizes);
        let err = (predicted - target).abs();
        if err < best_err {
            best_err = err;
            best_h = h;
        }
    }
    best_h
}

/// Minimal Incremental Interval (MII) content-defined chunker.
///
/// Reference: C. Zhang et al., "MII: A novel content defined chunking algorithm for
/// finding incremental data in data synchronization", IEEE Access, vol. 7, pp. 86932–86945,
/// 2019 (DOI `10.1109/access.2019.2926195`), and survey `arXiv:2409.06066v3`.
///
/// # Configuration & Bounds
/// - [`MiiChunker::new`] accepts a validated [`ChunkerConfig`] (`0 < min <= avg <= max`) and
///   derives `h` automatically via [`derive_threshold`].
/// - [`MiiChunker::with_config`] / [`MiiChunker::with_interval_len`] accept an explicit
///   `h` in `1..=256`, rejecting invalid values with [`MiiConfigError`].
/// - Scanning starts at `offset.saturating_add(min.saturating_sub(h))` so a strictly increasing
///   run of length `h` ending at `min` can trigger right at `min` without shifting the effective
///   minimum chunk size to `min + h`.
/// - For any `h >= 2`, setting `min = 1` is mathematically identical to an unbounded minimum (`0`)
///   because every triggered interval has length at least `h >= 2 > 1`; for `h = 6` (`min = 1`),
///   empirical uniform-random mean is `~887 B`, and for `h = 7`, `~6238 B` (matching
///   `arXiv:2409.06066v3` Table XI).
///
/// # Degenerate Inputs
/// - **All-identical bytes** (e.g., all-zero buffer): `B[i] > B[i-1]` never holds, so no MII
///   cut-point triggers and the stream is partitioned deterministically at `max` (plus tail).
/// - **Strictly ascending bytes** (e.g., `0, 1, 2, ...`): every byte extends the run, so cuts
///   occur immediately at `max(min, h)` (capped by `max`).
#[derive(Default)]
pub struct MiiChunker {
    config: MiiConfig,
}

impl MiiChunker {
    /// Creates an `MiiChunker` from validated [`ChunkerConfig`] bounds, deriving `h` automatically.
    pub fn new(sizes: ChunkerConfig) -> Self {
        Self {
            config: MiiConfig::new(sizes),
        }
    }

    /// Creates an `MiiChunker` from an explicit [`MiiConfig`], validating `config.threshold`.
    pub fn with_config(config: MiiConfig) -> Result<Self, MiiConfigError> {
        config.validate()?;
        Ok(Self { config })
    }

    /// Creates an `MiiChunker` with validated [`ChunkerConfig`] bounds and an explicit
    /// minimal incremental interval length `h` (`1..=256`).
    pub fn with_interval_len(
        sizes: ChunkerConfig,
        threshold: usize,
    ) -> Result<Self, MiiConfigError> {
        let config = MiiConfig::with_threshold(sizes, threshold)?;
        Ok(Self { config })
    }

    /// Returns the active [`MiiConfig`].
    pub fn config(&self) -> MiiConfig {
        self.config
    }

    /// Returns the configured [`ChunkerConfig`].
    pub fn sizes(&self) -> ChunkerConfig {
        self.config.sizes
    }

    /// Returns the configured minimal incremental interval length `h`.
    pub fn threshold(&self) -> usize {
        self.config.threshold
    }
}

impl Debug for MiiChunker {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MII, sizes: {:?}, h: {}",
            self.config.sizes, self.config.threshold
        )
    }
}

impl Chunker for MiiChunker {
    fn chunk_data(&mut self, data: &[u8], empty: Vec<Chunk>) -> Vec<Chunk> {
        let mut chunks = empty;
        if data.is_empty() {
            return chunks;
        }

        let min = self.config.sizes.min();
        let max = self.config.sizes.max();
        let threshold = self.config.threshold;
        let mut machine = IntervalStateMachine::new(threshold);
        let mut offset = 0;

        while offset < data.len() {
            let remaining = data.len() - offset;
            if remaining <= min {
                chunks.push(Chunk::new(offset, remaining));
                break;
            }

            machine.reset();
            let scan_start = offset.saturating_add(min.saturating_sub(threshold));
            let scan_end = offset.saturating_add(max).min(data.len());
            let mut cut_end = scan_end;

            for (idx, &byte) in data[scan_start..scan_end].iter().enumerate() {
                let pos = scan_start + idx;
                if machine.step(byte) == IntervalEvent::ThresholdReached
                    && (pos + 1 - offset) >= min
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
        // `ChunkerConfig` guarantees `0 < min <= avg <= max`, so dividing by `avg`
        // never panics, avoids over-allocation when `min == 1`, and satisfies `>= data.len() / max`.
        data.len() / self.config.sizes.avg() + 1
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::state_machine::{IntervalEvent, IntervalState, IntervalStateMachine};
    use super::{
        derive_threshold, predicted_mean_chunk_size, raw_expected_chunk_size, ChunkerConfig,
        MiiChunker, MiiConfig, MAX_INTERVAL_THRESHOLD,
    };
    use crate::hashers::Sha256Hasher;
    use crate::{create_cdc_filesystem, Chunk, Chunker, KB, MB, SEG_SIZE};

    fn sizes(min: usize, avg: usize, max: usize) -> ChunkerConfig {
        ChunkerConfig::new(min, avg, max).expect("test sizes are valid")
    }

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
    fn config_validation_and_serde_round_trip() {
        let cfg = MiiConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: MiiConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, cfg);

        let data = deterministic_random(32_768, 0x1111_2222);
        let c1 = MiiChunker::with_config(cfg)
            .unwrap()
            .chunk_data(&data, Vec::new());
        let c2 = MiiChunker::with_config(parsed)
            .unwrap()
            .chunk_data(&data, Vec::new());
        assert_eq!(c1, c2);

        // Reject invalid thresholds (0 and > 256).
        assert!(MiiConfig::with_threshold(cfg.sizes, 0).is_err());
        assert!(MiiConfig::with_threshold(cfg.sizes, 257).is_err());
        assert!(MiiChunker::with_interval_len(cfg.sizes, 0).is_err());
        assert!(MiiChunker::with_interval_len(cfg.sizes, 257).is_err());

        // Valid extremes (h = 1 and h = 256) succeed.
        assert!(MiiChunker::with_interval_len(cfg.sizes, 1).is_ok());
        assert!(MiiChunker::with_interval_len(cfg.sizes, 256).is_ok());

        // Deserialization rejects invalid ChunkerConfig bounds and unknown fields.
        for bad_json in [
            r#"{"sizes":{"min":0,"avg":8192,"max":32768},"threshold":7}"#,
            r#"{"sizes":{"min":8192,"avg":4096,"max":32768},"threshold":7}"#,
            r#"{"sizes":{"min":2048,"avg":8192,"max":32768},"threshold":7,"extra":1}"#,
        ] {
            assert!(
                serde_json::from_str::<MiiConfig>(bad_json).is_err(),
                "{bad_json}"
            );
        }

        // Deserializing threshold = 0 succeeds as raw struct but is rejected by MiiChunker::with_config.
        let zero_h: MiiConfig =
            serde_json::from_str(r#"{"sizes":{"min":2048,"avg":8192,"max":32768},"threshold":0}"#)
                .unwrap();
        assert!(MiiChunker::with_config(zero_h).is_err());
    }

    #[test]
    fn expected_mean_formula_matches_literature_orders() {
        // arXiv:2409.06066v3 Sec. IV-D Eq. (2) & Table XI:
        // mu(w) = (C(256, w) / 256^w)^(-1) + w -> ~130, 770, 5482, 45037 B for w = 5..=8.
        let mu5 = raw_expected_chunk_size(5);
        let mu6 = raw_expected_chunk_size(6);
        let mu7 = raw_expected_chunk_size(7);
        let mu8 = raw_expected_chunk_size(8);

        assert_eq!(mu5.round() as usize, 130, "mu5 = {mu5}");
        assert_eq!(mu6.round() as usize, 770, "mu6 = {mu6}");
        assert_eq!(mu7.round() as usize, 5482, "mu7 = {mu7}");
        assert_eq!(mu8.round() as usize, 45037, "mu8 = {mu8}");

        let p_mean = predicted_mean_chunk_size(7, sizes(2048, 8192, 32768));
        assert!(p_mean > 6500.0 && p_mean < 8500.0, "p_mean = {p_mean}");

        assert_eq!(derive_threshold(sizes(2048, 8192, 32768)), 7);
        assert_eq!(derive_threshold(sizes(1, 770, 65536)), 6);
    }

    #[test]
    fn strict_inequality_and_inclusive_boundary_and_warmup_mutations() {
        // Mutation check (`>` vs `>=`): equal bytes `[2, 2]` MUST reset the run.
        // With h = 5, `>=` would cut at 0..5 ([1, 2, 2, 3, 4]), whereas strict `>`
        // resets at index 2 and only reaches run_len = 5 at [2, 3, 4, 5, 6] -> 0..7.
        let flat_step = vec![1, 2, 2, 3, 4, 5, 6, 0, 0];
        let mut strict_chunker =
            MiiChunker::with_interval_len(sizes(1, 8, 64), 5).expect("valid config");
        let strict_chunks = strict_chunker.chunk_data(&flat_step, Vec::new());
        assert_eq!(strict_chunks.len(), 2);
        assert_eq!(strict_chunks[0].range(), 0..7);
        assert_eq!(strict_chunks[1].range(), 7..9);

        // All-identical (all-zero) degenerate input: `>` never triggers -> deterministic `max` cuts.
        let zeros = vec![0u8; 250];
        let mut max_chunker =
            MiiChunker::with_interval_len(sizes(16, 32, 64), 4).expect("valid config");
        let zero_chunks = max_chunker.chunk_data(&zeros, Vec::new());
        assert_eq!(
            zero_chunks.iter().map(Chunk::length).collect::<Vec<_>>(),
            vec![64, 64, 64, 58]
        );

        // Inclusive boundary byte: trigger byte (30 at index 3) must be the LAST byte of chunk 0.
        let inc_bound = vec![50, 10, 20, 30, 5, 4];
        let mut h3 = MiiChunker::with_interval_len(sizes(1, 8, 20), 3).expect("valid config");
        let b_chunks = h3.chunk_data(&inc_bound, Vec::new());
        assert_eq!(b_chunks.len(), 2);
        assert_eq!(b_chunks[0].range(), 0..4);
        assert_eq!(b_chunks[1].range(), 4..6);

        // Warmup off-by-1 checks for min = 6, h = 3 (warmup starts at offset + 3).
        let mut min6 = MiiChunker::with_interval_len(sizes(6, 10, 20), 3).expect("valid config");
        // Increasing run [10, 20, 30] ends at index 4 (len = 5 < min = 6) -> must NOT cut.
        let before_min = vec![99, 98, 10, 20, 30, 5, 4, 3, 2, 1];
        let before_chunks = min6.chunk_data(&before_min, Vec::new());
        assert_eq!(before_chunks, vec![Chunk::new(0, 10)]);

        // Increasing run [10, 20, 30] at [0, 1, 2] (len = 3 < min = 6) -> must NOT cut.
        let early_run = vec![10, 20, 30, 99, 98, 97, 5, 4, 3, 2];
        assert_eq!(
            min6.chunk_data(&early_run, Vec::new()),
            vec![Chunk::new(0, 10)]
        );
    }

    #[test]
    fn exact_cut_positions_and_min_warmup() {
        // min = 6, max = 20, h = 3.
        // Warmup starts at offset + (6 - 3) = 3, so bytes [3, 4, 5] = [10, 20, 30]
        // must trigger an exact cut at length 6 (right at `min`).
        let data = vec![99, 98, 97, 10, 20, 30, 5, 4, 3, 2];
        let mut chunker = MiiChunker::with_interval_len(sizes(6, 10, 20), 3).expect("valid config");
        let chunks = chunker.chunk_data(&data, Vec::new());
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].range(), 0..6);
        assert_eq!(chunks[1].range(), 6..10);
    }

    #[test]
    fn min_one_equals_unbounded_min_for_h_ge_2() {
        // For h >= 2, min = 1 never suppresses any MII boundary because every strictly
        // increasing interval of length h has chunk length >= h >= 2 > 1.
        let data = deterministic_random(16_384, 0x3333_4444);
        let mut min1 = MiiChunker::with_interval_len(sizes(1, 770, 32_768), 6).unwrap();
        let mut min6 = MiiChunker::with_interval_len(sizes(6, 770, 32_768), 6).unwrap();
        assert_eq!(
            min1.chunk_data(&data, Vec::new()),
            min6.chunk_data(&data, Vec::new())
        );
    }

    #[test]
    fn enforces_min_and_max_bounds() {
        // Monotonically decreasing bytes never trigger an MII cut -> always cuts at `max`.
        let data: Vec<u8> = (0..250).map(|i| (255 - (i % 200)) as u8).collect();
        let mut chunker =
            MiiChunker::with_interval_len(sizes(16, 32, 64), 4).expect("valid config");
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
        assert_eq!(chunks_inc.iter().map(Chunk::length).sum::<usize>(), 100);
    }

    #[test]
    fn handles_empty_short_fixed_like_and_estimate_invariants() {
        let mut chunker = MiiChunker::default();
        assert!(chunker.chunk_data(&[], Vec::new()).is_empty());
        assert_eq!(chunker.estimate_chunk_count(&[]), 0);

        let one = chunker.chunk_data(&[7], Vec::new());
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].range(), 0..1);

        let short = vec![1, 2, 3, 4, 5];
        let short_chunks = chunker.chunk_data(&short, Vec::new());
        assert_eq!(short_chunks.len(), 1);
        assert_eq!(short_chunks[0].range(), 0..5);

        // estimate_chunk_count sanity check past `max` (per _template.rs pitfall 4).
        let big = deterministic_random(MB, 12);
        for sample in [&[] as &[u8], &[1u8], &[1u8; 5000], big.as_slice()] {
            let est = chunker.estimate_chunk_count(sample);
            assert!(est >= sample.len() / chunker.sizes().max());
        }

        // min == avg == max behaves like fixed-size chunking without panics.
        let mut fixed_like =
            MiiChunker::with_interval_len(sizes(10, 10, 10), 4).expect("valid config");
        let buf: Vec<u8> = (0..25).collect();
        let fixed_chunks = fixed_like.chunk_data(&buf, Vec::new());
        assert_eq!(fixed_chunks.len(), 3);
        assert_eq!(fixed_chunks[0].range(), 0..10);
        assert_eq!(fixed_chunks[1].range(), 10..20);
        assert_eq!(fixed_chunks[2].range(), 20..25);

        // Degenerate 1-byte bounds with h = 1 produce 1-byte chunks cleanly.
        let mut single = MiiChunker::with_interval_len(sizes(1, 1, 1), 1).expect("valid config");
        let single_chunks = single.chunk_data(&buf, Vec::new());
        assert_eq!(single_chunks.len(), 25);
        assert!(single_chunks.iter().all(|c| c.length() == 1));
    }

    #[test]
    fn partitions_contiguously_and_round_trips_filesystem() {
        // Deterministic pseudo-random 2.5 MiB payload crossing SEG_SIZE (1 MiB) boundaries.
        let total_len = 2 * MB + 512 * 1024 + 137;
        let payload = deterministic_random(total_len, 0x9e37_79b9_7f4a_7c15);

        let mut chunker = MiiChunker::default();
        let chunks = chunker.chunk_data(&payload, Vec::new());
        assert!(!chunks.is_empty());
        let mut expected_offset = 0;
        for (i, c) in chunks.iter().enumerate() {
            assert_eq!(c.offset(), expected_offset);
            assert!(c.length() > 0);
            assert!(c.length() <= chunker.sizes().max());
            if i + 1 < chunks.len() {
                assert!(c.length() >= chunker.sizes().min());
            }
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
        let mut unbounded =
            MiiChunker::with_interval_len(sizes(4, 8, usize::MAX), 3).expect("valid config");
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

    fn simulate_storage_writer(
        data: &[u8],
        chunker: &mut MiiChunker,
        segment_size: usize,
    ) -> Vec<Chunk> {
        let mut emitted = Vec::new();
        let mut rest = Vec::new();
        let mut committed = 0usize;

        for segment in data.chunks(segment_size) {
            let mut buffer = rest;
            buffer.extend_from_slice(segment);
            let cap = chunker.estimate_chunk_count(&buffer);
            let mut chunks = chunker.chunk_data(&buffer, Vec::with_capacity(cap));
            assert!(
                !chunks.is_empty(),
                "non-empty buffer must never return empty chunks (StorageWriter invariant)"
            );
            let tail = chunks.pop().unwrap();
            for c in chunks {
                emitted.push(Chunk::new(committed + c.offset(), c.length()));
            }
            committed += tail.offset();
            rest = buffer[tail.range()].to_vec();
        }

        if !rest.is_empty() {
            emitted.push(Chunk::new(committed, rest.len()));
        }
        emitted
    }

    fn deterministic_random(len: usize, mut state: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            out.push(((z ^ (z >> 31)) >> 56) as u8);
        }
        out
    }

    #[test]
    fn segmented_storage_writer_matches_whole_buffer_exact_boundaries() {
        // > 2.5 MiB random payload crossing multiple 1 MiB SEG_SIZE segments.
        let large_random = deterministic_random(2 * MB + 512 * 1024 + 137, 0x2026_0019);
        let mut chunker = MiiChunker::default();
        let whole_large = chunker.chunk_data(&large_random, Vec::new());
        for seg_size in [SEG_SIZE, 65_537, 4096] {
            let segmented = simulate_storage_writer(&large_random, &mut chunker, seg_size);
            assert_eq!(
                segmented, whole_large,
                "exact boundary mismatch on large random payload for segment_size={seg_size}"
            );
        }

        // Degenerate and patterned payloads across tiny prime segment sizes.
        let small_payloads = [
            deterministic_random(32_768, 0x1234_5678),
            vec![0u8; 32_768],
            (0..32_768).map(|i| (i % 256) as u8).collect::<Vec<_>>(),
            deterministic_random(257, 0xabcd).repeat(100),
        ];
        let mut small_chunker =
            MiiChunker::with_interval_len(sizes(64, 512, 2048), 5).expect("valid config");
        for (idx, payload) in small_payloads.iter().enumerate() {
            let whole = small_chunker.chunk_data(payload, Vec::new());
            for seg_size in [1, 17, 64, 127, 1024, 4096] {
                let segmented = simulate_storage_writer(payload, &mut small_chunker, seg_size);
                assert_eq!(
                    segmented, whole,
                    "exact boundary mismatch on payload #{idx} for segment_size={seg_size}"
                );
            }
        }
    }

    #[test]
    fn empirical_rand_means_match_arxiv_table_xi() {
        // arXiv:2409.06066v3 Table XI RAND empirical means:
        // w = 6 -> 887 B (SD ~882 B); w = 7 -> 6238 B (SD ~6228 B).
        let rand_buf = deterministic_random(512 * 1024, 0x517c_c1b7_2722_0a95);

        let mut mii_h6 =
            MiiChunker::with_interval_len(sizes(1, 770, usize::MAX), 6).expect("valid config");
        let c6 = mii_h6.chunk_data(&rand_buf, Vec::new());
        let mean6 = rand_buf.len() as f64 / c6.len() as f64;
        assert!(
            (750.0..=1050.0).contains(&mean6),
            "h=6 RAND mean {mean6:.1} B out of Table XI (~887 B) range"
        );

        let mut mii_h7 =
            MiiChunker::with_interval_len(sizes(1, 5482, usize::MAX), 7).expect("valid config");
        let c7 = mii_h7.chunk_data(&rand_buf, Vec::new());
        let mean7 = rand_buf.len() as f64 / c7.len() as f64;
        assert!(
            (4800.0..=7800.0).contains(&mean7),
            "h=7 RAND mean {mean7:.1} B out of Table XI (~6238 B) range"
        );
    }

    #[test]
    fn predicted_mean_is_bounded_and_monotone_for_all_thresholds() {
        let configs = [
            sizes(2 * KB, 8 * KB, 32 * KB),
            sizes(1, 770, 16 * KB),
            sizes(1, 8 * KB, usize::MAX),
            sizes(128, 128, 128),
        ];

        for cfg in configs {
            let min_f = cfg.min() as f64;
            let max_f = cfg.max() as f64;
            let mut prev = 0.0_f64;
            for h in 1..=MAX_INTERVAL_THRESHOLD {
                let pred = predicted_mean_chunk_size(h, cfg);
                assert!(
                    pred.is_finite() && (min_f..=max_f).contains(&pred),
                    "predicted_mean_chunk_size({h}, {cfg:?}) = {pred} out of [{min_f}, {max_f}]"
                );
                assert!(
                    pred >= prev * (1.0 - 1e-12),
                    "non-monotone at h={h} for {cfg:?}: {prev} -> {pred}"
                );
                prev = pred;
            }
        }

        // Regression check for catastrophic cancellation at large thresholds (h >= 16):
        // previously `1.0 - (1.0 - p).powf(span)` overflowed max at h=16,18 and collapsed
        // to `min` (2048.0) for h=19..=180.
        let default_cfg = sizes(2 * KB, 8 * KB, 32 * KB);
        for h in [16, 18, 19, 50, 180, 256] {
            let pred = predicted_mean_chunk_size(h, default_cfg);
            assert!(
                (32_700.0..=32_768.0).contains(&pred),
                "expected predicted_mean_chunk_size({h}, default) near max=32768, got {pred}"
            );
        }
    }
}
