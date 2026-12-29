V=${VERUS_HOME:?}; RUSTUP_HOME=$V/rustup CARGO_HOME=$V/cargo RUSTUP_TOOLCHAIN=1.100.1-aarch64-apple-darwin $V/verus/verus-arm64-macos/verus --crate-type=lib --edition 2021 "$1"
