"""Resample whole jobs, then their pairs. Share machine draws across operations."""

import argparse, io, json, math, random, re, statistics as stats, subprocess as sp, zipfile
from collections import defaultdict
from html import escape
from pathlib import Path


def machine(rows):
    """Check one replica, including copies of its unscored Git/Git control."""
    hosts = [r.get('host', {}) for r in rows]
    if not hosts:
        raise ValueError('empty replica')
    host = hosts[0]
    cpu = host.get('cpu')
    if any(h.get('cpu') != cpu or h.get('arm_sample') != host.get('arm_sample')
           or ('arm_sample' in h) != ('arm_sample' in host) for h in hosts):
        raise ValueError('inconsistent CPU or control within replica')
    if cpu is not None and (not isinstance(cpu, str) or not cpu.strip() or not cpu.isprintable()):
        raise ValueError('invalid CPU model')
    if 'arm_sample' not in host:
        return cpu, None, None
    if not cpu or cpu in ('unknown', 'aarch64'):
        raise ValueError('invalid ARM sample')
    # Equal copies can still have invalid types: True compares equal to 1.
    for h in hosts:
        check_arm_sample(h['arm_sample'])
    sample = host['arm_sample']
    return cpu, sample['cores'], sample['source']


def check_arm_sample(sample):
    if not isinstance(sample, dict):
        raise ValueError('invalid ARM sample')
    cores, source, pairs = sample.get('cores'), sample.get('source'), sample.get('version_ns')
    if (type(cores) is not int or cores <= 0 or source not in ('hosted', 'pool')
            or not isinstance(sample.get('git_sha256'), str) or not re.fullmatch('[0-9a-f]{64}', sample['git_sha256'])
            or not isinstance(pairs, list) or len(pairs) != 20
            or any(not isinstance(p, list) or len(p) != 2 or any(
                type(t) not in (float, int) or not 0 < t < 2**63 or t != int(t) for t in p) for p in pairs)):
        raise ValueError('invalid ARM Git/Git control')


def machine_name(key):
    cpu, cores, source = key
    return f'{cpu} / {cores} logical cores / {source}' if source else cpu


def spread(sample):
    # Symmetric distance from parity: exchanging Git arms cannot hide noise.
    ratios = [a / b for a, b in sample['version_ns']]
    errors = sorted(max(r, 1 / r) - 1 for r in ratios)
    return stats.median(ratios), stats.median(errors), errors[18]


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
        # Diagnostic schedules are not additional DESIGN replicas.
        if workflow == 'fori-bench.yml' and (run.get('head_branch') or '').startswith(
                ('fori-ci/bench-push-', 'fori-ci/bench-age-', 'fori-ci/bench-groups-hour-')):
            continue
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


def design_operations():
    return {group: {name.split('/')[1] for name in names} for group, names in required().items()}


def cache_verified(row):
    if row.get('reference', '').split('-')[-1] != 'untrackedCache':
        return True
    try:
        prime, reuse = (row['cache_probe'][step]['opendir'] for step in ('prime', 'reuse'))
    except (KeyError, TypeError):
        return False
    # Trace2 encodes counts as decimal strings, not necessarily JSON numbers.
    return (str(prime).isdecimal() and str(reuse).isdecimal() and int(reuse) < int(prime))


def valid_service_split(arm):
    # Earlier jobs recorded only aggregate service time. Never infer the split.
    if 'before_server_ns' not in arm and 'after_server_ns' not in arm:
        return True
    before, after = arm.get('before_server_ns'), arm.get('after_server_ns')
    return (arm.get('server_calls') == 1 and arm.get('server_ns', 0) > 0
            and type(before) is int and type(after) is int and min(before, after) >= 0
            and before + arm['server_ns'] + after == arm['wall_ns'])


def service_observed(name, side, arm):
    if not valid_service_split(arm):
        return False
    if arm.get('server_ns', -1) > 0:
        calls = arm.get('server_calls', 1)
        return calls > 1 or (calls == 1 and arm['server_ns'] <= arm['wall_ns'])
    return (name in ('small/clone-local', 'go-200/clone-local') and side == 'b'
            and arm.get('server_calls') == 0 and arm.get('server_ns') == 0)


