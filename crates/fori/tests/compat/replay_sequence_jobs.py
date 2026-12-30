"""Compare a full sequence jobs snapshot with the current six-shard plan."""
import argparse
from datetime import datetime
from pathlib import Path
import re

from io_assignments import snapshot
from mixed_jobs import KINDS, sequence_jobs
from replay_arm_io import interval
from sequence_interrupt import CASES


RESTORE = 'Run bash crates/fori/ci/transfer.sh restore-sequence clients.tar'


def trial_times(job, start, end):
    steps = job['steps']
    restores = [i for i, step in enumerate(steps) if step['name'] == RESTORE]
    if len(restores) != 1 or steps[restores[0]]['conclusion'] != 'success':
        raise ValueError(f"{job['id']}: need one successful client restore")
    first = restores[0] + 1
    trials = steps[first:first + 8]
    other = steps[:first] + steps[first + 8:]
    if len(trials) != 8 or any(s['name'].startswith('sha') for s in other):
        raise ValueError(f"{job['id']}: expected eight trials after restore")
    restore, cursor = (datetime.strptime(steps[first - 1][key], '%Y-%m-%dT%H:%M:%SZ')
                       for key in ('started_at', 'completed_at'))
    if not start <= restore <= cursor < end:
        raise ValueError('restore outside job')
    failed = 0
    costs = {}
    for gf, fg in zip(trials[::2], trials[1::2]):
        kind, case, _ = gf['name'].split(' ')
        if kind not in KINDS or case not in CASES or (kind, case) in costs:
            raise ValueError(f"{job['id']}: unexpected pair {gf['name']}")
        costs[kind, case] = 0
        for step, producer in ((gf, 'GF'), (fg, 'FG')):
            if step['name'] != f'{kind} {case} {producer}' or step['conclusion'] not in ('success', 'failure'):
                raise ValueError(f"{job['id']}: incomplete or misplaced trial {step['name']}")
            lo, hi = (datetime.strptime(step[key], '%Y-%m-%dT%H:%M:%SZ')
                      for key in ('started_at', 'completed_at'))
            if not cursor <= lo < hi <= end:
                raise ValueError(f"{job['id']}: invalid interval {step['name']}")
            cursor = hi
            costs[kind, case] += int((hi - lo).total_seconds())
            failed += step['conclusion'] == 'failure'
    if bool(failed) != (job['conclusion'] == 'failure') or any(
            s['conclusion'] not in ('success', 'skipped') for s in other):
        raise ValueError(f"{job['id']}: unexplained job or setup failure")
    return costs, failed


def replay(directory, head):
    if (directory / 'jobs.json').stat().st_size > 8 << 20:
        raise ValueError('oversized jobs snapshot')
    rows = snapshot(directory, 'jobs')
    if not re.fullmatch('[0-9a-f]{40}', head) or any(
            (j['run_id'], j['run_attempt'], j['head_sha']) != (int(directory.name), 1, head) for j in rows):
        raise ValueError('need original attempt, numeric run directory and exact head')
    active = [j for j in rows if j['conclusion'] != 'skipped']
    jobs = {j['name']: j for j in active}
    names = [f'sequence shard {i}' for i in range(6)]
    if len(jobs) != len(active) or set(jobs) != {'plan', 'sequence-tools', *names}:
        raise ValueError('need plan, tools and six distinct sequence jobs')
    origin = datetime.strptime(jobs['plan']['created_at'], '%Y-%m-%dT%H:%M:%SZ')
    ready = origin
    machine = failures = 0
    costs = {}
    offsets = []
    loads = []
    for name in ['plan', 'sequence-tools', *names]:
        job = jobs[name]
        start, end = interval(job)
        created = datetime.strptime(job['created_at'], '%Y-%m-%dT%H:%M:%SZ')
        if not ready <= created <= start:
            raise ValueError(f'{name}: invalid dependency or queue timing')
        duration = int((end - start).total_seconds())
        machine += duration
        if name not in names:
            if job['conclusion'] != 'success' or any(
                    step['conclusion'] not in ('success', 'skipped') for step in job['steps']):
                raise ValueError(f'{name}: prerequisite failed')
            ready = end
            continue
        if not job['labels'] or job['labels'] != jobs['sequence-tools']['labels']:
            raise ValueError('mixed runner labels')
        pairs, failed = trial_times(job, start, end)
        if costs.keys() & pairs.keys():
            raise ValueError('duplicate pair across shards')
        costs.update(pairs)
        failures += failed
        load = sum(pairs.values())
        loads.append(load)
        offsets.append(int((end - origin).total_seconds()) - load)
        print(f"{name} job={job['id']} wait={int((start - created).total_seconds())}s "
              f'run={duration}s trials={load}s failed={failed}/8')
    if set(costs) != {(kind, case) for kind in KINDS for case in CASES}:
        raise ValueError('incomplete trial inventory')
    plan = sequence_jobs(KINDS)
    pairs = [[(p['kind'], p['case']) for p in row['pairs']] for row in plan]
    if (len(pairs) != len(names) or any(len(group) != 4 for group in pairs)
            or {pair for group in pairs for pair in group} != costs.keys()):
        raise ValueError('candidate inventory differs from measured jobs')
    candidate = [sum(costs[pair] for pair in group) for group in pairs]
    print(f'run={directory.name} head={head} starts={len(active)} minutes={machine / 60:.2f} '
          f'failed-steps={failures}/48')
    for label, durations in [('observed', loads), ('model', candidate)]:
        span = max(offset + load for offset, load in zip(offsets, durations))
        print(f'{label} trial-seconds={durations} max/min={max(durations)/min(durations):.2f} span={span}s')
    for kind in KINDS:
        print(kind, {case: costs[kind, case] for case in CASES})
    return int(bool(failures))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('head')
    args = parser.parse_args()
    try:
        raise SystemExit(replay(args.directory, args.head))
    except (KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
