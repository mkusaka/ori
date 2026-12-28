#!/usr/bin/env bash
set -eu
export LC_ALL=C
printf 'Release bytes: %s\n\n' "$(wc -c < "$1")"
"$1" rev-parse HEAD >/dev/null || { echo 'rev-parse HEAD not supported'; exit 0; }
if [[ $OSTYPE == darwin* ]]; then
  /usr/bin/time -l "$1" rev-parse HEAD 2>&1 >/dev/null | awk '/instructions retired/ {print "Instructions:", $1}'
else
  log=$(mktemp)
  trap 'rm -f "$log"' EXIT
  valgrind --tool=memcheck --leak-check=no --log-file="$log" "$1" rev-parse HEAD >/dev/null || true
  awk '/total heap usage/ {print "Allocations:", $5}' "$log"
  perf=$(find /usr/lib/linux-tools -name perf -type f 2>/dev/null | sort -V | tail -1)
  if [[ -n $perf ]] && "$perf" stat -x, -e instructions -o "$log" -- "$1" rev-parse HEAD >/dev/null && grep -q '^[0-9]' "$log"; then
    awk -F, '/^[0-9]+,/ {print "Instructions:", $1}' "$log"
  else
    valgrind --tool=cachegrind --cachegrind-out-file=/dev/null --log-file="$log" "$1" rev-parse HEAD >/dev/null || true
    awk '/I *refs:/ {print "Instructions (Cachegrind):", $NF}' "$log"
  fi
fi
