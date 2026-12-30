#!/usr/bin/env bash
# Show both panels even if one is incomplete or its join fails.
set -euo pipefail
shopt -s nullglob
status=0
for size in go linux; do
  files=(sample-"$size"-*/samples.json)
  for sample in 1 2 3 4 5; do
    path="sample-$size-$sample/samples.json"
    if [[ ! -s $path ]]; then
      echo "Missing or empty $path" >&2
      status=1
    fi
  done
  if (( ${#files[@]} != 5 )); then
    echo "Expected five $size samples, got ${#files[@]}" >&2
    status=1
  fi
  if (( ${#files[@]} )); then
    python3 crates/fori/bench/join.py "${files[@]}" >> "$GITHUB_STEP_SUMMARY" || status=1
  fi
done
exit "$status"
