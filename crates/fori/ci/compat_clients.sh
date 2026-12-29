#!/usr/bin/env bash
# Keep the release symlink and its siblings where the native build put them.
set -euo pipefail
host=$(rustc -vV | awk '/^host:/ {print $2}')
[[ -n $host ]]
bin="target/$host/release"
clients=("$bin/fori" "$bin/fori-http" "$bin/fori-tls")
files=(target/release/fori "${clients[@]}")
case ${1:-} in
  pack) ;;
  restore)
    # Some tar implementations silently skip existing files with -k.
    mkdir crates/fori/target
    tar -xkf compat-clients.tar -C crates/fori "${files[@]}"
    ;;
  *) exit 2 ;;
esac
for client in "${clients[@]}"; do
  path="crates/fori/$client"
  [[ -f $path && -x $path && ! -L $path ]] || { echo "Invalid client: $client" >&2; exit 1; }
done
test "$FORI" -ef "crates/fori/$bin/fori"
if [[ $1 == pack ]]; then
  tar -cf compat-clients.tar -C crates/fori "${files[@]}"
elif [[ $RUNNER_OS == Linux ]]; then
  bash crates/fori/ci/static.sh "$FORI"
fi
