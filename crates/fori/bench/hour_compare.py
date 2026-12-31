"""Compare complete warm hour or transfer runs from local artifact directories."""

import argparse
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import random
import re
from datetime import datetime
import statistics

import bench
import client_receipt
import fetch_structure
import join
import shards


def archives(root, prefix, expected):
    artifacts = json.loads((root / 'artifacts.json').read_bytes(), object_pairs_hook=client_receipt.unique_fields)['artifacts']
    indexed = {}
    for item in artifacts:
        name = item['name']
        if name.startswith(prefix):
            if name in indexed:
                raise ValueError(f'duplicate artifact {name}')
            indexed[name] = item
    if indexed.keys() != expected.keys():
        raise ValueError(f'not a complete panel: {sorted(indexed.keys() ^ expected.keys())}')
    files = []
    runs = set()
    for name in expected:
        item = indexed[name]
        run = item['workflow_run']
        if (type(item['id']) is not int or item['id'] <= 0 or type(run['id']) is not int or run['id'] <= 0
                or not isinstance(run['head_sha'], str) or not re.fullmatch('[0-9a-f]{40}', run['head_sha'])):
            raise ValueError('invalid artifact or workflow identity')
        runs.add((run['id'], run['head_sha']))
        path = root / (name + '.zip')
        with path.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        if item['digest'] != 'sha256:' + digest:
            raise ValueError(f'digest mismatch for {name}')
        files.append(path)
    if len(runs) != 1 or len({item['id'] for item in indexed.values()}) != len(files):
        raise ValueError('mixed runs or repeated artifact IDs')
    return runs.pop(), files


def model(rows):
    return join.machine_name(join.machine(rows))


def candidate(rows):
    digests = set()
    for row in rows:
        host = row.get('host', {})
        if 'candidate_sha256' not in host:
            digests.add(None)
            continue
        digest = host['candidate_sha256']
        if not isinstance(digest, str) or not re.fullmatch('[0-9a-f]{64}', digest):
            raise ValueError('invalid candidate SHA-256')
        digests.add(digest)
    if len(digests) != 1:
        raise ValueError('mixed or incomplete candidate SHA-256 evidence')
    return digests.pop() or 'not recorded'


def pilot_receipt(path, run, job):
    # A manifest checksum alone does not bind the measured executable.
    raw = join.read_archive(path, 'samples.json')
    client, digest = client_receipt.read_receipt(
        join.read_archive(path, 'client.json'), path.stem, str(run[0]), run[1], hashlib.sha256(raw).hexdigest())
    client_receipt.check_candidates(raw, digest)
    measured = candidate(job.values())
    if (client != 'target/aarch64-unknown-linux-gnu/release/fori' or measured == 'not recorded'
            or digest != measured):
        raise ValueError('pilot needs the measured Linux ARM candidate in every row')


def load(root, platform, *, pilot=False):
    if platform == 'transfer':
        return transfer(root)
    expected = {}
    ops = {label: (group, starts) for group, label, _, _, starts in bench.OPS}
    for shard in shards.hour():
        for i in range(1, 6):
            expected[f"raw-{platform}-{i}-{shard['id']}"] = {
                f"{shard['size']}/{op}/plain": ops[op] for op in shard['ops'].split()
            }
    run, files = archives(root, f'raw-{platform}-', expected)
    jobs = join.load_jobs(files)
    for job, schedule, path in zip(jobs, expected.values(), files):
        if job.keys() != schedule.keys():
            raise ValueError('unexpected operation set')
        model(job.values())
        if pilot:
            pilot_receipt(path, run, job)
        for name, row in job.items():
            if '/fetch-ssh-little/' in name:
                # Keep the verified source even after splitting jobs by CPU.
                row['_archive'] = path.name
            join.closure_visits(row)
            boundary_searches(row)
            check_phases(row)
            if (row['state'] != 'ok' or row['cold'] or row['reference'] != 'plain'
                    or (row['group'], row['starts']) != schedule[name] or len(row['pairs']) != 20):
                raise ValueError(f'invalid row {name}')
            for pair in row['pairs']:
                for side in 'ab':
                    arm = pair[side]
                    if not 0 < arm['wall_ns'] < float('inf'):
                        raise ValueError(f'invalid duration for {name}')
                    if row['group'] == 'Network' and not join.service_observed(name, side, arm):
                        raise ValueError(f'invalid service observation for {name}')
    check_status_age(jobs)
    check_fetch_pairs(jobs)
    check_count_pairs(jobs)
    print(f'Run {run[0]} candidate SHA-256:', candidate(row for job in jobs for row in job.values()))
    return run, jobs


def check_status_age(jobs):
    # Validate the whole panel before splitting by CPU. Older runs omitted
    # either the entire observation or both file-set digests.
    versions = set()
    counts = {}
    sizes = {}
    empty = hashlib.sha256(b'').hexdigest()
    for job in jobs:
        for name, row in job.items():
            if not name.endswith('/status-clean/plain'):
                if 'index_age' in row:
                    raise ValueError('unexpected index age')
                continue
            if 'index_age' not in row:
                versions.add('absent')
                continue
            age = row['index_age']
            if not isinstance(age, dict):
                raise ValueError('invalid index age')
            files, racy, size = (age.get(k) for k in ('files', 'racy', 'racy_bytes'))
            if (any(type(n) is not int for n in (files, racy, size)) or not 0 < files < 2**32
                    or not 0 <= racy <= files or not 0 <= size <= racy * (2**32 - 1)):
                raise ValueError('invalid index age counts')
            if 'tracked_sha256' not in age and 'eligible_sha256' not in age:
                versions.add('counts')
                continue
            versions.add('sets')
            tracked, eligible = age.get('tracked_sha256'), age.get('eligible_sha256')
            if (not all(isinstance(d, str) and re.fullmatch('[0-9a-f]{64}', d) for d in (tracked, eligible))
                    or tracked == empty or (eligible == empty) != (racy == 0)
                    or (tracked == eligible) != (files == racy)):
                raise ValueError('invalid index age digests')
            if (counts.setdefault(tracked, files) != files or counts.setdefault(eligible, racy) != racy
                    or sizes.setdefault(eligible, size) != size):
                raise ValueError('inconsistent index age counts')
    if len(versions) > 1:
        raise ValueError('inconsistent index age evidence')


