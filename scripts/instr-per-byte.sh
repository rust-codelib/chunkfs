#!/bin/sh
# Instructions per input byte for the Gear chunker alone (spec 05-gear,
# "metrics: ... instr/byte").
#
# perf stat and callgrind count the retired instructions of the whole process,
# so the example's `--gear-only` mode runs nothing but Gear over one fixed
# 8 MiB seeded random buffer, `ITERS` times. Dataset generation and process
# start-up are subtracted by also counting a 0-iteration run:
#
#   instr/byte = (instructions at ITERS passes - instructions at 0 passes)
#                / (buffer bytes * ITERS)
#
# The experiment VM had neither perf nor valgrind, so benchmarks/gear.md
# claims no local instr/byte numbers; this script is the procedure that
# produces them on a machine that has one of the two.
#
# Usage:
#   sh scripts/instr-per-byte.sh              # perf if available, else valgrind
#   PERF=1 sh scripts/instr-per-byte.sh       # force perf
#   VALGRIND=1 sh scripts/instr-per-byte.sh   # force valgrind
#   ITERS=20 sh scripts/instr-per-byte.sh     # counted chunking passes (default 20)
set -eu

ITERS=${ITERS:-20}

cd "$(dirname "$0")/.."
BIN=./target/release/examples/gear-compare
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

cargo build --release --features chunkers,hashers,bench --example gear-compare
BYTES=$("$BIN" --gear-only 0 | sed -n 's/^gear-only: bytes=\([0-9]*\).*/\1/p')
[ -n "$BYTES" ] || { echo "cannot read the buffer size from gear-compare" >&2; exit 1; }

# Retired instructions of the whole `--gear-only <passes>` process.
count() {
  if [ "$MODE" = perf ]; then
    # CSV output, one line per event: "<value>,<unit>,<event>,<runtime>,...".
    # With kernel.perf_event_paranoid >= 2 the event is reported as
    # "instructions:u" (user space only), and on machines where the PMU is
    # unavailable the value column reads "<not supported>" — only accept a
    # numeric value for either column layout perf has used.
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
    # callgrind prints the instruction total ("I   refs:") at the end of its
    # log; the column is space-padded, so match one or more spaces.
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
  echo "neither perf nor valgrind found; benchmarks/gear.md lists the"
  echo "survey's reference figure for scalar Gear (~13 instr/byte)."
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
