"""Inspect saved Actions jobs responses without contacting or changing CI."""
import argparse
from collections import Counter
from datetime import datetime
import json
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'tests/compat'))
from io_assignments import owners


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
    if name in ('Build interposable clients once for all interruption shards',
                'Run # Direct Linux syscalls and static binaries bypass LD_PRELOAD.'):
        return 'build'
    if name in ('Run bash crates/fori/ci/transfer.sh restore-sequence clients.tar',
                'Run bash crates/fori/ci/transfer.sh restore upstream.tar',
                'Run bash crates/fori/ci/compat_clients.sh restore-static',
                'Run bash crates/fori/ci/compat_clients.sh restore',
                'Run bash crates/fori/ci/compat_clients.sh restore-dynamic',
                'Restore static clients and install runtime dependencies',
                'Restore interposable clients and install runtime dependencies',
                'Restore the release client and install runtime dependencies',
                'Restore native clients and install runtime dependencies'):
        return 'setup'
    if name in ('Run bash crates/fori/ci/compat_clients.sh pack',
                'Run bash crates/fori/ci/compat_clients.sh pack-dynamic',
                'Pack only the interposable executable',
                'Pack the regular release for timed races and interruptions',
                'Pack the interposable client and its HTTP sibling',
                'Preserve the resolved executable path used by work counts',
                'Run cli=$(realpath "$FORI")'):
        return 'artifacts'
    if name in ('Check both loaders before publishing the I/O clients',
                'Recover from kernel ENOSPC on a private filesystem',
                'Interrupt add blob workers and publication',
                'Interrupt commit blob workers and publication',
                'Interrupt stash blob workers and publication'):
        return 'checks'
    if re.fullmatch(r'sha(?:1|256)-(?:files|reftable) [a-z-]+ (?:GF|FG)', name):
        return 'checks'
    if name == 'Run ./crates/fori/ci':
        return 'native'
    if name.startswith(('Run args=(--upstream "$FORI_GIT" --fori "$FORI" --kind ',
                        'Run read -ra names <<< "$WRITERS"')):
        return 'checks'
    if re.match(r'^(Trial|Publish) (interrupted|writer-sites|series)-', name):
        return 'checks' if name.startswith('Trial ') else 'artifacts'
    if name.startswith(('Run actions/cache', 'Post Run actions/cache', 'Post Run ./crates/fori/ci')):
        return 'cache/post'
    if name.startswith(('Run actions/download-artifact@', 'Run actions/upload-artifact@',
                        'Publish writer-errors-', 'Publish concurrent seed ', 'Publish work counts ',
                        'Publish storage-', 'Publish random-')):
        return 'artifacts'
    if name.startswith(('Set up ', 'Run actions/checkout@', 'Post Run actions/checkout@', 'Complete ',
                        'Reserve fresh race evidence directories')):
        return 'setup'
    if name in ('Refuse compatibility-format writers before touching state or stdin',
                'Test HTTPS with disposable certificates and Git http-backend',
                'Verify the public repository with the system trust store'):
        return 'checks'
    if name == 'Compare with the first parent when available' or name.startswith('Compare work counts '):
        return 'checks'
    if name.startswith(('Trial storage-', 'Trial random-', 'Run python3 "$SUITE/upkeep_storage.py" ',
                        'Run python3 "$SUITE/upkeep_random.py" ', 'Trial writer-errors-',
                        'Trial concurrent seed ', 'Verify stopped stash for seed ',
                        'Check shared race controls', 'Run cargo test ', 'Run cargo clippy ', 'Run cargo fmt ',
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


def native_times(path, invocations=1):
    # Nested composite steps are only visible in full job logs. Require a
    # following group boundary; a truncated last command has no duration.
    times = Counter()
    if not path.is_file() or path.stat().st_size > 128 << 20:
        return times
    commands = {'rustup toolchain install': 'rustup', 'echo "key=': 'prefix',
                'actions/cache@': 'restore', 'bash crates/fori/ci/upstream.sh': 'git',
                'host=$(rustc -vV': 'build'}
    previous = None
    cache_key = outcome = installed = None
    with path.open(encoding='utf-8-sig', errors='replace') as lines:
        while line := lines.readline(1 << 20):
            if not line.endswith('\n') and len(line) == 1 << 20:
                break
            stamp, _, message = line.partition(' ')
            if len(stamp) not in (20, 27, 28) or not stamp.endswith('Z'):
                continue
            message = message.strip()
            if previous and previous[0] == 'restore':
                if message.startswith(('key: fori-git-', 'key: fori-rust-')):
                    cache_key = message[5:]
                elif cache_key and message == 'Cache restored from key: ' + cache_key:
                    outcome = 'hit'
                elif cache_key and message == 'Cache not found for input keys: ' + cache_key:
                    outcome = 'miss'
            if not message.startswith('##[group]Run ') and message != 'Linux dependencies installed':
                continue
            # Actions logs use seven fractional digits; older Python accepts six.
            try:
                instant = datetime.fromisoformat(stamp[:-1][:26])
            except ValueError:
                continue
            if message == 'Linux dependencies installed':
                if previous and previous[0] == 'git':
                    installed = instant
                continue
            command = message[len('##[group]Run '):]
            if previous is None:
                if command == './crates/fori/ci':
                    previous = 'wrapper', instant
                continue
            label, start = previous
            if instant < start:
                break
            if label == 'restore' and outcome:
                label = f"{cache_key.split('-')[1]}-{outcome}"
            if label == 'git' and installed and start <= installed <= instant:
                times['packages'] += (installed - start).total_seconds()
                start = installed
            times[label] += (instant - start).total_seconds()
            cache_key = outcome = installed = None
            label = next((v for k, v in commands.items() if command.startswith(k)), None)
            # A second setup may follow lint. Exclude everything between the two.
            if not label:
                invocations -= 1
                if invocations <= 0:
                    break
                if command == './crates/fori/ci':
                    label = 'wrapper'
            previous = (label, instant) if label else None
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
            invocations = sum(stage(step['name']) == 'native' and step['conclusion'] != 'skipped'
                              for step in job['steps'])
            nested = native_times(path.with_name(f"{job['id']}.log"), invocations)
            if nested and sum(nested.values()) <= times['native'] + 2:
                print('  nested estimates:', ' '.join(f'{k}={v:.1f}' for k, v in nested.items()))
    coverage = 'partial' if len(closed) != len(jobs) else 'closed'
    print('step seconds:', ' '.join(f'{key}={value:g}' for key, value in categories.most_common()))
    print(f"timing {coverage} jobs={len(closed)}/{len(jobs)} wait={wait_total:g}s minutes={total/60:.2f} "
          f"span={seconds(first, last['completed_at']):g}s last={last['id']} {last['name']}")
    return len(closed) == len(jobs)


def occupancy(intervals):
    changes = Counter()
    for start, end in intervals:
        changes[start] += 1
        changes[end] -= 1
    active = 0
    previous = None
    for instant in sorted(changes):
        if active:
            yield previous, instant, active
        active += changes[instant]
        previous = instant


def delay_for(placed, incoming, limit):
    """Keep the actual overlap if it fits; otherwise reserve a peak-sized window."""
    required, _ = peak(incoming)
    if required > limit:
        raise ValueError(f'one run alone exceeds {limit} machines; reduce its parallelism')
    if peak([*placed, *incoming])[0] <= limit:
        return 0
    start = min(left for left, _ in incoming)
    duration = max(right for _, right in incoming) - start
    candidate = start
    for left, right, used in occupancy(placed):
        if left >= candidate + duration:
            break
        if used + required > limit:
            candidate = max(candidate, right)
    return candidate - start


def stagger_report(batches, limit):
    if limit <= 0 or not batches:
        raise ValueError('expected a positive machine limit and at least one run')
    # Actions jobs timestamps are UTC to whole seconds. Do not mix offset
    # formats or fractional endpoints in the half-open interval sweep.
    for jobs in batches:
        for job in jobs:
            for key in ('created_at', 'started_at', 'completed_at'):
                stamp = job.get(key)
                if not isinstance(stamp, str) or len(stamp) != 20:
                    raise ValueError(f"{job['id']}: missing or invalid {key}")
                datetime.strptime(stamp, '%Y-%m-%dT%H:%M:%SZ')
    origin = min(job['created_at'] for jobs in batches for job in jobs)
    original = []
    placed = []
    runs = set()
    lines = []
    for jobs in batches:
        run = jobs[0]['run_id']
        if run in runs or not jobs[0].get('head_sha') or any(
                job.get('head_sha') != jobs[0]['head_sha'] for job in jobs):
            raise ValueError(f'{run}: expected one snapshot per run and one head SHA')
        runs.add(run)
        intervals = []
        for job in jobs:
            if (classify(job) not in ('success', 'failed-step') or not job.get('runner_id')
                    or any(s['started_at'] and not s['completed_at'] for s in job['steps'])
                    or not job['created_at'] <= job['started_at'] < job['completed_at']):
                raise ValueError(f"{job['id']}: need closed assigned jobs without interruptions")
            intervals.append((seconds(origin, job['started_at']), seconds(origin, job['completed_at'])))
        delay = delay_for(placed, intervals, limit)
        original.extend(intervals)
        placed.extend((start + delay, end + delay) for start, end in intervals)
        finish = max(end for _, end in intervals)
        lines.append(f"run {run} head={jobs[0]['head_sha']} starts={len(jobs)} "
                     f"delay={delay:g}s finish={finish:g}s->{finish + delay:g}s")
    minutes = sum(end - start for start, end in original) / 60
    # Both sums describe the recorded schedule, not additional machine time.
    over = [(end - start, count - limit) for start, end, count in occupancy(original) if count > limit]
    print(f'stagger projection from {origin}, limit={limit}, input priority:')
    print(f'observed above limit={sum(duration for duration, _ in over):g}s '
          f'excess machine-minutes={sum(duration * n for duration, n in over)/60:.2f}')
    for line in lines:
        print(line)
    print(f'starts={len(original)} minutes={minutes:.2f} peak={peak(original)[0]}->{peak(placed)[0]} '
          f'span={max(end for _, end in original):g}s->{max(end for _, end in placed):g}s')


def saved_jobs(path, seen):
    if path.stat().st_size > 8 << 20:
        raise ValueError(f'{path}: oversized jobs snapshot')
    data = json.loads(path.read_text())
    if data['total_count'] != len(data['jobs']):
        raise ValueError(f'{path}: incomplete jobs response')
    for job in data['jobs']:
        if job['id'] in seen:
            raise ValueError(f"duplicate job {job['id']}")
        seen.add(job['id'])
    return data['jobs']


def listed_jobs(path):
    """Match a saved run listing to adjacent RUN_ID/jobs.json snapshots."""
    if path.stat().st_size > 8 << 20:
        raise ValueError(f'{path}: oversized listing')
    runs = json.loads(path.read_text())
    if not isinstance(runs, list) or not runs:
        raise ValueError('need a nonempty run list')
    seen_runs, seen_jobs = set(), set()
    for run in runs:
        number = run['databaseId']
        if type(number) is not int or number <= 0 or number in seen_runs:
            raise ValueError(f'invalid or duplicate run {number}')
        seen_runs.add(number)
        head = run['headSha']
        closed = run['status'] == 'completed'
        if not isinstance(head, str) or not head or closed != bool(run['conclusion']):
            raise ValueError(f'{number}: missing head or inconsistent run status')
        source = path.parent / str(number) / 'jobs.json'
        jobs = saved_jobs(source, seen_jobs) if source.is_file() else []
        attempts = [j['run_attempt'] for j in jobs]
        if any(j['run_id'] != number or j['head_sha'] != head for j in jobs):
            raise ValueError(f'{number}: run or head mismatch')
        if 'attempt' in run:
            attempts.append(run['attempt'])
        if any(type(n) is not int or n < 1 for n in attempts) or len(set(attempts)) > 1:
            raise ValueError(f'{number}: attempt mismatch')
        yield run, jobs


def artifact_rows(path, run, head):
    if path.stat().st_size > 8 << 20:
        raise ValueError('oversized artifact listing')
    data = json.loads(path.read_bytes())
    for item in data['artifacts']:
        source = item['workflow_run']
        if (source['id'], source['head_sha']) != (run, head):
            raise ValueError('wrong artifact run or head')
    return data


def manifest(path, run, head):
    data = artifact_rows(path, run, head)
    if data['total_count'] != len(data['artifacts']):
        raise ValueError('incomplete artifact listing')
    items, ids = {}, set()
    for item in data['artifacts']:
        name, number = item['name'], item['id']
        if (not isinstance(name, str) or not name or name in items
                or type(number) is not int or number <= 0 or number in ids):
            raise ValueError('ambiguous artifact')
        if not re.fullmatch('sha256:[0-9a-f]{64}', item['digest']):
            raise ValueError('invalid artifact digest')
        ids.add(number)
        items[name] = number, item['digest'][7:]
    return items


def writer_publications(jobs, artifacts):
    # A Mac consumer can still be running its second trial after the first upload.
    expected = {}
    for name, (job, _) in owners(jobs).items():
        if job['status'] != 'completed':
            expected.setdefault(job['id'], []).append(name)
    return {number: ([artifacts[name][0] for name in names if name in artifacts], len(names))
            for number, names in expected.items()}


def queue_report(path):
    pools = {}
    oldest = {}
    totals = Counter()
    for run, jobs in listed_jobs(path):
        number, head = run['databaseId'], run['headSha']
        closed = run['status'] == 'completed'
        pending = [j for j in jobs if j['status'] != 'completed']
        label = f"run {number} head={head} {run['workflowName']} {run['headBranch']}"
        if closed:
            # A completed run cannot still need a machine on that attempt.
            # A rerun can also make the listing older than the jobs snapshot.
            totals['terminal'] += 1
            if run['conclusion'] == 'cancelled':
                totals['cancelled'] += 1
            if pending or (not jobs and run['conclusion'] != 'cancelled'):
                totals['reconcile'] += 1
                totals['excluded-open'] += len(pending)
                print(label, run['conclusion'], 'reconcile', f'open={len(pending)} jobs={len(jobs)}')
            continue
        totals['active'] += 1
        if not pending:
            totals['no-open-snapshot'] += 1
            print(label, run['status'], 'no open jobs observed', f'jobs={len(jobs)}')
            continue
        source = path.parent / str(number) / 'artifacts.json'
        assigned = any(j.get('runner_id') for j in jobs)
        # Run-level artifacts do not identify the attempt. Never attribute a
        # previous upload to a rerun or a listing with an unknown attempt.
        writers = (run.get('attempt') == 1 and re.fullmatch('[0-9a-f]{40}', head)
                   and run['workflowName'] == 'fori mixed'
                   and any(j['name'].startswith('writer errors ') for j in pending))
        publications = {}
        if not assigned and source.is_file():
            artifacts = artifact_rows(source, number, head)['artifacts']
            if artifacts:
                totals['reconcile'] += 1
                totals['excluded-open'] += len(pending)
                print(label, 'reconcile: artifacts without assignments', len(artifacts))
                continue
        elif writers and source.is_file():
            publications = writer_publications(jobs, manifest(source, number, head))
        states = Counter()
        excluded = 0
        for job in pending:
            pool = ','.join(sorted(job['labels'])) or 'unlabeled'
            ids, count = publications.get(job['id'], ([], 0))
            if ids:
                print(f"run {number} job={job['id']} open with {len(ids)}/{count} writer artifacts {ids}")
                if not job.get('runner_id'):
                    excluded += 1
                    continue
            if ids and len(ids) == count:
                state = 'published-open'
            elif job.get('runner_id'):
                progress = job.get('started_at') and any(s['conclusion'] == 'success' for s in job['steps'])
                state = 'progress' if progress else 'assigned'
            elif job['status'] == 'queued':
                state = 'waiting'
                created = job['created_at']
                if not isinstance(created, str) or len(created) != 20 or not created.endswith('Z'):
                    raise ValueError(f"{job['id']}: expected UTC creation timestamp")
                candidate = datetime.strptime(created, '%Y-%m-%dT%H:%M:%SZ'), number, job['id']
                oldest[pool] = min(candidate, oldest.get(pool, candidate))
            else:
                state = 'unassigned'
            states[state] += 1
            pools.setdefault(pool, Counter())[state] += 1
        if excluded:
            totals['reconcile'] += 1
            totals['excluded-open'] += excluded
            print(label, 'reconcile: writer artifacts without pickup', excluded)
        print(label, run['status'], dict(states))
    for pool, states in sorted(pools.items()):
        detail = ''
        if pool in oldest:
            created, number, job = oldest[pool]
            detail = f'oldest-created={created.isoformat()}Z run={number} job={job}'
        print('pool', pool, dict(states), detail)
    print('snapshot', totals['terminal'] + totals['active'], 'runs', dict(totals))
    return int(bool(totals['active'] or totals['reconcile']))


def inspect(paths, *, timings=False, stagger=None):
    seen = set()
    pools = {}
    pickups = {}
    batches = []
    review = False
    for path in paths:
        snapshot = saved_jobs(path, seen)
        states = Counter()
        for job in snapshot:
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
        if timings or stagger is not None:
            jobs = [j for j in snapshot if j['conclusion'] != 'skipped']
            if len({(j['run_id'], j['run_attempt']) for j in jobs}) > 1:
                raise ValueError(f'{path}: use one run attempt per timing snapshot')
            if stagger is not None:
                if not jobs:
                    raise ValueError(f'{path}: no jobs to replay')
                batches.append(jobs)
            if timings and not timing_report(path, jobs):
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
    if stagger is not None:
        stagger_report(batches, stagger)
    return int(review)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--queue', action='store_true', help='reconcile one run list with saved job snapshots')
    parser.add_argument('--timings', action='store_true', help='show job and step seconds and combined peak')
    parser.add_argument('--stagger', type=int, metavar='LIMIT',
                        help='model delaying whole runs in input priority order to fit LIMIT machines')
    parser.add_argument('paths', type=Path, nargs='+')
    args = parser.parse_args()
    try:
        if args.queue:
            if len(args.paths) != 1 or args.timings or args.stagger is not None:
                parser.error('--queue requires one run list without --timings or --stagger')
            result = queue_report(args.paths[0])
        else:
            result = inspect(args.paths, timings=args.timings, stagger=args.stagger)
    except (ValueError, KeyError, TypeError, OSError) as error:
        parser.error(str(error))
    raise SystemExit(result)
