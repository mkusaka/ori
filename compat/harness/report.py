#!/usr/bin/env python3
"""Compares a run of ori with the fixed manifest.

usage: report.py LABEL [--os darwin] [--previous LABEL] [--list CLASS]

The denominator is every test of the manifest that is in scope and that upstream
runs in the lane, whether or not ori ran it. Results come from one run only.

  match        the same result as upstream
  environment  fails; examined: only a defined difference of the environment
  display      fails; examined: only text for humans differs
  different    fails
  unsupported  ended by something that is not ported, whatever the result
  not-run      no result, or skipped although upstream runs it
  skipped      upstream skips it, too, for a missing prerequisite (not in the
               denominator)

The known breakages of upstream are counted separately: "broken" if ori fails as
well, "fixed" if it does not.
"""
import argparse, hashlib, json, os, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RUNS = Path(os.environ.get("ORI_WORK", ROOT / ".work")) / "runs"
MANIFEST = ROOT / "compat" / "manifest"
LANES = list(json.loads((Path(__file__).parent / "lanes.json").read_text()))
CLASSES = ["match", "environment", "display", "different", "unsupported", "not-run"]


def title(test):
    if test["status"] == "skip":
        return test.get("reason", "").rsplit(" (missing ", 1)[0].strip()
    return test["title"].strip()


def load_manifest(name):
    path = MANIFEST / f"{name}.tsv"
    rows = [line.split("\t", 4) for line in path.read_text().splitlines() if not line.startswith("#")]
    return rows, hashlib.sha256(path.read_bytes()).hexdigest()


def load_differences():
    lines = (MANIFEST / "differences.tsv").read_text().splitlines()
    rows = [line.split("\t") for line in lines if line and not line.startswith("#")]
    return {(script, int(n)): kind for script, n, kind, _ in rows}


def classify(expected, test, examined):
    if test is None or test["status"] == "skip":
        return "not-run"
    if test.get("unported"):
        return "unsupported"
    if expected == "k":
        return "fixed" if test["status"] == "fixed-breakage" else "broken"
    if test["status"] == "pass":
        return "match"
    return examined or "different"


def evaluate(rows, examined, label, lane):
    """The class of each test in the lane, or None if the lane was not run."""
    path = RUNS / label / lane / "results.jsonl"
    if not path.exists():
        return None
    tests = {}
    for record in map(json.loads, path.open()):
        for test in record["tests"]:
            tests[record["script"], test["n"], title(test)] = test
    result = {}
    for script, n, kind, results, name in rows:
        expected = results[LANES.index(lane)]
        # A failure of upstream says nothing.
        if kind in ("excluded", "observer") or expected in "-f":
            continue
        key = script, int(n), name
        if expected == "s":
            result[key] = kind, "skipped"
        else:
            result[key] = kind, classify(expected, tests.get(key), examined.get(key[:2]))
    return result


def count(result, select=lambda key, kind: True):
    counts = {}
    for key, (kind, cls) in result.items():
        if select(key, kind):
            counts[cls] = counts.get(cls, 0) + 1
    return counts


def table(result, before):
    print(f"{'group':12}{'total':>7}" + "".join(f"{c:>13}" for c in CLASSES)
          + f"{'match %':>10}{'change':>8}{'broken':>8}{'fixed':>7}{'skipped':>9}")
    groups = [(f"t{d}", lambda key, kind, d=d: key[0][1] == d and kind != "setup") for d in "0123456789"]
    groups += [("(setup)", lambda key, kind: kind == "setup"), ("all", lambda key, kind: True)]
    for name, select in groups:
        c = count(result, select)
        total = sum(c.get(x, 0) for x in CLASSES)
        if not total:
            continue
        change = f"{c.get('match', 0) - count(before, select).get('match', 0):+d}" if before else ""
        print(f"{name:12}{total:7}" + "".join(f"{c.get(x, 0):13}" for x in CLASSES)
              + f"{100 * c.get('match', 0) / total:10.2f}{change:>8}"
              + f"{c.get('broken', 0):8}{c.get('fixed', 0):7}{c.get('skipped', 0):9}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("label")
    ap.add_argument("--os", default="darwin")
    ap.add_argument("--previous")
    ap.add_argument("--list", action="append", default=[], metavar="CLASS")
    a = ap.parse_args()
    rows, digest = load_manifest(a.os)
    examined = load_differences()
    print(f"manifest {a.os}.tsv sha256 {digest}")
    binaries = set()
    for lane in LANES:
        result = evaluate(rows, examined, a.label, lane)
        if result is None:
            print(f"\n== {lane}: not run")
            continue
        meta = json.loads((RUNS / a.label / lane / "meta.json").read_text())
        binaries.add(meta["binary_sha256"])
        print(f"\n== {lane}: commit {meta.get('ori_commit', '-')}{' (modified)' if meta.get('ori_dirty') else ''}"
              f" binary {meta['binary_sha256'][:16]}")
        table(result, evaluate(rows, examined, a.previous, lane) if a.previous else None)
        for (script, n, name), (_, cls) in sorted(result.items()):
            if cls in a.list:
                print(f"{cls}\t{script}\t{n}\t{name}")
    if len(binaries) > 1:
        sys.exit("the lanes are of different builds: they are no result for one candidate")


if __name__ == "__main__":
    main()
