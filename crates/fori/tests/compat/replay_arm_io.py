"""Replay the two ARM writer queues from a saved mixed I/O jobs response."""
import argparse
from datetime import datetime
from pathlib import Path
import re

from io_assignments import VOLUME_CHECKS, owners, snapshot
from mixed_jobs import ARM_AFTER_VOLUME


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


def replay(directory, *, split_head=None):
    if (directory / 'jobs.json').stat().st_size > 8 << 20:
        raise ValueError('oversized jobs snapshot')
    jobs = snapshot(directory, 'jobs')
    identities = {(job['run_id'], job['run_attempt'], job['head_sha']) for job in jobs}
    if len(identities) != 1:
        raise ValueError('need one run, head and attempt')
    run, attempt, head = identities.pop()
    if attempt != 1 or not re.fullmatch('[0-9a-f]{40}', head):
        raise ValueError('need original attempt and exact head')
    if split_head is not None and (type(run) is not int or run <= 0 or head != split_head or directory.name != str(run)):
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
    return int(failed)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--split', metavar='FULL_HEAD_SHA',
                        help='verify the current two-queue layout and report observed gaps by slot')
    args = parser.parse_args()
    try:
        raise SystemExit(replay(args.directory, split_head=args.split))
    except (KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