def boundary_searches(row):
    if not any(k in row for k in ('boundary_direct_rows', 'boundary_direct_hits', 'boundary_workers')):
        return ''
    rows, hits = row.get('boundary_direct_rows'), row.get('boundary_direct_hits')
    edges, headers = row.get('boundary_blob_edges', []), row.get('boundary_headers', [])
    if (not isinstance(rows, list) or not isinstance(hits, list) or not rows
            or not len(rows) == len(hits) == len(edges) == len(headers)):
        raise ValueError('incomplete boundary searches')
    parts = []
    for count, direct, total, parsed in zip(rows, hits, edges, headers):
        # The first edge selects the pack. Repeated IDs can hit the same row.
        if (type(count) is not int or type(direct) is not int or not 0 <= direct < total
                or (count == 0 and direct)
                or (count and not max(4096, parsed) <= count <= min(65535, 2 * (total - 1)))):
            raise ValueError('invalid boundary searches')
        parts.append(f'{count}/{direct}/{total - direct}')
    text = ' (index rows/direct hits/ordinary searches: ' + ' + '.join(parts) + ')'
    if 'boundary_workers' in row:
        workers = row['boundary_workers']
        reads = row.get('boundary_scan_reads', [])
        if (not isinstance(workers, list) or not isinstance(reads, list) or not len(workers) == len(rows) == len(reads)
                or any(type(n) is not int or not 1 <= n <= min(4, calls) or n > 1 and parsed < 8192
                       for n, calls, parsed in zip(workers, reads, headers))):
            raise ValueError('invalid boundary workers')
        text += ' (scan workers: ' + ' + '.join(map(str, workers)) + ')'
    return text


def check_phases(row):
    if 'closure_reused_lookups' in row:
        counts = row['closure_reused_lookups']
        visits = row.get('closure_objects', [])
        if (not isinstance(counts, list) or not counts or len(counts) != len(visits)
                or any(type(n) is not int or not 0 <= n <= total for n, total in zip(counts, visits))):
            raise ValueError('invalid closure lookup reuse')
    if 'collision_index_bytes' in row:
        sizes = row['collision_index_bytes']
        if (not isinstance(sizes, list) or not sizes
                or any(type(n) is not int or not 65536 < n <= 1048576 for n in sizes)):
            raise ValueError('invalid collision index lengths')
    if 'fetch_phases_us' not in row:
        return
    phases = row['fetch_phases_us']
    if not isinstance(phases, list) or not phases or 'closure_objects' not in row:
        raise ValueError('incomplete fetch phases')
    for pair in phases:
        if (not isinstance(pair, list) or len(pair) != 2 or type(pair[1]) is not int or pair[1] < 0
                or not any(pair[0] in names for names in bench.FETCH_PHASES.values())):
            raise ValueError('invalid fetch phase')


def phase_report(rows):
    # Trace2 is a separate execution. Keep retries and individual runs visible.
    heading = False
    for label, row in rows:
        if 'fetch_phases_us' not in row:
            continue
        if not heading:
            print('\nSeparate fori Trace2 probes (µs in execution order; not paired timings or service gaps):')
            heading = True
        phases = ', '.join(f'{name}={us}' for name, us in row['fetch_phases_us'])
        print(f'- {label}: {phases}{boundary_searches(row)}')


def rank_fetch_phases(jobs):
    # Compare like paths only. A retry or a kept pack has different work.
    expected = ('verify_received', 'install_loose', 'negative_trees', 'walk_objects',
                'boundary_lookup', 'boundary_sort', 'boundary_parse')
    for name in sorted(set().union(*jobs)):
        if '/fetch-ssh-little/' not in name:
            continue
        traces = [job[name].get('fetch_phases_us', []) for job in jobs if name in job]
        if not any(traces):
            continue
        if any(tuple(key for key, _ in trace) != expected for trace in traces):
            print(f'{name}: no phase ranking (missing or different execution paths)')
            continue
        medians = [(statistics.median(us for _, us in phase), phase[0][0]) for phase in zip(*traces)]
        print(f'{name}: {len(traces)} separate Trace2 probes, median µs by phase (not removable time): '
              + ', '.join(f'{key} {us:g}' for us, key in sorted(medians, reverse=True)))


def estimates(jobs, rng):
    panels = {}
    for name in sorted(set().union(*jobs)):
        panel = tuple(i for i, job in enumerate(jobs) if name in job)
        rows = [jobs[i][name] for i in panel]
        point, draws = join.estimate(rows, panel, panels, rng)
        yield name, (point, draws, list(join.metrics(rows)))


def fetch_tail(name, jobs):
    pairs = [pair for job in jobs if name in job for pair in job[name]['pairs']]
    # Require a complete split for both arms of every pair, not a favorable subset.
    if not pairs or any('after_server_ns' not in p[s] or not join.valid_service_split(p[s])
                        for p in pairs for s in 'ab'):
        return None
    gaps = [statistics.mean(p['b'][key] - p['a'][key] for p in pairs) / 1e6
            for key in ('before_server_ns', 'server_ns', 'after_server_ns', 'wall_ns')]
    excess = statistics.median(p['b']['wall_ns'] - p['a']['wall_ns'] / .95 for p in pairs) / 1e6
    tails = [(p['b']['after_server_ns'] - p['a']['after_server_ns']) / 1e6 for p in pairs]
    return len(pairs), gaps, excess, statistics.median(tails), max(tails)


def check_order(order, pairs, label):
    if (not isinstance(order, list) or len(order) != len(pairs) or len(order) % 2
            or any(x not in ('a', 'b') for x in order)
            or any(x == y for x, y in zip(order[::2], order[1::2]))):
        raise ValueError(f'invalid {label} order')


def check_start(arm, label):
    for key in join.COLD_METRICS:
        value = arm.get(key)
        if (type(value) not in (int, float) or not math.isfinite(value) or value < 0
                or (key not in ('cpu_s', 'system_cpu_s') and value != int(value))):
            raise ValueError(f'invalid single-start {label} {key}')
    if arm['system_cpu_s'] > arm['cpu_s']:
        raise ValueError(f'{label} system CPU exceeds total CPU')


def check_count_arm(arm):
    fields = join.COLD_METRICS.keys() | {'rss_bytes'}
    starts = arm.get('count_starts')
    if not isinstance(starts, list) or len(starts) != 2:
        raise ValueError('expected two count starts')
    for start in starts:
        if not isinstance(start, dict) or start.keys() != fields:
            raise ValueError('incomplete count start')
        check_start(start, 'count')
        if not start['wall_ns'] or type(start['rss_bytes']) is not int or start['rss_bytes'] < 0:
            raise ValueError('invalid count wall or RSS')
    for key in ('wall_ns', 'cpu_s', 'rss_bytes'):
        a, b = (s[key] for s in starts)
        expected = max(a, b) if key == 'rss_bytes' else (a + b) / 2
        if type(arm.get(key)) not in (int, float) or arm[key] != expected:
            raise ValueError(f'count starts disagree with {key}')


