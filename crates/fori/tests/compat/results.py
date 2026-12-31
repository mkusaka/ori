"""Check a compatibility result against the scenario registry of the tested revision."""
import argparse
from collections import Counter
import heapq
import json
from pathlib import Path
import re
import zipfile

from run import cases, comparison_part, files_only_gap, KINDS, PROGRESS_ERROR, PROGRESS_STEPS
from tables import geometric_weight


def load(path):
    if path.suffix != '.zip':
        return json.loads(path.read_bytes())
    return load_zip(path)


def load_zip(source):
    with zipfile.ZipFile(source) as archive:
        if archive.namelist().count('run.json') != 1:
            raise ValueError('expected exactly one run.json')
        if archive.getinfo('run.json').file_size > 64 << 20:
            raise ValueError('oversized run.json')
        return json.loads(archive.read('run.json'))


def parent_summary(row):
    """Show physical differences without treating compressed sizes as comparable state."""
    panel = row.get('parent_tables', {})
    version = 1 if row['kind'] == 'sha1-reftable' else 2
    latest = None
    for phase in ('before', 'after'):
        records = []
        for side in ('upstream', 'candidate'):
            stack = panel.get(phase, {}).get(side)
            if not isinstance(stack, list) or not stack:
                raise ValueError(f'missing parent stack {phase} {side}')
            parts = []
            previous = None
            for item in stack:
                first, last = item['range']
                size, weight = item['bytes'], item['weight']
                if (not all(type(n) is int for n in (first, last, size, weight))
                        or first < 0 or first > last or (previous is not None and first <= previous)
                        or weight < 1 or weight != geometric_weight(size, version)):
                    raise ValueError(f'invalid parent table {phase} {side}')
                previous = last
                for field in ('refs', 'logs'):
                    if not isinstance(item[field], list):
                        raise ValueError(f'invalid parent {field} {phase} {side}')
                    for update, name, value in item[field]:
                        if (type(update) is not int or not first <= update <= last or not isinstance(name, str)
                                or (field == 'refs' and (type(value) is not int or not 0 <= value <= 3))
                                or (field == 'logs' and value is not None and not isinstance(value, str))):
                            raise ValueError(f'invalid parent {field} {phase} {side}')
                parts.append(f'{first}-{last}: {size} bytes, weight {weight}')
            if not all(any(item[field] for item in stack) for field in ('refs', 'logs')):
                raise ValueError(f'empty parent records {phase} {side}')
            records.append([(t['range'], t['refs'], t['logs']) for t in stack])
            print(f'- Parent tables {phase} ({side}): ' + '; '.join(parts))
        if row['result'].startswith('equal'):
            if records[0] != records[1]:
                raise ValueError(f'contradictory parent records {phase}')
            end = panel[phase]['upstream'][-1]['range'][1]
            if latest is not None and end <= latest:
                raise ValueError('recursive checkout did not advance the parent stack')
            latest = end


def join(paths, parts=2):
    if len(paths) != parts:
        raise ValueError(f'expected {parts} comparison parts')
    rows = []
    for part, path in enumerate(paths, 1):
        batch = load(path)
        if not isinstance(batch, list) or not batch or any(row.get('part') != part for row in batch):
            raise ValueError(f'expected comparison part {part}')
        rows.extend(batch)
    return rows


