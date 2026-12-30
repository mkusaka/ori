"""Measure completed fast main checks in a saved Actions listing, without polling."""
import argparse
from collections import Counter, defaultdict
from datetime import datetime
from pathlib import Path
import re
from statistics import median

from runner_status import listed_jobs, seconds


NATIVE = 'Run ./crates/fori/ci'
CONTROLS = [NATIVE, 'Run bash crates/fori/ci/compare.sh controls', 'upload']
LINT = [NATIVE, 'Run python3 ci/check.py',
        'Run python3 -B -m unittest discover -s crates/fori/ci -p test_native_setup.py -v',
        'Check the independent TLS workspace and licence boundary', 'Run cargo fmt --all --check',
        'Run cargo clippy --locked --workspace --all-targets -- -D warnings',
        'Run python3 -B -m unittest discover -s crates/fori/ci -p test_control_jobs.py -v']
TESTS = [NATIVE, 'Run cargo test --locked --workspace --no-fail-fast',
         'Test the optional HTTP transport separately']


def step_key(name):
    if name in ('checkout', 'upload', 'download'):
        raise ValueError('expected a pinned action in check inventory')
    for action in ('checkout', 'upload-artifact', 'download-artifact'):
        if re.fullmatch(rf'Run actions/{action}@[0-9a-f]{{40}}', name):
            return action.removesuffix('-artifact')
    return name


def timestamp(value):
    if len(value) != 20:
        raise ValueError('expected UTC timestamp')
    return datetime.strptime(value, '%Y-%m-%dT%H:%M:%SZ')


def check_steps(job, expected):
    cursor = timestamp(job['started_at'])
    end = timestamp(job['completed_at'])
    if not timestamp(job['created_at']) <= cursor < end:
        raise ValueError(f"{job['id']}: invalid job interval")
    steps = []
    for step in job['steps']:
        if step['conclusion'] == 'skipped':
            continue
        lo, hi = timestamp(step['started_at']), timestamp(step['completed_at'])
        if step['conclusion'] != 'success' or not cursor <= lo <= hi <= end:
            raise ValueError(f"{job['id']}: inconsistent step {step['name']}")
        cursor = hi
        if (step['name'] not in ('Set up job', 'Complete job', 'Complete runner')
                and not step['name'].startswith('Post Run ')):
            steps.append(step)
    if [step_key(s['name']) for s in steps] != ['checkout', *expected]:
        raise ValueError(f"{job['id']}: unexpected check inventory")
    return steps


def measure(run, jobs):
    roles = {}
    pools = set()
    for job in jobs:
        if job['status'] != 'completed' or job['run_attempt'] != 1:
            raise ValueError('need closed original-attempt jobs')
        if job['conclusion'] == 'skipped' and not job['runner_id']:
            continue
        match = re.fullmatch(r'(tests|lint|controls) \((ubuntu-24\.04(?:-arm)?)\)', job['name'])
        if (not match or match[1] in roles or not job['runner_id'] or not job['labels']
                or type(job['id']) is not int or job['id'] <= 0
                or job['conclusion'] != 'success'):
            raise ValueError(f"{job['id']}: unexpected job or assignment")
        roles[match[1]] = job
        pools.add((match[2], tuple(sorted(job['labels']))))
    if not {'lint', 'tests'} <= roles.keys():
        raise ValueError('missing lint or tests')
    if len(pools) != 1:
        raise ValueError('mixed matrix or runner labels')
    platform, labels = pools.pop()
    tests = check_steps(roles['tests'], TESTS)
    separate = 'controls' in roles
    lint = check_steps(roles['lint'], LINT if separate else LINT + CONTROLS)
    controls = check_steps(roles['controls'], CONTROLS) if separate else lint
    first = min(j['created_at'] for j in roles.values())
    last = max(j['completed_at'] for j in roles.values())
    # A run can wait for the concurrency group before any job exists.
    origin = run.get('createdAt', first)
    if timestamp(origin) > timestamp(first):
        raise ValueError('run created after jobs')
    runtime = [seconds(j['started_at'], j['completed_at']) for j in roles.values()]
    values = dict(span=seconds(origin, last), pre_jobs=seconds(origin, first),
                  longest_run=max(runtime),
                  control_finish=seconds(origin, controls[-1]['completed_at']),
                  workspace=seconds(tests[-2]['started_at'], tests[-2]['completed_at']),
                  oracle=seconds(controls[-3]['started_at'], controls[-3]['completed_at']),
                  machine=sum(runtime))
    critical = []
    for role, job in roles.items():
        values[role + '_wait'] = seconds(job['created_at'], job['started_at'])
        if job['completed_at'] == last:
            critical.append(role)
    basis = 'run' if 'createdAt' in run else 'jobs-only'
    if basis == 'jobs-only':
        del values['pre_jobs']
    if 'event' not in run:
        basis += '/event-unknown'
    key = (basis, 'standalone' if separate else 'on-lint', labels, platform)
    return key, values, '+'.join(sorted(critical)), {role: j['id'] for role, j in roles.items()}


def report(path):
    groups = defaultdict(list)
    counts = Counter()
    for run, jobs in listed_jobs(path):
        if run['workflowName'] != 'fori' or run['headBranch'] != 'main' or run.get('event', 'push') != 'push':
            continue
        if not re.fullmatch('[0-9a-f]{40}', run['headSha']):
            raise ValueError('need full main revision')
        label = f"run={run['databaseId']} head={run['headSha']}"
        if run['status'] != 'completed' or run['conclusion'] != 'success':
            state = run['conclusion'] or 'active'
            counts[state] += 1
            print(label, 'excluded', state)
            continue
        key, row, critical, ids = measure(run, jobs)
        counts['measured'] += 1
        groups[key].append((row, critical))
        print(label, *key[:2], ids, f"span={row['span']:g}s last={critical}")
    print('main', dict(counts))
    for (basis, layout, labels, platform), samples in sorted(groups.items()):
        rows = [row for row, _ in samples]
        last = Counter(role for _, role in samples)
        starts = len(rows) * (3 if layout == 'standalone' else 2)
        minutes = sum(row['machine'] for row in rows) / 60
        print(basis, layout, ','.join(labels), f'runs={len(rows)} starts={starts} minutes={minutes:.2f}',
              f"span>=600s={sum(row['span'] >= 600 for row in rows)} last={dict(last)} platform={platform}")
        for field in rows[0]:
            values = sorted(row[field] for row in rows)
            print(f'  {field} median={median(values):g}s p90={values[(9 * len(values) - 1) // 10]:g}s '
                  f'max={values[-1]:g}s')
    return int(not groups or set(counts) != {'measured'})


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('listing', type=Path)
    args = parser.parse_args()
    try:
        raise SystemExit(report(args.listing))
    except (KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
