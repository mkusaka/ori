"""Review default integrated work-count assignments, timings and cached reports."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import sys
from zipfile import BadZipFile, ZipFile

from fast_main import check_steps
from log_spans import original_jobs
from runner_status import manifest, seconds

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'bench'))
from client_receipt import unique_fields
import shards


RESTORE = 'Restore static clients and install runtime dependencies'
LEGACY = 'Compare with the first parent when available'
LIMITS = hashlib.sha256((Path(shards.__file__).parent / 'limits.json').read_bytes()).hexdigest()


def assignments(jobs):
    rows = shards.plan('counts', '')
    counts = {name: job for name, job in jobs.items() if name.startswith('ci / counts (')}
    batches = shards.count_batches(rows, '')
    grouped = {'ci / counts (' + group[0]['id'] + ')': group for group in batches}
    if counts.keys() == grouped.keys():
        return 'batched', [(counts[name], group) for name, group in grouped.items()]
    old = {}
    for row in rows:
        name = f"ci / counts ({row['id']}, {row['size']}, {row['ops']})"
        # The API shortens long matrix names. Check every visible character;
        # only the report can establish which operations actually ran.
        if name not in counts and len(name) > 105:
            name = name[:102] + '...'
        old[name] = [row]
    if counts.keys() != old.keys():
        raise ValueError('expected the complete default count matrix at this revision')
    return 'standalone', [(counts[name], group) for name, group in old.items()]


def report_rows(path, digest, panel):
    if path.stat().st_size > 1 << 20:
        raise ValueError('oversized counts ZIP')
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f'{panel["id"]}: wrong ZIP digest')
    with ZipFile(io.BytesIO(data)) as archive:
        if archive.namelist() != ['counts.json'] or archive.getinfo('counts.json').file_size > 2 << 20:
            raise ValueError('expected one bounded counts.json')
        report = json.loads(archive.read('counts.json'), object_pairs_hook=unique_fields)
    if (report['platform'] != 'Linux x86_64' or report['limits'] != LIMITS
            or report['allocation_probe'] != 'callgrind-static'):
        raise ValueError('unexpected count platform, limits or allocation probe')
    expected = {size + '/' + op for size in ('small', 'middle') for op in panel['ops'].split()}
    rows = report['rows']
    if rows.keys() != expected:
        raise ValueError(f'{panel["id"]}: wrong operation inventory')
    errors = []
    for key, arms in rows.items():
        if arms.keys() != {'git', 'fori'}:
            raise ValueError(f'{key}: wrong clients')
        for side, row in arms.items():
            if 'error' in row:
                errors.append(key + ':' + side)
                continue
            values = [row['instructions'], row['allocations'], row['bytes_read'], *row['syscalls'].values()]
            if any(type(v) is not int or v < 0 for v in values) or not row['instructions']:
                raise ValueError(f'{key}: invalid {side} counts')
    return len(rows), errors


def timing(label, slots):
    durations = [duration for _, duration in slots]
    span = max(start + duration for start, duration in slots)
    print(f'{label} starts={len(slots)} minutes={sum(durations)/60:.2f} span={span}s '
          f'max={max(durations)}s max/min={max(durations)/min(durations):.2f}')


def inspect(root, head):
    run, actual, jobs = original_jobs(root)
    if str(run) != root.name or head != actual:
        raise ValueError('wrong run directory or requested head')
    items = manifest(root / 'artifacts.json', run, head)
    layout, groups = assignments(jobs)
    expected = {f"counts-{row['id']}-{head}" for _, group in groups for row in group}
    if any(name.startswith(('counts-', 'manual-counts-')) and name not in expected for name in items):
        raise ValueError('unexpected count artifact')
    pools = set()
    for job, _ in groups:
        labels = job['labels']
        if not isinstance(labels, list) or not labels or not all(isinstance(s, str) and s for s in labels):
            raise ValueError('missing count labels')
        pools.add(tuple(sorted(labels)))
    if len(pools) != 1:
        raise ValueError('inconsistent count labels')
    print(f'run={run} head={head} layout={layout} labels={pools.pop()}')
    slots, costs = {}, {}
    origin = min(job['created_at'] for job, _ in groups)
    verified = total = errors = 0
    for job, group in groups:
        number = job['id']
        if type(number) is not int or number <= 0:
            raise ValueError('invalid count job ID')
        if job['status'] != 'completed' or job['conclusion'] != 'success':
            print(f"job={number} excluded {job['status']} {job['conclusion']}")
            continue
        if type(job['runner_id']) is not int or job['runner_id'] <= 0:
            raise ValueError('missing count runner assignment')
        commands = ['download', RESTORE, 'download']
        if layout == 'standalone':
            commands.extend([LEGACY, 'upload'])
        else:
            for panel in group:
                commands.extend([f"Compare work counts {panel['id']}", f"Publish work counts {panel['id']}"])
        steps = check_steps(job, commands)
        duration = int(seconds(job['started_at'], job['completed_at']))
        slots[group[0]['id']] = int(seconds(origin, job['started_at'])), duration
        wait = int(seconds(job['created_at'], job['started_at']))
        setup = int(seconds(job['started_at'], steps[4]['started_at']))
        print(f'job={number} wait={wait}s setup={setup}s execution={duration}s')
        for i, panel in enumerate(group):
            trial, publish = steps[4+2*i:6+2*i]
            cost = int(seconds(trial['started_at'], trial['completed_at']))
            upload = int(seconds(publish['started_at'], publish['completed_at']))
            if not cost:
                raise ValueError('empty comparison interval')
            costs[panel['id']] = cost + upload
            name = f"counts-{panel['id']}-{head}"
            path = root / (name + '.zip')
            artifact, digest = items.get(name, (None, None))
            cached = path.is_file()
            print(f"  {panel['id']} compare={cost}s publish={upload}s artifact={artifact} zip={cached}")
            if cached:
                count, failed = report_rows(path, digest, panel)
                verified += 1
                total += count
                errors += len(failed)
                if failed:
                    print('  error arms:', ', '.join(failed))
    if len(slots) == len(groups):
        timing('observed', slots.values())
        if layout == 'standalone':
            projected = []
            for first, *peers in shards.count_batches(shards.plan('counts', ''), ''):
                start, duration = slots[first['id']]
                projected.append((start, duration + sum(costs[row['id']] for row in peers)))
            timing('model', projected)
    print(f'closed-success={len(slots)}/{len(groups)} reports={verified}/{len(expected)} '
          f'rows={total} errors={errors}')
    return verified == len(expected) and not errors


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('head')
    args = parser.parse_args()
    try:
        raise SystemExit(0 if inspect(args.directory, args.head) else 1)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, BadZipFile, RuntimeError) as exc:
        parser.error(str(exc))
