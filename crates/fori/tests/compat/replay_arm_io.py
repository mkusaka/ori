"""Replay the two ARM writer queues from a saved mixed I/O jobs response."""
import argparse
from datetime import datetime
from pathlib import Path
import re
from zipfile import BadZipFile

from io_assignments import VOLUME_CHECKS, archives, owners, snapshot, zip_evidence
from mixed_jobs import ARM_AFTER_VOLUME, io_jobs
from replay_io import receipts


def interval(job):
    if (not job['runner_id'] or job['status'] != 'completed' or
            job['conclusion'] not in ('success', 'failure')):
        raise ValueError(f"{job['id']}: need a completed assigned job")
    if job['conclusion'] == 'failure' and not any(s['conclusion'] == 'failure' for s in job['steps']):
        raise ValueError(f"{job['id']}: possible interruption")
    start, end = (datetime.strptime(job[key], '%Y-%m-%dT%H:%M:%SZ')
                  for key in ('started_at', 'completed_at'))
    if end <= start:
        raise ValueError(f"{job['id']}: invalid job interval")
    return start, end


def phase_seconds(job, names, start, end):
    # A failed setup or publication isn't a short writer trial.
    phases = [s for s in job['steps'] if s['name'] in names]
    if ([s['name'] for s in phases] != names or phases[-1]['conclusion'] != 'success'
            or any(s['conclusion'] not in ('success', 'failure') for s in phases)
            or any(s['conclusion'] not in ('success', 'skipped') for s in job['steps'] if s['name'] not in names)
            or any(s['conclusion'] == 'failure' for s in phases) != (job['conclusion'] == 'failure')):
        raise ValueError(f"{job['id']}: incomplete trials or publication")
    cursor = start
    seconds = []
    for step in phases:
        lo, hi = (datetime.strptime(step[key], '%Y-%m-%dT%H:%M:%SZ')
                  for key in ('started_at', 'completed_at'))
        if not cursor <= lo <= hi <= end:
            raise ValueError(f"{job['id']}: invalid phase interval")
        seconds.append(int((hi - lo).total_seconds()))
        cursor = hi
    if not all(seconds[:-1]):
        raise ValueError(f"{job['id']}: no measured trial time")
    return sum(seconds[:-1]), seconds[-1]


def queue_times(label, queue, ready, eligible):
    # created_at may be the same for all rows of a single-slot matrix.
    # Charge only the idle gap after the dependency and previous job finish.
    cursor = eligible
    idle = trials = uploads = overhead = 0
    for start, end, name, job in sorted(queue, key=lambda row: row[0]):
        if start < cursor:
            raise ValueError(f"{job['id']}: {label} started before its slot was free")
        trial, upload = phase_seconds(job, ['Trial ' + name, 'Publish ' + name], start, end)
        rest = int((end - start).total_seconds()) - trial - upload
        gap = int((start - cursor).total_seconds())
        idle += gap
        trials += trial
        uploads += upload
        overhead += rest
        cursor = end
        print(f"{label} job={job['id']} gap={gap}s trial={trial}s publish={upload}s other={rest}s")
    delay = int((eligible - ready).total_seconds())
    tail = int((cursor - ready).total_seconds())
    print(f'{label} delay={delay}s idle={idle}s trials={trials}s publish={uploads}s other={overhead}s tail={tail}s')


def workload(named, artifacts, files):
    platform = 'ubuntu-24.04-arm'
    plan = {f"writer-errors-{platform}-{row['shard']}": row
            for row in io_jobs(platform) if row['os'] == platform}
    if plan.keys() != {name for name in named if name.startswith(f'writer-errors-{platform}-')}:
        raise ValueError('need the tested ARM writer plan')
    observed = {name for name in artifacts.keys() | files.keys() if name.startswith('writer-errors-ubuntu-')}
    if observed - plan.keys() - {'writer-errors-ubuntu-24.04-volume'}:
        raise ValueError('unexpected Linux writer archive')
    samples = {}
    for name, row in plan.items():
        job, _ = named[name]
        trial = next(step for step in job['steps'] if step['name'] == 'Trial ' + name)
        start, end = (datetime.strptime(trial[key], '%Y-%m-%dT%H:%M:%SZ')
                      for key in ('started_at', 'completed_at'))
        timings = {}
        if name in files and files[name].stat().st_size > 32 << 20:
            raise ValueError(f'{name}: oversized ARM archive')
        with zip_evidence(name, files, artifacts.get(name)) as (state, stream):
            if stream is None:
                raise ValueError(f'{name}: {state}')
            totals = receipts(files[name], row, stream=stream, timings=timings)
        if totals['baseline_failures'] or (totals['failures'] and trial['conclusion'] != 'failure'):
            raise ValueError(f'{name}: failed baseline or inconsistent verdict')
        # ZIP member times are local, rounded down to two seconds. Use only
        # archives consistent with the UTC trial and the serial producer order.
        previous = datetime(*timings['durability'])
        if previous > end or (start - previous).total_seconds() > 2:
            raise ValueError(f'{name}: durability timestamp outside trial')
        for group in row['writers'].splitlines():
            kind, *writers = group.split()
            stamp, planned, passed, failures, classified = timings[kind]
            current = datetime(*stamp)
            duration = int((current - previous).total_seconds())
            if duration <= 0 or current > end:
                raise ValueError(f'{name}: inconsistent {kind} timestamp')
            if planned - passed > failures + classified:
                raise ValueError(f'{name}: missing trial outcomes')
            key = kind, tuple(writers)
            if key in samples:
                raise ValueError(f'{name}: repeated writer group')
            samples[key] = job['id'], artifacts[name]['id'], duration, planned, failures, classified
            previous = current
        if (end - previous).total_seconds() > 2:
            raise ValueError(f'{name}: last writer timestamp does not match trial end')
    lines = []
    for (kind, writers), (job, artifact, duration, planned, failures, classified) in samples.items():
        algorithm, backend = kind.split('-')
        peer = ('sha256' if algorithm == 'sha1' else 'sha1') + '-' + backend
        if (peer, writers) not in samples:
            raise ValueError(f'{kind}: no opposite-hash group with identical writer order')
        other, _, elapsed, count, _, _ = samples[peer, writers]
        rate = duration / planned
        lines.append(f'format job={job} artifact={artifact} {kind} writers={len(writers)} '
                     f'approx-seconds={duration} planned={planned} failures={failures} ms/planned={1000*rate:.1f} '
                     f'peer-job={other} peer-planned={count} relative-ms/planned={rate*count/elapsed:.3f} '
                     f'classified={classified}')
    print('\n'.join(lines))


