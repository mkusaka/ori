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
  if readelf -lW "$1" | grep -q INTERP; then
    valgrind --tool=memcheck --leak-check=no --log-file="$log" "$1" rev-parse HEAD >/dev/null
    awk '/total heap usage/ {print "Allocations:", $5}' "$log"
  else
    PYTHONPATH="$(dirname "$0")/../bench" python3 - "$1" <<'PY'
import count, sys, tempfile
from pathlib import Path
with tempfile.TemporaryDirectory() as root:
    print('Allocator calls (Callgrind):', count.static_allocations(
        [sys.argv[1], 'rev-parse', 'HEAD'], Path('/dev/null'), lambda: None, root))
PY
  fi
  perf=$(find /usr/lib/linux-tools -name perf -type f 2>/dev/null | sort -V | tail -1)
  if [[ -n $perf ]] && "$perf" stat -x, -e instructions -o "$log" -- "$1" rev-parse HEAD >/dev/null && grep -q '^[0-9]' "$log"; then
    awk -F, '/^[0-9]+,/ {print "Instructions:", $1}' "$log"
  else
    valgrind --tool=cachegrind --cachegrind-out-file=/dev/null --log-file="$log" "$1" rev-parse HEAD >/dev/null || true
    awk '/I *refs:/ {print "Instructions (Cachegrind):", $NF}' "$log"
  fi
fi
