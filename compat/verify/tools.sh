#!/bin/sh
# Installs the tools for the proofs below $ORI_WORK/tools, on macOS (arm64) and Linux (arm64):
#   ORI_WORK=... compat/verify/tools.sh
# The files of the releases are compared with the checksums of docs/verification.md. Needs rustup, curl, tar and unzip; nothing outside
# of the directory is changed. What is there already is left as it is.
set -eu

KANI=0.69.0 KANI_RUST=beta-2026-12-22 VERUS=0.2026.12.20.7c69201 VERUS_RUST=1.100.1
CARGO_KANI=29fd63cf2359e36fcc7ec9fa0c9ff882feb07b8e2b51464df678ff4533fcef1c
case $(uname -sm) in
"Darwin arm64")
	host=aarch64-apple-darwin verus=arm64-macos
	kani_sum=88de8afd40f652852bf5062621d5f0d71a9f2bac3fc70e40a2372ac96ad3eaeb
	verus_sum=2b4d17369c8e8e19d20455cda8ac057685c0f0735483ea964f99f4c7ba56627c ;;
"Linux aarch64")
	host=aarch64-unknown-linux-gnu verus=arm64-linux
	kani_sum=dbf9545e7a4d9c0daeb0e66ac095c3d9dd42aeb89acb976ccf942d41ea6925ec
	verus_sum=56a7e8e065e86b8fb0532f5543c7290061f8c86b0788d15df8b6a8b1f22bb8aa ;;
*)
	echo "no checksums for $(uname -sm)" >&2
	exit 1 ;;
esac

tools=${ORI_WORK:?}/tools
mkdir -p "$tools"
cd "$tools"
tools=$PWD
RUSTUP_HOME=$tools/rustup CARGO_HOME=$tools/cargo KANI_HOME=$tools/kani-home
export RUSTUP_HOME CARGO_HOME KANI_HOME
unset RUSTC_WRAPPER RUSTFLAGS RUSTUP_TOOLCHAIN
# Not below the sources, which cargo would take for the workspace of what is unpacked there.
download=$(mktemp -d)
trap 'rm -rf "$download"' EXIT

fetch() { # URL, name, checksum
	curl -fsSL --retry 5 --retry-all-errors -o "$download/$2" "$1"
	if command -v sha256sum >/dev/null; then sum=$(sha256sum <"$download/$2"); else sum=$(shasum -a 256 <"$download/$2"); fi
	if test "${sum%% *}" != "$3"; then
		echo "$1 has the checksum ${sum%% *}, not $3" >&2
		exit 1
	fi
}

if ! test -d "kani-home/kani-$KANI/bin"; then
	fetch "https://github.com/model-checking/kani/releases/download/kani-$KANI/kani-$KANI-$host.tar.gz" kani.tar.gz "$kani_sum"
	mkdir -p kani-home
	tar xzf "$download/kani.tar.gz" -C kani-home
fi
if ! test -d "verus/verus-$verus"; then
	fetch "https://github.com/verus-lang/verus/releases/download/release/$VERUS/verus-$VERUS-$verus.zip" verus.zip "$verus_sum"
	mkdir -p verus
	unzip -q "$download/verus.zip" -d verus
fi
if ! test -d "rustup/toolchains/$KANI_RUST-$host"; then
	rustup toolchain install --no-self-update --profile minimal -c rust-src,rustc-dev,llvm-tools "$KANI_RUST-$host"
fi
if ! test -d "rustup/toolchains/$VERUS_RUST-$host"; then
	rustup toolchain install --no-self-update --profile minimal "$VERUS_RUST-$host"
fi
if ! test -x cargo/bin/cargo-kani; then
	fetch "https://static.crates.io/crates/kani-verifier/kani-verifier-$KANI.crate" kani-verifier.tar.gz "$CARGO_KANI"
	tar xzf "$download/kani-verifier.tar.gz" -C "$download"
	cargo "+$KANI_RUST-$host" install --locked --path "$download/kani-verifier-$KANI" --target-dir "$download/target"
fi
ln -sfn "$RUSTUP_HOME/toolchains/$KANI_RUST-$host" "kani-home/kani-$KANI/toolchain"
