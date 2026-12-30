"""Replay the two ARM writer queues from a saved mixed I/O jobs response."""
import argparse
from datetime import datetime
from pathlib import Path

from io_assignments import owners, snapshot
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


def replay(directory):
    jobs = snapshot(directory, 'jobs')
    identities = {(job['run_id'], job['run_attempt'], job['head_sha']) for job in jobs}
    if len(identities) != 1:
        raise ValueError('need one run, head and attempt')
    run, attempt, head = identities.pop()
    builds = [job for job in jobs if job['name'] == 'io-linux-tools']
    if len(builds) != 1 or builds[0]['conclusion'] != 'success':
        raise ValueError('need one successful Linux producer')
    _, ready = interval(builds[0])
    named = owners(jobs)
    volume, _ = named['writer-errors-ubuntu-24.04-volume']
    volume_start, released = interval(volume)
    events = [(volume_start, 1), (released, -1)]
    delay = max(0, int((released - ready).total_seconds()))
    prefix = 'writer-errors-ubuntu-24.04-arm-'
    expected = {prefix + str(i) for i in range(6)}
    if {name for name in named if name.startswith(prefix)} != expected:
        raise ValueError('need exactly six ARM shards')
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
    try:
        raise SystemExit(replay(parser.parse_args().directory))
    except (KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