def replay(directory, *, split_head=None, with_workload=False):
    if with_workload and split_head is None:
        raise ValueError('--workload requires --split FULL_HEAD_SHA')
    if (directory / 'jobs.json').stat().st_size > 8 << 20:
        raise ValueError('oversized jobs snapshot')
    jobs = snapshot(directory, 'jobs')
    identities = {(job['run_id'], job['run_attempt'], job['head_sha']) for job in jobs}
    if len(identities) != 1 or any(type(job['run_attempt']) is not int for job in jobs):
        raise ValueError('need one run, head and attempt')
    run, attempt, head = identities.pop()
    if attempt != 1 or not re.fullmatch('[0-9a-f]{40}', head):
        raise ValueError('need original attempt and exact head')
    if split_head is not None and (any(type(job['run_id']) is not int for job in jobs)
                                   or run <= 0 or head != split_head or directory.name != str(run)):
        raise ValueError('need matching run directory and split checkout')
    builds = [job for job in jobs if job['name'] == 'io-linux-tools']
    if len(builds) != 1 or builds[0]['conclusion'] != 'success':
        raise ValueError('need one successful Linux producer')
    _, ready = interval(builds[0])
    named = owners(jobs)
    volume_name = 'writer-errors-ubuntu-24.04-volume'
    volume, volume_phases = named[volume_name]
    volume_start, released = interval(volume)
    events = [(volume_start, 1), (released, -1)]
    delay = max(0, int((released - ready).total_seconds()))
    prefix = 'writer-errors-ubuntu-24.04-arm-'
    expected = {prefix + str(i) for i in range(6)}
    if {name for name in named if name.startswith('writer-errors-ubuntu-')} != expected | {volume_name}:
        raise ValueError('need exactly six ARM shards and the x64 volume')
    queues = ([], [])
    loads = [0, 0]
    finish = ready
    failed = volume['conclusion'] != 'success'
    print(f'run={run} attempt={attempt} head={head} volume-delay={delay}s')
    for name in sorted(expected):
        job, _ = named[name]
        start, end = interval(job)
        if start < ready:
            raise ValueError(f"{job['id']}: started before clients were ready")
        events.extend(((start, 1), (end, -1)))
        finish = max(finish, end)
        duration = int((end - start).total_seconds())
        deferred = int(name[len(prefix):]) in ARM_AFTER_VOLUME
        if split_head is not None:
            if not job['labels'] or job['labels'] != builds[0]['labels']:
                raise ValueError('mixed ARM runner labels')
            queues[deferred].append((start, end, name, job))
        loads[deferred] += duration
        failed |= job['conclusion'] != 'success'
        print(name, job['id'], job['conclusion'], duration, 'after-volume' if deferred else 'direct')
    # At equal timestamps a finished job frees its slot before the next starts.
    active = peak = 0
    for _, change in sorted(events):
        active += change
        peak = max(peak, active)
    if peak > 2:
        raise ValueError('more than two simultaneous Linux consumers')
    if split_head is not None:
        if volume_phases != {'Publish': 'success'}:
            raise ValueError('expected standalone volume publication')
        trial, upload = phase_seconds(volume, [*VOLUME_CHECKS, 'Publish ' + volume_name], volume_start, released)
        print(f"volume job={volume['id']} trials={trial}s publish={upload}s")
        queue_times('direct', queues[0], ready, ready)
        queue_times('after-volume', queues[1], ready, max(ready, released))
    # Both models include the volume tail, but not new queue waits or Mac jobs.
    serial = max(sum(loads), delay)
    split = max(loads[0], delay + loads[1])
    observed = int((max(finish, released) - ready).total_seconds())
    print(f'observed Linux tail={observed}s ARM machine-minutes={sum(loads) / 60:.2f} consumer-peak={peak}')
    print(f'model direct={loads[0]}s after-volume={loads[1]}s serial={serial}s split={split}s')
    if with_workload:
        workload(named, *archives(directory, run, head, jobs))
    return int(failed)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--split', metavar='FULL_HEAD_SHA',
                        help='verify the current two-queue layout and report observed gaps by slot')
    parser.add_argument('--workload', action='store_true',
                        help='compare approximate per-format costs from all six verified ARM ZIPs')
    args = parser.parse_args()
    try:
        raise SystemExit(replay(args.directory, split_head=args.split, with_workload=args.workload))
    except (BadZipFile, KeyError, OSError, RuntimeError, TypeError, ValueError) as error:
        parser.error(str(error))
