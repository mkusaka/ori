"""Audit saved mixed-effects jobs and replay their writer timings on the current plan."""
import argparse
from datetime import datetime
import json
from pathlib import Path
import re
from statistics import median

from mixed_jobs import KINDS, effect_jobs
from writers import WRITERS


def trials(log, writers):
    # Use the actual selection, not the number of jobs, as the coverage key.
    lines = [line.split('Z ', 1)[1] for line in log.splitlines() if 'Z ' in line]
    selections = [line.split()[1:] for line in lines if line.startswith('  WRITERS: ')]
    if selections != [list(writers)]:
        raise ValueError('missing or unexpected writer selection')
    expected = {f'{w} {kind}' if kind else w for w in writers
                for kind in (KINDS if w == 'refs-migrate' else [None])}
    baselines = {}
    results = {}
    summaries = []
    for line in lines:
        baseline = re.fullmatch(r'(.+) baseline ok (\d+) sites', line)
        result = re.fullmatch(r'(.+): (\d+)/(\d+) recovered in (\d+\.\d+)s', line)
        summary = re.fullmatch(r'writers (\d+) planned (\d+) recovered (\d+) failures (\d+)', line)
        if baseline:
            key, sites = baseline.groups()
            if key in baselines or not int(sites):
                raise ValueError(f'duplicate or empty baseline: {key}')
            baselines[key] = int(sites)
        if result:
            key, recovered, sites, duration = result.groups()
            if key in results or baselines.get(key) != int(sites) or int(recovered) > int(sites):
                raise ValueError(f'inconsistent recovery: {key}')
            results[key] = int(recovered), int(sites), float(duration)
        if summary:
            summaries.append(tuple(map(int, summary.groups())))
    if baselines.keys() != expected or results.keys() != expected:
        raise ValueError('missing or unexpected writer/format')
    planned = sum(baselines.values())
    recovered = sum(row[0] for row in results.values())
    if summaries != [(len(writers), planned, recovered, planned - recovered)]:
        raise ValueError('inconsistent job summary')
    return results


def replay(directory):
    snapshot = json.loads((directory / 'jobs.json').read_text())
    jobs = snapshot['jobs']
    if len(jobs) != snapshot['total_count'] or len({(j['run_id'], j['run_attempt']) for j in jobs}) != 1:
        raise ValueError('expected one complete jobs response for one attempt')
    jobs = [job for job in jobs if job['name'].startswith('writer sites ')]
    if len({job['id'] for job in jobs}) != len(jobs):
        raise ValueError('duplicate writer job ID')
    target = effect_jobs()
    if len(jobs) not in (8, len(target)):
        raise ValueError('expected the original or current writer matrix')
    source = {row['shard']: row['writers'].split() for row in target}
    if len(jobs) == 8:
        source = {i: WRITERS[i::8] for i in range(8)}
    timings = {}
    overhead = []
    elapsed = []
    review = False
    for job in jobs:
        shard = int(job['name'].removeprefix('writer sites '))
        if (shard not in source or not job['runner_id'] or not job['started_at'] or not job['completed_at']
                or job['conclusion'] not in ('success', 'failure')):
            raise ValueError(f'duplicate, unknown or incomplete job: {job["id"]}')
        review |= job['conclusion'] != 'success'
        log = (directory / f"{job['id']}.log").read_text(errors='replace')
        rows = trials(log, source.pop(shard))
        if timings.keys() & rows.keys():
            raise ValueError('duplicate trial across jobs')
        timings.update(rows)
        start, end = (datetime.fromisoformat(job[k].replace('Z', '+00:00'))
                      for k in ('started_at', 'completed_at'))
        elapsed.append((end - start).total_seconds())
        remainder = elapsed[-1] - sum(row[2] for row in rows.values())
        # Job timestamps have second precision and each trial rounds to tenths.
        if remainder < -1 - len(rows) * 0.05:
            raise ValueError(f'trial durations exceed job time: {job["id"]}')
        overhead.append(max(0, remainder))
    costs = dict.fromkeys(WRITERS, 0.0)
    for key, (done, count, duration) in sorted(timings.items()):
        costs[key.split()[0]] += duration
        if done != count:
            print(f'review: {key} {done}/{count}')
            review = True
    estimates = [median(overhead) + sum(costs[w] for w in row['writers'].split()) for row in target]
    print(f'{len(costs)} writers, {len(timings)} trials, '
          f'{sum(t[0] for t in timings.values())}/{sum(t[1] for t in timings.values())} recovered')
    print(f'observed consumers: {len(jobs)} jobs, {sum(elapsed)/60:.2f} minutes, longest {max(elapsed):g}s')
    print(f'modeled consumers: {len(target)} jobs, {sum(estimates)/60:.2f} minutes, '
          f'seconds {[round(t, 1) for t in estimates]} including {median(overhead):.1f}s median overhead')
    return int(review)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    try:
        raise SystemExit(replay(parser.parse_args().directory))
    except (ValueError, KeyError, OSError) as exc:
        parser.error(str(exc))
