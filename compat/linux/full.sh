#!/bin/sh
# One step of the whole comparison on Linux, in the container: "lane.sh full STEP [K/N]" starts it.
#
#   controls-state, controls-diff, controls-faults   whether the harnesses find what they must find
#   diff K/N       compat/diff: output, status, files
#   processes K/N  the same with the programs that git starts
#   german K/N     compat/diff in the locale de_DE.UTF-8
#   fuzz K/N       compat/fuzz with the seeds 1 to 200; what it finds only goes into the records, which ci.sh encrypts
#   faults K/N     compat/faults: signals and failing system calls at each step
#   again          compat/faults: the sequences of steps at an index of again-linux.jsonl, which a whole run seldom meets
#   listing K/N    the same while directories are listed
#   wire K/N       compat/wire: ori and upstream at the two ends of a connection, the lines of units.tsv
#   state K/N      compat/state: repositories, processes and output after each official test, lane sha1-files
#
# K/N is the K-th of N shares; all of them together are the whole. The results are in .work/full/STEP-K, and those of the
# recorder of compat/state in .work/state. The exit status is that of the harness: anything but 0 has to be looked at. What
# is not run is said, and never counted as equal.
set -eu
step=$1 share=${2:-1/1} work=/ori/.work
up=$work/upstream ori=$work/ori-install out=$work/full/$step-${share%/*}
export ORI_WORK=$work PYTHONDONTWRITEBYTECODE=1 TMPDIR=/var/tmp
mkdir -p "$out"
$ori/bin/git version --build-options | tee "$out/version.txt"
counted () { python3 compat/exhaustion.py "$out/processes" -- "$@"; }
# How many sequences of steps each scenario has at least on Linux: a run that finds fewer is "not compared".
sequences=$(sed -n 's/^\([a-z0-9/-]*=[0-9]*\)$/--sequences \1/p' compat/faults/sequences-linux.txt | tr '\n' ' ')
rc=0
case $step in
controls-state) python3 compat/state/self_test.py || rc=$? ;;
controls-diff) python3 compat/audit/controls/run.py --upstream $up --jobs 1 || rc=$? ;;
controls-faults)
	python3 compat/faults/run.py --upstream $up --ori $ori --controls --jobs 1 || rc=$?
	python3 compat/faults/run.py --upstream $up --ori $ori --listing --controls --jobs 1 || rc=$?
	;;
diff | processes | german)
	case $step in diff) option= ;; processes) option=--processes ;; german) option='--locale de_DE.UTF-8' ;; esac
	counted python3 compat/diff/run.py --upstream $up --ori $ori --jobs "$JOBS" --again 3 -v --results "$out/results" $option \
		$(python3 compat/linux/share.py diff "$share") || rc=$?
	python3 compat/macos/count.py "$step" "$share" "$out" 1-200 || rc=5
	;;
fuzz)
	counted python3 compat/fuzz/fuzz.py --upstream $up --ori $ori --jobs "$JOBS" --seeds 1-200 --share "$share" --results "$out/results.tsv" >"$out/log.txt" 2>&1 || rc=$?
	echo "$rc" >"$out/fuzz-status.txt"
	# 1 is that something was found, or that a rule is missing here.
	test "$rc" != 1 || rc=0
	python3 compat/macos/count.py fuzz "$share" "$out" 1-200 || rc=5
	;;
faults) counted python3 compat/faults/run.py --upstream $up --all $ori --results "$out/results" --jobs "$JOBS" --share "$share" $sequences || rc=$? ;;
again) counted python3 compat/faults/run.py --upstream $up --ori $ori --only compat/faults/again-linux.jsonl --results "$out/results" --jobs "$JOBS" || rc=$? ;;
listing) counted python3 compat/faults/run.py --upstream $up --listing --all $ori --results "$out/results" --jobs "$JOBS" --share "$share" || rc=$? ;;
wire)
	python3 compat/linux/share.py wire "$share" >"$out/units.tsv"
	while read -r name arguments; do
		echo "== $name"
		# 2: something was not run or not recorded, anything else but 0: differences.
		counted python3 compat/wire/run.py --upstream $up --ori $ori --commit "$ORI_COMMIT" --out "$out/results" --name "$name" --jobs "$JOBS" $arguments </dev/null || rc=$?
		cat "$out/results/report-$name.txt" || rc=2
	done <"$out/units.tsv"
	;;
state)
	python3 compat/linux/share.py state "$share" >"$out/scripts.txt"
	. compat/state/share.sh
	;;
*) echo "no such step: $step" >&2; exit 129 ;;
esac
echo "$step $share: status $rc" | tee "$out/status.txt"
exit $rc