def check_count_pairs(jobs):
    formats = set()
    for job in jobs:
        for name, row in job.items():
            count = '/rev-list-count/' in name
            present = 'count_first' in row
            if present:
                if not count or row['starts'] != 2 or row['cold']:
                    raise ValueError('unexpected count order')
                check_order(row['count_first'], row['pairs'], 'count')
            if count:
                formats.add(present)
            for pair in row['pairs']:
                for side in 'ab':
                    arm = pair[side]
                    if not present:
                        if 'count_starts' in arm:
                            raise ValueError('count starts without order')
                        continue
                    check_count_arm(arm)
    if len(formats) > 1:
        raise ValueError('mixed count start evidence')


def check_fetch_pairs(jobs):
    # Old warm jobs have neither explicit order nor extended wait4 counters.
    counters = join.COLD_METRICS.keys() - {'wall_ns', 'cpu_s'}
    formats = set()
    for job in jobs:
        for name, row in job.items():
            if '/fetch-ssh-little/' not in name:
                if 'fetch_first' in row:
                    raise ValueError('unexpected fetch order')
                continue
            pairs = row['pairs']
            present = 'fetch_first' in row
            formats.add(present)
            if present:
                check_order(row['fetch_first'], pairs, 'fetch')
            for pair in pairs:
                for side in 'ab':
                    arm = pair[side]
                    if not present:
                        if counters.intersection(arm):
                            raise ValueError('fetch resources without order')
                        continue
                    check_start(arm, 'fetch')
    if len(formats) > 1:
        raise ValueError('mixed fetch resource evidence')


def fetch_extremes(name, jobs):
    samples = []
    for j, job in enumerate(jobs, 1):
        if name not in job:
            continue
        row = job[name]
        order = row.get('fetch_first')
        for i, pair in enumerate(row['pairs'], 1):
            first = order[i - 1] if order is not None else None
            samples.append((row.get('_archive', f'job {j}'), i, pair, first))

    def gap(sample, key):
        pair = sample[2]
        return (pair['b'][key] - pair['a'][key]) / 1e6

    # Count individual misses without rounding a ratio at the floor.
    misses = [p for _, _, p, _ in samples if 19 * p['b']['wall_ns'] > 20 * p['a']['wall_ns']]
    both = sum(p['b']['cpu_s'] > p['a']['cpu_s'] and p['b']['after_server_ns'] > p['a']['after_server_ns']
               for p in misses)
    print(f'- Below 0.95 in {len(misses)}/{len(samples)} individual pairs; '
          f'{both} of those also used more CPU and took longer after service.')
    if samples[0][3] is not None:
        for first, client in [('a', 'Git'), ('b', 'fori')]:
            subset = [s for s in samples if s[3] == first]
            wall, after = (statistics.median(gap(s, k) for s in subset) for k in ('wall_ns', 'after_server_ns'))
            print(f'- {client} first ({len(subset)} pairs): median paired wall/after gap {wall:+.3f}/{after:+.3f} ms.')
    # Show both directions and keep the two arms of each actual pair together.
    for label, pick in [('min', min), ('max', max)]:
        sample = pick(samples, key=lambda s: gap(s, 'after_server_ns'))
        source, i, pair, first = sample
        client_first = {'a': 'Git', 'b': 'fori', None: 'unknown'}[first]
        print(f'- {label} after gap {gap(sample, "after_server_ns"):+.3f} ms: {source}, pair {i}, first {client_first}.')
        for side, client in [('a', 'Git'), ('b', 'fori')]:
            arm = pair[side]
            times = '/'.join(f'{arm[k] / 1e6:.3f}' for k in ('wall_ns', 'server_ns', 'after_server_ns'))
            line = f'  - {client} wall/service/after {times} ms, CPU {arm["cpu_s"] * 1000:.3f} ms'
            if first is not None:
                line += (f', system {arm["system_cpu_s"] * 1000:.3f} ms, '
                         f'faults minor/major {arm["minor_faults"]:.0f}/{arm["major_faults"]:.0f}, '
                         f'input blocks {arm["input_blocks"]:.0f}, switches voluntary/involuntary '
                         f'{arm["voluntary_switches"]:.0f}/{arm["involuntary_switches"]:.0f}')
            print(line)


def status_report(before, after, *, counts_only=False):
    rows = [(side, i, name, row) for side, jobs in [('old', before), ('new', after)]
            for i, job in enumerate(jobs, 1) for name, row in job.items() if name.endswith('/status-clean/plain')]
    if not rows:
        return
    print('\nClean status: eligibility for content checks, not actual reads.')
    print('Set labels require identical CPU, workload, regular entries and eligible entries. '
          'Legacy counts alone cannot establish a match.')
    print('|Run|Job|Operation|CPU|Eligible/regular|Eligible B|Set|' + ('' if counts_only else 'Git ms|fori ms|'))
    print('|---|---:|---|---|---:|---:|---|' + ('' if counts_only else '---:|---:|'))
    labels = {}
    groups = {'old': Counter(), 'new': Counter()}
    for side, i, name, row in rows:
        cpu = model([row])
        age = row.get('index_age', {})
        label = counts = size = '—'
        if age:
            counts = f"{age['racy']}/{age['files']}"
            size = age['racy_bytes']
            if cpu and 'tracked_sha256' in age:
                key = (cpu, name, counts, size, age['tracked_sha256'], age['eligible_sha256'])
                label = labels.setdefault(key, len(labels) + 1)
                groups[side][label] += 1
        line = f'|{side}|{i}|{join.cell(name)}|{join.cell(cpu or "unknown")}|{counts}|{size}|{label}|'
        if not counts_only:
            git, fori, *_ = join.metrics([row])
            line += f'{git:.3f}|{fori:.3f}|'
        print(line)
    common = set(groups['old']) & set(groups['new'])
    if not common:
        print('No confirmed common eligibility set. Do not attribute the status delta to the client alone.')
    else:
        print('Common sets (old/new jobs, not paired hosts): ' + ', '.join(
            f"{label} ({groups['old'][label]}/{groups['new'][label]})" for label in sorted(common)))


