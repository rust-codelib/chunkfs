use chunkfs::bench::generator::{DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters};
use chunkfs::chunkers::{ChunkerConfig, FastChunker, RabinChunker, RamChunker, SizeParams};
use chunkfs::{Chunker, KB, MB};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};

fn bench<C: Chunker>(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    name: &str,
    data: &[u8],
    factory: impl Fn() -> C,
) {
    group.bench_function(name, |b| {
        b.iter_batched(
            || {
                let chunker = factory();
                let empty = Vec::with_capacity(chunker.estimate_chunk_count(data));
                (chunker, empty)
            },
            |(mut chunker, empty)| {
                std::hint::black_box(chunker.chunk_data(std::hint::black_box(data), empty))
            },
            BatchSize::PerIteration,
        )
    });
}

/// Compares throughput at equal requested sizes, not at equal actual ones. On this dataset the mean
/// chunk is about 8 KB for RAM, 10 KB for FastCDC and 18 KB for Rabin, which uses a fixed cut mask
/// regardless of `avg`.
fn compare(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let params = SeededParameters::new(dir.path().join("random"), 4 * MB, DatasetKind::Random);
    let dataset = SeededGenerator::new(42).generate(params).unwrap();
    let data = std::fs::read(dataset.path).unwrap();
    let sizes = ChunkerConfig::new(2 * KB, 8 * KB, 64 * KB).unwrap();
    let params = SizeParams::from(sizes);
    let mut group = c.benchmark_group("ram-chunking-only");
    group.throughput(Throughput::Bytes(data.len() as u64));
    bench(&mut group, "FastCDC", &data, || FastChunker::new(params));
    bench(&mut group, "Rabin", &data, || RabinChunker::new(params));
    bench(&mut group, "RAM", &data, || RamChunker::new(sizes));
    group.finish();
}

criterion_group!(benches, compare);
criterion_main!(benches);
