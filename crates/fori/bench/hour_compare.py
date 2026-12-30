"""Compare complete warm hour or transfer runs from local artifact directories."""

import argparse
import hashlib
import json
from pathlib import Path
import random
import re
from datetime import datetime
import statistics

import bench
import join
import shards


def archives(root, prefix, expected):
    artifacts = json.loads((root / 'artifacts.json').read_bytes())['artifacts']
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
    models = {row.get('host', {}).get('cpu') for row in rows}
    if len(models) != 1:
        raise ValueError('inconsistent CPU within a job')
    cpu = models.pop()
    if cpu is not None and (not isinstance(cpu, str) or not cpu.strip()):
        raise ValueError('invalid CPU model')
    return cpu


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


def load(root, platform):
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
    for job, schedule in zip(jobs, expected.values()):
        if job.keys() != schedule.keys():
            raise ValueError('unexpected operation set')
        model(job.values())
        for name, row in job.items():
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
    print(f'Run {run[0]} candidate SHA-256:', candidate(row for job in jobs for row in job.values()))
    return run, jobs


def estimates(jobs, rng):
    panels = {}
    for name in sorted(set().union(*jobs)):
        panel = tuple(i for i, job in enumerate(jobs) if name in job)
        rows = [jobs[i][name] for i in panel]
        point, draws = join.estimate(rows, panel, panels, rng)
        yield name, (point, draws, list(join.metrics(rows)))


def compare(before, after):
    # Replica numbers do not identify the same host across runs. Draw independently.
    rng = random.Random(42)
    old = dict(estimates(before, rng))
    current = dict(estimates(after, rng))
    print('Git / fori; change = new ratio / old ratio. Independent job and pair resampling.\n')
    print('|Operation|Old ×|New ×|New 95%|Change ×|Change 95%|Git ms old → new|fori ms old → new|New below|')
    print('|---|---:|---:|---|---:|---|---:|---:|---|')
    ordered = sorted(current, key=lambda n: current[n][0])
    for name in ordered:
        a, left, first = old[name]
        b, right, last = current[name]
        interval, _ = join.verdict([y / x for x, y in zip(left, right)])
        times = '|'.join(f'{x:.3f} → {y:.3f}' for x, y in zip(first[:2], last[:2]))
        below = '0.95 and 1.2' if b < .95 else '1.2' if b < 1.2 else '—'
        print(f'|{name}|{a:.4f}|{b:.4f}|{join.verdict(right)[0]}|{b/a:.4f}|{interval}|{times}|{below}|')

    print('\n|Operation|Git CPU ms old → new|fori CPU ms old → new|Git peak MiB old → new|fori peak MiB old → new|')
    print('|---|---:|---:|---:|---:|')
    for name in ordered:
        fields = '|'.join(f'{x:.3f} → {y:.3f}' for x, y in zip(old[name][2][2:], current[name][2][2:]))
        print(f'|{name}|{fields}|')


def transfer(root):
    import transfer_profile

    expected = {f'transfer-profile-{size}': size for size in ('small', 'go', 'go-200')}
    run, files = archives(root, 'transfer-profile-', expected)
    rows = {}
    for path, size in zip(files, expected.values()):
        missing = {(op, side) for op in transfer_profile.operations(size) for side in ('git', 'fori')}
        job = json.loads(join.read_archive(path, f'transfer-{size}.json'))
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
    print(f'Run {run[0]} candidate SHA-256:', candidate(row for arms in rows.values() for _, row in arms.values()))
    return run, rows


def large_reads(part, field, minimum, label):
    if field not in part:
        return '—'
    scans = part[field]
    keys = ('calls', 'bytes', 'repeated_bytes')
    if (any(type(scans[k]) is not int or not 0 <= scans[k] <= part[k] for k in keys)
            or scans['bytes'] < minimum * scans['calls'] or scans['repeated_bytes'] > scans['bytes']
            or bool(scans['calls']) != bool(scans['bytes'])):
        raise ValueError(f'invalid large {label} reads')
    return '/'.join(str(scans[k]) for k in keys)