def count_report(label, name, jobs):
    rows = [job[name] for job in jobs if name in job]
    pairs = [pair for row in rows for pair in row['pairs']]

    def short(pair):
        return 6 * pair['b']['wall_ns'] > 5 * pair['a']['wall_ns']

    def excess(pair):
        return (pair['b']['wall_ns'] - pair['a']['wall_ns'] / 1.2) / 1000

    cpu = statistics.median((p['b']['cpu_s'] - p['a']['cpu_s'] / 1.2) * 1e6 for p in pairs)
    print(f'\n{label} {name}: {sum(map(short, pairs))}/{len(pairs)} pairs below 1.2; '
          f'median paired fori − Git/1.2 wall {statistics.median(map(excess, pairs)):+.2f} µs, CPU {cpu:+.2f} µs.')
    if 'count_first' not in rows[0]:
        print('Individual count starts and launch order not recorded.')
        return
    order = [first for row in rows for first in row['count_first']]
    starts = [[{s: p[s]['count_starts'][i] for s in 'ab'} for p in pairs] for i in range(2)]
    misses = Counter((short(a), short(b)) for a, b in zip(*starts))
    print('Below 1.2 on first only/second only/both/neither: ' + '/'.join(
        str(misses[key]) for key in [(True, False), (False, True), (True, True), (False, False)]))
    for i, launches in enumerate(starts, 1):
        for first, client in [('a', 'Git'), ('b', 'fori')]:
            group = [p for p, side in zip(launches, order) if side == first]
            fields = []
            for key, (title, scale) in join.COLD_METRICS.items():
                gap = statistics.median((p['b'][key] - p['a'][key]) * scale for p in group)
                fields.append(f'{title} {gap:+.4f}' if key.endswith(('_ns', '_s')) else f'{title} {gap:+g}')
            print(f'- Start {i}, {client} first ({len(group)}): median excess {statistics.median(map(excess, group)):+.2f} µs; '
                  'median paired fori − Git: ' + ', '.join(fields))


def hour_groups(old, current):
    # Keep each draw aligned across operations from the same sample jobs.
    groups = {op: group for group, op, *_ in bench.OPS}
    eligible = join.design_operations()
    members = {}
    for shard in shards.hour():
        for op in shard['ops'].split():
            group = groups[op]
            if op in eligible.get(group, ()):
                members.setdefault(group, []).append(f"{shard['size']}/{op}/plain")
    for group, names in members.items():
        # A CPU may appear in only one fixture. Never label half a group as complete.
        if not all(name in old and name in current for name in names):
            continue
        points, samples = [], []
        for panel in (old, current):
            points.append(statistics.geometric_mean(panel[n][0] for n in names))
            draws = zip(*(panel[n][1] for n in names), strict=True)
            samples.append([statistics.geometric_mean(draw) for draw in draws])
        left, right = samples
        change = [y / x for x, y in zip(left, right, strict=True)]
        slow = [n for n in names if current[n][0] < .95]
        size = '1 row' if len(names) == 1 else f'{len(names)} rows'
        print(f'- Hour subset {group} ({size}): {points[0]:.4f} [{join.verdict(left)[0]}] → '
              f'{points[1]:.4f} [{join.verdict(right)[0]}]; change {points[1] / points[0]:.4f} '
              f'[{join.verdict(change)[0]}]; new below 0.95: {", ".join(slow) or "none"}.')


def compare(before, after):
    # Replica numbers do not identify the same host across runs. Draw independently.
    rng = random.Random(42)
    old = dict(estimates(before, rng))
    current = dict(estimates(after, rng))
    print('Git / fori; change = new ratio / old ratio. Independent job and pair resampling.\n')
    print('|Operation|Old ×|New ×|New 95%|Change ×|Change 95%|Git ms old → new|fori ms old → new|New below|Old 95%|')
    print('|---|---:|---:|---|---:|---|---:|---:|---|---|')
    ordered = sorted(current, key=lambda n: current[n][0])
    labels = {n: n + ' (diagnostic)' if '/rev-list-count/' in n else n for n in ordered}
    for name in ordered:
        a, left, first = old[name]
        b, right, last = current[name]
        interval, _ = join.verdict([y / x for x, y in zip(left, right)])
        times = '|'.join(f'{x:.3f} → {y:.3f}' for x, y in zip(first[:2], last[:2]))
        below = '0.95 and 1.2' if b < .95 else '1.2' if b < 1.2 else '—'
        if '/rev-list-count/' in name:
            below = '—'
        print(f'|{labels[name]}|{a:.4f}|{b:.4f}|{join.verdict(right)[0]}|{b/a:.4f}|{interval}|{times}|{below}|{join.verdict(left)[0]}|')

    print('\n|Operation|Git CPU ms old → new|fori CPU ms old → new|Git peak MiB old → new|fori peak MiB old → new|')
    print('|---|---:|---:|---:|---:|')
    for name in ordered:
        fields = '|'.join(f'{x:.3f} → {y:.3f}' for x, y in zip(old[name][2][2:], current[name][2][2:]))
        print(f'|{labels[name]}|{fields}|')
    print()
    hour_groups(old, current)
    status_report(before, after)
    for name in ordered:
        if '/rev-list-count/' in name:
            count_report('old', name, before)
            count_report('new', name, after)
        if '/fetch-' not in name:
            continue
        for side, jobs in [('old', before), ('new', after)]:
            if tail := fetch_tail(name, jobs):
                count, gaps, excess, typical, largest = tail
                first, service, last, wall = gaps
                print(f'\n{side} {name} ({count} pairs): mean fori − Git ms, before {first:+.3f}, '
                      f'service {service:+.3f}, after {last:+.3f}, wall {wall:+.3f}; '
                      f'median paired fori − Git/0.95 {excess:+.3f} ms; '
                      f'paired after gap median/max {typical:+.3f}/{largest:+.3f} ms.')
                if '/fetch-ssh-little/' in name:
                    fetch_extremes(name, jobs)
    phase_report((f'{side} job {i} {name}', row)
                 for side, jobs in [('old', before), ('new', after)]
                 for i, job in enumerate(jobs, 1) for name, row in job.items())


