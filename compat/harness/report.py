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

The known breakages of upstream are counted separately: "fixed" if ori passes
them, "broken" if it fails as well. Without a result they are problems, see below.

What the classes do not show is listed as "problem": scripts that failed, timed
out or bailed out although no test says so, something that is not ported after
the last test, tests that ori fails and upstream skips, and tests that upstream
does not have. Scripts that ran while the machine had nearly no process left are
problems as well (compat/exhaustion.py), and so are those that met a new start of fseventsd each time (compat/events.py:
all their tests are "not-run"), whatever their results: a test that
expects a failure passes then. Scripts that ran again with --update are listed as "again", those that met a new start with its times
as "events".

The exit status is 1 if anything but "match", "environment" and "display" is in
the denominator, or if there is a problem.

A test is identified by its script, its title and how many tests of that title
come before it. Its number is not used: t1517 has tests for each command that is
installed, so that one command less moves all others. Titles that contain the
directory of the run are compared without it.
"""
import argparse, hashlib, json, os, re, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "compat"))
sys.dont_write_bytecode = True
import events, exhaustion
from patterns import accepting
RUNS = Path(os.environ.get("ORI_WORK", ROOT / ".work")) / "runs"
MANIFEST = ROOT / "compat" / "manifest"
LANES = list(json.loads((Path(__file__).parent / "lanes.json").read_text()))
CLASSES = ["match", "environment", "display", "different", "unsupported", "not-run"]


# The directory that run.py makes for each script.
RUN_DIRECTORY = accepting(r"/\S*/tmp/[^/ ]+/(?=trash directory\.)")


def numbered(script, titles):
    """The identities of the tests of a script, in order."""
    seen = {}
    for name in titles:
        name = RUN_DIRECTORY.sub("", name)
        seen[name] = seen.get(name, 0) + 1
        yield script, name, seen[name]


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
    for row in rows:
        if len(row) != 4 or not re.fullmatch(r"t\d+-[\w-]+\.sh", row[0]) or not row[1].isdigit() or row[2] not in ("environment", "display") or not row[3].strip():
            sys.exit(f"differences.tsv: a line names a script, a test, environment or display, and a reason: {row}")
    return {(script, int(n)): kind for script, n, kind, _ in rows}


def classify(expected, test, examined):
    # Never in the denominator, so that this is the same for every run.
    if expected == "k":
        if test is None or test["status"] == "skip":
            return "no-result"
        return "fixed" if test["status"] == "fixed-breakage" else "broken"
    if test is None or test["status"] == "skip":
        return "not-run"
    if test.get("unported"):
        return "unsupported"
    if test["status"] == "pass":
        return "match"
    return examined or "different"


def evaluate(rows, examined, label, lane):
    """The class of each test in the lane and a list of problems, or None if the lane was not run."""
    path = RUNS / label / lane / "results.jsonl"
    if not path.exists():
        return None
    tests, problems, expected_ids = {}, [], set()
    processes, unrecorded = exhaustion.load(path.with_name("processes")), 0
    excluded = {script for script, _, kind, _, _ in rows if kind == "excluded"}
    for record in map(json.loads, path.open()):
        if record.get("events_lost"):
            problems.append(f"{record['script']}: {events.LOST}")
            continue
        if record["script"] not in excluded:
            failed = any(t["status"] == "fail" for t in record["tests"])
            if record["timeout"]:
                problems.append(f"{record['script']}: timed out")
            elif record["exit"] and not failed:
                problems.append(f"{record['script']}: exit status {record['exit']} without a failed test")
            begin = record.get("started")
            if short := begin and exhaustion.short(processes, begin, begin + record["seconds"]) or not begin and exhaustion.NOT_RECORDED:
                if short == exhaustion.NOT_RECORDED:
                    unrecorded += 1
                else:
                    problems.append(f"{record['script']}: {short}")
            if record["bail"]:
                problems.append(f"{record['script']}: {record['bail']}")
            if record.get("unported"):
                problems.append(f"{record['script']}: not ported, after the last test: {'; '.join(record['unported'])}")
        tests.update(zip(numbered(record["script"], map(title, record["tests"])), record["tests"]))
    if unrecorded:
        problems.append(f"{unrecorded} scripts: {exhaustion.NOT_RECORDED}")
    result = {}
    names = {}
    for script, _, _, results, name in rows:
        if results[LANES.index(lane)] != "-":
            names.setdefault(script, []).append(name)
    identities = {script: numbered(script, titles) for script, titles in names.items()}
    for script, n, kind, results, name in rows:
        expected = results[LANES.index(lane)]
        if expected == "-":
            continue
        identity = next(identities[script])
        expected_ids.add(identity)
        # A failure of upstream says nothing.
        if kind in ("excluded", "observer") or expected == "f":
            continue
        key = script, int(n), name
        test = tests.get(identity)
        if expected == "s":
            result[key] = kind, "skipped"
            if test and test["status"] == "fail":
                problems.append(f"{script}: fails, but upstream skips it: {name}")
        else:
            result[key] = kind, classify(expected, test, examined.get(key[:2]))
            if result[key][1] == "no-result":
                problems.append(f"{script}: no result for a known breakage: {name}")
    problems += [f"{script}: {test['status']}, but upstream has no such test: {name}" for (script, name, _), test in tests.items()
                 if script not in excluded and (script, name, _) not in expected_ids]
    return result, problems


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
    binaries, bad = set(), False
    for lane in LANES:
        evaluated = evaluate(rows, examined, a.label, lane)
        if evaluated is None:
            print(f"\n== {lane}: not run")
            continue
        result, problems = evaluated
        meta = json.loads((RUNS / a.label / lane / "meta.json").read_text())
        binaries.add(meta["binary_sha256"])
        print(f"\n== {lane}: commit {meta.get('ori_commit', '-')}{' (modified)' if meta.get('ori_dirty') else ''}"
              f" binary {meta['binary_sha256'][:16]}")
        table(result, (evaluate(rows, examined, a.previous, lane) or [None])[0] if a.previous else None)
        for update in meta.get("updated", []):
            print(f"again\t{update['at']}\t{' '.join(update['scripts'])}")
        for record in map(json.loads, (RUNS / a.label / lane / "results.jsonl").open()):
            if repeated := record.get("repeated"):
                times = "; ".join(f"{before or '-'} -> {after or '-'}" for before, after in (r["fseventsd"] for r in [*repeated, record]))
                print(f"events\t{record['script']}\trepeated {len(repeated)} times\t{times}")
        if (explained := RUNS / a.label / lane / "events.jsonl").exists():
            print(*(f"events\t{line}" for line in explained.read_text().splitlines()), sep="\n")
        print(*(f"problem\t{p}" for p in problems), sep="\n", end="\n" if problems else "")
        bad |= bool(problems) or any(cls in ("different", "unsupported", "not-run") for _, cls in result.values())
        for (script, n, name), (_, cls) in sorted(result.items()):
            if cls in a.list:
                print(f"{cls}\t{script}\t{n}\t{name}")
    if len(binaries) > 1:
        sys.exit("the lanes are of different builds: they are no result for one candidate")
    sys.exit(bad)


if __name__ == "__main__":
    main()
