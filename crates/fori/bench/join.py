"""Resample whole jobs, then their pairs. Share machine draws across operations."""

import argparse, io, json, random, re, statistics as stats, subprocess as sp, zipfile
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


def estimate(rows, panel, panels, rng):
    if panel not in panels:
        panels[panel] = [rng.choices(range(len(rows)), k=len(rows)) for _ in range(2000)]
    data = [ratio(r) for r in rows]
    point = stats.median(sum(data, []))
    boot = [
        stats.median(x for i in indices for x in rng.choices(data[i], k=len(data[i])))
        for indices in panels[panel]
    ]
    return point, boot


def artifacts(commit):
    def pages(path, key):
        data = sp.check_output([
            "gh", "api", "--paginate", "--slurp", "repos/{owner}/{repo}/actions/" + path
        ])
        for page in json.loads(data):
            yield from page[key]

    seen = set()
    for run in pages(f"runs?head_sha={commit}&per_page=100", "workflow_runs"):
        if run["head_sha"] != commit:
            raise ValueError("unexpected workflow commit")
        workflow = Path(run["path"]).name
        if workflow not in ("fori-bench.yml", "fori-upkeep.yml"):
            continue
        for item in pages(f"runs/{run['id']}/artifacts?per_page=100", "artifacts"):
            name = item["name"]
            if workflow == "fori-bench.yml" and name.startswith("raw-"):
                platform = name.split("-")[1]
            elif workflow == "fori-upkeep.yml" and name.startswith("sample-"):
                mac = run["head_branch"].startswith("fori-ci/upkeep-mac-")
                platform = "macos" if mac else "ubuntu"
            else:
                continue
            if item["id"] in seen:
                continue
            seen.add(item["id"])
            if item["expired"]:
                print(f"Expired: {item['id']}")
                continue
            if item["workflow_run"]["head_sha"] != commit:
                raise ValueError("unexpected sample commit")
            data = sp.check_output([
                "gh", "api", f"repos/{{owner}}/{{repo}}/actions/artifacts/{item['id']}/zip"
            ])
            with zipfile.ZipFile(io.BytesIO(data)) as archive:
                if "samples.json" not in archive.namelist():
                    print(f"Missing samples.json: {item['id']}")
                    continue
                yield platform, item["id"], json.loads(archive.read("samples.json"))


def required():
    import bench, shards

    # Only DESIGN operations count. In particular, pack plumbing is not gc.
    extra = {"rev-list-count", "tag", "symbolic-ref", "show-ref", "config-get",
             "pack", "pack-objects", "revert"}
    groups = {label: group for group, label, *_ in bench.OPS}
    expected = defaultdict(list)
    for shard in shards.plan("bench", ""):
        for op in shard["ops"].split():
            if op not in extra and not op.endswith("-uptodate"):
                expected[groups[op]].append(f"{shard['size']}/{op}")
    expected["Upkeep"] = [
        f"{size}/{op}" for size in ("small", "go", "linux") for op in ("gc", "repack", "commit-graph")
    ]
    return expected


def gate(names, jobs, upkeep=False):
    panels, rng = {}, random.Random(42)
    points, boots, missing, slow = [], [], [], []
    measured = set()
    for name in sorted(names):
        panel = tuple(i for i, job in enumerate(jobs) if name in job)
        rows = [jobs[i][name] for i in panel]
        if not rows or any(
            r["state"] != "ok" or len(r.get("pairs", [])) < 20
            or any(p[s]["wall_ns"] <= 0 for p in r["pairs"] for s in "ab")
            or (r.get('group') == 'Network' and any(
                p[s].get('server_ns', -1) <= 0 and not (
                    name in ('small/clone-local', 'go-200/clone-local') and s == 'b'
                    and p[s].get('server_calls') == 0 and p[s].get('server_ns') == 0
                ) for p in r['pairs'] for s in 'ab'))
            or (upkeep and not (r.get("size_ok") and r.get("memory_ok")))
            for r in rows
        ):
            missing.append(name + (" (invalid)" if rows else ""))
            continue
        measured.add(name)
        if len(rows) < 5:
            missing.append(f"{name} ({len(rows)}/5)")
        point, boot = estimate(rows, panel, panels, rng)
        points.append(point)
        boots.append(boot)
        if point < 0.95:
            slow.append(f"{name} {point:.4f}")
    if not points:
        return "—", "—", "INCOMPLETE", missing, slow, measured
    means = sorted(stats.geometric_mean(b) for b in zip(*boots))
    lower = means[int(0.025 * len(means))]
    result = "INCOMPLETE" if missing else "FAIL" if slow or lower < 1.2 else "PASS"
    interval = verdict(means)[0] + (" (below 1.2)" if lower < 1.2 else "")
    return f"{stats.geometric_mean(points):.4f}", interval, result, missing, slow, measured


