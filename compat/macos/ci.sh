#!/bin/sh
# What the workflow for macOS in GitHub Actions does. It changes the machine (packages of Homebrew), so it is only for one that is
# thrown away; on another, compat/upstream/build.sh and the harnesses are started by hand.
#
#   ci.sh packages            the libraries that both programs are built with; every machine needs them
#   ci.sh environment DIR     the build of upstream: from DIR/upstream.tar.gz, which is made if it is missing
#   ci.sh crates              the tests of the crates, some of which need upstream
#   ci.sh build DIR           builds and installs ori, into DIR/build.tar.gz
#   ci.sh use-build DIR       the same back, for another machine
#   ci.sh full STEP K/N       the K-th of N shares of a step of the whole comparison:
#       diff                  compat/diff: output, status, files
#       processes             the same with the programs that git starts
#       german                compat/diff in the locale de_DE.UTF-8
#       official              the official tests in all lanes, with upstream and with ori on this machine
#       fuzz                  compat/fuzz with the seeds of $SEEDS
#       faults                compat/faults: signals and failing calls at each step
#       listing               the same while directories are listed
#       state                 compat/state: repositories, processes and output after each official test, lane sha1-files
#       tty                   compat/harness/terminal.py: the official tests that need a terminal, a share of the lanes
#   ci.sh results DIR         the records into DIR/results.tar.gz, those of the fuzzer into DIR/results.cms
#
# The fuzzer finds damaged files with which upstream crashes or reads what it must not. Some of that is not reported yet, and logs and
# artifacts are public: only the numbers of cases are printed, and the records are encrypted for the owner of the key of
# results.crt, who evaluates them:  openssl cms -decrypt -binary -inform DER -in results.cms -inkey KEY | tar -xzf -
# The other steps have nothing of that kind; what they need for it is not in the repository (compat/local.py).
#
# The results are in full/STEP-K below $ORI_WORK, by default ~/ori-work: machine.txt, count.tsv (how many cases the share and the whole have, and how many have a result),
# status.txt and the records of the harness. The exit status is that of the harness, or 5 if a case has no result.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
cd "$root"
. compat/upstream/BASE
# Not below the checkout: cargo would take the crate of upstream for a part of the workspace of ori.
export ORI_WORK=${ORI_WORK:-$HOME/ori-work} PYTHONDONTWRITEBYTECODE=1 PCRE2_SYS_STATIC=0 HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1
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
	python3 -B compat/upstream/mac_iconv.py "$work/upstream/git" --system
	"$work/upstream/git" version --build-options
	;;
crates)
	nextest=cargo-nextest-0.9.101-universal-apple-darwin.tar.gz
	curl -fsSL --retry 3 -o "$work/$nextest" "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.101/$nextest"
	echo "e5f73bb459b62d85b7cd13a580417c46bc77a81e6c49e17eb23a04c412f07323  $work/$nextest" | shasum -a 256 -c
	tar -xzf "$work/$nextest" -C "$work" cargo-nextest
	CARGO_INCREMENTAL=0 "$work/cargo-nextest" nextest run --workspace --locked --no-fail-fast --test-threads "$jobs"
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
	diff | processes | german)
		case $what in diff) option= ;; processes) option=--processes ;; german) option='--locale de_DE.UTF-8' ;; esac
		names=$(python3 compat/share.py diff "$share")
		counted python3 compat/diff/run.py --upstream "$up" --ori "$ori" --jobs "$jobs" --again 3 -v --results "$out/results" $option $names || rc=$?
		;;
	official) counted python3 compat/macos/official.py --share "$share" --jobs "$jobs" --out "$out" || rc=$? ;;
	fuzz)
		counted python3 compat/fuzz/fuzz.py --upstream "$up" --ori "$ori" --jobs "$jobs" --seeds "${SEEDS:-1-200}" --share "$share" --results "$out/results.tsv" >"$out/log.txt" 2>&1 || rc=$?
		echo "$rc" >"$out/fuzz-status.txt"
		# 1 is that something was found, or that a rule is missing here. Whether each case has a result is checked below.
		test "$rc" != 1 || rc=0
		;;
	faults)
		# How many sequences of steps each scenario has at least on macOS: a run that finds fewer is "not compared".
		counted python3 compat/faults/run.py --upstream "$up" --all "$ori" --results "$out/results" --jobs "$jobs" --share "$share" \
			--sequences merge-autostash=3 --sequences rebase-i=3 --sequences rebase-autostash=3 || rc=$?
		;;
	listing) counted python3 compat/faults/run.py --upstream "$up" --listing --all "$ori" --results "$out/results" --jobs "$jobs" --share "$share" || rc=$? ;;
	state)
		python3 compat/share.py state-macos "$share" >"$out/scripts.txt"
		JOBS=$jobs
		. compat/state/share.sh
		;;
	tty) counted python3 compat/harness/terminal.py --jobs "$jobs" --share "$share" --out "$out" || rc=$? ;;
	*)
		echo >&2 "no step $what"
		exit 129
		;;
	esac
	date -u '+%FT%TZ end' >>"$out/machine.txt"
	python3 compat/count.py "$what" "$share" "$out" "${SEEDS:-1-200}" || rc=5
	echo "$what $share: status $rc" | tee "$out/status.txt"
	exit $rc
	;;
results)
	mkdir -p "$what"
	cd "$work"
	cp full/*/count.tsv "$what/" 2>/dev/null || :
	if ls -d full/fuzz-* >/dev/null 2>&1; then
		tar -czf - full/fuzz-* | "$(brew --prefix openssl@3)/bin/openssl" cms -encrypt -binary -stream -aes256 -outform DER -out "$what/results.cms" "$here/../results.crt"
	else
		ls -d full state runs 2>/dev/null | tar -czf "$what/results.tar.gz" --exclude state/run --exclude 'runs/*/tmp' -T -
	fi
	;;
*)
	sed -n '2,/^set -eu/{/^#/s/^# \{0,1\}//p;}' "$0"
	exit 129
	;;
esac
