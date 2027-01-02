#!/bin/sh
# Installs the tools for the proofs below $ORI_WORK/tools, on macOS (arm64) and Linux (arm64 or x86_64):
#   ORI_WORK=... compat/verify/tools.sh
# The files of the releases are compared with the checksums of docs/verification.md. Needs rustup, curl, tar and unzip; nothing outside
# of the directory is changed. Run with --check-releases for notices only.
set -eu

KANI=0.69.0 KANI_RUST=beta-2026-12-22 VERUS=0.2026.12.27.fb52791 VERUS_RUST=1.100.1
if test "${1-}" = --check-releases; then
	python3 - "$VERUS" "$KANI" <<'PY' || :
import json, sys, urllib.request

for repo, prefix, pin in [('verus-lang/verus', 'release/', sys.argv[1]), ('model-checking/kani', 'kani-', sys.argv[2])]:
    try:
        with urllib.request.urlopen(f'https://api.github.com/repos/{repo}/releases/latest', timeout=10) as response:
            tag = json.load(response)['tag_name']
        version = tag.removeprefix(prefix)
        # Verus ends in a commit hash, not another version number.
        parts = 4 if repo == 'verus-lang/verus' else 3
        if tuple(map(int, version.split('.')[:parts])) > tuple(map(int, pin.split('.')[:parts])):
            print(f'::notice::{repo} has release {version}; pinned to {pin}')
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        print(f'Cannot check {repo}: {error}')
PY
	exit 0
fi
CARGO_KANI=29fd63cf2359e36fcc7ec9fa0c9ff882feb07b8e2b51464df678ff4533fcef1c
case $(uname -sm) in
"Darwin arm64")
	host=aarch64-apple-darwin verus=arm64-macos
	kani_sum=88de8afd40f652852bf5062621d5f0d71a9f2bac3fc70e40a2372ac96ad3eaeb
	verus_sum=9aa31006c93e010339b03eabcee58125ea1e92fdf31816a2d50788462eb720cd ;;
"Linux aarch64")
	host=aarch64-unknown-linux-gnu verus=arm64-linux
	kani_sum=dbf9545e7a4d9c0daeb0e66ac095c3d9dd42aeb89acb976ccf942d41ea6925ec
	verus_sum=ddbe77ddad5d4b790c0cad567b45a1445baab3bc12335178791467f7e223f7a2 ;;
"Linux x86_64")
	host=x86_64-unknown-linux-gnu verus=x86-linux
	kani_sum=1e1085ea784c153027bc0160b37fc530efbebad31751158f2a8063684de23e35
	verus_sum=5ba9497f2f90cf652b3aced4b5cb259cac6345b69f47c4c704c6a8702e78ac75 ;;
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
if test "${1-}" = --miri; then
	rustup toolchain install --no-self-update --profile minimal -c miri,rust-src nightly-2026-12-27
	exit 0
fi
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
if ! grep -Fqx "$verus_sum" "verus/verus-$verus/.checksum" 2>/dev/null; then
	fetch "https://github.com/verus-lang/verus/releases/download/release/$VERUS/verus-$VERUS-$verus.zip" verus.zip "$verus_sum"
	mkdir -p verus
	rm -f "verus/verus-$verus/.checksum"
	unzip -oq "$download/verus.zip" -d verus
	echo "$verus_sum" >"verus/verus-$verus/.checksum"
fi
if ! test -d "rustup/toolchains/$KANI_RUST-$host"; then
	rustup toolchain install --no-self-update --profile minimal -c rust-src,rustc-dev,llvm-tools "$KANI_RUST-$host"
fi
if ! test -d "rustup/toolchains/$VERUS_RUST-$host"; then
	rustup toolchain install --no-self-update --profile minimal "$VERUS_RUST-$host"
fi
# A reused tools directory must run the pinned release, not the previous installation.
RUSTUP_TOOLCHAIN="$VERUS_RUST-$host" "verus/verus-$verus/verus" --version | grep -F "Version: $VERUS"
"verus/verus-$verus/z3" --version | grep -F 'Z3 version 4.16.0 '
if ! test -x cargo/bin/cargo-kani; then
	fetch "https://static.crates.io/crates/kani-verifier/kani-verifier-$KANI.crate" kani-verifier.tar.gz "$CARGO_KANI"
	tar xzf "$download/kani-verifier.tar.gz" -C "$download"
	cargo "+$KANI_RUST-$host" install --locked --path "$download/kani-verifier-$KANI" --target-dir "$download/target"
fi
ln -sfn "$RUSTUP_HOME/toolchains/$KANI_RUST-$host" "kani-home/kani-$KANI/toolchain"

temporal=verus_temporal_logic-0.1.1
if ! test -f "$temporal/src/lib.rs"; then
	fetch "https://static.crates.io/crates/verus_temporal_logic/$temporal.crate" temporal.crate \
		3d6d7fb2a33a24f405117e94fdf1e6297df160e25374a1e941baa58c253b07be
	tar xzf "$download/temporal.crate"
fi
