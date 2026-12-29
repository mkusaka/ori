"""Audit mixed-series push archives and estimate scheduling cost from recorded trials."""
import argparse
from collections import Counter
from pathlib import Path
import re
from zipfile import ZipFile

from mixed_jobs import LANES, plan, series_order


def timings(archive, kind, seed, count):
    names = Counter(archive.namelist())
    if names['run.log'] != 1:
        raise ValueError('missing or duplicate run.log')
    log = archive.read('run.log').decode(errors='replace')
    trials = re.findall(r'^series (\S+) seed (\d+): (\d+) steps in ([\d.]+)s$', log, re.M)
    expected = range(seed, seed + count)
    if [(k, int(n)) for k, n, _, _ in trials] != [(kind, n) for n in expected]:
        raise ValueError('missing, duplicate or unexpected seed results')
    results = re.findall(r'^(\S+) (\d+) refused \{[^\n]*?\} (equal|\(.*\))$', log, re.M)
    if [(k, int(n)) for k, n, _ in results] != [(kind, n) for n in expected]:
        raise ValueError('missing, duplicate or unexpected comparison outcomes')
    differences = [f'{k}-{n}' for k, n, result in results if result != 'equal']
    checkpoints = re.findall(r'^reducing .*?; checkpoint: mixed-failures/(.*)\.json$', log, re.M)
    reductions = re.findall(r'^reduced .*? in ([\d.]+)s; replay with --replay mixed-failures/(.*)\.json$', log, re.M)
    costs = {}
    failures = []
    for _, number, steps, seconds in trials:
        n = int(number)
        costs[n] = float(seconds)
        base = f'mixed-failures/{kind}-{n}'
        if names[base + '.full.refs.jsonl.gz'] != 1:
            raise ValueError(f'missing or duplicate history for {base}')
        witnesses = ('.json', '.full.json', '.refs.jsonl.gz')
        if any(base + suffix in names for suffix in witnesses):
            failures.append(f'{kind}-{n}')
            for suffix in witnesses:
                if names[base + suffix] != 1:
                    raise ValueError(f'incomplete witness for {base}')
        elif int(steps) != 100:
            raise ValueError(f'short trial without witness for {base}')
    if differences != failures or checkpoints != failures or [key for _, key in reductions] != failures:
        raise ValueError('reduction logs and witnesses disagree')
    for seconds, key in reductions:
        costs[int(key.rsplit('-', 1)[1])] += float(seconds)
    return costs, len(failures)


def replay(costs):
    seed, count = min(costs), len(costs)
    fixed = [sum(costs[n] for n in range(seed + i*count//LANES, seed + (i+1)*count//LANES))
             for i in range(LANES)]
    queue = [0.] * LANES
    for n in series_order(seed, count):
        queue[queue.index(min(queue))] += costs[n]
    return max(fixed), max(queue)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--x64', action='store_true', help='full x64 plus ARM coverage instead of ARM only')
    args = parser.parse_args()
    rows = plan('push', 'series', '', '', 170, 'fori-ci/mixed-series-replay', x64=args.x64)['series']['include']
    missing = 0
    for system in sorted({row['os'] for row in rows}):
        fixed = queued = 0.
        total = failures = 0
        for row in rows:
            if row['os'] != system:
                continue
            path = args.directory / 'series-{os}-{kind}-seed-{seed}.zip'.format(**row)
            if not path.is_file():
                print('missing', path.name)
                missing += 1
                continue
            with ZipFile(path) as archive:
                costs, failed = timings(archive, row['kind'], row['seed'], row['count'])
            before, after = replay(costs)
            print(f'{path.name}: {len(costs)} seeds, {failed} differences, model {before:.1f}s -> {after:.1f}s')
            total += len(costs)
            failures += failed
            fixed += before
            queued += after
        print(f'{system}: {total} seeds, {failures} differences, modeled worker minutes {fixed/60:.2f} -> {queued/60:.2f}')
    return int(bool(missing))


if __name__ == '__main__':
    raise SystemExit(main())
