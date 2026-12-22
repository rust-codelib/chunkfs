# QuickCDC experiment

Source: Xu and Zhang, QuickCDC (2021), DOI [10.1109/ISPA-BDCloud-SocialCom-SustainCom52081.2021.00049](https://doi.org/10.1109/ISPA-BDCloud-SocialCom-SustainCom52081.2021.00049).
The full paper was checked: Algorithm 1, two front/end indexes, minimum skipping,
dynamic masks, and the 48-byte Rabin window. The fingerprint uses the standard
restic degree-53 polynomial. Sparse bounded indexes and deferred ChunkFS tails
are implementation adaptations; feature matches predict boundaries, not equal contents.

## Method

- Intel i5-1135G7, Rust 1.98.0, release build, affinity CPU 0,1 (2/8 logical CPUs).
- Seed 42; three samples per row, fresh chunker/history, median elapsed time.
- Only chunking is timed; setup, file I/O, allocation of the output vector,
  content-equality deduplication and statistics are outside the timer.
- Synthetic inputs: 4 MiB each; 16 KiB generation blocks, 50% intentional copies.
  Repetitive blocks contain a 64-byte motif.
- Real input: the [conference PDF](https://www.cloud-conf.net/ispa2021/proc/pdfs/ISPA-BDCloud-SocialCom-SustainCom2021-3mkuIWCJVSdKJpBYM7KEKW/264600a288/264600a288.pdf), 1,047,066 bytes;
  SHA-256 `0b82d16b7d13c6eb5c38364ae006b85bbb7fbb3630321a1cfe0b9fe2530887ee`.
- Incremental input concatenates that original and its seeded edited version:
  one local edit region (1%) per 16 KiB block, no injected duplicate blocks.
- Identical requested min/avg/max for every comparator: avg in 4/8/16/64 KiB,
  min=avg/4, max=avg*8. QuickCDC sweeps skip in {0, min/2, min} and mask adjustment in {0, 1, 2}.
- Gear is a benchmark-only scalar reference with a fixed table generated with seed 0;
  it does not replace the separate production Gear task. The supplied
  cdc-chunkers Rabin uses a fixed cut mask internally despite its avg parameter.

## Results

The full [CSV](quickcdc.csv) has 208 rows. At min/avg/max=2/8/64 KiB,
QuickCDC below uses skip=min, normalization=1, and enabled duplicate jumps.
Throughput is MiB/s; these are observations on this workload and CPU allocation.

| Dataset | FastCDC | Rabin | Gear ref | QuickCDC | No jumps | Skipped % |
|---|---:|---:|---:|---:|---:|---:|
| random | 2177.3 | 483.2 | 830.0 | 334.9 | 218.7 | 37.3 |
| repetitive | 1854.9 | 494.7 | 875.8 | 365.4 | 232.6 | 34.9 |
| incremental | 1897.0 | 461.3 | 883.0 | 505.2 | 207.8 | 55.8 |
| real | 2189.1 | 423.8 | 873.5 | 289.6 | 225.9 | 19.1 |

The selected QuickCDC configuration is 1.28–2.43x faster than its no-jump control
in this run; FastCDC remains faster on all four workloads. More skipping changes
chunk-size distributions and can reduce deduplication: on random input the selected
configuration gives 1.428 versus 1.437 for the no-jump control. Deduplication is
computed with byte-equality checks, not feature-vector matches. Skipped fraction
counts bytes not fed to the rolling fingerprint; feature probes still read bytes.

## Reproduction

Download the linked PDF and run with a new CSV output path:

```sh
taskset --cpu-list 0,1 env CARGO_BUILD_JOBS=2 cargo run --release --example quickcdc-compare --all-features -- /tmp/quickcdc-rerun.csv 4194304 42 3 /path/to/quickcdc-2021.pdf
cargo bench --bench quickcdc --all-features
```

Library configuration supports serde; construction validates all size, mask, jump
and index limits. CLI: `--chunker quick`, `--quick-jump` (KiB),
`--quick-normalization`, `--quick-no-duplicate-jumps`. Disable both kinds of jumps
with `--quick-jump 0 --quick-no-duplicate-jumps`; normalization=0 also disables
mask adjustment for the plain BSW control.
