#!/usr/bin/env python3
"""Splits a state run of all scripts in scope into parts that can run beside each other.

usage: parts.py [--of N] [--jobs J] --label LABEL --ori PREFIX --stable PREFIX

prints the command for each part, in the order in which they matter. Each part has a label of its own, LABEL.PART, with its own copy of the
programs, so that any of them can run, stop and go on alone:

  packs        the scripts whose bytes depend on qsort() or on threads, and those of the last open questions
  packs-qsort  those of qsort() again, with the same ori beside an upstream that was built with INTERNAL_QSORT=1;
               the shortest first, since a script does not run in two parts at the same time
  t1517        this one alone, without the programs that only upstream has, see run.py
  1ofN ... NofN  all the others, with about the same time each, the longest first

With 11 jobs it ends soonest with N = 1: 9 jobs for the others, 1 for packs-qsort, and 1 for packs and then t1517. That is 2.5 hours at
the speed of 19fe155.

compare.py --label LABEL evaluates all parts together. It refuses parts with other programs, and names each script that is in scope
(../manifest/scope.tsv) and not recorded.
"""
import argparse, fnmatch
from pathlib import Path

HERE = Path(__file__).resolve().parent
QSORT = "t5308", "t5310", "t5319", "t5326", "t5327", "t5333"
FIRST = *QSORT, "t0027", "t5334"
# Commands that ori does not have; t1517 makes tests for each command, so that the numbers of its tests would differ.
WITHOUT = "git-archimport,git-cvsexportcommit,git-cvsimport,git-cvsserver,git-p4,git-svn"


def in_scope(tests):
    """The names of the official scripts in a directory that are in scope."""
    left_out = [line.split("\t")[0] for line in (HERE.parent / "manifest/scope.tsv").read_text().splitlines() if line and line[0] != "#"]
    return [name for name in sorted(p.name for p in tests.glob("t[0-9]*.sh")) if not any(fnmatch.fnmatch(name, glob) for glob in left_out)]


def plan(scripts, number):
    """{part: scripts}, the longest first."""
    times = {name: int(seconds) for name, seconds in (line.split("\t") for line in (HERE / "times.tsv").read_text().splitlines() if line[0] != "#")}
    # What has no time yet may be long.
    scripts = sorted(scripts, key=lambda name: (-times.get(name, 1000), name))
    parts = {"packs": [s for s in scripts if s[:5] in FIRST], "packs-qsort": [s for s in reversed(scripts) if s[:5] in QSORT], "t1517": [s for s in scripts if s[:5] == "t1517"]}
    rest, load = [s for s in scripts if s not in {*parts["packs"], *parts["t1517"]}], [0] * number
    parts |= {f"{n}of{number}": [] for n in range(1, number + 1)}
    for script in rest:
        n = load.index(min(load))
        load[n] += times.get(script, 1000)
        parts[f"{n + 1}of{number}"].append(script)
    return parts


def number_of(part):
    """The number of parts in the name of one, 1 for the others."""
    return int(part.rpartition("of")[2]) if "of" in part else 1


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--of", type=int, default=1)
    ap.add_argument("--jobs", type=int, default=9, help="of each part of the others; the first three have 1")
    for name in "label", "ori", "stable":
        ap.add_argument(f"--{name}", required=True)
    a = ap.parse_args()
    for part in plan([], a.of):
        print(f"python3 -u {HERE / 'run.py'} --label {a.label} --part {part} --jobs {a.jobs if 'of' in part else 1} --ori {a.ori}"
              + (f" --upstream {a.stable}" if part == "packs-qsort" else ""))


if __name__ == "__main__":
    main()
