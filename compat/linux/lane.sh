#!/bin/sh
# Builds and tests upstream and ori on Linux, in a container.
#
#   lane.sh image                     build the environment (Dockerfile)
#   lane.sh upstream                  build the pinned upstream commit
#   lane.sh reference                 run its tests: all lanes, and once traced
#   lane.sh manifest                  write compat/manifest/linux.tsv from that
#   lane.sh build                     build and install the commit HEAD of ori
#   lane.sh nextest [<argument>...]   the tests of the crates, after build
#   lane.sh diff [<argument>...]      compat/diff/run.py
#   lane.sh test <lane> [<glob>...]   the official tests with ori
#   lane.sh full <step> [<k>/<n>]     a step of the whole comparison, or a share of it (full.sh)
#   lane.sh send                      only the tree of the commit HEAD
#   lane.sh copy <directory>          copy the records of all runs out
#
# The order matters: the manifest is the denominator for ori, so it must exist
# before ori runs a test, and is written only once.
#
# Sources and results are in volumes, not on the disk of the host, which can have
# other rules for names and times. The container has no network except for
# downloading crates, and there is no other Git in it.
#
# HEAD is the commit that is sent, or ORI_REV if that is set.
#
# With LANE_IN=lima all of this happens in a virtual machine instead, see lima.sh.
#
# JOBS (default 3) limits the load. The full lanes do not start while the load of
# the host is above MAX_LOAD (default 100).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
. "$here/../upstream/BASE"
src=${ORI_GIT_SRC:-$HOME/src/github.com/git/git}
jobs=${JOBS:-3}
image=ori-linux:$tag
nextest=https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.101/cargo-nextest-0.9.101-aarch64-unknown-linux-gnu.tar.gz
nextest_sha256=24ec2bafd6c4da1ce17d9821cca0ddf675eca482f193ec70e3b66eb2311e0c6b
rev=$(git -C "$root" rev-parse --verify "${ORI_REV:-HEAD}^{commit}")

die () { echo >&2 "$*"; exit 1; }

# in_container <network> <script> [<argument>...]
# The servers of the tests listen on ports up to 59999 (compat/state adds 50000): no connection may get one of them by chance.
in_container () {
	network=$1 script=$2; shift 2
	docker run --rm -i --init --platform linux/arm64 --network "$network" --cpus "$jobs" ${options:-} \
		--sysctl "net.ipv4.ip_local_port_range=60000 65000" \
		-v ori-linux-tree:/ori -v ori-linux-cargo:/cargo \
		-e JOBS="$jobs" -e ORI_COMMIT="$rev" \
		"$image" sh -euc "$script" sh "$@"
}

# Another place for the same steps.
make_image () {
	docker build --platform linux/arm64 -t "$image" "$here"
}
stop () {
	die "every step has a container of its own"
}
test "${LANE_IN:-docker}" = docker || . "$here/$LANE_IN.sh"

# The commit, without what was built or recorded. The files get the current
# time: with that of the commit, cargo could take them for unchanged.
send_tree () {
	in_container none 'find . -mindepth 1 -maxdepth 1 ! -name .work ! -name target -exec rm -rf {} +'
	git -C "$root" archive "$rev" | in_container none 'tar -xmf -'
}

check_load () {
	load=$(LC_ALL=C uptime | sed 's/.*averages*: *//; s/[., ].*//')
	test "$load" -le "${MAX_LOAD:-100}" || die "the load of the host is $load; not starting full lanes"
}

command=${1:-}
test $# = 0 || shift
case $command in
image)
	make_image
	;;
stop)
	stop
	;;
upstream)
	got=$(git -C "$src" rev-parse "$tag^{commit}")
	test "$got" = "$commit" || die "base mismatch: $got != $commit"
	in_container none 'test ! -e .work/upstream && mkdir -p .work/upstream' || die "upstream was already built"
	git -C "$src" archive "$commit" | in_container none 'tar -xf - -C .work/upstream'
	in_container none '
		cd .work/upstream
		: >".exported-$1"
		cat >config.mak <<-EOF
		prefix = /ori/.work/upstream-install
		CFLAGS = -O2 -g -Wall
		USE_LIBPCRE2 = YesPlease
		GIT_BUILT_FROM_COMMIT = $1
		DEFAULT_TEST_TARGET = prove
		EOF
		make -j"$JOBS" all
		make -C t -j"$JOBS" unit-tests
		./git version --build-options | tee build-options.txt' "$commit"
	;;
reference)
	check_load
	send_tree
	# A slow machine must not shape the manifest.
	in_container none '
		test ! -e .work/runs/upstream || { echo >&2 "there are results already"; exit 1; }
		for lane in sha1-files sha256-files sha1-reftable sha256-reftable; do
			python3 compat/harness/run.py --impl upstream --lane $lane --jobs "$JOBS" --timeout 7200
		done
		python3 compat/harness/run.py --impl upstream --label subject --trace-subject --jobs "$JOBS" --timeout 7200'
	;;
manifest)
	tsv=$root/compat/manifest/linux.tsv
	test ! -e "$tsv" || die "$tsv exists; it must not be generated again"
	send_tree
	in_container none '
		! grep -l "\"impl\": \"ori\"" .work/runs/*/*/meta.json || { echo >&2 "ori has run already"; exit 1; }
		python3 compat/manifest/generate.py linux >&2
		cat compat/manifest/linux.tsv' >"$tsv.new"
	mv "$tsv.new" "$tsv"
	;;
build)
	send_tree
	in_container bridge 'cargo fetch --locked'
	in_container none '
		export PCRE2_SYS_STATIC=0 ORI_BUILT_FROM_COMMIT="$ORI_COMMIT"
		cargo build --release --offline --locked -j"$JOBS"
		PO_DIR=.work/upstream/po sh compat/install.sh target/release .work/ori-install
		.work/ori-install/bin/git version'
	;;
nextest)
	in_container bridge '
		test ! -x /cargo/bin/cargo-nextest || exit 0
		mkdir -p /cargo/bin && cd /cargo/bin
		python3 -c "import sys, urllib.request as u; u.urlretrieve(sys.argv[1], \"nextest.tar.gz\")" "$1"
		echo "$2  nextest.tar.gz" | sha256sum -c
		tar -xzf nextest.tar.gz cargo-nextest
		rm nextest.tar.gz' "$nextest" "$nextest_sha256"
	in_container none '
		export PCRE2_SYS_STATIC=0 PATH="/cargo/bin:$PATH"
		cargo nextest run --workspace --offline --locked --no-fail-fast --build-jobs "$JOBS" --test-threads "$JOBS" "$@"' "$@"
	;;
diff)
	in_container none 'python3 compat/diff/run.py --jobs "$JOBS" "$@"' "$@"
	;;
test)
	test -e "$root/compat/manifest/linux.tsv" || die "the manifest has to be generated first"
	test $# -gt 1 || check_load
	in_container none '
		lane=$1; shift
		python3 compat/harness/run.py --impl ori --lane "$lane" --jobs "$JOBS" "$@"' "$@"
	;;
full)
	# compat/faults watches system calls by a filter of its own, and has its trees in /dev/shm.
	options='--security-opt seccomp=unconfined --shm-size 4g'
	in_container none 'sh compat/linux/full.sh "$@"' "$@"
	;;
send)
	send_tree
	;;
copy)
	in_container none 'tar -cf - -C .work runs' | tar -xf - -C "$1"
	;;
*)
	sed -n '2,/^set -eu/{/^#/s/^# \{0,1\}//p;}' "$0"
	exit 129
	;;
esac
