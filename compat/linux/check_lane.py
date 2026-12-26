#!/usr/bin/env python3
"""Decides whether a lane of the official tests is as it has to be.

usage: check_lane.py LABEL LANE

compat/harness/report.py counts against the fixed manifest and ends with 1 as long as anything is not run. Here the tests
without a match and the problems must be exactly those of expected.txt, which has a reason for each: neither one more
nor, without a change of that file, one less. The numbers are printed as they are.
"""
import collections, sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "harness"))
sys.dont_write_bytecode = True
import report


def main():
    label, lane = sys.argv[1:]
    rows, digest = report.load_manifest("linux")
    evaluated = report.evaluate(rows, report.load_differences(), label, lane)
    if evaluated is None:
        sys.exit(f"{lane}: not run")
    result, problems = evaluated
    classes = collections.Counter(cls for _, cls in result.values())
    total = sum(classes[c] for c in report.CLASSES)
    print(f"manifest linux.tsv sha256 {digest}")
    print(f"{lane}: {classes['match']} of {total} tests match; " + ", ".join(f"{c} {classes[c]}" for c in report.CLASSES if c != "match"))
    found = {f"{cls}\t{script}\t{n}\t{name}" for (script, n, name), (_, cls) in result.items() if cls in report.CLASSES and cls != "match"}
    found |= {f"problem\t{p}" for p in problems}
    expected = {l for l in (HERE / "expected.txt").read_text().splitlines() if l and l[0] != "#"}
    for line in sorted(found - expected):
        print(f"NOT EXPECTED\t{line}")
    for line in sorted(expected - found):
        print(f"EXPECTED, BUT NOT FOUND\t{line}")
    sys.exit(found != expected)


main()
