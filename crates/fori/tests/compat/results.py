"""Check a compatibility result against the scenario registry of the tested revision."""
import argparse
from collections import Counter
import heapq
import json
from pathlib import Path
import re
import zipfile

from run import cases, files_only_gap, KINDS


def load(path):
    if path.suffix != '.zip':
        return json.loads(path.read_bytes())
    with zipfile.ZipFile(path) as archive:
        if archive.namelist().count('run.json') != 1:
            raise ValueError('expected exactly one run.json')
        return json.loads(archive.read('run.json'))


def review(rows, kind, pattern='', *, self_test=False):
    pending = {name for name in cases if re.search(pattern, name)}
    if not pending or not isinstance(rows, list):
        raise ValueError('expected a nonempty scenario selection and a result list')
    counts = Counter()
    steps = 0
    for row in rows:
        name = row['scenario']
        if row['kind'] != kind or name not in pending:
            raise ValueError(f'{name}: wrong kind, duplicate or unplanned scenario')
        pending.remove(name)
        result = row['result']
        if result not in ('equal', 'equal, other wording', 'not supported', 'not exercised', 'different', 'failed'):
            raise ValueError(f'{name}: unknown result')
        n = row['steps']
        if type(n) is not int or n < 0 or (result == 'not exercised' and n):
            raise ValueError(f'{name}: invalid step count')
        steps += n
        counts[result] += 1
        if result in ('failed', 'different'):
            continue  # A failed fixture may not have reached both checks.
        if result == 'not exercised':
            if not files_only_gap(kind, name):
                raise ValueError(f'{name}: unexpected empty scenario')
        elif not n:
            raise ValueError(f'{name}: no paired command')
        checks = row['fsck']
        for side in ('upstream', 'candidate'):
            check = checks.get(side, {})
            if (type(check.get('exit')) is not int or check['exit'] < 0
                    or not all(isinstance(check.get(k), str) for k in ('stdout', 'stderr'))):
                raise ValueError(f'{name}: missing or invalid {side} fsck')
        if result == 'not supported':
            if self_test:
                raise ValueError(f'{name}: unexpected refusal in Git self-comparison')
        elif checks['upstream'] != checks['candidate']:
            raise ValueError(f'{name}: fsck findings differ')
    if pending:
        raise ValueError(f'{len(pending)} missing scenarios; first: {min(pending)}')
    print(f'### {kind}: {len(rows)} scenarios, {steps} paired commands')
    print(dict(counts))
    return int(bool(counts['different'] or counts['failed']))


def pool_span(durations, workers):
    # Schedule whole scenarios on the next free worker. No gain from empty slots.
    free = [0] * min(workers, len(durations))
    for duration in durations:
        heapq.heapreplace(free, free[0] + duration)
    return max(free)


def timings(rows):
    # Called after review has checked the exact registry selection and verdicts.
    intervals = []
    costs = {}
    workers = None
    for row in rows:
        name = row['scenario']
        timing = row.get('timing')
        if not isinstance(timing, dict):
            raise ValueError(f'{name}: missing worker timing')
        count, start, duration = (timing.get(key) for key in ('workers', 'start_ns', 'elapsed_ns'))
        if (any(type(n) is not int for n in (count, start, duration))
                or not 0 < count < 2**63 or start < 0 or duration <= 0 or start + duration >= 2**63
                or workers is not None and count != workers):
            raise ValueError(f'{name}: invalid worker timing')
        workers = count
        intervals.append((start, start + duration, name))
        costs[name] = duration

    active = []
    peak = 0
    for start, end, _ in sorted(intervals):
        while active and active[0] <= start:
            heapq.heappop(active)
        heapq.heappush(active, end)
        peak = max(peak, len(active))
    if peak > workers:
        raise ValueError('more simultaneous scenarios than workers')

    registry = [costs[name] for name in cases if name in costs]
    longest = sorted(registry, reverse=True)
    _, span, last = max(intervals, key=lambda interval: interval[1])
    total = sum(registry)
    lower = max(longest[0], (total + workers - 1) // workers)
    print(f'Worker pool: {workers} slots, peak {peak}, last finish {span/1e9:.3f}s, '
          f'summed worker time {total/1e9:.3f}s, last scenario `{last}`')
    print(f'Fixed-cost model: registry {pool_span(registry, workers)/1e9:.3f}s, '
          f'longest first {pool_span(longest, workers)/1e9:.3f}s, lower bound {lower/1e9:.3f}s')
    print('Slowest observed scenarios (including setup, checks and cleanup; failures may be partial):')
    for row in sorted(rows, key=lambda r: -costs[r['scenario']])[:10]:
        print(f"- `{row['scenario']}`: {costs[row['scenario']]/1e9:.3f}s, "
              f"start {row['timing']['start_ns']/1e9:.3f}s, {row['steps']} commands, {row['result']}")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path)
    parser.add_argument('kind', choices=KINDS)
    parser.add_argument('--filter', default='')
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--timings', action='store_true', help='require and summarize scenario worker intervals')
    args = parser.parse_args()
    rows = load(args.path)
    status = review(rows, args.kind, args.filter, self_test=args.self_test)
    if args.timings:
        timings(rows)
    raise SystemExit(status)
