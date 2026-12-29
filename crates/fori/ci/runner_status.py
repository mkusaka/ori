"""Inspect saved Actions jobs responses without contacting or changing CI."""
import argparse
from collections import Counter
from datetime import datetime
import json
from pathlib import Path


def classify(job):
    if job['status'] != 'completed':
        return job['status']
    if job['conclusion'] != 'failure':
        return job['conclusion']
    steps = job['steps']
    if any(step['conclusion'] == 'failure' for step in steps):
        return 'failed-step'
    # A lost runner leaves a started step open. Never infer this from an
    # empty log or an unassigned job's synthetic start timestamp alone.
    if job.get('runner_id') and any(step['started_at'] and not step['completed_at']
                                    and not step['conclusion'] for step in steps):
        return 'interrupted?'
    return 'unexplained'


def peak(intervals):
    # End before start at ties: adjacent jobs need not overlap.
    events = [(t, delta) for start, end in intervals if start < end
              for t, delta in ((start, 1), (end, -1))]
    active = maximum = 0
    when = None
    for t, delta in sorted(events):
        active += delta
        if active > maximum:
            maximum, when = active, t
    return maximum, when


def seconds(start, end):
    return (datetime.fromisoformat(end.replace('Z', '+00:00')) -
            datetime.fromisoformat(start.replace('Z', '+00:00'))).total_seconds()


def stage(name):
    if name == 'Run ./crates/fori/ci':
        return 'native'
    if name.startswith(('Run actions/cache', 'Post Run actions/cache', 'Post Run ./crates/fori/ci')):
        return 'cache/post'
    if name.startswith(('Run actions/download-artifact@', 'Run actions/upload-artifact@')):
        return 'artifacts'
    if name.startswith(('Set up ', 'Run actions/checkout@', 'Post Run actions/checkout@', 'Complete ')):
        return 'setup'
    if name.startswith(('Run cargo test ', 'Run cargo clippy ', 'Run cargo fmt ',
                        'Run sh compat/verify/ci.sh run ', 'Run python3 -B -m unittest ',
                        'Run bash crates/fori/ci/compare.sh ', 'Run FORI="$FORI_GIT" bash crates/fori/ci/compare.sh ')):
        return 'checks'
    return 'other'


def job_times(job):
    # The service can leave a step open for minutes after losing contact.
    # Never assign that tail to the last test or to a cache operation.
    start, end = job['started_at'], job['completed_at']
    cursor = start
    times = Counter()
    longest = (0, '')
    for step in job['steps']:
        lo, hi = step['started_at'], step['completed_at']
        if not lo or not hi or step['conclusion'] == 'skipped':
            continue
        lo, hi = max(cursor, lo), min(end, hi)
        if hi <= lo:
            continue
        elapsed = seconds(lo, hi)
        cursor = hi
        times[stage(step['name'])] += elapsed
        longest = max(longest, (elapsed, step['name']))
    times['gap'] = seconds(start, end) - sum(times.values())
    return times, longest


def native_times(path):
    # Nested composite steps are only visible in full job logs. Require a
    # following group boundary; a truncated last command has no duration.
    times = Counter()
    if not path.is_file():
        return times
    commands = {'rustup toolchain install': 'rustup', 'echo "key=': 'prefix',
                'actions/cache@': 'restore', 'bash crates/fori/ci/upstream.sh': 'git',
                'host=$(rustc -vV': 'build'}
    previous = None
    with path.open(encoding='utf-8-sig', errors='replace') as lines:
        for line in lines:
            stamp, sep, command = line.partition(' ##[group]Run ')
            if not sep or len(stamp) not in (20, 27, 28) or not stamp.endswith('Z'):
                continue
            # Actions logs use seven fractional digits; older Python accepts six.
            try:
                instant = datetime.fromisoformat(stamp[:-1][:26])
            except ValueError:
                continue
            if previous is None:
                if command.strip() == './crates/fori/ci':
                    previous = 'wrapper', instant
                continue
            label, start = previous
            if instant < start:
                break
            times[label] += (instant - start).total_seconds()
            label = next((v for k, v in commands.items() if command.startswith(k)), None)
            if not label:
                break
            previous = label, instant
    return times


