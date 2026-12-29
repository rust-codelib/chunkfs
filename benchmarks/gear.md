# Gear experiment

Source: W. Xia, H. Jiang, D. Feng, L. Tian, M. Fu, Y. Zhou, "Ddelta: A
deduplication-inspired fast delta compression approach", Performance
Evaluation, vol. 79, pp. 258-272, 2014,
DOI [10.1016/j.peva.2014.06.003](https://doi.org/10.1016/j.peva.2014.06.003).
Section III of the paper defines the gear hash over a table of 256 random
**32-bit** integers with the update `hash = (hash << 1) + gear[byte]`; a
boundary fires when the **`d` most significant bits** of the 32-bit hash are
all zero, with the paper's `d = log2(M)` for a target mean `M`. This
implementation (`src/chunkers/gear.rs`) uses `d = floor(log2(avg))` (rounded
down explicitly, clamped to `1..=31`): every scanned byte triggers the
boundary with probability `2^-d`, and the first candidate cut is at exactly
`min` bytes after the previous cut, so the expected chunk length is about
`min + 2^d` — larger than
`avg`, because the mask targets `avg` itself. The table is a deterministic
splitmix64-derived 32-bit table; `Default` takes the sizes of the paper's
deduplication evaluation, 2/8/64 KiB. The Ddelta post-processing (delta
compression on top of chunking) is out of scope by the spec; SIMD is not
required by the spec. The secondary source is the CDC survey
[arXiv:2409.06066](https://arxiv.org/abs/2409.06066) (Gregoriadis et al.),
which reports Gear as the fastest BSW chunker in its tests (≈599 MiB/s
scalar, ≈13 instructions per byte on their RAND dataset) and recommends
"Gear with NC and AE as the most attractive choice for CDC".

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
  The duplicates are concentrated: they are all copies of the first 16 KiB
  block (`src/bench/generator/seeded.rs`, issue #34) — this visibly distorts
  the rows with large targets (see below).
- Datasets are produced with the seeded generator (`bench::generator`), so
  inputs are byte-reproducible from the seed. A "real" dataset (e.g. a
  tarball) is intentionally out of scope of the synthetic harness; the CLI
  (`--chunker gear measure --dataset-path <real-file>`) covers it with the
  same chunker.
- Baselines: FastCDC (v2020, via the `fastcdc` crate), Rabin (via
  `cdc-chunkers`) and AE — Asymmetric Extremum (Zhang et al., INFOCOM 2015),
  included as a benchmark-only scalar reference in
  `examples/support/ae.rs`, because the production AE chunker is a separate
  task (specs/01-ae.md). The AE reference follows the paper's mechanism: a
  byte is a candidate when it strictly exceeds every byte since the previous
  cut (the running maximum is tracked from the cut) and is >= every byte of
  the fixed forward horizon `h`; the cut is placed `h` bytes after the
  candidate. For iid bytes the maximum saturates a few hundred bytes after
  the cut, so the measured mean is about `h` plus that distance, and the
  horizon is calibrated to the target (below).
- **Equal actual mean.** Every algorithm is calibrated per (dataset, target
  mean μ) so that the *measured* mean chunk size is the same across the
  algorithms of a row: dedup and throughput are compared at an equal actual
  chunk size, not at equal requested parameters. The harness
  (`examples/gear-compare.rs`) measures a grid of candidate parameters per
  algorithm and picks the configuration whose measured mean is closest to μ
  (preferring, among candidates already within 3%, the one with the largest
  `max`, so the content-defined configuration wins over cap-dominated ones);
  up to four corrective rounds then nudge the algorithm's main knob (min for
  Gear and Rabin, avg for FastCDC, the horizon for AE). For Gear and Rabin a
  corrective `min` past the starting candidate's `avg` raises `avg` together
  with `min`, keeping `min <= avg <= max` — without this a best grid
  candidate with `min == avg` could not move its `min` at all (the rerun
  below hit exactly that on the incremental 64 KiB row). The calibrated
  parameters are recorded in the CSV and listed below.
- μ variants: μ = 4/8/16/64 KiB, the target *mean* chunk size.
- Quality metrics per row: chunk count, min/max/mean/sd chunk length, and
  dedup ratio computed as total bytes over bytes in unique chunks
  (byte-equality, not hash equality).
- instr/byte: the survey reports ≈13 instructions per input byte for scalar
  Gear (Table VI, RAND, μ = 2 KiB), against ≈30 for Rabin and PCI.
  `scripts/instr-per-byte.sh` measures the metric locally: `gear-compare
  --gear-only <passes>` chunks one fixed 8 MiB buffer with Gear and nothing
  else, the script counts the retired instructions of that process with perf
  (or callgrind) for `passes` and for 0 passes, subtracts the setup baseline
  and divides by bytes × passes. The experiment VM had neither perf nor
  valgrind; the number was measured locally with callgrind (valgrind 3.24,
  Rust 1.101.0, release build) after the script's parser fix: **6.21
  instructions per byte**, the same value at 5 and at 20 passes.
- All tables below are generated from [gear.csv](gear.csv) by
  `python3 scripts/gen-gear-tables.py` (the review of #36 caught the tables
  diverging from the CSV; they are now derived from it mechanically).

## Results

The [CSV](gear.csv) has 48 rows. 43 of 48 land within ±3% of the target
mean; the exceptions are flagged below.

Rerun note (second review round of #36): the chunker now checks the boundary
at exactly `min` bytes after the previous cut (previously the first check was
at `min + 1`), so the boundaries shifted slightly and the experiment was
rerun end to end with the fixed chunker — all numbers in this report come
from that rerun. Three Gear rows re-calibrated marginally (the calibrated
`min` moved by a few bytes; the incremental 64 KiB row now calibrates to
+2.4% instead of the previous +5.8% — its corrective proposals can now raise
`avg` past the starting candidate, see Method). No other algorithm's
calibration changed.

### Throughput (MiB/s)
| Dataset | target mean | Gear | FastCDC | Rabin | AE |
|---|---|---:|---:|---:|---:|
| random | 4 KiB | 1766 | 2308 | 4234 | 708 |
| random | 8 KiB | 3225 | 2000 | 4802 | 710 |
| random | 16 KiB | 1843 | 2379 | 5253 | 710 |
| random | 64 KiB | 8419 | 2415 | 4330 | 701 |
| repetitive | 4 KiB | 3038 | 2270 | 4186 | 706 |
| repetitive | 8 KiB | 3187 | 2350 | 2491 | 698 |
| repetitive | 16 KiB | 3227 | 2353 | 1301 | 711 |
| repetitive | 64 KiB | 3283 | 2347 | 879 | 704 |
| incremental | 4 KiB | 1823 | 1998 | 4332 | 712 |
| incremental | 8 KiB | 3216 | 2355 | 4870 | 711 |
| incremental | 16 KiB | 1864 | 2031 | 5128 | 707 |
| incremental | 64 KiB | 6339 | 2398 | 5015 | 708 |

### Actual mean chunk size (bytes)
| Dataset | target mean | Gear | FastCDC | Rabin | AE |
|---|---|---:|---:|---:|---:|
| random | 4 KiB | 4159 | 4096 | 4090 | 4120 |
| random | 8 KiB | 8027 | 8473 | 8160 | 7974 |
| random | 16 KiB | 16644 | 16226 | 16289 | 16644 |
| random | 64 KiB | 60787 | 61231 | 67109 | 65536 |
| repetitive | 4 KiB | 4025 | 4049 | 4094 | 4047 |
| repetitive | 8 KiB | 8128 | 8176 | 8184 | 8168 |
| repetitive | 16 KiB | 16289 | 16352 | 16352 | 16352 |
| repetitive | 64 KiB | 65028 | 65536 | 65028 | 68200 |
| incremental | 4 KiB | 4163 | 4344 | 4092 | 4102 |
| incremental | 8 KiB | 8089 | 8035 | 8176 | 8082 |
| incremental | 16 KiB | 16513 | 16677 | 16320 | 16644 |
| incremental | 64 KiB | 67109 | 64035 | 65536 | 65536 |

### Dedup ratio (total bytes / bytes in unique chunks)
| Dataset | target mean | Gear | FastCDC | Rabin | AE |
|---|---|---:|---:|---:|---:|
| random | 4 KiB | 1.662 | 1.808 | 1.625 | 1.562 |
| random | 8 KiB | 1.436 | 1.460 | 1.480 | 1.264 |
| random | 16 KiB | 1.303 | 1.468 | 1.252 | 1.039 |
| random | 64 KiB | 1.062 | 1.000 | 1.000 | 1.000 |
| repetitive | 4 KiB | 3.285 | 3.234 | 3.270 | 2.293 |
| repetitive | 8 KiB | 1.728 | 1.622 | 1.636 | 1.469 |
| repetitive | 16 KiB | 1.373 | 1.524 | 1.344 | 1.223 |
| repetitive | 64 KiB | 1.067 | 1.076 | 1.049 | 1.018 |
| incremental | 4 KiB | 2.547 | 2.729 | 2.438 | 2.217 |
| incremental | 8 KiB | 2.006 | 2.000 | 2.004 | 1.687 |
| incremental | 16 KiB | 1.585 | 1.547 | 1.519 | 1.154 |
| incremental | 64 KiB | 1.041 | 1.000 | 1.023 | 1.008 |

### Chunk-size SD (bytes), random dataset
| target mean | Gear | FastCDC | Rabin | AE |
|---|---:|---:|---:|---:|
| 4 KiB | 1918 | 2044 | 80 | 283 |
| 8 KiB | 3876 | 4653 | 273 | 356 |
| 16 KiB | 10123 | 5621 | 348 | 685 |
| 64 KiB | 14194 | 10560 | 10531 | 3607 |

### Calibrated parameters (min/avg/max bytes; h = AE horizon)
| Dataset | target mean | Gear | FastCDC | Rabin | AE |
|---|---|---|---|---|
| random | 4 KiB | 386/4096/6144 | 1024/4608/32768 | 3584/4096/4096 | 1024/4096/32768 (h=3840) |
| random | 8 KiB | 4096/4096/65536 | 1024/9414/65536 | 7168/8192/8192 | 2048/8192/65536 (h=7680) |
| random | 16 KiB | 2048/16384/131072 | 4096/13304/131072 | 14336/16384/16384 | 4096/16384/131072 (h=16384) |
| random | 64 KiB | 49108/65536/98304 | 16384/57546/65536 | 57344/65536/524288 | 16384/65536/524288 (h=65536) |
| repetitive | 4 KiB | 2048/2048/4096 | 1024/3072/4096 | 3584/4096/4096 | 1024/4096/32768 (h=3840) |
| repetitive | 8 KiB | 4096/4096/8192 | 2048/6144/8192 | 6144/8192/8192 | 2048/8192/65536 (h=7680) |
| repetitive | 16 KiB | 8192/8192/16384 | 4096/12288/16384 | 8192/16384/16384 | 4096/16384/131072 (h=15360) |
| repetitive | 64 KiB | 32768/32768/65536 | 16384/32768/65536 | 16384/65536/65536 | 16384/65536/524288 (h=49152) |
| incremental | 4 KiB | 512/4096/6144 | 512/5120/32768 | 3584/4096/4096 | 1024/4096/32768 (h=3840) |
| incremental | 8 KiB | 4096/4096/65536 | 2048/9216/65536 | 7168/8192/8192 | 2048/8192/65536 (h=7680) |
| incremental | 16 KiB | 2048/16384/131072 | 2048/14336/131072 | 14336/16384/16384 | 4096/16384/131072 (h=16384) |
| incremental | 64 KiB | 49831/52495/524288 | 16384/49152/65536 | 57344/65536/524288 | 16384/65536/524288 (h=65536) |

## Observations

Read the tables together with the calibrated parameters: the equal-mean
requirement pushes the baselines into configurations that partially undo
what makes them content-defined.

- **Baselines degenerate at small targets.** The cut target of the
  `cdc-chunkers` Rabin is fixed inside the crate (its natural scan after
  `min` is far longer than 4-16 KiB), so at μ = 4-16 KiB the calibration can
  only reach the target by narrowing (min, max) to a ~μ/8-wide window —
  Rabin turns into near-fixed-size cutting (SD/mean 0.01-0.03), which
  inflates its throughput (4.2-5.3 GiB/s on random and incremental input)
  and aligns its cuts with the 16 KiB block structure of the synthetic data. At μ = 64 KiB its
  configuration skips 56 of every 64 KiB (`min` = 57344) and the crate
  hashes only after `min - 64` bytes, so its 4.3-5.0 GiB/s on random and
  incremental input measure skipped bytes, not fingerprinting. Gear,
  FastCDC and AE stay content-defined at every target.
- **Deduplication at equal mean.** Gear and FastCDC trade places without a
  consistent winner: FastCDC leads on random input (1.808 vs 1.662 at 4 KiB,
  1.468 vs 1.303 at 16 KiB) and on incremental input at 4 KiB (2.729 vs
  2.547), Gear leads on repetitive input at 4-8 KiB (3.285 vs 3.234; 1.728
  vs 1.622) and on incremental input at 8-16 KiB (2.006 vs 2.000; 1.585 vs
  1.547); the gaps are at most 13 % in either direction. AE has the lowest
  dedup of the four in every row (its chunks are nearly deterministic around
  the target, SD/mean 0.04-0.07, so it finds fewer duplicate prefixes than
  the mask chunkers on these inputs). The earlier claim that Gear keeps the
  best dedup of the four was an artifact of comparing at unequal actual
  chunk sizes and does not hold at equal means.
- **Throughput at equal mean.** On the content-defined rows Gear runs at
  0.77-1.6x of FastCDC's throughput, in both directions (1766-3227 vs
  1998-2379 MiB/s): the share of prefix bytes skipped by the calibrated
  `min` (a quarter to a half of the target) drives the difference more than
  the per-byte hash cost does. AE stays at ≈0.70 GiB/s for every target —
  its per-byte cost is the running-maximum update, independent of `h` — and
  is the slowest content-defined configuration here. Rabin's 4.2-5.3 GiB/s at
  4-16 KiB is the near-fixed-size degeneration described above.
- **μ = 64 KiB rows are confounded by the dataset (issue #34).** With all
  duplicates being copies of one 16 KiB block, the boundary statistics at
  mask depth d = 16 stop following 2^-d (measured ≈ 2^-14.6 on the seeded
  random set, ≈ 2^-16 on pure random bytes); the calibration compensates
  with a larger min (Gear: min ≈ 49 KiB, means land at 60.8-67.1 KiB instead
  of 65.5 KiB; FastCDC: -6.6% at 64 KiB random). The remaining exceptions
  are FastCDC +3.4% (random 8 KiB) and +6.1% (incremental 4 KiB), Gear -7.2%
  and AE +4.1% (64 KiB rows). The throughput of those rows reflects the
  large skipped prefixes
  (Gear 6.3-8.4 GiB/s, Rabin 4.3-5.0 GiB/s on random and incremental input)
  more than the algorithms; dedup collapses toward 1.0 for everyone because
  no duplicates exist at 64 KiB granularity in these datasets. Treat the
  64 KiB rows as boundary cases.
- **Variance.** Gear's SD/mean ≈ 0.46-0.61 at 4-16 KiB on random input is
  the geometric spread of a BSW mask chunker; FastCDC's is 0.35-0.55 at the
  same targets, and its two-level normalization narrows the spread only at
  the largest target (0.17 at 64 KiB). AE's signature small variance (0.04-
  0.07) is visible at every target now that the reference follows the paper;
  Rabin's 0.01-0.03 at 4-16 KiB is the near-fixed-size configuration, not a
  CDC property.
- **Survey thesis.** The survey's "Gear is the fastest BSW chunker" cannot
  be cleanly re-tested on this harness at equal means: the Rabin BSW
  baseline only stays content-defined at μ = 64 KiB, where Gear leads
  1.3-1.9x on random and incremental input — but on rows that the dataset
  confound (see above). The
  survey's own instrumented numbers (≈599 MiB/s, ≈13 instr/byte for scalar
  Gear vs ≈30 for Rabin, Table VI) remain the primary evidence; the local
  callgrind run measures 6.21 instructions per byte for this
  implementation. The full survey
  recommendation "Gear with NC" (normalized chunking, two masks around the
  target as in FastCDC) is future work for this chunker; no normalization
  knob is provided until it is implemented.

## Reproduction

```sh
cargo run --release --features chunkers,hashers,bench --example gear-compare -- /tmp/gear-rerun.csv 8388608 42 3
python3 scripts/gen-gear-tables.py   # regenerates the tables above from a CSV
cargo bench --features chunkers,hashers,bench --bench gear -- --quick
sh scripts/instr-per-byte.sh         # local instr/byte via perf/callgrind
```

(The table generator reads `benchmarks/gear.csv`; point it at a rerun by
copying the CSV there first.) Library usage: `chunkers::GearChunker`, built
from a validated `ChunkerConfig` (`GearChunker::new(sizes)`, or
`with_gear_table(sizes, table)` for a reproducible table of one's own).
CLI: `--chunker gear` with the common `--min/--avg/--max` parameters (KiB).
