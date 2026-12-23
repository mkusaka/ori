#!/usr/bin/env python3
"""Shows that interop.py can be trusted, without ori:

- With upstream in the place of ori everything must match. One chain is enough:
  they only differ in who is who. The check "ori" is then no check, and not counted.
- With a wrapper of upstream that does one thing wrong, the difference must be
  found, in the right check and with the right class.
- Upstream in the place of ori under the guard for ori must not run at all.

usage: self_test.py [--upstream DIR] [--jobs N] [--controls] [--variant V]... [workflows...]
"""
import argparse, concurrent.futures as cf, sys, tempfile
from pathlib import Path

from interop import WORK, Actor, Broken, Guard, execute, load_matrix, make_tools, names, summary

# What the wrapper does wrong: (name, workflow, variant, shell code before `$real "$@"`, and then what must be
# all differences of the first step with one: check, class, step).
CONTROLS = [
    ("another exit status", "rebase_continue", "v04", 'case $1 in rebase) $real "$@"; exit 2;; esac', "run", "different", "rebase"),
    ("another message", "gc", "v03", 'case $1 in hash-object) $real "$@"; s=$?; echo "warning: extra" >&2; exit $s;; esac',
     "run", "display", "garbage"),
    ("machine-readable output", "plumbing", "v04", 'case $1 in ls-files) $real "$@" | tr "\\000" "\\n"; exit;; esac',
     "run", "different", "unmerged"),
    ("another message in the reflog", "plumbing", "v02", 'case $1 in commit) GIT_REFLOG_ACTION=other; export GIT_REFLOG_ACTION;; esac',
     "state", "different", "first"),
    ("a lost executable bit", "plumbing", "v04", 'case $1 in update-index) $real "$@"; s=$?; test -f x.txt && chmod +x x.txt; exit $s;; esac',
     "state", "different", "tree"),
    ("a file left in the Git directory", "rebase_abort", "v04",
     'case $1 in rebase) $real "$@"; s=$?; : >"$($real rev-parse --git-path LEFT)"; exit $s;; esac', "state", "different", "rebase"),
    ("another date in a commit", "plumbing", "v10", 'case $1 in commit) GIT_COMMITTER_DATE="1112912000 +0000"; export GIT_COMMITTER_DATE;; esac',
     "state", "different", "first"),
    ("stat data of another file in the index", "plumbing", "v03",
     'case $1 in commit) $real "$@"; s=$?; touch -c -t 200001010000 two.txt; exit $s;; esac', "state", "different", "second"),
    ("an object too many", "plumbing", "v09", 'case $1 in tag) echo extra | $real hash-object -w --stdin >/dev/null;; esac',
     "state", "different", "tags"),
    ("no bitmap", "gc", "v04", 'case $1 in gc) set -- -c repack.writeBitmaps=false "$@";; esac', "state", "different", "gc"),
    ("a wrong answer about the state", "plumbing", "v01", 'case $1 in for-each-ref) $real "$@" | sed 1d; exit;; esac',
     "ori", "different", "first"),
    ("something that is not ported", "plumbing", "v01",
     'case $1 in notes) test -f "$ORI_UNPORTED_LOG" && echo "##unported not ported: notes" >>"$ORI_UNPORTED_LOG"; exit 128;; esac', "run", "unsupported", "notes"),
    ("an answer that is not ported", "plumbing", "v01",
     'case $1 in worktree) test -f "$ORI_UNPORTED_LOG" && echo "##unported not ported: worktree" >>"$ORI_UNPORTED_LOG"; exit 128;; esac', "ori", "unsupported", "init"),
]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", default=WORK / "upstream", type=Path)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--controls", action="store_true", help="only the wrappers and the guard")
    ap.add_argument("--variant", action="append")
    ap.add_argument("workflows", nargs="*")
    a = ap.parse_args()
    a.upstream = a.upstream.resolve()
    bad = 0
    with tempfile.TemporaryDirectory(prefix="ori-tools-") as scratch:
        scratch = Path(scratch).resolve()
        tools = make_tools(scratch / "bin")
        upstream = Actor("upstream", a.upstream / "bin-wrappers", tools, build=a.upstream)

        guard = Guard(a.upstream, tools)
        try:
            Actor("ori", a.upstream / "bin-wrappers", tools, guard)
            bad += 1
            print("NOT FOUND: a script that starts upstream is taken for ori")
        except Broken as e:
            print(f"found: {e}")
        # Even a program with the name of ori that starts upstream later must fail.
        spy = Actor("spy", a.upstream / "bin-wrappers", tools)
        spy.guard = guard
        env = {"ORI_UNPORTED_LOG": str(scratch / "log"), "GIT_TRACE2_EVENT": str(scratch / "trace")}
        done = spy.run(["/bin/sh", "-c", "git version"], scratch, env)
        if guard.sandbox and done[0] == 0:
            bad += 1
            print("NOT FOUND: the sandbox lets upstream run")
        guard.sandbox = []
        spy.run(["/bin/sh", "-c", "git version"], scratch, env)
        if not guard.foreign(scratch / "trace", Path("/nowhere")):
            bad += 1
            print("NOT FOUND: the trace does not show upstream")
        print("found: upstream under the guard")

        def control(number):
            name, workflow, variant, code, check, cls, step = CONTROLS[number]
            wrapper = scratch / f"wrapper{number}"
            wrapper.mkdir()
            (wrapper / "git").write_text(f'#!/bin/sh\nreal="{a.upstream}/bin-wrappers/git"\n{code}\nexec "$real" "$@"\n')
            (wrapper / "git").chmod(0o755)
            rows = execute([workflow], [variant], ["GOG", "OGO", "OOO"], {"G": upstream, "O": Actor("wrapper", wrapper, tools)}, 1)
            wrong = [r for r in rows if r[5] not in ("match", "not-run")]
            first = {(r[4], r[5], r[2]) for r in wrong if (r[0], r[2]) == (wrong[0][0], wrong[0][2])}
            good = first == {(check, cls, step)}
            return good, f"{'found' if good else 'NOT FOUND'}: {name}: {first or 'nothing'}"

        with cf.ThreadPoolExecutor(a.jobs) as pool:
            for good, line in pool.map(control, range(len(CONTROLS))):
                bad += not good
                print(line, flush=True)

        if not a.controls:
            rows = execute(a.workflows or names(), a.variant or list(load_matrix()), ["GOG"],
                           {"G": upstream, "O": upstream}, a.jobs)
            rows = [r for r in rows if r[4] != "ori"]
            wrong = [r for r in rows if r[5] != "match"]
            bad += len(wrong)
            print(summary(rows))
            for row in wrong[:40]:
                print("NOT EQUAL:", *row[:6], [(n, x, y) for n, x, y in row[6]][:2] if row[5] != "not-run" else "")
    print("FAILED" if bad else "all as expected")
    sys.exit(bad != 0)


if __name__ == "__main__":
    try:
        main()
    except Broken as e:
        sys.exit(f"harness: {e}")