def design(commit):
    jobs = defaultdict(list)
    for platform, artifact, rows in artifacts(commit):
        print(f"Sample {artifact}: {platform}, {len(rows)} rows")
        split = defaultdict(dict)
        for row in rows:
            size, op, *_ = row["name"].split("/")
            ref = row["reference"]
            if ref == "files":
                ref = "plain"
            if not ref.startswith(("sha1-", "sha256-")):
                ref = "sha1-files-" + ref
            if row["cold"]:
                ref += "-cold"
            name = size + "/" + op
            if name in split[ref]:
                raise ValueError(f"duplicate {ref} {name} in {artifact}")
            split[ref][name] = row
        for ref, job in split.items():
            jobs[platform, ref].append(job)
    expected = required()
    results = defaultdict(set)
    linux = {}
    shared = []
    print(f"\n## {commit} — incomplete intervals are descriptive only")
    print("|OS / storage / reference|Group|×|95%|Verdict|Missing or invalid|Below 0.95|")
    print("|---|---|---:|---|---|---|---|")
    for platform in ("ubuntu", "macos"):
        for algo in ("sha1", "sha256"):
            for refs in ("files", "reftable"):
                controls = ["plain", "untrackedCache", "watcher", "paced"]
                if platform == "ubuntu":
                    controls.extend(("plain-cold", "untrackedCache-cold"))
                for control in controls:
                    key = f"{algo}-{refs}-{control}"
                    for group, names in expected.items():
                        if control == 'paced':
                            names = [n for n in names if '-ssh' in n]
                        elif not control.startswith("plain"):
                            names = [n for n in names if ("/status-" in n and group == "Looking") or n.endswith("/add-all")]
                        if control.endswith("-cold"):
                            names = [n for n in names if n.endswith(("/head", "/status-clean"))]
                        if not names:
                            continue
                        point, ci, result, missing, slow, measured = gate(names, jobs[platform, key], group == "Upkeep")
                        if platform == "ubuntu":
                            linux[key, group] = measured
                        else:
                            both = linux[key, group] & measured
                            shared.append((key, group, len(names), both))
                        results[group].add(result)
                        print(f"|{platform} / {key}|{group}|{point}|{ci}|{result}|{', '.join(missing)}|{', '.join(slow)}|")
    print("\nValid measurements on both systems (not necessarily five jobs; cold is Linux-only):")
    print("|Storage / reference|Group|Both / required|Rows on both|")
    print("|---|---|---:|---|")
    for key, group, total, both in shared:
        print(f"|{key}|{group}|{len(both)}/{total}|{', '.join(sorted(both)) or '—'}|")
    print("\nAcross panels:")
    for group, states in results.items():
        result = "FAIL" if "FAIL" in states else "INCOMPLETE" if "INCOMPLETE" in states else "PASS"
        print(f"- {group}: {result}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--design", metavar="COMMIT", help="read this commit's sample artifacts via gh")
    parser.add_argument("files", type=Path, nargs="*")
    args = parser.parse_args()
    if args.design is not None:
        if args.files or not re.fullmatch("[0-9a-f]{40}", args.design):
            parser.error("--design requires one full commit SHA and no files")
        return design(args.design)
    if not args.files:
        parser.error("supply sample files or --design COMMIT")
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
        point, boot = estimate(rows, panel, panels, rng)
        groups[group].append((name, point, boot, list(metrics(rows))))
        if all('server_ns' in p[s] for r in rows for p in r['pairs'] for s in 'ab'):
            values = [stats.median(p[s]['server_ns'] for r in rows for p in r['pairs']) / 1e6 for s in 'ab']
            print(f'|{name} server (included)|—|—|{values[0]:.3f}|{values[1]:.3f}|—|—|—|—|service wall ms|')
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
