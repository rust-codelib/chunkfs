# HcrboCDC incremental backups

Source: Meng et al., *Efficient Incremental Backup Chunking Algorithm Based on
Historical Chunk Reuse and Boundary Stability Optimization*, ICPADS 2025,
[DOI 10.1109/ICPADS67057.2025.11323127](https://doi.org/10.1109/ICPADS67057.2025.11323127),
sections III and IV. The paper describes a fingerprint index, strong and weak
anchoring, four masks and SHA-256 verification. The following implementation
choices fill in details left open in the paper:

- Keep the immediately preceding version in memory. Predict the first chunk,
  then the successor of the last match. When scanning finds several identical
  entries, use the first in file order. Verify a predicted successor directly.
- A 64-bit Gear fingerprint with a one-bit left shift per byte depends only
  on the last 64 bytes. Check that suffix first, then verify the entire
  candidate with SHA-256. A miss restarts scanning at the last confirmed cut.
- Use minimum/target/maximum sizes 2/8/64 KiB for all algorithms. HcrboCDC
  switches masks at 4/8/16 KiB, testing 15/14/12/11 low bits respectively
  across the four stages. These are experimental settings. The actual mean
  chunk sizes vary by algorithm.

## Reproduce

From the repository root, using the locked dependencies:

```sh
cargo run --release --locked --features chunkers,bench --example hcrbocdc-incremental > benchmarks/hcrbocdc-incremental.csv
cargo run --release --locked --features chunkers --example hcrbocdc-compare > benchmarks/hcrbocdc.csv
cargo bench --locked --all-features --bench hcrbocdc -- --sample-size 20 --measurement-time 3 --warm-up-time 1
```

Recorded on an Intel Core i5-14450HX with Rust 1.100.1. Timing depends on the host.

## Ten successive backups

The [CSV](hcrbocdc-incremental.csv) contains ten transitions per algorithm.
The seeded random v0 is 16 MiB (seed 42, no block duplication). Each step of
IncrementalScenario applies four local edits totaling 1% of the preceding
version, rounded down, using seeds 42 through 51. Every algorithm sees the
same files. Each replay starts fresh at v0. Only v1 through v10 are reported.

One buffer per version, seven complete replays. The timer includes chunking
and HcrboCDC's finish_version() once per file, including index promotion.
It excludes file I/O, generation, stability analysis and dedup accounting.
Each row reports median time and throughput derived from that median.

| Algorithm | Mean MiB/s | Absolute | Absolute outside edits | Adjusted | Mean change amplification | Final dedup ratio |
|---|---:|---:|---:|---:|---:|---:|
| HcrboCDC | 2042 | 30.04% | 30.23% | 99.93% | 1.042 | 9.883 |
| Gear | 2437 | 30.61% | 30.81% | 99.99% | 0.866 | 10.042 |
| FastCDC | 3010 | 29.82% | 30.03% | 99.87% | 1.091 | 9.840 |

Means weight each transition equally. The boundary and amplification columns
use the [incremental scenario](../src/bench/incremental.rs) definitions.
Absolute considers all old internal boundaries. The other two fractions exclude
boundaries inside removed/replaced regions, with adjusted offsets accounting
for shifts. Amplification divides bytes in chunks absent from the previous
version by edited bytes. The cumulative dedup ratio divides logical bytes from
v0 through the current version by bytes in distinct chunks across those versions
(SHA-256 identity, excluding metadata). This models storage without writing it.

HcrboCDC verified 16,312 jumps out of 16,511 chunks (98.79%, including EOF).
Fallback boundary search processed 2,167,256 of 166,128,985 bytes. This skipped
163,961,729 bytes (98.70%) of boundary search, while SHA-256 still processed
166,128,985 bytes. The scan counter excludes Gear suffix checks. Gear and
FastCDC perform full-file chunking without a history index. Blank work counters
mean that the algorithm does not provide those counters.

## Cost of history

Criterion measures v1 of a separate 4 MiB seeded random v0 with the same edit
parameters. History construction for v0 is outside the timer. The cold control
runs on the same v1 with an empty index. Both HcrboCDC paths include hashing
and history promotion. Times are Criterion point estimates for 20 samples.

| Algorithm | Time per v1 |
|---|---:|
| HcrboCDC, empty history | 5.121 ms |
| HcrboCDC, with v0 history | 1.941 ms |
| Gear | 1.612 ms |
| FastCDC | 1.308 ms |

History reduced HcrboCDC chunking time by 62% (2.64× speedup) on this pair.
Gear and FastCDC remained faster on both workloads. They only find boundaries,
whereas HcrboCDC also verifies content and builds the next index. All three
preserved over 99.8% of adjusted boundaries on average in the chain. These
measurements cover in-memory chunking on synthetic input, with no end-to-end
backup or storage timing.

## Independent edits

[Separate CSV](hcrbocdc.csv). Each sample starts from a fresh instance and
the same random 16 MiB v0 (StdRng seed 42). The second version is an exact
copy, a one-byte insertion at zero, a 4096-byte deletion at the midpoint,
or a bitwise inversion of the same region. The timer covers the second
version only, with seven samples. Reused byte fraction counts bytes in chunks
present anywhere in v0, including matches found by scanning.

All 1,673 unchanged boundaries were confirmed. The insertion, deletion and
replacement required 22,886, 28,339 and 19,535 bytes of fallback search,
respectively. SHA-256 still processed the entire new version in each case.
