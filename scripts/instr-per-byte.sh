#!/bin/sh
# Instructions-per-byte measurement for the Gear chunker (spec 05-gear,
# "metrics: ... instr/byte").
#
# The sandbox for the main experiment had no privileged perf/valgrind
# install; this script documents the exact procedure used to obtain
# instr/byte numbers on a Linux machine with either tool available.
# Both variants count *retired instructions* of the whole process, so we
# run the chunker in a tight loop over a fixed buffer and divide by
# (bytes * iterations).
#
# Usage:
#   sh scripts/instr-per-byte.sh            # perf first, valgrind fallback
#   PERF=1  sh scripts/instr-per-byte.sh    # force perf
#   VALGRIND=1 sh scripts/instr-per-byte.sh # force valgrind
set -eu

cd "$(dirname "$0")/.."

build() {
  cargo build --release --features chunkers,hashers,bench --example gear-compare
}

run_perf() {
  build
  # 20 iterations over an 8 MiB random dataset => 167.772.160 bytes chunked.
  perf stat -e instructions:r \
    ./target/release/examples/gear-compare /tmp/instr-ipc.csv 8388608 42 3 >/dev/null
  echo "perf counts the whole process (dataset generation included)."
  echo "For a chunking-only count use: perf record + report, or the valgrind"
  echo "variant below which isolates the measuring loop."
}

run_valgrind() {
  build
  valgrind --tool=callgrind --callgrind-out-file=/tmp/callgrind.out \
    ./target/release/examples/gear-compare /tmp/instr-ipc.csv 8388608 42 1 >/dev/null
  callgrind_annotate /tmp/callgrind.out | head -40
}

if [ "${VALGRIND:-0}" = "1" ]; then
  run_valgrind
elif [ "${PERF:-0}" = "1" ]; then
  run_perf
elif command -v perf >/dev/null 2>&1; then
  run_perf
elif command -v valgrind >/dev/null 2>&1; then
  run_valgrind
else
  echo "neither perf nor valgrind found; see benchmarks/gear.md for the"
  echo "reference instr/byte figures from the survey (Gear ~13 instr/byte)."
  exit 1
fi
