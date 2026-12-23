#!/bin/sh
# Lets the compiler and clippy look at the code for Linux, on any host.
#
#   check.sh [<cargo command> [<option>...]]        default: clippy
#
# Nothing is linked or run, so that neither a C compiler for Linux nor its
# libraries are needed: the build scripts of libz-sys, pcre2-sys and curl-sys get
# a compiler that writes empty files. For everything else use lane.sh. TARGETS
# names the targets, by default those with glibc for x86-64 and ARM; musl would
# need a port of compat/regex.
#
# The toolchain is below .work/tools/linux; nothing global is changed.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
tools=${ORI_LINUX_TOOLS:-$root/.work/tools/linux}
toolchain=1.100.1
export RUSTUP_HOME="$tools/rustup" CARGO_HOME="$tools/cargo" CARGO_TARGET_DIR="$root/target/linux-check"
export CARGO_BUILD_JOBS="${JOBS:-3}"
targets=${TARGETS:-x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu}
test $# != 0 || set -- clippy

if ! test -d "$RUSTUP_HOME/toolchains"; then
	rustup toolchain install $toolchain --profile minimal --component clippy --no-self-update
fi
rustup target add --toolchain $toolchain $targets

mkdir -p "$tools/bin"
cat >"$tools/bin/cc" <<'X'
#!/bin/sh
# Not a compiler: it creates the files that it is asked for.
case $(basename "$0") in
ar)
	shift
	: >"$1"
	;;
*)
	while test $# != 0; do
		test "$1" != -o || : >"$2"
		shift
	done
	;;
esac
X
chmod +x "$tools/bin/cc"
cp "$tools/bin/cc" "$tools/bin/ar"
printf '#!/bin/sh\nexit 1\n' >"$tools/bin/pkg-config"
chmod +x "$tools/bin/pkg-config"
export TARGET_CC="$tools/bin/cc" TARGET_AR="$tools/bin/ar" PKG_CONFIG="$tools/bin/pkg-config"

command=$1
shift
# mode_t, dev_t and c_char are other types on macOS, so that conversions are
# needed there which clippy finds useless here.
test "$command" != clippy || set -- "$@" -- -D warnings -A clippy::useless_conversion -A clippy::unnecessary_cast
status=0
for target in $targets; do
	echo "== $target"
	cargo +$toolchain "$command" --locked --workspace --all-targets --target "$target" "$@" || status=1
done
exit $status
