#!/bin/sh
# What the workflow for macOS in GitHub Actions does. It changes the machine (packages of Homebrew), so it is only for one that is
# thrown away; on another, compat/upstream/build.sh and the harnesses are started by hand.
#
#   ci.sh packages            the libraries that both programs are built with; every machine needs them
#   ci.sh environment DIR     the build of upstream: from DIR/upstream.tar.gz, which is made if it is missing
#   ci.sh build DIR           builds and installs ori, into DIR/build.tar.gz
#   ci.sh use-build DIR       the same back, for another machine
#   ci.sh full STEP K/N       the K-th of N shares of a step of the whole comparison:
#       diff                  compat/diff: output, status, files
#       processes             the same with the programs that git starts
#       fuzz                  compat/fuzz with the seeds of $SEEDS
#   ci.sh results DIR         the records into DIR/results.tar.gz
#
# The results are in .work/full/STEP-K: machine.txt, count.tsv (how many cases the share and the whole have, and how many have a result),
# status.txt and the records of the harness. The exit status is that of the harness, or 5 if a case has no result.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"
. compat/upstream/BASE
export ORI_WORK=$root/.work PYTHONDONTWRITEBYTECODE=1 PCRE2_SYS_STATIC=0 HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1
work=$ORI_WORK jobs=${JOBS:-$(getconf _NPROCESSORS_ONLN)}
mkdir -p "$work"
command=$1 what=${2:-}
case $command in
packages)
	# Those that are there keep their version.
	for package in gettext pcre2 openssl@3 pkgconf; do
		brew list --versions "$package" || brew install -q "$package"
	done
	;;
environment)
	mkdir -p "$what"
	if ! test -e "$what/upstream.tar.gz"; then
		git clone -q --depth 1 --branch "$tag" https://github.com/git/git "$what/git"
		ORI_GIT_SRC=$what/git sh compat/upstream/build.sh
		make -C "$work/upstream" install >/dev/null
		# With hard links; the names of the builtins are links to one file.
		tar -czf "$what/upstream.tar.gz" -C "$work" upstream upstream-install
		rm -rf "$what/git"
	else
		tar -xzf "$what/upstream.tar.gz" -C "$work"
	fi
	"$work/upstream/git" version --build-options
	;;
build)
	ORI_BUILT_FROM_COMMIT=$(git rev-parse HEAD)
	export ORI_BUILT_FROM_COMMIT
	cargo build --release --locked
	PO_DIR=$work/upstream/po sh compat/install.sh target/release "$work/ori-install"
	mkdir -p "$what"
	tar -czf "$what/build.tar.gz" -C "$work" ori-install
	;;
use-build)
	tar -xzf "$what/build.tar.gz" -C "$work"
	"$work/ori-install/bin/git" version --build-options | grep -x "built from commit: $(git rev-parse HEAD)"
	;;
full)
	share=${3:-1/1} up=$work/upstream ori=$work/ori-install out=$work/full/$what-${3%/*}
	mkdir -p "$out"
	{
		sw_vers
		uname -v
		sysctl hw.model hw.ncpu hw.memsize machdep.cpu.brand_string
		csrutil status || :
		python3 --version
		brew list --versions gettext pcre2 openssl@3
		shasum -a 256 "$up/git" "$ori/bin/git"
		date -u '+%FT%TZ start'
	} >"$out/machine.txt" 2>&1
	cat "$out/machine.txt"
	counted () { python3 compat/exhaustion.py "$out/processes" -- "$@"; }
	rc=0
	case $what in
	diff | processes)
		option=; test "$what" = diff || option=--processes
		names=$(python3 compat/linux/share.py diff "$share")
		counted python3 compat/diff/run.py --upstream "$up" --ori "$ori" --jobs "$jobs" --again 3 -v --results "$out/results" $option $names || rc=$?
		;;
	fuzz)
		counted python3 compat/fuzz/fuzz.py --upstream "$up" --ori "$ori" --jobs "$jobs" --seeds "${SEEDS:-1-200}" --share "$share" --results "$out/results.tsv" || rc=$?
		;;
	*)
		echo >&2 "no step $what"
		exit 129
		;;
	esac
	date -u '+%FT%TZ end' >>"$out/machine.txt"
	python3 compat/macos/count.py "$what" "$share" "$out" "${SEEDS:-1-200}" || rc=5
	echo "$what $share: status $rc" | tee "$out/status.txt"
	exit $rc
	;;
results)
	mkdir -p "$what"
	tar -czf "$what/results.tar.gz" -C "$work" full
	;;
*)
	sed -n '2,/^set -eu/{/^#/s/^# \{0,1\}//p;}' "$0"
	exit 129
	;;
esac
