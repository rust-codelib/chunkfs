use chunkfs::chunkers::SizeParams;
use chunkfs::{Chunk, Chunker};

/// Benchmark-only scalar AE (Asymmetric Extremum) reference for the Gear
/// experiment; the production AE task is separate (specs/01-ae.md).
///
/// Source: Y. Zhang, C. Wu, J. Li, W. Gu, L. Liu, Y. Hu, "A Fast Asymmetric
/// Extremum Content Defined Chunking Algorithm for Data Deduplication",
/// IEEE INFOCOM 2015 (extended version in IEEE Trans. on Computers, 2016):
/// a boundary is placed after position i + h when byte i is a strict maximum
/// over the bytes scanned since the previous cut and is >= every byte in the
/// horizon of h bytes ahead (asymmetric: fixed right horizon, dynamic left).
#[derive(Debug)]
pub struct AeReference {
    sizes: SizeParams,
    /// Fixed forward horizon h (paper: h <= 2 * mu / (mu - min)).
    horizon: usize,
}

impl AeReference {
    pub fn new(sizes: SizeParams) -> Self {
        // Paper Eq. (5): the expected chunk length is ~ min + h(h+1)/2, so
        // the horizon that hits the target average is h ≈ sqrt(2(mu - min)),
        // capped so the scan window always fits inside (min, max).
        let horizon = ((2.0 * (sizes.avg - sizes.min) as f64).sqrt() as usize)
            .clamp(1, (sizes.max - sizes.min) / 2);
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
            let soft_end = (start + max).min(data.len());
            let scan_end = soft_end.saturating_sub(horizon);
            let mut cut = soft_end;
            let mut position = start;

            while position < scan_end {
                let len = position + 1 - start;
                let byte = data[position];
                if len >= min {
                    // Maximum of the asymmetric window: strictly greater
                    // than the previous min(h, len - 1) bytes (the left
                    // window may be shorter right after a cut)…
                    let mut is_max = true;
                    let left_end = (position.saturating_sub(horizon)).max(start);
                    let mut left = position;
                    while left > left_end {
                        left -= 1;
                        if data[left] >= byte {
                            is_max = false;
                            break;
                        }
                    }
                    // …and >= every byte in the forward horizon.
                    if is_max {
                        for &ahead in &data[position + 1..position + 1 + horizon] {
                            if ahead > byte {
                                is_max = false;
                                break;
                            }
                        }
                    }
                    if is_max {
                        cut = position + 1 + horizon;
                        break;
                    }
                }
                position += 1;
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
