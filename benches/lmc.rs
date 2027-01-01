use chunkfs::chunkers::{ChunkerConfig, FastChunker, LmcChunker, LmcConfig, RabinChunker};
use chunkfs::{Chunker, KB, MB};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use rand::{rngs::StdRng, RngCore, SeedableRng};

fn compare(c: &mut Criterion) {
    let mut data = vec![0; 4 * MB];
    StdRng::seed_from_u64(42).fill_bytes(&mut data);
    let mut group = c.benchmark_group("chunk-only");
    group.throughput(Throughput::BytesDecimal(data.len() as u64));
    let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).unwrap();
    let mut bench = |name: &str, chunker: &mut dyn Chunker| {
        // Small windows can produce many more chunks than the configured target suggests.
        let capacity = chunker.chunk_data(&data, vec![]).len();
        group.bench_function(name, |b| {
            b.iter_batched(
                || Vec::with_capacity(capacity),
                |empty| chunker.chunk_data(std::hint::black_box(&data), empty),
                BatchSize::PerIteration,
            )
        });
    };
    bench("rabin", &mut RabinChunker::new(sizes.into()));
    bench("fast", &mut FastChunker::new(sizes.into()));
    for w in [129, 257, 513, 825, 1025, 2049, 8193] {
        let mut lmc = LmcChunker::new(LmcConfig {
            sizes,
            window: Some(w),
        })
        .unwrap();
        bench(&format!("lmc/{w}"), &mut lmc);
    }
}
criterion_group!(benches, compare);
criterion_main!(benches);
