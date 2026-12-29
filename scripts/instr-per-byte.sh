#!/bin/sh
# Instructions retired per input byte by the Gear chunker in isolation
# (specification 05-gear, metric "instr/byte").
#
# Both profiling tools considered here, perf stat and callgrind, count the
# retired instructions of the entire process. The example's `--gear-only`
# mode therefore confines the measured process to chunking alone: one fixed
# 8 MiB seeded-random buffer is chunked ITERS times and no other work is
# performed. The contribution of dataset generation and process start-up is
# eliminated by differencing against a zero-iteration run of the same
# process:
#
#   instr/byte = (I(ITERS) - I(0)) / (bytes * ITERS),
#
# where I(n) denotes the retired-instruction count reported for an n-pass
# run. The figure obtained for the present implementation is recorded in
# benchmarks/gear.md; the present script is the procedure by which that
# figure is reproduced on a host that provides either tool.
#
# Usage:
#   sh scripts/instr-per-byte.sh              # perf when available, otherwise valgrind
#   PERF=1 sh scripts/instr-per-byte.sh       # select perf
#   VALGRIND=1 sh scripts/instr-per-byte.sh   # select valgrind
#   ITERS=20 sh scripts/instr-per-byte.sh     # number of measured passes (default 20)
set -eu

ITERS=${ITERS:-20}

cd "$(dirname "$0")/.."
BIN=./target/release/examples/gear-compare
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

cargo build --release --features chunkers,hashers,bench --example gear-compare
BYTES=$("$BIN" --gear-only 0 | sed -n 's/^gear-only: bytes=\([0-9]*\).*/\1/p')
[ -n "$BYTES" ] || { echo "cannot read the buffer size from gear-compare" >&2; exit 1; }

# Retired-instruction count of the complete `--gear-only <passes>` process.
count() {
  if [ "$MODE" = perf ]; then
    # perf(1) emits one CSV record per event with the column order
    # "<value>,<unit>,<event>,<runtime>,...". Under
    # kernel.perf_event_paranoid >= 2 the event is reported as
    # "instructions:u" (user-space counting only), and on hosts without a
    # performance-monitoring unit the value field holds the literal
    # "<not supported>". The parser accordingly accepts a numeric value in
    # either of the two column orders that perf has employed historically
    # and rejects all non-numeric output.
    perf stat -e instructions -x, --no-big-num -o "$TMP/stat.$1" \
      -- "$BIN" --gear-only "$1" >/dev/null
    awk -F, '{
      gsub(/"/, "")
      for (i = 1; i <= NF; i++)
        if ($i ~ /^instructions(:u)?$/) {
          if ($1 ~ /^[0-9]+$/) print $1
          else if ($(i + 2) ~ /^[0-9]+$/) print $(i + 2)
          exit
        }
    }' "$TMP/stat.$1"
  else
    valgrind --tool=callgrind --callgrind-out-file="$TMP/callgrind.$1" \
      -- "$BIN" --gear-only "$1" >"$TMP/run.$1.out" 2>"$TMP/vg.$1.log"
    # callgrind reports the total retired-instruction count in the final
    # summary line of its log ("I   refs: ..."). The label column is
    # space-padded and the value is thousands-separated; the pattern
    # therefore matches one or more spaces, and the grouping separators
    # are removed before the value is used.
    grep -E 'I +refs:' "$TMP/vg.$1.log" | tail -1 | awk '{gsub(",", "", $NF); print $NF}'
  fi
}

if [ "${VALGRIND:-0}" = "1" ]; then
  MODE=valgrind
elif [ "${PERF:-0}" = "1" ]; then
  MODE=perf
elif command -v perf >/dev/null 2>&1; then
  MODE=perf
elif command -v valgrind >/dev/null 2>&1; then
  MODE=valgrind
else
  echo "neither perf nor valgrind is available on this host; the locally"
  echo "measured figure and the survey's reference value are both recorded"
  echo "in benchmarks/gear.md."
  exit 1
fi

BASE=$(count 0)
FULL=$(count "$ITERS")
[ -n "$BASE" ] && [ -n "$FULL" ] || {
  echo "could not read an instruction count from $MODE" >&2
  exit 1
}
awk -v full="$FULL" -v base="$BASE" -v bytes="$BYTES" -v iters="$ITERS" -v mode="$MODE" 'BEGIN {
  per_byte = (full - base) / (bytes * iters)
  printf "Gear: %.2f instr/byte (%s: %d instructions over %d bytes x %d passes, baseline %d subtracted)\n", \
    per_byte, mode, full - base, bytes, iters, base
}'
