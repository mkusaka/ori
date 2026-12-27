#!/usr/bin/env python3
"""Whether each case of a share has one result, and whether the shares together are the whole.

usage: count.py STEP K/N DIR SEEDS                    after a share, with its records in DIR; writes DIR/count.tsv
       count.py --total DIR...                          the count.tsv of all shares of one step

count.tsv has: step, K/N, cases of the share, cases of the whole, results. The numbers of cases come from the lists, not from the results. A case is
a line of compat/diff with one variant, a case of the fuzzer, a part of compat/faults, or a script of compat/state.
"""
import json, os, sys
from pathlib import Path

COMPAT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(COMPAT / "linux"), str(COMPAT / "fuzz")]
sys.dont_write_bytecode = True
import share


def count(step, part, out, seeds):
    k, n = map(int, part.split("/"))
    if step == "fuzz":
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
    else:
        sizes = dict(share.diff())
        cases, total = sum(sizes[name] for name in share.shares(share.diff(), n)[k - 1]), sum(sizes.values())
        # A line that is in a file twice is one case; an interrupted run may have a result again.
        found = {(r["case"], r["variant"], r["line"]) for r in map(json.loads, open(out / "results/results.jsonl"))}
        right = len(found) == cases
    (out / "count.tsv").write_text(f"{step}\t{part}\t{cases}\t{total}\t{len(found)}\n")
    print(f"{step} {part}: {len(found)} results for {cases} cases of {total}{'' if right else ': NOT EACH CASE HAS ONE'}")
    return not right


def total(files):
    rows = [Path(f, "count.tsv").read_text().split() for f in files]
    steps, n = {r[0] for r in rows}, {r[1].split("/")[1] for r in rows}
    wholes, shares = {int(r[3]) for r in rows}, sorted(int(r[1].split("/")[0]) for r in rows)
    cases, results = sum(int(r[2]) for r in rows), sum(int(r[4]) for r in rows)
    right = len(steps) == len(n) == len(wholes) == 1 and shares == list(range(1, int(*n) + 1)) and {cases, results} == wholes
    print(f"{' '.join(steps)}: {len(rows)} shares, {cases} cases, {results} results, the whole has {wholes}: {'complete' if right else 'NOT COMPLETE'}")
    return not right


if __name__ == "__main__":
    if sys.argv[1:2] == ["--total"]:
        sys.exit(total(sys.argv[2:]))
    step, part, out, seeds = sys.argv[1:]
    sys.exit(count(step, part, Path(out), seeds))
