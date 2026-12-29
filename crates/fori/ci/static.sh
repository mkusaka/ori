#!/usr/bin/env bash
# Check the actual Linux image, not just the flags passed to Cargo.
set -euo pipefail
for exe in "$@"; do
  headers=$(readelf -Whld "$exe")
  if grep -Eq 'INTERP|\(NEEDED\)' <<<"$headers"; then
    echo "expected static executable: $exe" >&2
    exit 1
  fi
  grep -E 'Type:.*DYN' <<<"$headers"
  grep GNU_RELRO <<<"$headers"
  grep BIND_NOW <<<"$headers"
  size "$exe"
done
