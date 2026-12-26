#!/usr/bin/env python3
"""Writes the fixed list of upstream tests from runs of upstream Git.

usage: generate.py OS-NAME 

Needs the runs "upstream" (all lanes) and "subject" (compat/harness/run.py
--trace-subject). The result is committed and is the denominator for all later
runs of ori: it must not be generated again to fit them.

Columns: script, number, class, upstream's result for each lane, title.

Classes:
  behavior  starts Git; counts
  setup     starts Git, but the title says that it only prepares later tests;
            counts, and is reported separately
  observer  only upstream's test-tool or the shell library runs: the test does
            not start Git and calls test-tool, or no test of the script starts
            Git. It says nothing about ori and does not count. Other tests that
            do not start Git count, as they check what Git did before
  excluded  out of scope, see scope.tsv

Results: p pass, k known breakage (upstream expects the failure), f failure,
s skipped for a missing prerequisite, - no such test in this lane.
"""
import argparse, fnmatch, hashlib, json, re, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import local

HERE = Path(__file__).resolve().parent
RUNS = HERE.parents[1] / ".work" / "runs"
LANES = list(json.loads((HERE.parent / "harness" / "lanes.json").read_text()))
CODES = {"pass": "p", "known-breakage": "k", "fixed-breakage": "k", "fail": "f", "skip": "s"}
SETUP = re.compile(r"^(?:\W*)(?:initial |basic |further |more |common |test |another |repo(?:sitory)? )?"
                   r"(?:set[ -]?up|prepare|preparation)\b", re.I)


def load(label, lane):
    path = RUNS / label / lane / "results.jsonl"
    records = {r["script"]: r for r in map(json.loads, path.open())}
    # The tests that did not run would be missing in the denominator. (The trace
    # hides some results behind output without a newline; those tests count.)
    for r in records.values():
        failed = any(test["status"] == "fail" for test in r["tests"])
        lost = r["plan"] != len(r["tests"]) and not r["skip_all"]
        if r["timeout"] or r["bail"] or r["exit"] and not failed or lost and label == "upstream":
            sys.exit(f"{label}, {lane}: {r['script']} did not end: run it again first")
    return records


def title(test):
    # The title of a skipped test is in the reason. Some titles have the directory of the run: not that of this machine.
    if test["status"] == "skip":
        name = re.sub(r" \(missing .*\)$", "", test.get("reason", ""))
    else:
        name = test["title"]
    return local.clean(name.strip().encode()).decode()


def calls_test_tool(script):
    """The numbers of the tests whose code or output mentions test-tool."""
    found, current = set(), None
    text = (RUNS / "subject" / "sha1-files" / "tap" / (script[:-3] + ".tap")).read_text(errors="replace")
    for line in text.splitlines():
        m = re.match(r"^(?:expecting success|checking known breakage) of \d+\.(\d+) ", line)
        if m:
            current = int(m[1])
        elif current and "test-tool" in line:
            found.add(current)
    return found


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("os")
    args = ap.parse_args()
    scope = [line.split("\t") for line in (HERE / "scope.tsv").read_text().splitlines() if not line.startswith("#")]
    observers = set()
    for script, record in load("subject", "sha1-files").items():
        test_tool = calls_test_tool(script)
        for test in record["tests"]:
            unused = not record["subject"] or test["n"] in test_tool and test["n"] not in record["subject"]
            if unused and test["status"] != "skip":
                observers.add((script, test["n"], title(test)))
    rows, skipped = {}, {}
    for i, lane in enumerate(LANES):
        for script, record in load("upstream", lane).items():
            if record["skip_all"]:
                skipped.setdefault((script, record["skip_all"]), ["-"] * len(LANES))[i] = "s"
            for test in record["tests"]:
                key = script, test["n"], title(test)
                rows.setdefault(key, ["-"] * len(LANES))[i] = CODES[test["status"]]
    lines = []
    for (script, n, name), results in sorted(rows.items()):
        if any(fnmatch.fnmatch(script, glob) for glob, _ in scope):
            kind = "excluded"
        # Tests that the trace does not know count.
        elif (script, n, name) in observers:
            kind = "observer"
        else:
            kind = "setup" if SETUP.match(name) else "behavior"
        lines.append("\t".join([script, str(n), kind, "".join(results), name]))
    for (script, reason), results in sorted(skipped.items()):
        kind = "excluded" if any(fnmatch.fnmatch(script, glob) for glob, _ in scope) else "behavior"
        lines.append("\t".join([script, "0", kind, "".join(results), f"(whole script) {reason}"]))
    header = [f"# upstream v2.98.0 on {args.os}; lanes: {' '.join(LANES)}", "# script\tnumber\tclass\tresults\ttitle"]
    text = "\n".join(header + lines) + "\n"
    path = HERE / f"{args.os}.tsv"
    path.write_text(text)
    print(path, len(lines), hashlib.sha256(text.encode()).hexdigest())
    for i, lane in enumerate(LANES):
        count = {}
        for line in lines:
            _, _, kind, results, _ = line.split("\t", 4)
            if results[i] != "-":
                count[kind, results[i]] = count.get((kind, results[i]), 0) + 1
        print(lane, " ".join(f"{k}:{r}={n}" for (k, r), n in sorted(count.items())))
    # They do not count for ori, so each must be a failure of upstream and not of the machine.
    for line in lines:
        if "f" in line.split("\t", 4)[3]:
            print("upstream fails; check by running it alone:", line)


main()