def timing_report(path, jobs):
    closed = [job for job in jobs if job.get('runner_id') and job['started_at'] and job['completed_at']
              and job['completed_at'] >= job['started_at']]
    if not closed:
        print('timing: no closed assigned jobs')
        return False
    first = min(job['created_at'] for job in jobs)
    last = max(closed, key=lambda job: job['completed_at'])
    total = wait_total = 0
    categories = Counter()
    for job in sorted(closed, key=lambda j: seconds(j['started_at'], j['completed_at']), reverse=True):
        elapsed = seconds(job['started_at'], job['completed_at'])
        total += elapsed
        wait = max(0, seconds(job['created_at'], job['started_at']))
        wait_total += wait
        times, (longest, name) = job_times(job)
        categories.update(times)
        detail = ' '.join(f'{key}={value:g}' for key, value in times.most_common())
        print(f"job {job['id']} wait={wait:g} run={elapsed:g} {detail} longest={longest:g}s {name} | {job['name']}")
        if times['native']:
            nested = native_times(path.with_name(f"{job['id']}.log"))
            if nested and sum(nested.values()) <= times['native'] + 2:
                print('  nested estimates:', ' '.join(f'{k}={v:.1f}' for k, v in nested.items()))
    coverage = 'partial' if len(closed) != len(jobs) else 'closed'
    print('step seconds:', ' '.join(f'{key}={value:g}' for key, value in categories.most_common()))
    print(f"timing {coverage} jobs={len(closed)}/{len(jobs)} wait={wait_total:g}s minutes={total/60:.2f} "
          f"span={seconds(first, last['completed_at']):g}s last={last['id']} {last['name']}")
    return len(closed) == len(jobs)


def inspect(paths, *, timings=False):
    seen = set()
    pools = {}
    pickups = {}
    review = False
    for path in paths:
        data = json.loads(path.read_text())
        if data['total_count'] != len(data['jobs']):
            raise ValueError(f'{path}: incomplete jobs response')
        states = Counter()
        for job in data['jobs']:
            if job['id'] in seen:
                raise ValueError(f"duplicate job {job['id']}")
            seen.add(job['id'])
            state = classify(job)
            if state == 'skipped':
                continue
            states[state] += 1
            label = ','.join(job['labels']) or 'unlabeled'
            if state != 'success':
                review = True
                print(job['run_id'], job['id'], label, state, job['name'],
                      job['created_at'], job['started_at'] if job.get('runner_id') else 'unassigned',
                      job['completed_at'] or '-')
            if not job.get('runner_id') or not job['started_at']:
                continue
            if any(step['conclusion'] == 'success' for step in job['steps']):
                pickup = (job['started_at'], job['id'])
                pickups[label] = max(pickup, pickups.get(label, pickup))
            if job['completed_at']:
                pools.setdefault(label, []).append((job['started_at'], job['completed_at']))
        if timings:
            jobs = [j for j in data['jobs'] if j['conclusion'] != 'skipped']
            if len({(j['run_id'], j['run_attempt']) for j in jobs}) > 1:
                raise ValueError(f'{path}: use one run attempt per timing snapshot')
            if not timing_report(path, jobs):
                review = True
        if not states:
            review = True
        print(path, dict(states) or 'no executed jobs')
    for label, (start, job_id) in pickups.items():
        print(label, 'latest start with a successful step:', start, 'job', job_id)
    if timings:
        count, when = peak(interval for pool in pools.values() for interval in pool)
        print('combined closed job intervals: peak', count, 'at', when)
    for label, intervals in pools.items():
        count, when = peak(intervals)
        duration = sum(seconds(start, end) for start, end in intervals if start < end)
        print(label, 'closed job intervals: peak', count, 'at', when, 'minutes', round(duration/60, 2))
    return int(review)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--timings', action='store_true', help='show job and step seconds and combined peak')
    parser.add_argument('paths', type=Path, nargs='+')
    args = parser.parse_args()
    raise SystemExit(inspect(args.paths, timings=args.timings))
