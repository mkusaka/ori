#!/usr/bin/env bash
# Opt-in, native GNU/Linux only. Train on the exact static baseline, not a saved symbol list.
set -euo pipefail
host=$(rustc -vV | awk '/^host:/ {print $2}')
[[ $host == *-linux-gnu ]] || { echo 'Requires native GNU/Linux' >&2; exit 1; }
: "${FORI_GIT:?Set FORI_GIT to the pinned Git executable}"
export RUSTFLAGS='-Ctarget-feature=+crt-static -Crelocation-model=pic -Clink-arg=-fuse-ld=lld'
base="target/$host/release/fori"
out=target/ordered
variant="$out/$host/release/fori"
mkdir -p "$out"
cargo build --locked --release --target-dir target --target "$host" -p fori
bash ci/static.sh "$base"
sha256sum "$base" > "$out/inputs.sha256"
python3 bench/symbol_order.py --binary "$base" --order "$out/symbols.txt" | tee "$out/order-base.txt"
# Cargo tracks linker arguments, not changes to the contents of a linker input.
digest=$(sha256sum "$out/symbols.txt" | cut -d' ' -f1)
order="$out/$digest.order"
cp "$out/symbols.txt" "$order"
sha256sum "$order" >> "$out/inputs.sha256"
export RUSTFLAGS="$RUSTFLAGS -Clink-arg=-Wl,--symbol-ordering-file=$PWD/$order"
echo "$RUSTFLAGS" > "$out/variant-flags.txt"
cargo build --locked --release --target-dir "$out" --target "$host" -p fori
sha256sum -c "$out/inputs.sha256"
bash ci/static.sh "$variant"
python3 bench/symbol_order.py --verify --binary "$variant" --order "$order" | tee "$out/order-variant.txt"