def transfer(root):
    import transfer_profile

    expected = {f'transfer-profile-{size}': size for size in ('small', 'go', 'go-200')}
    run, files = archives(root, 'transfer-profile-', expected)
    rows = {}
    evidence = set()
    overlaps = set()
    structures = set()
    for path, size in zip(files, expected.values()):
        missing = {(op, side) for op in transfer_profile.operations(size) for side in ('git', 'fori')}
        job = json.loads(join.read_archive(path, f'transfer-{size}.json'), object_pairs_hook=client_receipt.unique_fields)
        for row in job:
            key = row['op'], row['client']
            if row['size'] != size or key not in missing:
                raise ValueError(f'unexpected transfer row {size} {key}')
            missing.remove(key)
            times = [s['wall_ns'] for s in row['full']]
            if len(times) != 5 or not all(0 < t < float('inf') for t in times):
                raise ValueError('expected five successful transfer starts')
            rows.setdefault(size + '/' + row['op'], {})[row['client']] = (statistics.median(times) / 1e6, row)
        if missing:
            raise ValueError(f'missing transfer rows for {size}: {sorted(missing)}')
        model(job)
        little = rows.get(size + '/fetch-ssh-little')
        if little:
            structures.add(fetch_structure.check_pair(little['git'][1], little['fori'][1]))
        for row in job:
            if row['op'] != 'fetch-ssh-little' and row.keys() & {'receiver', 'timeline', 'connectivity'}:
                raise ValueError('unexpected one-behind fetch evidence')
            receiver(row)  # Check both clients, even for unmatched CPU models.
            if (row['op'], row['client']) == ('fetch-ssh-little', 'fori'):
                if 'walk_work' in row:
                    if 'pack_overlap' not in row:
                        raise ValueError('missing pack probe for walk work')
                    transfer_profile.check_walk(row['walk_work'], row.get('closure_objects', []),
                                                row.get('boundary_blob_edges', []))
                if 'parse_work' in row:
                    if 'walk_work' not in row:
                        raise ValueError('missing timed walk for boundary parse')
                    transfer_profile.check_parse(row['parse_work'], row)
                overlaps.add(('parse_work' in row, 'pack_overlap' in row, 'walk_work' in row, 'sources' in row.get('pack_overlap', {}),
                              'tree_count' in row.get('walk_work', {}), 'walk_seed_trees' in row.get('walk_work', {}),
                              'walk_repeats' in row.get('pack_overlap', {}), 'tree_split_count' in row.get('walk_work', {}),
                              'ofs_adjacent' in row.get('pack_overlap', {}).get('sources', {}),
                              'tree_refilled' in row.get('walk_work', {}), 'boundary_workers' in row,
                              'range_scope_ns' in row.get('parse_work', {})))
            elif 'pack_overlap' in row or 'walk_work' in row or 'parse_work' in row:
                raise ValueError('unexpected pack overlap probe')
            if row['op'].startswith('fetch-'):
                reads = row.get('receiver_pread', {})
                parts = [reads[k] for k in ('.pack', '.idx') if k in reads]
                evidence.add(tuple(frozenset(part) for part in parts))
                preads = row['calls'].get('pread64', 0)
                if type(preads) is not int or preads < sum(p['calls'] for p in parts):
                    raise ValueError('receiver calls exceed process preads or invalid count')
    if len(evidence) > 1 or len(overlaps) > 1 or len(structures) > 1:
        raise ValueError('inconsistent receiver evidence across fetch rows')
    print(f'Run {run[0]} candidate SHA-256:', candidate(row for arms in rows.values() for _, row in arms.values()))
    return run, rows


def possible(calls, size, repeated):
    # Each call covers any one byte at most once. A successful EOF read can return zero.
    return (all(type(n) is int and n >= 0 for n in (calls, size, repeated))
            and repeated <= size and size <= calls * (size - repeated))


def read_parts(part, field, minimum, label):
    calls, size = part.get('calls'), part.get('bytes')
    if not possible(calls, size, part.get('repeated_bytes', 0)):
        raise ValueError(f'invalid {label} totals or repeated bytes')
    other = 'other_repeated_bytes' in part
    if field not in part:
        if other:
            raise ValueError(f'missing large {label} reads')
        return '—', '—'
    scans = part[field]
    keys = ('calls', 'bytes', 'repeated_bytes')
    error = f'invalid large {label} reads'
    if not isinstance(scans, dict) or 'repeated_bytes' not in part:
        raise ValueError(error)
    n, copied, repeats = (scans.get(k) for k in keys)
    if (not possible(n, copied, repeats) or n > calls or copied > size
            or copied < minimum * n or (n and copied - repeats < minimum)):
        raise ValueError(error)
    rest = size - copied
    residual = part['repeated_bytes'] - repeats
    if (not 0 <= residual <= rest or (n == calls and rest)
            or (field == 'over_4k' and rest > (calls - n) * 4096)):
        raise ValueError(error)
    summary = f'{n}/{copied}/{repeats}'
    if not other:
        return summary, '—'
    within = part['other_repeated_bytes']
    if not possible(calls - n, rest, within) or not 0 <= residual - within <= copied - repeats:
        raise ValueError(f'invalid {label} overlap split')
    return summary, f'{within}/{residual - within}'


def overlap_report(row):
    summary = row['pack_overlap']
    streams = summary.get('streams') if isinstance(summary, dict) else None
    names = ('walk', 'ordered', 'base')
    if not isinstance(streams, dict) or set(streams) != set(names):
        raise ValueError('invalid pack streams')
    groups = ('walk', 'ordered', 'base', 'walk+ordered', 'walk+base', 'ordered+base', 'walk+ordered+base')
    coverage = summary.get('coverage')
    if (not isinstance(coverage, dict) or not coverage.keys() <= set(groups)
            or any(type(n) is not int or n <= 0 for n in coverage.values())):
        raise ValueError('invalid pack coverage')
    fields = []
    for name in names:
        stats = streams[name]
        if not isinstance(stats, dict):
            raise ValueError('invalid pack stream counts')
        calls, size = stats.get('calls'), stats.get('bytes')
        union = sum(n for key, n in coverage.items() if name in key.split('+'))
        if (type(size) is not int or not possible(calls, size, size - union)
                or not calls <= size <= calls * 65536):
            raise ValueError('invalid pack stream counts')
        if name == 'ordered' and (not calls or row.get('boundary_scan_reads') != [calls]
                                  or row.get('boundary_scan_bytes') != [size]):
            raise ValueError('pack stream disagrees with boundary scan')
        fields.append(f'{name} {calls}/{size}/{size - union}')
        if name == 'walk' and 'walk_repeats' in summary:
            repeats = summary['walk_repeats']
            if (not isinstance(repeats, dict) or repeats.keys() != {'immediate', 'alternating'}
                    or any(type(n) is not int or n < 0 for n in repeats.values())):
                raise ValueError('invalid walk repeats')
            immediate, alternating = repeats['immediate'], repeats['alternating']
            older = size - union - immediate - alternating
            # The first two reads cannot contribute alternating bytes, nor
            # the first three older bytes. One call cannot exceed the union.
            limit = min(union, 65536)
            if (older < 0 or alternating + older > max(0, calls - 2) * limit
                    or older > max(0, calls - 3) * limit):
                raise ValueError('inconsistent walk repeats')
            fields.append(f'walk repeats B immediate/alternating/older {immediate}/{alternating}/{older}')
    shared = [f'{key} {coverage.get(key, 0)}' for key in groups if '+' in key]
    result = ', '.join(fields) + '; exclusive overlaps B: ' + ', '.join(shared)
    if 'sources' in summary:
        import transfer_profile
        s = summary['sources']
        transfer_profile.check_sources(s, row, streams['base']['calls'])
        window = s['bases'] - s['backward'] - s['forward'] - s['split']
        result += (f"; targets {s['targets']}, OFS/REF/prefixes {s['ofs']}/{s['ref']}/{s['prefixes']}, "
                   f"base parses backward/forward/split/window {s['backward']}/{s['forward']}/{s['split']}/{window}")
        if 'ofs_adjacent' in s:
            distances = '/'.join(str(s[k]) for k in bench.OFS_FIELDS)
            result += f'; requested OFS rows 1/2–8/9+/unrequested {distances}'
    return result


