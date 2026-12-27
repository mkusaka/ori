#!/bin/sh
# What the workflows of GitHub Actions do around lane.sh, which runs everything in a container without a network.
#
#   ci.sh environment DIR     the image and the build of upstream: from DIR/environment.tar.gz, which is made if it is missing
#   ci.sh keep-build DIR      the installation of ori into DIR/build.tar.gz
#   ci.sh use-build DIR       the same back, for another machine
#   ci.sh lane LANE           the official tests of one lane, compared with the manifest
#   ci.sh step STEP K/N       a share of a step of ../plan.py
#   ci.sh results DIR         the records of all runs into DIR/results.tar.gz, those of the fuzzer encrypted into DIR/results.cms
#                             instead, for the reason in ../macos/ci.sh. What compat/state records of each program is much more
#                             than the rest, and only goes into DIR/records.tar.gz.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../upstream/BASE"
in_volume () {
	docker run --rm -i --platform linux/arm64 --network none -v ori-linux-tree:/ori -v ori-linux-cargo:/cargo "ori-linux:$tag" sh -euc "$1"
}
command=$1 what=${2:-}
case $command in
environment)
	mkdir -p "$what"
	if test -e "$what/environment.tar.gz"; then
		mkdir "$what/unpacked"
		tar -xzf "$what/environment.tar.gz" -C "$what/unpacked"
		docker load -i "$what/unpacked/image.tar"
		in_volume 'mkdir -p .work && tar -xf - -C .work' <"$what/unpacked/upstream.tar"
		rm -r "$what/unpacked"
		exit
	fi
	test -d "$what/git" || git clone -q --depth 1 --branch "$tag" https://github.com/git/git "$what/git"
	"$here/lane.sh" image
	ORI_GIT_SRC=$what/git "$here/lane.sh" upstream
	in_volume 'make -C .work/upstream install >/dev/null'
	mkdir "$what/packed"
	docker save -o "$what/packed/image.tar" "ori-linux:$tag"
	in_volume 'tar -cf - -C .work upstream upstream-install' >"$what/packed/upstream.tar"
	tar -czf "$what/environment.tar.gz" -C "$what/packed" image.tar upstream.tar
	rm -rf "$what/packed" "$what/git"
	;;
keep-build)
	mkdir -p "$what"
	in_volume 'tar -czf - -C .work ori-install' >"$what/build.tar.gz"
	;;
use-build)
	"$here/lane.sh" send
	in_volume 'tar -xzf - -C .work' <"$what/build.tar.gz"
	commit=$(git -C "$here" rev-parse HEAD)
	in_volume ".work/ori-install/bin/git version --build-options | grep -x 'built from commit: $commit'"
	;;
lane)
	"$here/lane.sh" test "$what" --label ci --timeout 7200
	in_volume "python3 compat/linux/check_lane.py ci $what"
	;;
step)
	case $what in
	official)
		set -- sha1-files sha256-files sha1-reftable sha256-reftable "$3"
		share=${5%/*}; shift $((share - 1))
		exec sh "$0" lane "$1"
		;;
	esac
	# compat/faults reads the arguments of system calls from the memory of the programs that it watches. Debian allows that, as in the
	# virtual machine of lima.yaml; the machines of GitHub Actions only for debuggers.
	sudo sysctl -w kernel.yama.ptrace_scope=0
	"$here/lane.sh" full "$what" "$3"
	;;
results)
	mkdir -p "$what"
	in_volume 'cat .work/full/*/count.tsv 2>/dev/null || :' >"$what/count.tsv"
	if in_volume 'ls -d .work/full/fuzz-* >/dev/null 2>&1'; then
		in_volume 'tar -czf - -C .work full' | openssl cms -encrypt -binary -stream -aes256 -outform DER -out "$what/results.cms" "$here/../results.crt"
		exit
	fi
	in_volume 'cd .work; ls -d runs full wire 2>/dev/null | tar -czf - --exclude=tmp --exclude="*/layouts*/*/*" -T -' >"$what/results.tar.gz"
	if in_volume 'test -d .work/state'; then
		in_volume 'tar -czf - --exclude=state/run -C .work state' >"$what/records.tar.gz"
	fi
	;;
*)
	sed -n '2,/^set -eu/{/^#/s/^# \{0,1\}//p;}' "$0"
	exit 129
	;;
esac
