#!/bin/sh
# One step of the whole comparison on Linux, in the container: "lane.sh full STEP [K/N]" starts it.
#
#   controls-state, controls-diff, controls-faults   whether the harnesses find what they must find
#   diff K/N       compat/diff: output, status, files
#   processes K/N  the same with the programs that git starts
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
diff | processes)
	option=; test "$step" = diff || option=--processes
	counted python3 compat/diff/run.py --upstream $up --ori $ori --jobs "$JOBS" --again 3 -v --results "$out/results" $option \
		$(python3 compat/linux/share.py diff "$share") || rc=$?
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
	record () { counted python3 compat/state/run.py --upstream $work/upstream-install --ori $ori --lane sha1-files --label full --jobs "$JOBS" --timeout 7200 --again "$@"; }
	record $(grep -v '^t1517-' "$out/scripts.txt") || rc=$?
	# Both sides without the programs that only upstream has.
	if grep -q '^t1517-' "$out/scripts.txt"; then record --part t1517 || rc=$?; fi
	while read -r script; do
		for part in full full.t1517; do
			at=$work/state/$part/sha1-files/${script%.sh}
			test ! -e "$at/cut" || { echo "CUT SHORT $script"; rc=5; }
			test ! -e "$at/done" || continue 2
		done
		echo "NOT RUN $script"; rc=5
	done <"$out/scripts.txt"
	evaluate () {
		python3 compat/state/compare.py --label full --summary --jobs "$JOBS" --text "$out/compare.txt" >"$out/summary.txt" 2>"$out/errors.txt" || { cat "$out/errors.txt"; rc=1; }
		# What follows the last title of the summary, without the classes that have been examined, and
		# those that are gone when both sides have the same clock ("clock", "timing"; see differences() of compare.py).
		awk -F '\t' '/^# script\ttest\tclass\t/ { found = 1; next }
			found && $3 !~ /^(environment|display|implementation|proven|finding|seen|nondeterministic|clock|timing)$/' "$out/summary.txt" >"$out/findings.txt"
	}
	evaluate
	# What depends on the time: upstream alone gives the same if it is run often enough (class "seen").
	cp "$out/findings.txt" "$out/findings-first.txt"
	cut -f 1 "$out/findings.txt" | sort -u >"$out/more.txt"
	if test -s "$out/more.txt"; then
		# The first call makes the directory that all of them use.
		python3 compat/state/more.py --upstream $work/upstream-install --times 0 none
		xargs -P "$JOBS" -n 1 python3 compat/state/more.py --upstream $work/upstream-install --times "${TIMES:-20}" <"$out/more.txt" >"$out/more.log" 2>&1 || rc=1
		evaluate
	fi
	echo "findings that upstream alone does not show in further runs: $(wc -l <"$out/findings.txt") of $(wc -l <"$out/findings-first.txt")"
	cat "$out/findings.txt"
	test ! -s "$out/findings.txt" || rc=1
	;;
*) echo "no such step: $step" >&2; exit 129 ;;
esac
echo "$step $share: status $rc" | tee "$out/status.txt"
exit $rc
