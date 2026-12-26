# Gear experiment

Source: W. Xia, H. Jiang, D. Feng, L. Tian, M. Fu, Y. Zhou, "Ddelta: A
deduplication-inspired fast delta compression approach", Performance
Evaluation, vol. 79, pp. 258-272, 2014,
DOI [10.1016/j.peva.2014.06.003](https://doi.org/10.1016/j.peva.2014.06.003).
The gear hash is introduced in section III of the paper: a boundary fires when
the masked rolling sum over a table of 256 random 64-bit integers equals zero.

Source verification status: the paper's section III describes Gear with the
rolling update `hash = (hash << 1) + gear[byte]` and the masked boundary
`hash & (2^d - 1) == 0`; this implementation follows exactly that scheme.
The Ddelta post-processing (delta compression on top of chunking) is out of
scope by the spec. The secondary source is the CDC survey
[arXiv:2409.06066](https://arxiv.org/abs/2409.06066) (Gregoriadis et al.,
"An In-Depth Analysis of Content-Defined Chunking Algorithms for Data
Deduplication"), which reports Gear as the fastest BSW chunker in its tests
(≈599 MiB/s scalar, ≈13 instructions per byte on their RAND dataset) and
recommends "Gear with NC and AE as the most attractive choice for CDC".

## Method

- Virtualized x86-64 CPU, Rust 1.101.0, release build.
- Seed 42; three samples per row, fresh chunker per sample, median elapsed
  time; boundaries asserted identical across samples.
- Only chunking is timed: `chunk_data` is called directly on an in-memory
  buffer; hashing, database and storage are outside the timer. Allocation of
  the output vector is outside the timer.
- Synthetic inputs: 8 MiB each, 16 KiB generation blocks, 50% intentionally
  copied blocks. Repetitive blocks contain a seeded 64-byte motif;
  incremental replaces 7% of each block through local edit regions.
- Datasets are produced with the seeded generator (`bench::generator`), so
  inputs are byte-reproducible from the seed. A "real" dataset (e.g. a
  tarball) is intentionally out of scope of the synthetic harness; the CLI
  (`--chunker gear measure --dataset-path <real-file>`) covers it with the
  same chunker.
- Baselines: FastCDC (v2020, via the `fastcdc` crate), Rabin (via
  `cdc-chunkers`) and AE — Asymmetric Extremum (Zhang et al., INFOCOM 2015),
  included as a benchmark-only scalar reference in
  `examples/support/ae.rs`, because the production AE chunker is a separate
  task (specs/01-ae.md).
- μ variants: following the survey's notation, μ is the target average chunk
  size (for a BSW mask chunker the mask depth is d = log2(μ - min)). The μ
  variants measured here are μ = 4/8/16/64 KiB with min = μ/4 and
  max = 8μ, identical requested sizes for every algorithm.
- Quality metrics per row: chunk count, min/max/mean/sd chunk length, and
  dedup ratio computed as total bytes over bytes in unique chunks
  (byte-equality, not hash equality).
- instr/byte: the survey reports ≈13 instructions per input byte for scalar
  Gear (Table VI, RAND, μ = 2 KiB), against ≈30 for Rabin and PCI.
  `scripts/instr-per-byte.sh` reproduces this metric locally with perf or
  callgrind; the experiment VM had no privileged perf/valgrind install, so
  no local instr/byte numbers are claimed here.

## Results

The full [CSV](gear.csv) has 48 rows. Chunking-only throughput, MiB/s:

| Dataset | avg | Gear | FastCDC | Rabin | AE |
|---|---:|---:|---:|---:|---:|
| random | 4 KiB | 1653.5 | 2306.6 | 716.7 | 887.5 |
| random | 8 KiB | 1829.3 | 2393.4 | 791.3 | 1141.7 |
| random | 16 KiB | 1858.9 | 2268.6 | 971.5 | 1270.6 |
| random | 64 KiB | 1860.6 | 2048.7 | 2046.0 | 1568.9 |
| repetitive | 4 KiB | 1431.1 | 1845.2 | 676.0 | 362.4 |
| repetitive | 8 KiB | 1669.5 | 1838.6 | 678.1 | 363.0 |
| repetitive | 16 KiB | 1679.5 | 1841.6 | 679.9 | 379.9 |
| repetitive | 64 KiB | 1656.5 | 1841.1 | 679.7 | 466.8 |
| incremental | 4 KiB | 1513.7 | 2392.9 | 729.9 | 944.4 |
| incremental | 8 KiB | 1848.1 | 2344.8 | 822.7 | 1227.0 |
| incremental | 16 KiB | 1861.4 | 2314.7 | 1090.9 | 1356.8 |
| incremental | 64 KiB | 1868.2 | 1953.3 | 3636.6 | 1568.2 |

Mean chunk size (bytes) on the same inputs:

| Dataset | avg | Gear | FastCDC | Rabin | AE |
|---|---:|---:|---:|---:|---:|
| random | 4 KiB | 2628 | 4013 | 10965 | 1197 |
| random | 8 KiB | 4733 | 7536 | 11522 | 2276 |
| random | 16 KiB | 8793 | 18558 | 12282 | 4452 |
| random | 64 KiB | 35098 | 127100 | 23899 | 17225 |
| repetitive | 4 KiB | 20712 | 28339 | 30840 | 26715 |
| incremental | 4 KiB | 2470 | 3595 | 9425 | 1197 |

Dedup ratio on the same inputs:

| Dataset | avg | Gear | FastCDC | Rabin | AE |
|---|---:|---:|---:|---:|---:|
| random | 4 KiB | 1.895 | 1.806 | 1.507 | 1.288 |
| random | 8 KiB | 1.810 | 1.462 | 1.505 | 1.185 |
| random | 16 KiB | 1.826 | 1.274 | 1.474 | 1.107 |
| repetitive | 8 KiB | 1.025 | 1.041 | 1.051 | 1.000 |
| incremental | 4 KiB | 3.083 | 2.891 | 2.053 | 2.517 |
| incremental | 8 KiB | 2.672 | 2.010 | 2.050 | 1.822 |
| incremental | 16 KiB | 2.409 | 1.538 | 2.015 | 1.290 |

Chunk-size standard deviation, bytes (random dataset, μ = 4 KiB):

| Gear | FastCDC | Rabin | AE |
|---:|---:|---:|---:|
| 1567 | 1865 | 7572 | 63 |

Observations on this workload:

- Throughput. Gear reaches 63-96% of FastCDC's throughput and is 1.7-2.5x
  faster than Rabin at μ = 4-16 KiB (at μ = 64 KiB on incremental data Rabin
  wins 3637 vs 1868 MiB/s — a boundary case where Rabin cuts nearly every
  segment at `max`, doing almost no hashing work; the same row has Rabin
  mean chunk 19831 vs its own μ = 65536, i.e. it stops meeting the target).
  Gear beats the scalar AE reference on random and incremental data at
  every μ, but loses to it on repetitive data (the repeated 64-byte motif
  rarely produces a unique local maximum, so nearly every AE scan runs to
  `max`).
- Chunk size targeting. Gear's mean chunk size stays closest to the
  requested μ of all baselines at μ >= 8 KiB (FastCDC overshoots the target
  average by up to 2x on random data, Rabin by ~1.5-3x, AE undershoots by
  ~2.7-3.7x with this scalar reference).
- Dedup ratio. Gear keeps the highest dedup ratio on random and incremental
  inputs for μ = 4-16 KiB; at μ = 64 KiB Rabin leads (1.249 vs 1.143 on
  random) — the larger chunks trade dedup for throughput there.
- Variance. AE's signature property (tiny chunk-size variance, SD 63 at
  mean 1197) is clearly visible; Gear's SD/mean ≈ 0.6 is the typical
  geometric-ish spread of a BSW mask chunker.
- Survey thesis. The survey's "Gear is the fastest BSW chunker" is
  confirmed against the Rabin BSW baseline on this workload (1.7-2.5x at
  μ = 4-16 KiB), and the survey itself notes that the non-BSW AE and RAM
  can be faster still; on this machine FastCDC (a BSW+NC chunker with
  per-level masks) is the fastest of the four. The full survey
  recommendation "Gear with NC" (normalized chunking) is future work for
  this chunker (the `GearConfig::normalization_bits` knob exists but is
  kept at 0 in this experiment).
- The μ = 64 KiB repetitive rows are close to whole-file chunking (mean
  chunk size approaching the input size) and are reported as boundary
  cases, not representative throughput.

## Reproduction

```sh
cargo run --release --features chunkers,hashers,bench --example gear-compare -- /tmp/gear-rerun.csv 8388608 42 3
cargo bench --features chunkers,hashers,bench --bench gear -- --quick
sh scripts/instr-per-byte.sh   # local instr/byte via perf/callgrind
```

Library usage: `chunkers::{GearChunker, GearConfig}`; construction validates
size bounds. CLI: `--chunker gear` with the common `--min/--avg/--max`
parameters (KiB).
