use chunkfs::chunkers::SizeParams;
use chunkfs::{Chunk, Chunker};

/// Benchmark-only scalar AE (Asymmetric Extremum) reference for the Gear
/// experiment; the production AE chunker is a separate task (specs/01-ae.md).
///
/// Mechanism per Y. Zhang, C. Wu, J. Li, W. Gu, L. Liu, Y. Hu, "A Fast
/// Asymmetric Extremum Content Defined Chunking Algorithm for Data
/// Deduplication", IEEE INFOCOM 2015: a byte is a boundary candidate when it
/// strictly exceeds every byte seen since the previous cut (the left window is
/// the whole chunk so far; like the paper, the implementation tracks the
/// position of the running maximum from the cut) and is >= every byte of the
/// fixed forward horizon of `h` bytes (asymmetric: the right horizon is
/// fixed). The cut is placed `h` bytes after the candidate.
///
/// For iid bytes the running maximum saturates at the largest byte value
/// within a few hundred bytes of the cut (the first `0xFF` is expected after
/// 256 bytes), after which no further candidate can appear, so the cut lands
/// about `h` bytes later: the measured mean chunk length is roughly `h` plus a
/// few hundred bytes (`h + 240…306` on the random and incremental sets of the
/// experiment, `h + 67…368` on the repetitive set for `h <= 4 KiB`). A horizon
/// with `h` below `min` by more than that saturation distance never produces a
/// cut before `min` and degenerates to cutting at `max`. The horizon is thus
/// the knob that targets the configured average; the experiment harness
/// calibrates it so the *measured* mean matches the target.
#[derive(Debug)]
pub struct AeReference {
    sizes: SizeParams,
    /// Fixed forward horizon h.
    horizon: usize,
}

impl AeReference {
    /// Creates a reference with an explicit forward horizon; the experiment
    /// harness calibrates the horizon so the measured mean matches the
    /// target average.
    pub fn with_horizon(sizes: SizeParams, horizon: usize) -> Self {
        Self { sizes, horizon }
    }
}

impl Chunker for AeReference {
    fn chunk_data(&mut self, data: &[u8], mut chunks: Vec<Chunk>) -> Vec<Chunk> {
        let min = self.sizes.min;
        let max = self.sizes.max;
        let horizon = self.horizon;
        let mut start = 0;

        while start < data.len() {
            let soft_end = start.saturating_add(max).min(data.len());
            let mut cut = soft_end;
            // Running maximum since the cut: `max_pos` is the position of the
            // first byte holding it, so the candidate strictly exceeds every
            // earlier byte of the chunk.
            let mut max_pos = start;
            let mut max_val = data[start];
            for (position, &byte) in data.iter().enumerate().take(soft_end).skip(start + 1) {
                if byte > max_val {
                    max_val = byte;
                    max_pos = position;
                }
                // `h` bytes have passed since the running maximum without a
                // strictly greater byte, so the candidate is a strict maximum
                // of the whole left window and >= the forward horizon.
                if position == max_pos + horizon && position + 1 - start >= min {
                    cut = position + 1;
                    break;
                }
            }

            chunks.push(Chunk::new(start, cut - start));
            start = cut;
        }
        chunks
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        data.len().div_ceil(self.sizes.min)
    }
}
