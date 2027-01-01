//! Strict byte maxima with a symmetric window and bounded chunk sizes.
use super::ChunkerConfig;
use crate::{Chunk, Chunker, KB};

/// Return the cut offset just after the center if it uniquely maximizes an odd window.
pub fn local_max_boundary(window: &[u8]) -> Option<usize> {
    let h = window.len() / 2;
    if window.len().is_multiple_of(2) {
        return None;
    }
    let peak = window[h];
    (window[..h].iter().all(|&b| b < peak) && window[h + 1..].iter().all(|&b| b < peak))
        .then_some(h + 1)
}

/// Chunk sizes and an optional odd window width in bytes.
#[derive(Clone, Copy, Debug)]
pub struct LmcConfig {
    pub sizes: ChunkerConfig,
    /// Estimate the width from the minimum and average when omitted.
    pub window: Option<usize>,
}

impl LmcConfig {
    pub fn new(sizes: ChunkerConfig) -> Self {
        Self {
            sizes,
            window: None,
        }
    }
}

/// The selected window cannot be used with the maximum chunk size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LmcConfigError {
    pub width: usize,
    pub max: usize,
}

impl std::fmt::Display for LmcConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "LMC requires an odd window >= 3 with radius < max (window {}, max {})",
            self.width, self.max
        )
    }
}

impl std::error::Error for LmcConfigError {}

/// Local maximum chunking with strict byte comparisons and bounded chunk sizes.
///
/// Based on [Bjørner, Blass and Gurevich (JCSS, 2010)](https://doi.org/10.1016/j.jcss.2009.06.004).
/// For a width of `2h + 1` bytes, cut just after a byte strictly greater than
/// all `h` bytes on either side. Both sides must exist, even if the window
/// crosses a previous boundary. Skip cuts before `min`, force a cut at `max`
/// and keep any short final tail. Streaming may wait for `max + h - 1` bytes
/// from the next chunk start or EOF before committing a cut.
///
/// ```
/// use chunkfs::chunkers::{ChunkerConfig, ChunkerRegistry, LmcChunker, LmcConfig};
///
/// let sizes = ChunkerConfig::new(2048, 8192, 32768)?;
/// let estimated = ChunkerRegistry::get("lmc", sizes)?;
/// let explicit = LmcChunker::new(LmcConfig { sizes, window: Some(513) })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct LmcChunker {
    sizes: ChunkerConfig,
    radius: usize,
}

// Distribution filenames and plot labels use the text before the first comma.
impl std::fmt::Debug for LmcChunker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "LmcChunker-w{}-min{}-avg{}-max{}",
            2 * self.radius + 1,
            self.sizes.min(),
            self.sizes.avg(),
            self.sizes.max()
        )
    }
}

fn estimate_window(sizes: ChunkerConfig) -> usize {
    // Approximate the strict peak probability by summing a geometric
    // series over byte values: p ≈ 1 / (256 * (exp(2h/256) - 1)).
    // Solve for h with 1/p equal to the gap after the minimum.
    let gap = (sizes.avg() - sizes.min()) as f64;
    let radius = (128.0 * (gap / 256.0).ln_1p()).round() as usize;
    2 * radius.max(1) + 1
}

impl LmcChunker {
    /// With no override, estimate the window for uniform bytes.
    /// The observed mean also depends on ties, the minimum skip and the hard cap.
    ///
    /// Returns [`LmcConfigError`] unless the width is odd, at least three bytes
    /// and has radius strictly less than the maximum chunk size.
    pub fn new(config: LmcConfig) -> Result<Self, LmcConfigError> {
        let LmcConfig { sizes, window } = config;
        let width = window.unwrap_or_else(|| estimate_window(sizes));
        if width < 3 || width.is_multiple_of(2) || width / 2 >= sizes.max() {
            return Err(LmcConfigError {
                width,
                max: sizes.max(),
            });
        }
        Ok(Self {
            sizes,
            radius: width / 2,
        })
    }

    fn first_boundary(&self, data: &[u8], start: usize, stop: usize) -> Option<usize> {
        let h = self.radius;
        // Every pair of candidates in a block sees each other. Only one
        // occurrence of its maximum needs a full window check, even on ties.
        for (index, block) in data.get(start..stop)?.chunks(h + 1).enumerate() {
            let peak = *block.iter().max().unwrap();
            let offset = block.iter().position(|&b| b == peak).unwrap();
            let center = start + index * (h + 1) + offset;
            if let Some(cut) = local_max_boundary(&data[center - h..=center + h]) {
                return Some(center - h + cut);
            }
        }
        None
    }
}

