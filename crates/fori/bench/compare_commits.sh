#!/usr/bin/env bash
# Build two committed Fori releases and compare them with Git on one Linux worker.
set -euo pipefail
if (( $# < 4 )) || [[ $1 == --help ]]; then
  echo 'Usage: bash bench/compare_commits.sh BEFORE AFTER /path/to/git SOURCE [--rows FILE | --filter REGEX] [sweep options]'
  echo 'Requires a full fixture history, pinned Rust, and Valgrind with Cachegrind. SOURCE is the shared Git fixture.'
  if [[ ${1:-} == --help ]]; then exit 0; fi
  exit 2
fi
if [[ $(uname -s) != Linux ]] || ! command -v valgrind >/dev/null; then
  echo 'compare_commits requires Linux with Valgrind' >&2
  exit 2
fi
bench=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(git -C "$bench" rev-parse --show-toplevel)
before=$(git -C "$root" rev-parse --verify --end-of-options "$1^{commit}")
after=$(git -C "$root" rev-parse --verify --end-of-options "$2^{commit}")
reference=$3
source=$4
shift 4
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
toolchain=1.100.1
host=$(rustc "+$toolchain" -vV | awk '/^host:/ {print $2}')
build() {
  local arm=$1 commit=$2
  echo "Building $arm $commit" >&2
  mkdir "$scratch/$arm"
  git -C "$root" archive "$commit" crates/fori | tar -xf - -C "$scratch/$arm"
  (
    cd "$scratch/$arm/crates/fori"
    cargo "+$toolchain" build --locked --release --jobs 3 -p fori --target "$host" --target-dir "$scratch/$arm/target"
  )
  cp "$scratch/$arm/target/$host/release/fori" "$scratch/$arm/fori"
  rm -rf -- "$scratch/$arm/target"
}
build before "$before"
build after "$after"
bash "$bench/../ci/static.sh" "$scratch/before/fori" "$scratch/after/fori"
"$reference" --version >&2
python3 "$bench/sweep.py" "$reference" "$scratch/after/fori" "$source" --baseline "$scratch/before/fori" "$@"
