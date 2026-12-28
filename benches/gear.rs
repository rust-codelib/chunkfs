//! Criterion benchmark of the Gear chunker against FastCDC and Rabin.
//!
//! Only chunking is timed: `chunk_data` is called directly on an in-memory
//! buffer, without hashing, database or storage, isolating the algorithm
//! itself. Run with
//! `cargo bench --features chunkers,hashers,bench --bench gear`.

use chunkfs::bench::generator::{DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters};
use chunkfs::chunkers::{ChunkerConfig, FastChunker, GearChunker, RabinChunker, SizeParams};
use chunkfs::{Chunker, MB};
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

fn compare(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let mut params = SeededParameters::new(dir.path().join("random"), 4 * MB, DatasetKind::Random);
    params.dedup_percentage = 50;
    params.block_size = 16 * 1024;
    let dataset = SeededGenerator::new(42).generate(params).unwrap();
    let data = std::fs::read(dataset.path).unwrap();
    let gear_sizes = ChunkerConfig::new(2048, 8192, 65536).unwrap();
    let sizes = SizeParams::from(gear_sizes);
    let mut group = c.benchmark_group("chunking-only");
    group.throughput(Throughput::Bytes(data.len() as u64));
    bench(&mut group, "FastCDC", &data, || FastChunker::new(sizes));
    bench(&mut group, "Rabin", &data, || RabinChunker::new(sizes));
    bench(&mut group, "Gear", &data, || GearChunker::new(gear_sizes));
    group.finish();
}

criterion_group!(benches, compare);
criterion_main!(benches);
