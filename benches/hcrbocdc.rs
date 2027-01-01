use chunkfs::bench::generator::{DatasetGenerator, DatasetKind, SeededGenerator, SeededParameters};
use chunkfs::bench::incremental::{chunk_version, IncrementalScenario};
use chunkfs::chunkers::{ChunkerConfig, FastChunker, GearChunker, HcrboChunker};
use chunkfs::{Chunker, MB};
use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use std::hint::black_box;

fn compare(c: &mut Criterion) {
    let sizes = ChunkerConfig::new(2048, 8192, 65536).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let base = SeededGenerator::new(42)
        .generate(SeededParameters::new(
            dir.path().join("v0"),
            4 * MB,
            DatasetKind::Random,
        ))
        .unwrap();
    let versions = IncrementalScenario {
        steps: 1,
        seed: 42,
        edit_count: 4,
        edit_percentage: 1,
    }
    .generate(base, dir.path())
    .unwrap();
    let old = std::fs::read(&versions[0].dataset.path).unwrap();
    let new = std::fs::read(&versions[1].dataset.path).unwrap();
    let mut group = c.benchmark_group("incremental-v1");
    group.throughput(Throughput::Bytes(new.len() as u64));
    for (name, history) in [("HcrboCDC-cold", false), ("HcrboCDC", true)] {
        group.bench_function(name, |b| {
            b.iter_batched_ref(
                || {
                    let mut cdc = HcrboChunker::new(sizes);
                    if history {
                        chunk_version(&mut cdc, &old);
                    }
                    cdc
                },
                |cdc| chunk_version(cdc, black_box(&new)),
                BatchSize::PerIteration,
            )
        });
    }
    let mut gear = GearChunker::new(sizes.into()).unwrap();
    let mut fast = FastChunker::new(sizes.into());
    for (name, cdc) in [
        ("Gear", &mut gear as &mut dyn Chunker),
        ("FastCDC", &mut fast),
    ] {
        group.bench_function(name, |b| {
            b.iter_with_large_drop(|| chunk_version(cdc, black_box(&new)))
        });
    }
    group.finish();
}

criterion_group!(benches, compare);
criterion_main!(benches);
