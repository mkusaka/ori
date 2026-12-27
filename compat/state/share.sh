# Sourced: compat/state for the scripts in $out/scripts.txt, and the evaluation of their records. Used by compat/linux/full.sh and
# compat/macos/ci.sh, with $work, $ori, $out, $JOBS and counted(). Sets rc: 5 if something was not run, 1 if something has to be looked at.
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
