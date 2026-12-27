#!/usr/bin/env python3
"""Whether each case of a share has one result, and whether the shares together are the whole.

usage: count.py STEP K/N DIR SEEDS                    after a share, with its records in DIR; writes DIR/count.tsv
       count.py --total all|STEP DIR                    after all shares, with their count.tsv somewhere below DIR

count.tsv has: step, K/N, cases of the share, cases of the whole, results. The numbers of cases come from the lists, not from the results. A case is
a line of compat/diff with one variant, a case of the fuzzer, a part of compat/faults, a script of compat/state, a script of the official
tests in one lane, or a test of compat/manifest/tty.tsv in one lane.
"""
import json, os, sys
from pathlib import Path

COMPAT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(COMPAT / "linux"), str(COMPAT / "fuzz")]
sys.dont_write_bytecode = True
import plan, share


def count(step, part, out, seeds):
    k, n = map(int, part.split("/"))
    if step == "official":
        rows = [line.split("\t") for line in (out / "lanes.tsv").read_text().splitlines()]
        whole, mine = list(share.official()), json.loads((out / "scripts.json").read_text())
        cases, total = 4 * len(mine), 4 * len(whole)
        found = [r for r in rows if r[2] == "recorded"]
        right = sorted(mine) == sorted(share.shares(whole, n)[k - 1]) and len(found) == cases
    elif step == "fuzz":
        import fuzz
        first, last = map(int, seeds.split("-"))
        whole = fuzz.all_cases(list(fuzz.TARGETS), first, last)
        mine, found = whole[k - 1::n], [line.split("\t")[0] for line in (out / "results.tsv").read_text().splitlines()]
        cases, total = len(mine), len(whole)
        right = sorted(found) == sorted(mine)
    elif step in ("faults", "listing"):
        plan = json.loads((out / "results/parts.json").read_text())
        found = {r["part"] for r in map(json.loads, open(out / "results/results.jsonl")) if r["kind"] == "part"}
        cases, total = len(plan["parts"]), plan["of"]
        right = found == set(plan["parts"])
    elif step == "state":
        whole = list(share.state_macos())
        mine, recorded = share.shares(whole, n)[k - 1], Path(os.environ["ORI_WORK"]) / "state"
        found = [s for s in mine if any(d.is_dir() and (d / "done").exists() and not (d / "cut").exists() for d in recorded.glob(f"full*/sha1-files/{s[:-3]}"))]
        cases, total = len(mine), len(whole)
        right = found == mine
    elif step == "tty":
        tests = sum(line[0] != "#" for line in open(COMPAT / "manifest/tty.tsv"))
        lanes = list(json.loads((COMPAT / "harness/lanes.json").read_text()))
        cases, total = tests * len(lanes[k - 1::n]), tests * len(lanes)
        rows = [line.split("\t") for line in (out / "results.tsv").read_text().splitlines()]
        found = [r for r in rows if r[3] == "tty" and not any(s == "-" or s.startswith("skip") for s in r[4:6])]
        right = len(found) == cases
    else:
        sizes = dict(share.diff())
        cases, total = sum(sizes[name] for name in share.shares(share.diff(), n)[k - 1]), sum(sizes.values())
        # A line that is in a file twice is one case; an interrupted run may have a result again.
        found = {(r["case"], r["variant"], r["line"]) for r in map(json.loads, open(out / "results/results.jsonl"))}
        right = len(found) == cases
    (out / "count.tsv").write_text(f"{step}\t{part}\t{cases}\t{total}\t{len(found)}\n")
    print(f"{step} {part}: {len(found)} results for {cases} cases of {total}{'' if right else ': NOT EACH CASE HAS ONE'}")
    return not right


def total(step, top):
    """Whether each step has all its shares (plan.py), and their cases and results add up to the whole."""
    rows, wrong = [f.read_text().split() for f in top.rglob("count.tsv")], False
    for name, n in plan.SHARES.items():
        if name not in ([s for s in plan.SHARES if s != "official"] if step == "all" else [step]):
            continue
        mine = [r for r in rows if r[0] == name]
        shares, wholes = sorted(r[1] for r in mine), {int(r[3]) for r in mine}
        cases, results = sum(int(r[2]) for r in mine), sum(int(r[4]) for r in mine)
        right = shares == sorted(f"{k}/{n}" for k in range(1, n + 1)) and wholes == {cases} == {results}
        wrong |= not right
        print(f"{name}: {len(mine)} of {n} shares, {cases} cases, {results} results, the whole has {' or '.join(map(str, wholes)) or 'none'}: {'complete' if right else 'NOT COMPLETE'}")
    return wrong


if __name__ == "__main__":
    if sys.argv[1:2] == ["--total"]:
        sys.exit(total(sys.argv[2], Path(sys.argv[3])))
    step, part, out, seeds = sys.argv[1:]
    sys.exit(count(step, part, Path(out), seeds))
