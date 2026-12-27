#!/usr/bin/env python3
"""Divides the comparisons for runs on several machines.

usage: share.py diff|state|state-macos|official|wire K/N

Prints the names of the K-th of N shares, one per line: case files of compat/diff, scripts of compat/state (linux.txt) but for those in
ELSEWHERE, or lines of compat/wire/units.tsv. The scripts for macOS, and those of the official tests, are all in scope that upstream in
ORI_WORK has. compat/faults takes its parts from here, too. Each name is in one share, whatever N is; count.py checks that.

times.tsv has how long each took in GitHub Actions on Linux, only to give all shares the same time: what is not there is taken for an
average one.
"""
import os, sys
from pathlib import Path

COMPAT = Path(__file__).resolve().parent
# These need rules that are not in the repository (compat/local.py), and run where those are.
ELSEWHERE = {"t5538-push-shallow.sh"}


def diff():
    """[(case file, number of its lines with all variants)]"""
    cases = COMPAT / "diff/cases"
    for file in sorted(p for p in cases.iterdir() if p.is_file() and "." not in p.name):
        variants = cases / f"{file.name}.env"
        lines = sum(bool(l) and l[0] != "#" for l in file.read_text().splitlines())
        yield file.name, lines * (len(variants.read_text().splitlines()) if variants.exists() else 1)


def measured(kind, names):
    """[(name, seconds)]"""
    rows = [l.split("\t") for l in (COMPAT / "times.tsv").read_text().splitlines() if l and l[0] != "#"]
    times = {name.replace("\\t", "\t"): float(seconds) for k, name, seconds in rows if k == kind}
    names = list(names)
    known = [times[name] for name in names if name in times]
    return [(name, times.get(name, sum(known) / len(known) if known else 1)) for name in names]


def state():
    for script in (COMPAT / "state/linux.txt").read_text().splitlines():
        if script and script[0] != "#" and script not in ELSEWHERE:
            yield script


def state_macos():
    sys.path.insert(0, str(COMPAT / "state"))
    import parts
    tests = Path(os.environ.get("ORI_WORK", COMPAT.parent / ".work")) / "upstream/t"
    yield from (script for script in parts.in_scope(tests) if script not in ELSEWHERE)


def official():
    yield from state_macos()
    yield from sorted(ELSEWHERE)


def wire():
    for line in (COMPAT / "wire/units.tsv").read_text().splitlines():
        if line and line[0] != "#":
            yield line


def shares(kind, names, n):
    """The names in N shares: the longest first, each to the share that has the least so far."""
    found = [[0, i, []] for i in range(n)]
    for name, seconds in sorted(measured(kind, names), key=lambda item: (-item[1], item[0])):
        least = min(found)
        least[0] += seconds
        least[2].append(name)
    return [names for _, _, names in sorted(found, key=lambda share: share[1])]


def share_of(what, part):
    k, n = map(int, part.split("/"))
    if not 1 <= k <= n:
        sys.exit(f"{part}: not a share")
    kinds = {"diff": ("diff", lambda: [name for name, _ in diff()]), "state": ("state", state), "state-macos": ("state", state_macos),
             "official": ("state", official), "wire": ("wire", wire)}
    kind, names = kinds[what]
    return shares(kind, names(), n)[k - 1]


if __name__ == "__main__":
    print(*share_of(*sys.argv[1:]), sep="\n")