def review(rows, kind, pattern='', *, self_test=False, part=0, parts=2):
    pending = {name for name in cases if re.search(pattern, name)
               and (not part or comparison_part(kind, name, parts) == part)}
    if not pending or not isinstance(rows, list):
        raise ValueError('expected a nonempty scenario selection and a result list')
    counts = Counter()
    steps = 0
    split = part or any('part' in row for row in rows)
    for row in rows:
        name = row['scenario']
        if split and (type(row.get('part')) is not int or row['part'] != comparison_part(kind, name, parts)):
            raise ValueError(f'{name}: wrong comparison part')
        if row['kind'] != kind or name not in pending:
            raise ValueError(f'{name}: wrong kind, duplicate or unplanned scenario')
        pending.remove(name)
        result = row['result']
        if result not in ('equal', 'equal, other wording', 'not supported', 'not exercised', 'different', 'failed',
                          'unverified-progress'):
            raise ValueError(f'{name}: unknown result')
        n = row['steps']
        if type(n) is not int or n < 0 or (result == 'not exercised' and n):
            raise ValueError(f'{name}: invalid step count')
        steps += n
        counts[result] += 1
        if result in ('failed', 'different'):
            continue  # A failed fixture may not have reached both checks.
        if split and name == 'names.config-edits' and n != (4000 if parts == 2 and kind == 'sha1-files' and not self_test else 8):
            raise ValueError('wrong configuration stress count')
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
        if result != 'unverified-progress' and 'progress' in row:
            raise ValueError(f'{name}: replay refusal reported as {result}')
        if result == 'unverified-progress':
            proof = row.get('progress')
            if (self_test or PROGRESS_STEPS.get(name) != n or checks['candidate']['exit'] != 0
                    or not isinstance(proof, dict) or type(proof.get('upstream')) is not int
                    or proof['upstream'] != 0 or type(proof.get('candidate')) is not int or proof['candidate'] != 128
                    or not isinstance(proof.get('error'), str) or not proof['error'].startswith(PROGRESS_ERROR.decode())):
                raise ValueError(f'{name}: invalid replay refusal evidence')
            print(f'- {name} step {n}: Git continued; fori refused (unverified-progress)')
        if result == 'not supported':
            if self_test:
                raise ValueError(f'{name}: unexpected refusal in Git self-comparison')
        elif checks['upstream'] != checks['candidate']:
            raise ValueError(f'{name}: fsck findings differ')
    if pending:
        raise ValueError(f'{len(pending)} missing scenarios; first: {min(pending)}')
    label = f'{kind} part {part}/{parts} (partial)' if part else kind
    print(f'### {label}: {len(rows)} scenarios, {steps} paired commands')
    print(dict(counts))
    if kind.endswith('-reftable'):
        for row in rows:
            if row['scenario'] != 'submodule.recursive-names':
                continue
            try:
                parent_summary(row)
            except (AttributeError, KeyError, TypeError, ValueError) as exc:
                if row['result'].startswith('equal'):
                    raise ValueError('incomplete recursive parent diagnostics') from exc
                print('Recursive parent diagnostics incomplete')
    return int(bool(counts['different'] or counts['failed']))


def pool_span(durations, workers):
    # Schedule whole scenarios on the next free worker. No gain from empty slots.
    free = [0] * min(workers, len(durations))
    for duration in durations:
        heapq.heapreplace(free, free[0] + duration)
    return max(free)


def timings(rows):
    # Called after review has checked the exact registry selection and verdicts.
    parts = {row.get('part') for row in rows}
    if len(parts) > 1:
        # Each runner has its own clock origin and worker pool.
        for part in sorted(parts):
            print(f'Part {part} timings:')
            timings([row for row in rows if row['part'] == part])
        return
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
    mode = parser.add_mutually_exclusive_group()
    parser.add_argument('--parts', type=int, choices=(2, 3), default=2, help='three for macOS, two for Linux')
    mode.add_argument('--part', type=int, choices=(0, 1, 2, 3), default=0)
    mode.add_argument('--join', nargs='+', type=Path, help='check all comparison parts and write the complete panel')
    parser.add_argument('--timings', action='store_true', help='require and summarize scenario worker intervals')
    args = parser.parse_args()
    if (args.part or args.join) and (args.filter or not args.timings):
        parser.error('parts require an unfiltered timed panel')
    rows = join(args.join, args.parts) if args.join else load(args.path)
    status = review(rows, args.kind, args.filter, self_test=args.self_test, part=args.part, parts=args.parts)
    if args.timings:
        timings(rows)
    if args.join:
        # Publish a complete red comparison for diagnosis, never a partial inventory.
        with args.path.open('x') as report:
            json.dump(rows, report)
    raise SystemExit(status)
