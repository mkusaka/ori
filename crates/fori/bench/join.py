"""Resample whole jobs, then their pairs. Share machine draws across operations."""

import argparse, json, random, statistics as stats
from collections import defaultdict
from html import escape
from pathlib import Path


def ratio(row, metric="wall_ns"):
    return [p["a"][metric] / p["b"][metric] for p in row["pairs"] if p["b"][metric]]


def verdict(samples):
    ordered = sorted(samples)
    lo, hi = (ordered[int(q * len(ordered))] for q in (0.025, 0.975))
    return f"{lo:.3f}–{hi:.3f}", (
        "faster" if lo > 1 else "slower" if hi < 1 else "undecided"
    )


def cell(text):
    return (
        escape(" ".join(text.split()), quote=False)
        .replace("|", "&#124;")
        .replace("`", "&#96;")
    )


def metrics(rows):
    for key, scale in [("wall_ns", 1e-6), ("cpu_s", 1000), ("rss_bytes", 1 / 2**20)]:
        for side in "ab":
            yield stats.median(p[side][key] * scale for r in rows for p in r["pairs"])


def show(name, point, boot, values, note=""):
    interval, result = verdict(boot)
    fields = "|".join(f"{v:.3f}" for v in values)
    print(f"|{name}|{point:.3f}|{interval}|{fields}|{result} {note}|")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("files", type=Path, nargs="+")
    args = parser.parse_args()
    jobs = [{r["name"]: r for r in json.loads(f.read_text())} for f in args.files]
    n = len(jobs)
    rng = random.Random(42)
    # Separate shards can finish independently. Reuse a draw only for rows
    # measured on exactly the same machines, not across unrelated shards.
    panels = {}
    print(
        f"{n} job(s). Git / fori wall ratio (>1 wins); geometric means of measured rows only. Times and peaks are medians per operation.\n"
    )
    print(
        "|group or operation|×|95% low–high|Git ms|fori ms|Git CPU ms|fori CPU ms|Git peak MiB|fori peak MiB|result|\n|---|---:|---|---:|---:|---:|---:|---:|---:|---|"
    )
    groups = defaultdict(list)
    missing = defaultdict(int)
    failed = []
    for name in sorted(set().union(*jobs)):
        panel = tuple(i for i, j in enumerate(jobs) if name in j)
        rows = [jobs[i][name] for i in panel]
        row = rows[0]
        group = (
            row["group"] + " / " + row["reference"] + (" / cold" if row["cold"] else "")
        )
        errors = {
            r["state"] + ": " + (r.get("error") or "reason not recorded")
            for r in rows
            if r["state"] != "ok"
        }
        if len(rows) != n:
            name += f" ({len(rows)} {'job' if len(rows)==1 else 'jobs'})"
        if errors:
            missing[group] += 1
            failed.append((name, cell("; ".join(sorted(errors)))))
            continue
        if panel not in panels:
            panels[panel] = [
                rng.choices(range(len(rows)), k=len(rows)) for _ in range(2000)
            ]
        data = [ratio(r) for r in rows]
        point = stats.median(sum(data, []))
        boot = [
            stats.median(
                x for i in indices for x in rng.choices(data[i], k=len(data[i]))
            )
            for indices in panels[panel]
        ]
        groups[group].append((name, point, boot, list(metrics(rows))))
    for group in sorted(groups.keys() | missing.keys()):
        if not groups[group]:
            print(f"|**{group}**|—|—|—|—|—|—|—|—|no valid results|")
            continue
        _, points, boots, values = zip(*groups[group])
        note = f"(partial: {missing[group]} excluded)" if missing[group] else ""
        show(
            f"**{group}**",
            stats.geometric_mean(points),
            [stats.geometric_mean(b) for b in zip(*boots)],
            [stats.geometric_mean(v) if min(v) > 0 else 0 for v in zip(*values)],
            note,
        )
    print("|**Slowest ten by ratio**||||||||||")
    operations = sorted((x for g in groups.values() for x in g), key=lambda x: x[1])
    for op in operations[:10]:
        show(*op)
    for name, reason in failed:
        print(f"|{name}|—|—|—|—|—|—|—|—|{reason}|")
    if len(operations) > 10:
        print("\n<details><summary>Remaining operations</summary>\n")
        print(
            "|operation|×|95%|Git ms|fori ms|Git CPU ms|fori CPU ms|Git peak MiB|fori peak MiB|result|\n|---|---:|---|---:|---:|---:|---:|---:|---:|---|"
        )
        for op in operations[10:]:
            show(*op)
        print("\n</details>")


if __name__ == "__main__":
    main()