def receiver(row):
    visits = join.closure_visits(row) + boundary_searches(row)
    check_phases(row)
    if 'pack_overlap' in row:
        overlap_report(row)
    if 'closure_reused_lookups' in row:
        visits += ' (reused lookups: ' + ' + '.join(map(str, row['closure_reused_lookups'])) + ')'
    if 'collision_index_bytes' in row:
        visits += ' (collision index B: ' + ' + '.join(map(str, row['collision_index_bytes'])) + ')'
    if 'receiver_pread' not in row:
        return (visits,) + ('—',) * 8
    parts = row['receiver_pread']
    if not isinstance(parts, dict) or any(not isinstance(parts.get(k), dict) for k in ('.pack', '.idx')):
        raise ValueError('incomplete receiver reads')
    pack, index = parts['.pack'], parts['.idx']
    if any((k in pack) != (k in index) for k in ('repeated_bytes', 'other_repeated_bytes')):
        raise ValueError('incomplete receiver overlap split')
    large, pages = read_parts(pack, 'over_4k', 4097, 'pack')
    prefixes, probes = read_parts(index, 'prefix_over_64k', 65537, 'index')
    overlap = '/'.join(str(part.get('repeated_bytes', '—')) for part in (pack, index))
    union = '/'.join(str(p['bytes'] - p['repeated_bytes']) if 'repeated_bytes' in p else '—'
                     for p in (pack, index))
    return (visits, f"{pack['calls']}/{pack['bytes']}", f"{index['calls']}/{index['bytes']}",
            overlap, union, pages, probes, large, prefixes)


def range_report(work, counts_only):
    # The sum minus the union counts each additional live range once.
    # Even with just a max and sum, the union is bounded by the phase.
    total, longest = work['range_sum_ns'], work['range_max_ns']
    if not counts_only:
        print(f'  range sum/max {total}/{longest} ns; reads and prefixes are worker sums')
    if 'range_scope_ns' not in work:
        if not counts_only:
            lower = max(0, total - (work['parse_us'] + 1) * 1000)
            print(f'  extra live range time bounded by {lower}–{total - longest} ns (no intervals)')
        return
    sizes, prefixes = work['range_bytes'], work['range_prefixes']
    print('  physical ranges (caller first), bytes/prefixes: ' + ', '.join(f'{b}/{n}' for b, n in zip(sizes, prefixes)))
    if counts_only:
        return
    starts, stops = work['range_start_ns'], work['range_stop_ns']
    scope = work['range_scope_ns']
    # Half-open intervals need no tie-breaking at simultaneous events.
    endpoints = sorted({0, *starts, *stops, scope})
    histogram = [0] * (len(starts) + 1)
    for left, right in zip(endpoints, endpoints[1:]):
        live = sum(a <= left < b for a, b in zip(starts, stops))
        histogram[live] += right - left
    union = scope - histogram[0]
    print('  start–stop ns: ' + ', '.join(f'{a}–{b}' for a, b in zip(starts, stops)))
    print(f"  scope {scope} ns, post-join resolution {work['range_resolve_ns']} ns, "
          f'wall ns at 0…{len(starts)} live ranges: ' + '/'.join(map(str, histogram)))
    print(f'  extra live range time {total - union} ns, union beyond longest {union - longest} ns; '
          f'first start {min(starts)} ns, last stop to join {scope - max(stops)} ns')


def compare_transfer(before, after, *, counts_only=False):
    if counts_only:
        print('Unmatched fetch jobs: work counters only, not elapsed estimates.\n')
    else:
        print('Full transfer medians, five starts per client, not paired. Table counters describe fori.\n')
    timing = '' if counts_only else 'Old ×|New ×|Git ms old → new|fori ms old → new|'
    print(f'|Operation|{timing}pread64 old → new|Visits old → new|'
          'Receiver pack calls/B old → new|Index calls/B old → new|Repeated B (pack/index) old → new|'
          'Distinct B (pack/index) old → new|Pack other/cross repeats B old → new|'
          'Index other/cross repeats B old → new|Pack >4 KiB calls/B/repeated B old → new|'
          'Index prefix >64 KiB calls/B/repeated B old → new|')
    print('|---|' + ('---:|' * (0 if counts_only else 4)) + '---:|---|' + '---:|' * 8)
    for name in sorted(before):
        a, b = before[name], after[name]
        old, new = a['fori'][1], b['fori'][1]
        timing = ''
        if not counts_only:
            ratios = '|'.join(f"{r['git'][0] / r['fori'][0]:.4f}" for r in (a, b))
            times = '|'.join(f'{a[s][0]:.3f} → {b[s][0]:.3f}' for s in ('git', 'fori'))
            timing = f'{ratios}|{times}|'
        calls = ' → '.join(str(r['calls'].get('pread64', 0)) for r in (old, new))
        fields = '|'.join(f'{a} → {b}' for a, b in zip(receiver(old), receiver(new)))
        print(f'|{name}|{timing}{calls}|{fields}|')
    for name in sorted(before):
        for side, rows in [('old', before), ('new', after)]:
            row = rows[name]['fori'][1]
            if 'git' in rows[name] and 'connectivity' in rows[name]['git'][1]:
                print(f'\n{side} {name} restored fetch probes:')
                fetch_structure.report(rows[name]['git'][1], row, counts_only)
            if 'pack_overlap' in row:
                print(f'\n{side} {name} pack probe calls/B/within-stream repeats B: {overlap_report(row)}')
            if 'parse_work' in row:
                p = row['parse_work']
                print(f"  requested prefixes/compressed B {p['prefix_count']}/{p['prefix_compressed']}")
                if p.get('range_sum_ns'):
                    range_report(p, counts_only)
                if not counts_only:
                    reads, nested = p['ordered_read_ns'], p['prefix_read_ns']
                    exclusive = p['prefix_ns'] - nested
                    print(f"  boundary parse {p['parse_us']} µs: ordered reads {reads} ns "
                          f"(inside prefixes {nested} ns), prefixes excluding ordered reads {exclusive} ns")
            if 'walk_work' in row:
                w = row['walk_work']
                print(f"{side} {name} verified trees/B {w['walk_trees']}/{w['walk_tree_bytes']}, "
                      f"buffered whole/B {w['buffered']}/{w['buffered_bytes']}, under 260 B {w['below_260']}")
                if 'walk_seed_trees' in w:
                    print(f"  witness seeds/child edges/inherited trees {w['walk_seed_trees']}/"
                          f"{w['walk_negative_edges']}/{w['walk_inherited_trees']}")
                if 'tree_count' in w:
                    print(f"  buffered tree compressed B {w['tree_compressed']}")
                if 'tree_split_count' in w:
                    metrics = bench.STREAM_METRICS[:-1] if counts_only else bench.STREAM_METRICS
                    groups = []
                    for kind in bench.STREAM_TYPES:
                        values = '/'.join(str(w[f'tree_{kind}_{k}']) for k in metrics)
                        groups.append(f'{kind} {values}')
                    print('  tree streams count/B/compressed B' + ('' if counts_only else '/decode ns')
                          + ': ' + ', '.join(groups))
                if 'tree_refilled' in w:
                    refilled, calls, size, elapsed = (w[k] for k in bench.REFILL_FIELDS)
                    cached = w['tree_split_count'] - refilled
                    clocks = '' if counts_only else f", refill/remaining split ns {elapsed}/{w['tree_split_decode_ns'] - elapsed}"
                    print(f'  split trees without/with reads {cached}/{refilled}, refill calls/B {calls}/{size}{clocks}')
                if not counts_only:
                    print(f"  separate walk µs {w['walk_us']}, header/body/links ns "
                          f"{w['walk_header_ns']}/{w['walk_body_ns']}/{w['walk_links_ns']}")
                    parts = {k: w[f'walk_{k}_ns'] for k in ('header', 'body', 'links')}
                    parts['unattributed'] = max(0, w['walk_us'] * 1000 - sum(parts.values()))
                    ranked = sorted(parts.items(), key=lambda item: -item[1])
                    print('  walk breakdown µs (separate probe): ' + ', '.join(
                        f'{key} {ns / 1000:.1f}' for key, ns in ranked))
                    if 'tree_count' in w:
                        decode, verify, output = (w[f'tree_{k}_ns'] for k in ('decode', 'hash', 'output'))
                        other = w['walk_body_ns'] - decode - verify - output
                        print(f'  within body ns: buffered tree decode/hash/output {decode}/{verify}/{output}, '
                              f'other {other}')
    if not counts_only:
        phase_report((f'{side} {name}', rows[name]['fori'][1])
                     for side, rows in [('old', before), ('new', after)] for name in sorted(before))