def gate(names, jobs, upkeep=False):
    if len({machine(job.values()) for job in jobs if job.keys() & names}) > 1:
        raise ValueError('cannot certify a group across different machines')
    panels, rng = {}, random.Random(42)
    points, boots, missing, slow = [], [], [], []
    measured = set()
    for name in sorted(names):
        panel = tuple(i for i, job in enumerate(jobs) if name in job)
        rows = [jobs[i][name] for i in panel]
        if not rows or any(
            r["state"] != "ok" or not cache_verified(r) or len(r.get("pairs", [])) < 20
            or any(p[s]["wall_ns"] <= 0 for p in r["pairs"] for s in "ab")
            or (r.get('group') == 'Network' and any(
                not service_observed(name, s, p[s]) for p in r['pairs'] for s in 'ab'))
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


def read_archive(path, member):
    with zipfile.ZipFile(path) as archive:
        if archive.namelist().count(member) != 1:
            raise ValueError(f'expected one {member} per job archive')
        with archive.open(member) as stream:
            raw = stream.read(16 << 20)
            if stream.read(1):
                raise ValueError('sample archive exceeds 16 MiB')
            return raw


def load_jobs(files):
    jobs, seen, metadata = [], set(), {}
    for path in files:
        st = path.stat()
        identity = st.st_dev, st.st_ino
        if identity in seen:
            raise ValueError('duplicate sample job')
        seen.add(identity)
        raw = read_archive(path, 'samples.json') if path.suffix == '.zip' else path.read_bytes()
        job = {}
        for row in json.loads(raw):
            name = row['name']
            if name in job:
                raise ValueError(f'duplicate operation {name} in job {len(jobs) + 1}')
            # Some older panels omit the reference from the operation name.
            panel = row.get('group'), row.get('reference'), row.get('cold')
            if metadata.setdefault(name, panel) != panel:
                raise ValueError(f'inconsistent group, reference or cold flag for {name}')
            job[name] = row
        jobs.append(job)
    return jobs


COLD_METRICS = {
    'wall_ns': ('Wall ms', 1e-6), 'cpu_s': ('CPU ms', 1000),
    'system_cpu_s': ('System ms', 1000), 'input_blocks': ('Input blocks', 1),
    'minor_faults': ('Minor faults', 1), 'major_faults': ('Major faults', 1),
    'voluntary_switches': ('Voluntary', 1), 'involuntary_switches': ('Involuntary', 1),
}


def cold_deltas(warm, cold):
    if warm['cold'] or not cold['cold'] or any(warm[k] != cold[k] for k in ('group', 'reference')):
        raise ValueError('mismatched controls')
    if warm.get('cache_probe') != cold.get('cache_probe'):
        raise ValueError('different cache probes')
    if not warm.get('pairs') or len(warm['pairs']) != len(cold.get('pairs', [])):
        raise ValueError('missing or unequal pair count')
    # Older jobs have total CPU and wall time only. Never impute missing counters.
    keys = list(COLD_METRICS)
    if not any(k in p[s] for r in (warm, cold) for p in r['pairs'] for s in 'ab' for k in keys[2:]):
        keys = keys[:2]
    gaps, levels = [], []
    for row in (warm, cold):
        if row['state'] != 'ok' or not cache_verified(row):
            raise ValueError('invalid sample or unverified cache')
        for pair in row['pairs']:
            for side in 'ab':
                sample = pair[side]
                for key in keys:
                    v = sample.get(key)
                    if type(v) not in (int, float) or not math.isfinite(v) or v < 0:
                        raise ValueError(f'missing or invalid {key}')
                if sample.get('system_cpu_s', 0) > sample['cpu_s']:
                    raise ValueError('system_cpu_s exceeds total CPU')
        gaps.append([(p['b']['wall_ns'] - p['a']['wall_ns']) / 1e6 for p in row['pairs']])
        levels.append([stats.median(p[s][key] for p in row['pairs']) * COLD_METRICS[key][1]
                       for key in keys for s in 'ab'])

    # Arms are paired within a mode. Cold and warm orders are randomized separately.
    rng = random.Random(42)
    a, b = gaps
    boot = [stats.median(rng.choices(b, k=len(b))) - stats.median(rng.choices(a, k=len(a)))
            for _ in range(2000)]
    delta = [y - x for x, y in zip(*levels)]
    return stats.median(b) - stats.median(a), verdict(boot)[0], delta


def cold_report(jobs):
    names = sorted({name.removesuffix('/cold') for job in jobs for name, row in job.items() if row['cold']})
    if not names:
        return
    print('\n### Cold minus warm, within each job')
    print('Extra ms: change in the median paired fori − Git wall gap. Positive means a larger cold penalty for fori. '
          'Other columns: changes in medians, Git / fori. Intervals do not cover host variation.\n')
    print('|Job|Operation|Pairs per mode|Extra ms|95%|' + '|'.join(v[0] for v in COLD_METRICS.values()) + '|')
    print('|---|---|' + '---:|' * (3 + len(COLD_METRICS)))
    skipped = []
    for name in names:
        for i, job in enumerate(jobs, 1):
            warm, cold = job.get(name), job.get(name + '/cold')
            if not warm and not cold:
                continue
            try:
                if not warm or not cold:
                    raise ValueError('missing cold' if warm else 'missing warm')
                gap, interval, delta = cold_deltas(warm, cold)
            except ValueError as error:
                skipped.append(f'- {cell(name)}, job {i}: {cell(str(error))}')
                continue
            fields = '|'.join(f'{a:.3f} / {b:.3f}' for a, b in zip(delta[::2], delta[1::2]))
            fields += '|—' * (len(COLD_METRICS) - len(delta) // 2)
            print(f"|{i}|{cell(name)}|{len(cold['pairs'])}|{gap:.3f}|{interval}|{fields}|")
    if skipped:
        print('\nUnavailable cold comparisons:\n' + '\n'.join(skipped))


def closure_visits(row):
    if 'closure_objects' not in row:
        if any(key in row for key in ('boundary_blob_edges', 'boundary_headers',
                                      'boundary_scan_reads', 'boundary_scan_bytes')):
            raise ValueError('boundary data without closure counts')
        return '—'
    visits = row['closure_objects']
    if not isinstance(visits, list) or any(type(v) is not int or v < 0 for v in visits):
        raise ValueError('invalid closure counts')
    text = ' + '.join(map(str, visits)) or 'no event'
    if 'boundary_blob_edges' in row:
        edges = row['boundary_blob_edges']
        if (not isinstance(edges, list) or not 0 < len(edges) <= len(visits)
                or any(type(n) is not int or n <= 0 for n in edges)):
            raise ValueError('invalid boundary edge counts')
        text += ' (batched blob edges: ' + ' + '.join(map(str, edges)) + ')'
    if 'boundary_headers' in row:
        headers = row['boundary_headers']
        if (not isinstance(headers, list) or not headers or len(headers) != len(row.get('boundary_blob_edges', []))
                or any(type(n) is not int or n <= 0 for n in headers)):
            raise ValueError('invalid boundary header counts')
        text += ' (headers parsed: ' + ' + '.join(map(str, headers)) + ')'
    if 'boundary_scan_reads' in row or 'boundary_scan_bytes' in row:
        reads, sizes = row.get('boundary_scan_reads'), row.get('boundary_scan_bytes')
        for values in (reads, sizes):
            if (not isinstance(values, list) or not values or len(values) != len(row.get('boundary_headers', []))
                    or any(type(n) is not int or n <= 0 for n in values)):
                raise ValueError('invalid boundary scan counts')
        if any(not n <= size <= n * 65536 for n, size in zip(reads, sizes)):
            raise ValueError('invalid boundary scan bytes')
        text += ' (ordered reads/B: ' + ' + '.join(f'{n}/{size}' for n, size in zip(reads, sizes)) + ')'
    return text


def service_report(jobs):
    printed = False
    for i, job in enumerate(jobs, 1):
        for name, row in sorted(job.items()):
            if row['group'] != 'Network' or row['state'] != 'ok':
                continue
            pairs = row['pairs']
            if not any('server_ns' in p[s] for p in pairs for s in 'ab'):
                continue
            if not printed:
                print('\n### Single-service wall gaps by job')
                print('Median paired fori − Git ms. Outside = command wall minus one nested service lifetime, '
                      'not client CPU. Medians need not add up.\n')
                print('|Job|Operation|Pairs|Wall|Service|Outside|95% outside|Before|After|Closure visits (untimed)|')
                print('|---|---|---:|---:|---:|---:|---|---:|---:|---|')
                printed = True
            prefix = f'|{i}|{cell(name)}|{len(pairs)}|'
            closure = closure_visits(row)
            if any(p[s].get('server_calls') != 1 or not 0 < p[s].get('server_ns', 0) <= p[s]['wall_ns']
                   for p in pairs for s in 'ab'):
                print(prefix + f'—|—|—|requires one nested service per arm|—|—|{closure}|')
                continue

            def gaps(key):
                return [(p['b'][key] - p['a'][key]) / 1e6 for p in pairs]

            wall, service = gaps('wall_ns'), gaps('server_ns')
            outside = [w - t for w, t in zip(wall, service)]
            rng = random.Random(42)
            boot = [stats.median(rng.choices(outside, k=len(pairs))) for _ in range(2000)]
            fields = '|'.join(f'{stats.median(v):.3f}' for v in (wall, service, outside))
            phases = ('before_server_ns', 'after_server_ns')
            split = '—|—'
            if any(k in p[s] for p in pairs for s in 'ab' for k in phases):
                if not all('before_server_ns' in p[s] and valid_service_split(p[s]) for p in pairs for s in 'ab'):
                    raise ValueError(f'inconsistent service intervals for {name}')
                split = '|'.join(f'{stats.median(gaps(k)):.3f}' for k in phases)
            print(f'{prefix}{fields}|{verdict(boot)[0]}|{split}|{closure}|')


def transport_delta(rows):
    # Draw the same machines for both transports, but never pair independent
    # local and SSH rounds by ordinal. Each round already pairs the clients.
    def gaps(row, key):
        return [(p['b'][key] - p['a'][key]) / 1e6 for p in row['pairs']]

    def contrast(local, ssh):
        return stats.median(ssh) - stats.median(local)

    for pair in rows:
        for row in pair:
            if (row['state'] != 'ok' or row['cold'] or row['reference'] != 'plain'
                    or row['group'] != 'Network' or row['starts'] != 1 or len(row['pairs']) < 20
                    or any('before_server_ns' not in arm or not valid_service_split(arm)
                           for p in row['pairs'] for arm in (p['a'], p['b']))):
                raise ValueError('need valid warm pairs with one nested service')
    keys = ('before_server_ns', 'server_ns', 'after_server_ns', 'wall_ns')
    fields = [stats.median(contrast(gaps(local, key), gaps(ssh, key)) for local, ssh in rows) for key in keys]
    wall = [(gaps(local, 'wall_ns'), gaps(ssh, 'wall_ns')) for local, ssh in rows]
    rng = random.Random(42)
    draws = [stats.median(contrast(rng.choices(a, k=len(a)), rng.choices(b, k=len(b)))
                          for a, b in rng.choices(wall, k=len(wall))) for _ in range(2000)]
    return fields, verdict(draws)[0]


def check_push_wire(row, volume):
    for side in 'ab':
        wire = row['push_wire'][side]
        if volume == 'uptodate':
            if wire != dict(commands=0, objects=0, pack_bytes=0, wire_bytes=4):
                raise ValueError('expected flush-only probe')
        elif not (wire['commands'] == 1 and wire['objects'] > 0 and 0 < wire['pack_bytes'] < wire['wire_bytes']):
            raise ValueError('expected one update with a pack')


def age_report(jobs):
    rows = [(i, row) for i, job in enumerate(jobs, 1) for row in job.values()
            if row['state'] == 'ok' and 'index_age' in row]
    if not rows:
        return
    print('\n### Clean status by restored index age')
    print('Regular entries at or after the index second are eligible for content checks. '
          'Opens count distinct tracked paths on a separate Linux replay. Times are medians.\n')
    print('|Job|Row|CPU|Eligible/total|Eligible B|Opens Git/fori|Git ms|fori ms|Git/fori ×|')
    print('|---:|---|---|---:|---:|---:|---:|---:|---:|')
    for i, row in rows:
        age = row['index_age']
        opened = row.get('tracked_opens')
        paths = '—' if opened is None else f"{opened['a']}/{opened['b']}"
        git, fori, *_ = metrics([row])
        print(f"|{i}|{cell(row['name'])}|{cell(row['host']['cpu'])}|{age['racy']}/{age['files']}|"
              f"{age['racy_bytes']}|{paths}|{git:.3f}|{fori:.3f}|{stats.median(ratio(row)):.4f}|")


def push_report(jobs):
    sizes = sorted({name.split('/')[0] for job in jobs for name, row in job.items()
                    if 'push_wire' in row and name.endswith('/push-ssh-uptodate/plain')})
    if not sizes:
        return
    print('\n### SSH minus local: change in the paired fori − Git gap')
    print('Median of within-job differences in median gaps (ms). Positive means SSH favors Git more. '
          'Wrapper and scheduling costs are included. Separate medians need not add up.\n')
    print('|Control|Jobs|Before|Service|After|Wall|95% wall|')
    print('|---|---:|---:|---:|---:|---:|---|')
    for size in sizes:
        for op, volume in [('push', 'uptodate'), ('push', 'one'), ('fetch', 'none')]:
            names = [f'{size}/{op}-{transport}-{volume}/plain' for transport in ('local', 'ssh')]
            panel = [job for job in jobs if any(name in job for name in names)]
            prefix = f'|{cell(size)}/{op}-{volume}|{len(panel)}|'
            try:
                if len(panel) < 5:
                    raise ValueError('need five jobs')
                rows = [[job[name] for name in names] for job in panel]
                if op == 'push':
                    for pair in rows:
                        for row in pair:
                            check_push_wire(row, volume)
                fields, interval = transport_delta(rows)
            except (KeyError, ValueError) as error:
                print(prefix + '—|—|—|—|' + cell(str(error)) + '|')
                continue
            print(prefix + '|'.join(f'{v:.3f}' for v in fields) + f'|{interval}|')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--design", metavar="COMMIT", help="read this commit's sample artifacts via gh")
    parser.add_argument("files", type=Path, nargs="*", help="one samples.json or raw job ZIP per input")
    args = parser.parse_args()
    if args.design is not None:
        if args.files or not re.fullmatch("[0-9a-f]{40}", args.design):
            parser.error("--design requires one full commit SHA and no files")
        return design(args.design)
    if not args.files:
        parser.error("supply sample files or --design COMMIT")
    jobs = load_jobs(args.files)
    groups = defaultdict(list)
    for path, job in zip(args.files, jobs, strict=True):
        key = machine(job.values())
        groups[key].append(job)
        if key[2]:
            sample = next(iter(job.values()))['host']['arm_sample']
            ratio, mid, tail = spread(sample)
            print(f'{cell(path.parent.name)}: {cell(machine_name(key))}, Git/Git median {ratio:.4f}, '
                  f'median/p95 deviation {mid:.2%}/{tail:.2%}\n')
    if len(groups) > 1:
        print(f'{len(jobs)} job(s) split by machine; no combined estimate.\n')
    for key, subset in groups.items():
        if len(groups) > 1 or key[2]:
            print(f'## {cell(machine_name(key) or "unknown machine")}\n')
        report(subset)


def report(jobs):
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
    eligible = design_operations()
    groups = defaultdict(list)
    diagnostics = []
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
        if not all(cache_verified(r) for r in rows):
            errors.add('unverified untracked-cache reuse')
        scored = groups[group]
        diagnostic = name.partition('/')[2].partition('/')[0] not in eligible.get(row['group'], ())
        if diagnostic:
            name += ' (diagnostic)'
        if len(rows) != n:
            name += f" ({len(rows)} {'job' if len(rows)==1 else 'jobs'})"
        if errors:
            if not diagnostic:
                missing[group] += 1
            failed.append((name, cell("; ".join(sorted(errors)))))
            continue
        point, boot = estimate(rows, panel, panels, rng)
        target = diagnostics if diagnostic else scored
        target.append((name, point, boot, list(metrics(rows))))
        if all('server_ns' in p[s] for r in rows for p in r['pairs'] for s in 'ab'):
            values = [stats.median(p[s]['server_ns'] for r in rows for p in r['pairs']) / 1e6 for s in 'ab']
            print(f'|{name} server (included)|—|—|{values[0]:.3f}|{values[1]:.3f}|—|—|—|—|service wall ms|')
    for group in sorted(groups.keys() | missing.keys()):
        if not groups[group]:
            print(f"|**{group}**|—|—|—|—|—|—|—|—|no valid DESIGN operations; no group score|")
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
    operations = sorted(diagnostics + [x for g in groups.values() for x in g], key=lambda x: x[1])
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
    cold_report(jobs)
    service_report(jobs)
    push_report(jobs)
    age_report(jobs)


if __name__ == "__main__":
    main()
