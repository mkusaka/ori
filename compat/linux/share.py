#!/usr/bin/env python3
"""Divides the comparisons for runs on several machines.

usage: share.py diff|state|state-macos|official|wire K/N

Prints the names of the K-th of N shares, one per line: case files of compat/diff, by the number of their lines and
variants, scripts of compat/state (linux.txt), by the time that they take (times.tsv), but for those in ELSEWHERE, or
lines of compat/wire/units.tsv. The scripts for macOS, and those of the official
tests, are all in scope that upstream in ORI_WORK has.
Each name is in one share, whatever N is.
"""
import os, sys
from pathlib import Path

COMPAT = Path(__file__).resolve().parents[1]
# These need rules that are not in the repository (compat/local.py), and run where those are.
ELSEWHERE = {"t5538-push-shallow.sh"}


def diff():
    cases = COMPAT / "diff/cases"
    for file in sorted(p for p in cases.iterdir() if p.is_file() and "." not in p.name):
        variants = cases / f"{file.name}.env"
        lines = sum(bool(l) and l[0] != "#" for l in file.read_text().splitlines())
        yield file.name, lines * (len(variants.read_text().splitlines()) if variants.exists() else 1)


def state():
    rows = [l.split("\t") for l in (COMPAT / "state/times.tsv").read_text().splitlines() if l and l[0] != "#"]
    times = {script: float(seconds) for script, seconds in rows}
    for script in (COMPAT / "state/linux.txt").read_text().splitlines():
        if script and script[0] != "#" and script not in ELSEWHERE:
            yield script, times.get(script, 60)


def state_macos():
    sys.path.insert(0, str(COMPAT / "state"))
    import parts
    tests = Path(os.environ.get("ORI_WORK", COMPAT.parent / ".work")) / "upstream/t"
    known = dict(state())
    for script in parts.in_scope(tests):
        if script not in ELSEWHERE:
            yield script, known.get(script, 60)


def official():
    yield from ((script, seconds) for script, seconds in state_macos())
    yield from ((script, 60) for script in ELSEWHERE)


def wire():
    for line in (COMPAT / "wire/units.tsv").read_text().splitlines():
        if line and line[0] != "#":
            yield line, 1


def shares(items, n):
    """The longest first, each to the share that has the least so far."""
    found = [[0, i, []] for i in range(n)]
    for name, weight in sorted(items, key=lambda item: (-item[1], item[0])):
        least = min(found)
        least[0] += weight
        least[2].append(name)
    return [names for _, _, names in sorted(found, key=lambda share: share[1])]


if __name__ == "__main__":
    what, share = sys.argv[1:]
    k, n = map(int, share.split("/"))
    if not 1 <= k <= n:
        sys.exit(f"{share}: not a share")
    print(*shares({"diff": diff, "state": state, "state-macos": state_macos, "official": official, "wire": wire}[what](), n)[k - 1], sep="\n")
