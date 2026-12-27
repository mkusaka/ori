#!/usr/bin/env python3
"""Runs the tests that need a terminal with upstream Git and with ori on macOS, where upstream skips them, and compares them.

usage: terminal.py [--share K/N] [--jobs N] [--ori-dir DIR] [--out DIR] [--timeout SECONDS] [--label NAME] [--again N] [SCRIPT-GLOB]...

run.py --with-tty runs all scripts that have such tests, in each lane of the share, once with either program; tty.patch is
what it changes in the tests, for both. The records are in runs/NAME-upstream and runs/NAME-ori below $ORI_WORK.

DIR/results.tsv has a line for each test of these scripts: lane, script, number, "tty" or "other", upstream's result, that of ori, title.
"tty" are the tests of ../manifest/tty.tsv, which count. A test has no result ("-") if its script reached the time limit
before it, or was cut otherwise. If a result differs, its script runs again with both, N times (3), and the results of all runs
are in DIR/again.tsv, which tells whether upstream varies by itself; the difference stays one. The exit status is 1 if a result differs, if a script did not end, or if a test of tty.tsv did not run with both.
"""
import argparse, collections, json, os, subprocess, sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import report

HERE = Path(__file__).resolve().parent


def needing():
    """The identities of the tests that count, as those of report.py."""
    rows = [line.split("\t", 2) for line in (report.MANIFEST / "tty.tsv").read_text().splitlines() if line and line[0] != "#"]
    titles = collections.defaultdict(list)
    for script, _, title in rows:
        titles[script].append(title)
    return {identity for script, names in titles.items() for identity in report.numbered(script, names)}


def results(label, lane):
    """Each test with its number and result, and what is wrong with whole scripts."""
    tests, wrong = {}, []
    for record in map(json.loads, (report.RUNS / label / lane / "results.jsonl").open()):
        script = record["script"]
        if record.get("events_lost"):
            wrong.append(f"{script}: {report.events.LOST}")
            continue
        for name in ("timeout", "bail", "skip_all", "unported"):
            if record.get(name):
                wrong.append(f"{script}: {name} {record[name]}")
        if not record["skip_all"] and record["plan"] != len(record["tests"]):
            wrong.append(f"{script}: {len(record['tests'])} tests, planned {record['plan']}")
        for identity, test in zip(report.numbered(script, map(report.title, record["tests"])), record["tests"]):
            status = "unported" if test.get("unported") else test["status"]
            if status == "skip":
                status += f" ({test.get('reason', '').rpartition(' (missing ')[2].rstrip(')')})"
            tests[identity] = test["n"], status
    return tests, wrong


def run(impl, lane, label, a, tests):
    subprocess.run([sys.executable, HERE / "run.py", "--impl", impl, "--label", f"{label}-{impl}", "--lane", lane, "--with-tty",
                    "--jobs", a.jobs, "--timeout", a.timeout, *(["--ori-dir", a.ori_dir] if a.ori_dir and impl == "ori" else []), *tests], check=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--share", default="1/1", help="the K-th of N shares of the lanes")
    ap.add_argument("--jobs", default=str(os.cpu_count()))
    ap.add_argument("--timeout", default="1800")
    ap.add_argument("--ori-dir")
    ap.add_argument("--out", type=Path)
    ap.add_argument("--label", default="tty")
    ap.add_argument("--again", type=int, default=3)
    ap.add_argument("tests", nargs="*")
    a = ap.parse_args()
    k, n = map(int, a.share.split("/"))
    lanes = report.LANES[k - 1::n]
    if not 1 <= k <= n or not lanes:
        sys.exit(f"{a.share}: not a share of {len(report.LANES)} lanes")
    out = a.out or report.RUNS / f"{a.label}-compared"
    out.mkdir(parents=True, exist_ok=True)
    needed, bad, lines, again = needing(), False, [], []
    if a.tests:
        needed = {i for i in needed if any(Path(i[0]).match(g.rstrip("*") + "*") for g in a.tests)}
    for lane in lanes:
        for impl in ("upstream", "ori"):
            print(f"== {lane}, {impl}", flush=True)
            run(impl, lane, a.label, a, a.tests)
        (up, wrong_up), (ori, wrong_ori) = results(f"{a.label}-upstream", lane), results(f"{a.label}-ori", lane)
        bad |= bool(wrong_up or wrong_ori)
        for impl, wrong in ("upstream", wrong_up), ("ori", wrong_ori):
            print(*(f"{impl}\t{w}" for w in wrong), sep="\n", end="\n" if wrong else "")
        counts, differing = collections.Counter(), {}
        for identity in sorted(needed | up.keys() | ori.keys(), key=lambda i: (i[0], (up.get(i) or ori.get(i) or (0,))[0], i)):
            (number, first), (_, second) = up.get(identity, (0, "-")), ori.get(identity, (0, "-"))
            kind = "tty" if identity in needed else "other"
            ran = not any(s == "-" or s.startswith("skip") for s in (first, second))
            lost = "-" in (first, second)
            result = "not run" if lost else "different" if first != second else "equal" if ran else "not run"
            counts[kind, result] += 1
            if result == "different":
                differing[identity] = {"upstream": [first], "ori": [second]}
            if lost or result == "different" or kind == "tty" and not ran:
                bad = True
                print(f"{lane}\t{identity[0]}\t{number}\t{kind}\t{first}\t{second}\t{identity[1]}")
            lines.append(f"{lane}\t{identity[0]}\t{number}\t{kind}\t{first}\t{second}\t{identity[1]}\n")
        for kind in "tty", "other":
            print(f"{lane}, {kind}: " + ", ".join(f"{counts[kind, r]} {r}" for r in ("equal", "different", "not run")), flush=True)
        for i in range(1, a.again + 1 if differing else 1):
            for impl in ("upstream", "ori"):
                label = f"{a.label}-again{i}"
                run(impl, lane, label, a, sorted({script for script, _, _ in differing}))
                tests, _ = results(f"{label}-{impl}", lane)
                for identity, found in differing.items():
                    found[impl].append(tests.get(identity, (0, "-"))[1])
        for (script, title, _), found in differing.items():
            again.append("\t".join([lane, script, *(f"{impl}: {', '.join(found[impl])}" for impl in found), title]) + "\n")
            print("again\t" + again[-1], end="", flush=True)
    (out / "again.tsv").write_text("".join(again))
    (out / "results.tsv").write_text("".join(lines))
    sys.exit(bad)


if __name__ == "__main__":
    main()
