//! Criterion benchmarks for [`MiiChunker`] and baseline CDC algorithms.
//!
//! - **Dataset:** Deterministic `2 MiB` SplitMix64 pseudo-random payload generated in memory.
//! - **Cold setup:** Both `chunk_data` and `fs_write` use `BatchSize::PerIteration` with a fresh
//!   chunker instance per iteration so stateful chunkers (`QuickCDC`) do not gain artificial
//!   cross-iteration duplicate-jump cache hits on the same buffer.
//! - **Empirical chunk sizes under shared `2/8/32 KiB` `ChunkerConfig`:** Actual mean chunk sizes
//!   differ across implementations on uniform random bytes: `MiiDefault` ~8 KiB (`h = 7`),
//!   `Fast`/`Quick` ~9–10 KiB, `Rabin` ~15 KiB (`cdc-chunkers::rabin` uses a fixed internal mask),
//!   and `Seq` ~4.9 KiB (driven by `min = 2 KiB` + default `seq_length`).

use std::collections::HashMap;

use criterion::measurement::WallTime;
use criterion::{BatchSize, BenchmarkGroup, BenchmarkId, Criterion, Throughput};

use chunkfs::chunkers::{
    ChunkerConfig, FastChunker, MiiChunker, QuickCdcConfig, QuickChunker, RabinChunker, SeqChunker,
    SizeParams,
};
use chunkfs::hashers::Sha256Hasher;
use chunkfs::{create_cdc_filesystem, Chunker, ChunkerRef, KB, MB};

const SAMPLE_SIZE: usize = 30;
const BENCH_SIZE: usize = 2 * MB;

#[derive(Copy, Clone, Debug)]
enum Algorithm {
    MiiH6,
    MiiH7,
    MiiDefault,
    Rabin,
    Fast,
    Quick,
    Seq,
}

fn algorithms() -> Vec<Algorithm> {
    vec![
        Algorithm::MiiH6,
        Algorithm::MiiH7,
        Algorithm::MiiDefault,
        Algorithm::Rabin,
        Algorithm::Fast,
        Algorithm::Quick,
        Algorithm::Seq,
    ]
}

fn make_chunker(algorithm: Algorithm) -> ChunkerRef {
    let matched = ChunkerConfig::new(2 * KB, 8 * KB, 32 * KB).expect("valid matched config");
    let matched_sizes = SizeParams::from(matched);
    match algorithm {
        Algorithm::MiiH6 => MiiChunker::with_interval_len(
            ChunkerConfig::new(1, 770, 16 * KB).expect("valid MII h=6 config"),
            6,
        )
        .expect("valid MII h=6 threshold")
        .into(),
        Algorithm::MiiH7 => MiiChunker::with_interval_len(
            ChunkerConfig::new(1, 5482, 32 * KB).expect("valid MII h=7 config"),
            7,
        )
        .expect("valid MII h=7 threshold")
        .into(),
        Algorithm::MiiDefault => MiiChunker::new(matched).into(),
        Algorithm::Rabin => RabinChunker::new(matched_sizes).into(),
        Algorithm::Fast => FastChunker::new(matched_sizes).into(),
        Algorithm::Quick => QuickChunker::new(QuickCdcConfig::new(matched))
            .expect("valid QuickCDC config")
            .into(),
        Algorithm::Seq => SeqChunker::new(
            chunkfs::chunkers::seq::OperationMode::Increasing,
            matched_sizes,
            chunkfs::chunkers::seq::Config::default(),
        )
        .into(),
    }
}

fn generate_payload(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    let mut state = 0x517c_c1b7_2722_0a95_u64;
    for _ in 0..size {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        out.push(((z ^ (z >> 31)) >> 56) as u8);
    }
    out
}

fn bench_chunk_only(payload: &[u8], group: &mut BenchmarkGroup<WallTime>, algorithm: Algorithm) {
    group.bench_function(
        BenchmarkId::new("chunk_data", format!("{algorithm:?}")),
        |b| {
            b.iter_batched(
                || {
                    let chunker = make_chunker(algorithm);
                    let cap = chunker.lock().unwrap().estimate_chunk_count(payload);
                    (chunker, Vec::with_capacity(cap))
                },
                |(chunker, empty)| {
                    let mut guard = chunker.lock().unwrap();
                    let chunks = guard.chunk_data(std::hint::black_box(payload), empty);
                    std::hint::black_box(chunks);
                },
                BatchSize::PerIteration,
            )
        },
    );
}

fn bench_fs_write(payload: &[u8], group: &mut BenchmarkGroup<WallTime>, algorithm: Algorithm) {
    group.bench_function(
        BenchmarkId::new("fs_write", format!("{algorithm:?}")),
        |b| {
            b.iter_batched(
                || {
                    let mut fs = create_cdc_filesystem(HashMap::default(), Sha256Hasher::default());
                    let chunker = make_chunker(algorithm);
                    let handle = fs.create_file("bench", chunker).unwrap();
                    (fs, handle)
                },
                |(mut fs, mut handle)| {
                    fs.write_to_file(&mut handle, std::hint::black_box(payload))
                        .unwrap();
                    fs.close_file(handle).unwrap();
                },
                BatchSize::PerIteration,
            )
        },
    );
}

pub fn bench(c: &mut Criterion) {
    let payload = generate_payload(BENCH_SIZE);

    let mut group = c.benchmark_group("MiiChunker");
    group.sample_size(SAMPLE_SIZE);
    group.throughput(Throughput::Bytes(payload.len() as u64));

    for alg in algorithms() {
        bench_chunk_only(&payload, &mut group, alg);
        bench_fs_write(&payload, &mut group, alg);
    }

    group.finish();

    // Standalone direct MiiChunker::chunk_data microbenchmark without Mutex overhead.
    let mut direct_group = c.benchmark_group("MiiDirect");
    direct_group.sample_size(SAMPLE_SIZE);
    direct_group.throughput(Throughput::Bytes(payload.len() as u64));
    direct_group.bench_function("MiiChunker_default_direct", |b| {
        let mut chunker = MiiChunker::default();
        b.iter(|| {
            let data = std::hint::black_box(payload.as_slice());
            let cap = chunker.estimate_chunk_count(data);
            let chunks = chunker.chunk_data(data, Vec::with_capacity(cap));
            std::hint::black_box(chunks);
        })
    });
    direct_group.finish();
}

pub fn benches() {
    let mut criterion: Criterion<_> = Criterion::default().configure_from_args();
    bench(&mut criterion);
}

fn main() {
    benches();
    Criterion::default().configure_from_args().final_summary();
}