def by_cpu(before, after, transfer):
    # Keep job boundaries for resampling. Replica numbers are not machine IDs.
    def split(panel):
        groups = {}
        if transfer:
            for name, arms in panel.items():
                cpu = model(row for _, row in arms.values())
                groups.setdefault(cpu, {})[name] = arms
        else:
            for job in panel:
                groups.setdefault(model(job.values()), []).append(job)
        return groups

    left, right = split(before), split(after)
    unmatched = {name for name in before if '/fetch-' in name} if transfer else set()
    print('CPU subsets are diagnostic. Check runner labels separately; fewer than five jobs cannot certify a row.')
    for cpu in sorted(left.keys() | right.keys(), key=str):
        a, b = left.get(cpu, []), right.get(cpu, [])
        print(f'\n## CPU: {join.cell(cpu) if cpu else "unknown"}')
        if transfer:
            print(f'Operations: {len(a)} → {len(b)}')
            common = set(a) & set(b)
            if cpu and common:
                unmatched.difference_update(common)
                compare_transfer({k: a[k] for k in common}, b)
            if not cpu or set(a) != set(b):
                skipped = set(a) | set(b) if not cpu else set(a) ^ set(b)
                print('No CPU match: ' + ', '.join(sorted(skipped)))
            continue
        sizes = sorted({name.split('/')[0] for job in a + b for name in job})
        matched_before, matched_after = [], []
        for size in sizes:
            old, new = [[job for job in jobs if next(iter(job)).startswith(size + '/')] for jobs in (a, b)]
            print(f'\n### {size} jobs: {len(old)} → {len(new)}')
            if not cpu or not old or not new:
                print('No CPU match')
                status_report(old, new, counts_only=True)
                continue
            matched_before.extend(old)
            matched_after.extend(new)
        if matched_before:
            # Looking spans both fixtures. Keep each job intact so only rows
            # measured together share draws, even with unequal replica counts.
            print('\n### Matched fixtures')
            compare(matched_before, matched_after)
            for label, jobs in [('Before', matched_before), ('After', matched_after)]:
                print(label)
                join.service_report(jobs)
                rank_fetch_phases(jobs)
    if unmatched:
        compare_transfer({k: before[k] for k in unmatched}, after, counts_only=True)