impl Default for LmcChunker {
    fn default() -> Self {
        let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).unwrap();
        Self::new(LmcConfig::new(sizes)).unwrap()
    }
}

impl Chunker for LmcChunker {
    fn chunk_data(&mut self, data: &[u8], chunks: Vec<Chunk>) -> Vec<Chunk> {
        self.chunk_stream(data, 0, true, chunks).0
    }

    fn chunk_stream(
        &mut self,
        data: &[u8],
        context: usize,
        eof: bool,
        mut chunks: Vec<Chunk>,
    ) -> (Vec<Chunk>, usize) {
        let h = self.radius;
        let required = self.sizes.max().saturating_add(h - 1);
        let mut start = context;
        while start < data.len() {
            // Wait for right context up to the last candidate before max.
            // This also avoids rescanning an incomplete chunk on every short read.
            if !eof && data.len() - start < required {
                break;
            }
            let limit = start.saturating_add(self.sizes.max()).min(data.len());
            let stop = (limit - 1).min(data.len().saturating_sub(h));
            let first = start.saturating_add(self.sizes.min() - 1).max(h);
            let end = self.first_boundary(data, first, stop).unwrap_or(limit);
            chunks.push(Chunk::new(start, end - start));
            start = end;
        }
        // The earliest next center is min-1 bytes past the new start.
        let keep = h.saturating_sub(self.sizes.min() - 1).min(start);
        (chunks, keep)
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        data.len().div_ceil(self.sizes.avg())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_keys_include_effective_width_and_sizes() {
        let key = |min, avg, max, window| {
            let sizes = ChunkerConfig::new(min, avg, max).unwrap();
            let lmc = LmcChunker::new(LmcConfig { sizes, window }).unwrap();
            format!("{lmc:?}").split(',').next().unwrap().to_owned()
        };
        let base = key(2, 4, 8, None);
        assert_eq!(base, key(2, 4, 8, Some(3)));
        assert_ne!(base, key(2, 4, 8, Some(5)));
        assert_ne!(base, key(1, 4, 8, Some(3)));
        assert_ne!(base, key(2, 5, 8, Some(3)));
        assert_ne!(base, key(2, 4, 9, Some(3)));
    }

    #[test]
    fn strict_center() {
        for window in [
            &[][..],
            &[1, 2],
            &[3, 3, 1],
            &[1, 3, 3],
            &[4, 3, 2],
            &[1, 2, 3],
        ] {
            assert_eq!(local_max_boundary(window), None);
        }
        assert_eq!(local_max_boundary(&[1, 2, 5, 2, 1]), Some(3));
    }

    #[test]
    fn validates_window_width() {
        let sizes = ChunkerConfig::new(2, 4, 8).unwrap();
        for width in [0, 1, 4, 17] {
            assert!(LmcChunker::new(LmcConfig {
                sizes,
                window: Some(width)
            })
            .is_err());
        }
        assert_eq!(LmcChunker::default().radius, 412);
    }

    #[test]
    fn default_cap_waits_for_the_last_candidates_right_window() {
        let mut lmc = LmcChunker::default();
        let max = lmc.sizes.max();
        let mut data = vec![0; max + lmc.radius - 1];
        data[max - 2] = 255;
        let (early, _) = lmc.chunk_stream(&data[..max + 1], 0, false, vec![]);
        assert!(early.is_empty());
        let (stable, _) = lmc.chunk_stream(&data, 0, false, vec![]);
        assert_eq!(stable, [Chunk::new(0, max - 1)]);
    }

    #[test]
    fn matches_exhaustive_scan() {
        for width in [3, 5, 9] {
            let mut lmc = LmcChunker::new(LmcConfig {
                sizes: ChunkerConfig::new(2, 4, 7).unwrap(),
                window: Some(width),
            })
            .unwrap();
            let h = width / 2;
            for bits in 0..4096 {
                let data: Vec<u8> = (0..12).map(|i| ((bits >> i) & 1) as u8).collect();
                for n in 0..=data.len() {
                    let mut expected = vec![];
                    let mut start = 0;
                    while start < n {
                        let end = ((start + 2)..=(start + 7).min(n))
                            .find(|&end| {
                                end > h
                                    && end + h <= n
                                    && (end - 1 - h..end + h)
                                        .all(|j| j == end - 1 || data[j] < data[end - 1])
                            })
                            .unwrap_or((start + 7).min(n));
                        expected.push(Chunk::new(start, end - start));
                        start = end;
                    }
                    assert_eq!(lmc.chunk_data(&data[..n], vec![]), expected);
                }
            }
        }
    }
}
