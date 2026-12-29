#!/usr/bin/env bash
# Keep the release symlink and its siblings where the native build put them.
set -euo pipefail
host=$(rustc -vV | awk '/^host:/ {print $2}')
[[ -n $host ]]
case ${1:-} in
  pack|restore)
    target=target
    archive=compat-clients.tar
    files=(target/release/fori)
    ;;
  pack-dynamic|restore-dynamic)
    [[ $RUNNER_OS == Linux ]]
    target='target-dynamic'
    archive=overlap-clients.tar
    files=()
    ;;
  *) exit 2 ;;
esac
bin="$target/$host/release"
clients=("$bin/fori" "$bin/fori-http" "$bin/fori-tls")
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
test "$FORI" -ef "crates/fori/$bin/fori"
if [[ $1 == pack* ]]; then
  tar -cf "$archive" -C crates/fori "${files[@]}"
elif [[ $RUNNER_OS == Linux ]]; then
  bash crates/fori/ci/static.sh "$FORI"
fi