def receiver(row):
    visits = join.closure_visits(row)
    if 'receiver_pread' not in row:
        return visits, '—', '—', '—', '—', '—'
    pack, index = (row['receiver_pread'][k] for k in ('.pack', '.idx'))
    for part in (pack, index):
        repeated = part.get('repeated_bytes', 0)
        if type(repeated) is not int or not 0 <= repeated <= part['bytes']:
            raise ValueError('invalid repeated bytes')
    overlap = '/'.join(str(part.get('repeated_bytes', '—')) for part in (pack, index))
    large = large_reads(pack, 'over_4k', 4097, 'pack')
    prefixes = large_reads(index, 'prefix_over_64k', 65537, 'index')
    return visits, f"{pack['calls']}/{pack['bytes']}", f"{index['calls']}/{index['bytes']}", overlap, large, prefixes


def compare_transfer(before, after, *, counts_only=False):
    if counts_only:
        print('Unmatched fetch jobs: fori work counters only, not elapsed estimates.\n')
    else:
        print('Full transfer medians, five starts per client, not paired. Counts below are fori diagnostics.\n')
    timing = '' if counts_only else 'Old ×|New ×|Git ms old → new|fori ms old → new|'
    print(f'|Operation|{timing}pread64 old → new|Visits old → new|'
          'Receiver pack calls/B old → new|Index calls/B old → new|Repeated B (pack/index) old → new|'
          'Pack >4 KiB calls/B/repeated B old → new|Index prefix >64 KiB calls/B/repeated B old → new|')
    print('|---|' + ('---:|' * (0 if counts_only else 4)) + '---:|---|---:|---:|---:|---:|---:|')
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
        for size in sizes:
            old, new = [[job for job in jobs if next(iter(job)).startswith(size + '/')] for jobs in (a, b)]
            print(f'\n### {size} jobs: {len(old)} → {len(new)}')
            if not cpu or not old or not new:
                print('No CPU match')
                continue
            compare(old, new)
            for label, jobs in [('Before', old), ('After', new)]:
                print(label)
                join.service_report(jobs)
    if unmatched:
        compare_transfer({k: before[k] for k in unmatched}, after, counts_only=True)


def schedule(root, panel, run):
    """Check the hosted job snapshot separately from the measured samples."""
    snapshot = json.loads((root / 'jobs.json').read_bytes())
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
    waits, setup, uploads = [], [], []

    def clock(value):
        # Python before 3.11 needs an explicit UTC offset for GitHub timestamps.
        return datetime.fromisoformat(value[:-1] + '+00:00' if value.endswith('Z') else value)

    start = min(clock(j['created_at']) for j in jobs)
    for j in tools + samples:
        if (j['status'] != 'completed' or j['conclusion'] != 'success'
                or j['labels'] != [system] or j['runner_group_id'] != 0):
            raise ValueError(f"not a successful hosted {system} job: {j['id']}")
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
        setup.append((b - a).total_seconds())
        uploads.append(done)
    elapsed = (max(uploads) - start).total_seconds()
    print(f'Run {run[0]}: {len(samples)} hosted {system} jobs, group 0; '
          f'wait median/max {statistics.median(waits):g}/{max(waits):g}s, '
          f'CI action median {statistics.median(setup):g}s, first job creation to last upload {elapsed:g}s')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--jobs', action='store_true', help='also check completed hosted jobs.json snapshots')
    parser.add_argument('--by-cpu', action='store_true', help='compare only matching recorded processor models')
    parser.add_argument('panel', choices=['ubuntu-24.04-arm', 'macos-26', 'transfer'])
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    args = parser.parse_args()
    old, before = load(args.before, args.panel)
    new, after = load(args.after, args.panel)
    if old[0] == new[0]:
        parser.error('supply two independent runs')
    print(f'{args.panel}: {old[0]} ({old[1]}) → {new[0]} ({new[1]})\n')
    if args.jobs:
        schedule(args.before, args.panel, old)
        schedule(args.after, args.panel, new)
    if args.by_cpu:
        return by_cpu(before, after, args.panel == 'transfer')
    if args.panel == 'transfer':
        return compare_transfer(before, after)
    compare(before, after)
    for run, jobs in [(old, before), (new, after)]:
        print(f'\n## Run {run[0]}')
        join.service_report(jobs)


if __name__ == '__main__':
    main()
