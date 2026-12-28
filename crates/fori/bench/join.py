"""Resample the same jobs across operations to retain machine effects."""

import argparse, json, math, random, statistics as stats
from collections import defaultdict
from pathlib import Path


def ratio(row, metric="wall_ns"):
    return [p["a"][metric] / p["b"][metric] for p in row["pairs"] if p["b"][metric]]


def verdict(samples):
    lo, hi = (
        sorted(samples)[int(0.025 * len(samples))],
        sorted(samples)[int(0.975 * len(samples))],
    )
    return f"{lo:.3f}–{hi:.3f}", (
        "faster" if lo > 1 else "slower" if hi < 1 else "undecided"
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("files", type=Path, nargs="+")
    args = parser.parse_args()
    if len(args.files) < 5:
        parser.error("need at least five jobs")
    jobs = [{r["name"]: r for r in json.loads(f.read_text())} for f in args.files]
    if not all(j.keys() == jobs[0].keys() for j in jobs):
        parser.error("different workloads")
    rng = random.Random(42)
    n = len(jobs)
    draws = [rng.choices(range(n), k=n) for _ in range(2000)]
    print(
        "|operation or group|wall ×|95%|CPU ×|RSS ×|result|\n|---|---:|---|---:|---:|---|"
    )
    groups = defaultdict(list)
    failed = {}
    for name, row in jobs[0].items():
        group = (
            row["group"] + " / " + row["reference"] + (" / cold" if row["cold"] else "")
        )
        rows = [j[name] for j in jobs]
        states = {r["state"] for r in rows}
        if states != {"ok"}:
            state = "invalid" if "invalid" in states else "not supported"
            print(f"|{name}|—|—|—|—|{state}|")
            failed[group] = state
            continue
        data = [ratio(r) for r in rows]
        point = stats.median(sum(data, []))
        boot = [
            stats.median(
                x for i in indices for x in rng.choices(data[i], k=len(data[i]))
            )
            for indices in draws
        ]
        groups[group].append((point, boot))
        interval, result = verdict(boot)
        extra = []
        for metric in ("cpu_s", "rss_bytes"):
            values = [x for r in rows for x in ratio(r, metric)]
            extra.append(f"{stats.median(values):.3f}" if values else "—")
        print(f"|{name}|{point:.3f}|{interval}|{extra[0]}|{extra[1]}|{result}|")
    for group in sorted(groups.keys() | failed.keys()):
        if group in failed:
            print(f"|**{group}**|—|—|—|—|{failed[group]}|")
            continue
        points, boots = zip(*groups[group])
        interval, result = verdict([stats.geometric_mean(b) for b in zip(*boots)])
        print(
            f"|**{group}**|{stats.geometric_mean(points):.3f}|{interval}|—|—|{result}|"
        )


if __name__ == "__main__":
    main()