def schedule(root, panel, run, *, source=None, pool_label=None):
    """Check the runner assignment independently of the sample's source field."""
    snapshot = json.loads((root / 'jobs.json').read_bytes(), object_pairs_hook=client_receipt.unique_fields)
    jobs = snapshot['jobs']
    if not jobs or len(jobs) != snapshot['total_count']:
        raise ValueError('incomplete job snapshot')
    if any((j['run_id'], j['head_sha']) != run for j in jobs):
        raise ValueError('job snapshot does not match the samples')
    system = 'ubuntu-24.04-arm' if panel == 'transfer' else panel
    if panel == 'transfer':
        producer = 'profile-tools'
        prefixes = ('transfer (',)
        expected = {f'transfer ({size})' for size in ('small', 'go', 'go-200')}
    else:
        producer = 'macos-tools' if panel == 'macos-26' else 'linux-tools'
        prefixes = (f'sample ({system}, ', f'sample-macos ({system}, ')
        expected = {f"{i}, 20, {s['id']}, {s['size']}" for i in range(1, 6) for s in shards.hour()}
    samples, tools = [], []
    for job in jobs:
        name = job['name']
        if name == producer:
            tools.append(job)
        elif name.startswith(prefixes):
            key = name if panel == 'transfer' else ', '.join(name.split(', ')[1:5])
            if key not in expected:
                raise ValueError(f'unexpected or duplicate job: {name}')
            expected.remove(key)
            samples.append(job)
    if expected or len(tools) > 1:
        raise ValueError('incomplete sample inventory or duplicate producer')
    if panel != 'transfer':
        matrix = 'sample-macos' if tools and system == 'macos-26' else 'sample'
        if any(not j['name'].startswith(matrix + ' (') for j in samples):
            raise ValueError('wrong platform matrix')
    if len({j['id'] for j in samples + tools}) != len(samples + tools):
        raise ValueError('repeated job ID')
    if source:
        preview = [j for j in jobs if j['name'] == 'hour-linux']
        if len(tools) != 1 or len(preview) != 1 or preview[0]['conclusion'] != 'success':
            raise ValueError('pilot needs a producer and successful Linux preview')
        if any(j['status'] != 'completed' for j in jobs):
            raise ValueError('unfinished pilot job snapshot')
        selected = tools + samples + preview
        branches = {j['head_branch'] for j in selected}
        if len(branches) != 1 or not branches.pop().startswith(f'fori-ci/bench-hour-pilot-{source}-'):
            raise ValueError('wrong pilot branch')
        if (len({j['run_attempt'] for j in selected}) != 1 or len({j['id'] for j in jobs}) != len(jobs)
                or any(type(j[k]) is not int or j[k] <= 0 for j in selected for k in ('id', 'runner_id', 'run_attempt'))):
            raise ValueError('invalid pilot job assignment or mixed attempts')
        if source == 'pool':
            groups = {j['runner_group_id'] for j in samples}
            if (not pool_label or pool_label == system or len(groups) != 1
                    or any(type(j['runner_group_id']) is not int or j['runner_group_id'] <= 0
                           or j['labels'] != [pool_label] for j in samples)):
                raise ValueError('expected the configured ARM pool for every sample')
    waits, setup, uploads = [], [], []

    def clock(value):
        # Python before 3.11 needs an explicit UTC offset for GitHub timestamps.
        return datetime.fromisoformat(value[:-1] + '+00:00' if value.endswith('Z') else value)

    start = min(clock(j['created_at']) for j in jobs)
    for j in tools + samples:
        # The pilot moves only samples. The binary producer stays hosted.
        hosted = source != 'pool' or j['name'] == producer
        if (j['status'] != 'completed' or j['conclusion'] != 'success'
                or (hosted and (j['labels'] != [system] or type(j['runner_group_id']) is not int
                                or j['runner_group_id'] != 0))):
            placement = f'hosted {system}' if hosted else 'configured ARM pool'
            raise ValueError(f"not a successful {placement} job: {j['id']}")
        created, started, ended = (clock(j[k]) for k in ('created_at', 'started_at', 'completed_at'))
        if not created <= started <= ended:
            raise ValueError('invalid job timestamps')
        wait = (started - created).total_seconds()
        if j['name'] == producer:
            print(f"{producer} {j['id']}: wait {wait:g}s, running {(ended - started).total_seconds():g}s")
            continue
        waits.append(wait)
        steps = j['steps']
        restores = [s for s in steps if s['name'].startswith('Run bash crates/fori/ci/compat_clients.sh')
                    and 'restore-' in s['name']]
        if len(restores) != len(tools) or any(s['conclusion'] != 'success' for s in restores):
            raise ValueError('inconsistent shared producer and restore steps')
        [upload] = [s for s in steps if s['name'].startswith('Run actions/upload-artifact@')]
        [controls] = [s for s in steps if s['name'] == 'Run ./crates/fori/ci']
        if any(s['conclusion'] != 'success' for s in (upload, controls)):
            raise ValueError('missing successful setup or upload')
        a, b = (clock(controls[k]) for k in ('started_at', 'completed_at'))
        done = clock(upload['completed_at'])
        if not started <= a <= b <= done <= ended:
            raise ValueError('invalid step timestamps')
        if source:
            [receipt] = [s for s in steps if s['name'] == 'Bind returned samples to the restored client']
            [restore] = restores
            if (receipt['conclusion'] != 'success'
                    or restore['name'] != 'Run bash crates/fori/ci/compat_clients.sh restore-bench'):
                raise ValueError('missing successful pilot restore or client binding')
            previous = controls
            for step in (restore, receipt, upload):
                if (step['number'] <= previous['number']
                        or not clock(previous['completed_at']) <= clock(step['started_at']) <= clock(step['completed_at'])):
                    raise ValueError('invalid pilot restore, client binding or upload order')
                previous = step
        setup.append((b - a).total_seconds())
        uploads.append(done)
    elapsed = (max(uploads) - start).total_seconds()
    placement = 'configured ARM pool' if source == 'pool' else f'hosted {system}'
    print(f'Run {run[0]}: {len(samples)} {placement} jobs, group {samples[0]["runner_group_id"]}; '
          f'wait median/max {statistics.median(waits):g}/{max(waits):g}s, '
          f'CI action median {statistics.median(setup):g}s, first job creation to last upload {elapsed:g}s')


def pilot(before, after):
    # load() supplies the same ten artifact slots in plan order on both sides.
    git = set()
    noisier = False
    for i, jobs in enumerate(zip(before, after, strict=True), 1):
        deviations = []
        for job, source in zip(jobs, ('hosted', 'pool'), strict=True):
            key = join.machine(job.values())
            if key[2] != source:
                raise ValueError('need hosted then pool controls on every replica')
            sample = next(iter(job.values()))['host']['arm_sample']
            git.add(sample['git_sha256'])
            ratio, mid, tail = join.spread(sample)
            print(f'{i}: {join.cell(join.machine_name(key))} Git/Git {ratio:.4f}, '
                  f'median/p95 deviation {mid:.3%}/{tail:.3%}')
            deviations.append((mid, tail))
        noisier |= any(pool > hosted for hosted, pool in zip(*deviations))
    if len(git) != 1:
        raise ValueError('need identical Git binaries')
    print('Keep hosted: wider control spread.' if noisier else 'Pool controls no noisier in this pilot.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--arm-pilot', action='store_true', help='compare hosted then pool Git/Git controls only')
    parser.add_argument('--pool-label', help='expected configured ARM runner label for --arm-pilot')
    parser.add_argument('--jobs', action='store_true', help='also check completed hosted jobs.json snapshots')
    parser.add_argument('--by-cpu', action='store_true', help='compare only matching recorded processor models')
    parser.add_argument('panel', choices=['ubuntu-24.04-arm', 'macos-26', 'transfer'])
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    args = parser.parse_args()
    if args.arm_pilot:
        if args.panel != 'ubuntu-24.04-arm' or args.by_cpu or args.jobs or not args.pool_label:
            parser.error('pilot needs Linux hour runs and --pool-label, without --jobs or --by-cpu')
    elif args.pool_label is not None:
        parser.error('--pool-label requires --arm-pilot')
    old, before = load(args.before, args.panel, pilot=args.arm_pilot)
    new, after = load(args.after, args.panel, pilot=args.arm_pilot)
    if old[0] == new[0]:
        parser.error('supply two independent runs')
    print(f'{args.panel}: {old[0]} ({old[1]}) → {new[0]} ({new[1]})\n')
    if args.jobs:
        schedule(args.before, args.panel, old)
        schedule(args.after, args.panel, new)
    if args.arm_pilot:
        if old[1] != new[1]:
            parser.error('pilot needs two Linux hour runs at one revision')
        schedule(args.before, args.panel, old, source='hosted')
        schedule(args.after, args.panel, new, source='pool', pool_label=args.pool_label)
        return pilot(before, after)
    if args.by_cpu or args.panel == 'transfer' or len({model(j.values()) for j in before + after}) > 1:
        return by_cpu(before, after, args.panel == 'transfer')
    compare(before, after)
    for run, jobs in [(old, before), (new, after)]:
        print(f'\n## Run {run[0]}')
        join.service_report(jobs)


if __name__ == '__main__':
    main()
