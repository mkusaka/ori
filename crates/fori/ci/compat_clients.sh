#!/usr/bin/env bash
# Keep the release symlink and its siblings where the native build put them.
set -euo pipefail
case ${1:-} in
  pack-static|restore-static)
    # Counts and faults run only on Linux x64 and do not install Rust.
    # Bash 3.2 can continue after a false [[ ... ]] even with errexit.
    [[ $RUNNER_OS == Linux && $RUNNER_ARCH == X64 ]] || exit 1
    host=x86_64-unknown-linux-gnu
    target=target
    archive=fori.tar
    files=(target/release/fori)
    ;;
  pack-bench|restore-bench|pack-bench-http|restore-bench-http)
    target=target
    archive=bench-client.tar
    files=(target/release/fori)
    ;;
  pack|restore)
    target=target
    archive=compat-clients.tar
    files=(target/release/fori)
    ;;
  pack-dynamic|restore-dynamic)
    [[ $RUNNER_OS == Linux ]] || exit 1
    target='target-dynamic'
    archive=overlap-clients.tar
    files=()
    ;;
  *) exit 2 ;;
esac
if [[ $1 != *-static ]]; then
  host=$(rustc -vV | awk '/^host:/ {print $2}')
  [[ -n $host ]] || exit 1
fi
bin="$target/$host/release"
clients=("$bin/fori")
case $1 in
  *-bench-http) clients+=("$bin/fori-http") ;;
  *-static|*-bench) ;;
  *) clients+=("$bin/fori-http" "$bin/fori-tls") ;;
esac
files+=("${clients[@]}")
if [[ $1 == restore* ]]; then
  # Some tar implementations silently skip existing files with -k.
  mkdir "crates/fori/$target"
  tar -xkf "$archive" -C crates/fori "${files[@]}"
fi
for client in "${clients[@]}"; do
  path="crates/fori/$client"
  [[ -f $path && -x $path && ! -L $path ]] || { echo "Invalid client: $client" >&2; exit 1; }
done
if [[ $1 == restore-dynamic ]]; then
  # Only checkpoint tests use this path. Damage and metrics use the release link.
  echo "FORI=$PWD/crates/fori/$bin/fori" >> "$GITHUB_ENV"
  exit 0
fi
if [[ $1 == *-static || $1 == *-bench* ]]; then
  test "$(readlink "$FORI")" = "../$host/release/fori"
fi
test "$FORI" -ef "crates/fori/$bin/fori"
if [[ $1 == *-bench* ]]; then
  # Identify the exact executables measured by each independent sample.
  (cd crates/fori && shasum -a 256 "${clients[@]}")
fi
if [[ $1 == pack* ]]; then
  tar -cf "$archive" -C crates/fori "${files[@]}"
elif [[ $RUNNER_OS == Linux ]]; then
  bash crates/fori/ci/static.sh "$FORI"
fi
