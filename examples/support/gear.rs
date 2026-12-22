use chunkfs::chunkers::SizeParams;
use chunkfs::{Chunk, Chunker};
use rand::{Rng, SeedableRng};

/// Benchmark-only scalar Gear reference; the production Gear task is separate.
#[derive(Debug)]
pub struct GearReference {
    sizes: SizeParams,
    table: [u64; 256],
    mask: u64,
}

impl GearReference {
    pub fn new(sizes: SizeParams) -> Self {
        let mut rng = rand::rngs::StdRng::seed_from_u64(0);
        let table = std::array::from_fn(|_| rng.random());
        let bits = usize::BITS - (sizes.avg - 1).leading_zeros();
        Self {
            sizes,
            table,
            mask: (1 << bits) - 1,
        }
    }
}

impl Chunker for GearReference {
    fn chunk_data(&mut self, data: &[u8], mut chunks: Vec<Chunk>) -> Vec<Chunk> {
        let mut start = 0;
        let mut hash = 0u64;
        for (index, &byte) in data.iter().enumerate() {
            hash = hash.wrapping_shl(1).wrapping_add(self.table[byte as usize]);
            let len = index + 1 - start;
            if len >= self.sizes.min && (hash & self.mask == 0 || len >= self.sizes.max) {
                chunks.push(Chunk::new(start, len));
                start = index + 1;
                hash = 0;
            }
        }
        if start < data.len() {
            chunks.push(Chunk::new(start, data.len() - start));
        }
        chunks
    }

    fn estimate_chunk_count(&self, data: &[u8]) -> usize {
        data.len().div_ceil(self.sizes.min)
    }
}
