#!/usr/bin/env python3
"""Generate the gear.md results tables from benchmarks/gear.csv.

Guarantees the tables match the CSV exactly (review of #36 caught them
diverging). Rows are written by gear-compare in a fixed order:
dataset x mu in {4,8,16,64} KiB x algorithm in {gear,fastcdc,rabin,ae}.
"""
import csv
import sys

ROWS = list(csv.DictReader(open("benchmarks/gear.csv")))
MUS = [4, 8, 16, 64]
ALGOS = ["gear", "fastcdc", "rabin", "ae"]
DATASETS = ["random", "repetitive", "incremental"]

assert len(ROWS) == 48, f"expected 48 rows, got {len(ROWS)}"
by_key = {}
i = 0
for ds in DATASETS:
    for mu in MUS:
        for algo in ALGOS:
            r = ROWS[i]
            assert r["dataset"] == ds and r["algorithm"] == algo, (i, r)
            by_key[(ds, mu, algo)] = r
            i += 1


def table(field, fmt, first_header, mu_header):
    out = [f"| Dataset | {mu_header} | Gear | FastCDC | Rabin | AE |",
           "|---|---|---:|---:|---:|---:|"]
    for ds in DATASETS:
        for mu in MUS:
            cells = " | ".join(
                fmt(by_key[(ds, mu, a)][field]) for a in ALGOS
            )
            out.append(f"| {ds} | {mu} KiB | {cells} |")
    return "\n".join(out)


print("### Throughput (MiB/s)")
print(table("mib_per_second", lambda v: f"{float(v):.0f}", "", "target mean"))
print()
print("### Actual mean chunk size (bytes)")
print(table("mean_chunk", lambda v: f"{float(v):.0f}", "", "target mean"))
print()
print("### Dedup ratio (total bytes / bytes in unique chunks)")
print(table("dedup_ratio", lambda v: f"{float(v):.3f}", "", "target mean"))
print()
print("### Chunk-size SD (bytes), random dataset")
out = ["| target mean | Gear | FastCDC | Rabin | AE |", "|---|---:|---:|---:|---:|"]
for mu in MUS:
    cells = " | ".join(
        f"{float(by_key[('random', mu, a)]['sd_chunk']):.0f}" for a in ALGOS
    )
    out.append(f"| {mu} KiB | {cells} |")
print("\n".join(out))
print()
print("### Calibrated parameters (min/avg/max bytes; h = AE horizon)")
out = ["| Dataset | target mean | Gear | FastCDC | Rabin | AE |", "|---|---|---|---|---|"]
for ds in DATASETS:
    for mu in MUS:
        cells = []
        for a in ALGOS:
            r = by_key[(ds, mu, a)]
            p = f"{r['min_size']}/{r['target_avg']}/{r['max_size']}"
            if a == "ae":
                p += f" (h={r['horizon']})"
            cells.append(p)
        out.append(f"| {ds} | {mu} KiB | " + " | ".join(cells) + " |")
print("\n".join(out))
