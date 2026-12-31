"""Match cached I/O archives to the exact matrix jobs, not their list positions."""
import argparse
import hashlib
import json
import os
from contextlib import contextmanager
from datetime import datetime, timedelta
from pathlib import Path
import re

from mixed_jobs import ARM_AFTER_VOLUME, io_jobs


VOLUME_CHECKS = (
    'Recover from kernel ENOSPC on a private filesystem',
    'Interrupt add blob workers and publication',
    'Interrupt commit blob workers and publication',
    'Interrupt stash blob workers and publication',
)


def snapshot(directory, key):
    data = json.loads((directory / (key + '.json')).read_text())
    rows = data[key]
    if len(rows) != data['total_count'] or len({row['id'] for row in rows}) != len(rows):
        raise ValueError(f'incomplete or duplicate {key}')
    return rows


LINUX_MATRIX = 'writer errors ${{ matrix.os }} ${{ matrix.shard }}'
MAC_MATRIX = LINUX_MATRIX + ' and ${{ matrix.peer.shard }}'
DEFERRED = {f'writer-errors-ubuntu-24.04-arm-{n}' for n in ARM_AFTER_VOLUME}


def cancellation_times(job):
    # An unexpanded matrix can be marked complete one second before its synthetic start.
    stamp = '%Y-%m-%dT%H:%M:%SZ'
    try:
        created = datetime.strptime(job['created_at'], stamp)
        completed = datetime.strptime(job['completed_at'], stamp)
    except (TypeError, ValueError):
        return False
    return (job['created_at'] == job['started_at']
            and created - completed in (timedelta(0), timedelta(seconds=1)))


def owners(jobs):
    result = {}
    cancelled = {}
    for job in jobs:
        if job['conclusion'] == 'skipped' or not job['name'].startswith('writer errors '):
            continue
        # A cancellation can leave both the Mac and post-volume matrices unexpanded.
        if job['name'] in (MAC_MATRIX, LINUX_MATRIX):
            if (job['name'] in cancelled or not job['id'] or job['status'] != 'completed'
                    or job['conclusion'] != 'cancelled'
                    or not (job['runner_id'] is None or type(job['runner_id']) is int and job['runner_id'] == 0)
                    or job.get('runner_name') or job['labels'] != []
                    or job['steps'] != [] or not cancellation_times(job)):
                raise ValueError('unexpected matrix cancellation')
            cancelled[job['name']] = job['id']
            continue
        match = re.fullmatch(r'writer errors (\S+) (volume|\d+)(?: and (\d+))?', job['name'])
        if not match or (match[3] and match[1] != 'macos-26'):
            raise ValueError(f"unexpected matrix job: {job['name']}")
        names = [f'writer-errors-{match[1]}-{match[2]}']
        if match[3]:
            if match[2] == match[3]:
                raise ValueError('repeated Mac shard')
            names.append(f'writer-errors-{match[1]}-{match[3]}')
        phases = {name: {} for name in names}
        order = {(name, phase): 2*i + j for i, name in enumerate(names)
                 for j, phase in enumerate(('Trial', 'Publish'))}
        previous = -1
        for step in job['steps']:
            phase, _, name = step['name'].partition(' ')
            if phase not in ('Trial', 'Publish') or not name.startswith('writer-errors-'):
                continue
            # Linux snapshots can list the absent Mac peer before it is skipped.
            if (match[1] != 'macos-26' and name == f'writer-errors-{match[1]}-'
                    and step['conclusion'] in (None, 'skipped')):
                continue
            position = order.get((name, phase), -1)
            if position <= previous:
                raise ValueError(f"job {job['id']}: unexpected {step['name']}")
            previous = position
            phases[name][phase] = step['conclusion'] or 'open'
        named = any(phases.values())
        for name in names:
            if name in result:
                raise ValueError(f'duplicate owner for {name}')
            result[name] = job, phases[name] if named else None
    if LINUX_MATRIX in cancelled:
        # Both ARM matrices share a name. Only attribute the placeholder when the
        # first matrix expanded and cancellation of volume blocked the second.
        volume = result.get('writer-errors-ubuntu-24.04-volume')
        early = {f'writer-errors-ubuntu-24.04-arm-{n}' for n in range(6)} - DEFERRED
        if (not volume or volume[0]['conclusion'] != 'cancelled' or not early <= result.keys()
                or DEFERRED.intersection(result)):
            raise ValueError('ambiguous post-volume matrix cancellation')
        print(f'job={cancelled[LINUX_MATRIX]} post-volume matrix cancelled before assignment; no deferred owners')
    if MAC_MATRIX in cancelled:
        if any(name.startswith('writer-errors-macos-26-') for name in result):
            raise ValueError('cancelled Mac matrix also has assigned shards')
        print(f'job={cancelled[MAC_MATRIX]} macos-26 matrix cancelled before assignment; no Mac owners')
    return result


def inputs(directory):
    jobs = snapshot(directory, 'jobs')
    # Validate before grouping: True and 1.0 compare equal to the original attempt number.
    if any(type(job[key]) is not int or job[key] <= 0
           for job in jobs for key in ('id', 'run_id', 'run_attempt')):
        raise ValueError('need positive job and run IDs and an original attempt')
    identities = {(job['run_id'], job['run_attempt'], job['head_sha']) for job in jobs}
    if len(identities) != 1:
        raise ValueError('need one run, head and attempt')
    run, attempt, head = identities.pop()
    # Artifact metadata identifies a run but not which retry produced a ZIP.
    if attempt != 1 or not isinstance(head, str) or not re.fullmatch('[0-9a-f]{40}', head):
        raise ValueError('need original attempt and exact head')
    by_name = owners(jobs)
    artifacts, files = archives(directory, run, head, jobs)
    return run, attempt, head, by_name, artifacts, files


def archives(directory, run, head, jobs):
    if (directory / 'artifacts.json').stat().st_size > 8 << 20:
        raise ValueError('oversized artifact manifest')
    artifacts = {}
    for artifact in snapshot(directory, 'artifacts'):
        name = artifact['name']
        if not name.startswith('writer-errors-'):
            continue
        source = artifact['workflow_run']
        if (type(artifact['id']) is not int or artifact['id'] <= 0 or type(source['id']) is not int
                or source['id'] != run or source['head_sha'] != head or name in artifacts):
            raise ValueError(f'{name}: wrong run, head or duplicate artifact')
        artifacts[name] = artifact
    files = {path.stem: path for path in directory.glob('writer-errors-*.zip')}
    if (any(job['name'] == MAC_MATRIX and job['conclusion'] == 'cancelled' for job in jobs)
            and any(name.startswith('writer-errors-macos-26-') for name in artifacts.keys() | files.keys())):
        raise ValueError('cancelled Mac matrix also has archive evidence')
    if (any(job['name'] == LINUX_MATRIX and job['conclusion'] == 'cancelled' for job in jobs)
            and DEFERRED.intersection(artifacts.keys() | files.keys())):
        raise ValueError('cancelled post-volume matrix also has archive evidence')
    return artifacts, files


@contextmanager
def zip_evidence(name, files, artifact):
    if not artifact or name not in files:
        yield ('no-zip' if artifact else 'no-manifest'), None
        return
    digest = hashlib.sha256()
    with files[name].open('rb') as stream:
        for chunk in iter(lambda: stream.read(65536), b''):
            digest.update(chunk)
        if artifact['digest'] != 'sha256:' + digest.hexdigest():
            raise ValueError(f'{name}: digest mismatch')
        size = artifact.get('size_in_bytes')
        if type(size) is not int or size <= 0 or os.fstat(stream.fileno()).st_size != size:
            raise ValueError(f'{name}: wrong ZIP size')
        # A concurrent cache refresh can replace the path after verification.
        stream.seek(0)
        yield 'verified-zip', stream


def volume_complete(job, name):
    # In the shared x64 matrix the numbered trial is skipped for the volume row.
    expected = (*VOLUME_CHECKS, 'Publish ' + name)
    actual = [(s['name'], s['conclusion']) for s in job['steps'] if s['name'] in expected]
    return actual == [(step, 'success') for step in expected]


def assignments(directory):
    run, attempt, head, by_name, artifacts, files = inputs(directory)
    observed = by_name.keys() | artifacts.keys() | files.keys()
    platforms = {m[1] for name in observed
                 if (m := re.fullmatch(r'writer-errors-(ubuntu-24\.04(?:-arm)?)-\d+', name))}
    if len(platforms) != 1:
        raise ValueError('need one numbered Linux writer platform')
    linux = platforms.pop()
    expected = {f"writer-errors-{row['os']}-{row['shard']}" for row in io_jobs(linux)}
    if observed - expected:
        raise ValueError(f'unexpected I/O inventory: {sorted(observed - expected)}')
    print(f'run={run} attempt={attempt} head={head}')
    # A single workflow revision cannot mix legacy jobs and named steps.
    named = any(phases is not None for _, phases in by_name.values())
    review = False
    verified = 0
    for name in sorted(expected):
        job, phases = by_name.get(name, ({}, None))
        artifact = artifacts.get(name, {})
        state = job.get('conclusion') or job.get('status', 'missing')
        with zip_evidence(name, files, artifact) as (evidence, stream):
            verified += stream is not None
        if (state != 'success' or job.get('status') != 'completed' or not job.get('runner_id')
                or evidence != 'verified-zip'):
            review = True
        if named:
            if not phases or phases.get('Publish') != 'success':
                review = True
            elif name.endswith('-volume'):
                if not volume_complete(job, name) or phases.get('Trial', 'skipped') != 'skipped':
                    print(name, 'incomplete volume steps')
                    review = True
            elif phases.get('Trial') != 'success':
                review = True
        print(name, f"job={job.get('id', '-')} state={state} artifact={artifact.get('id', '-')}",
              evidence, phases if phases is not None else 'no named steps')
    print(f'{len(by_name)} assigned names, {verified}/{len(expected)} verified ZIPs')
    return int(review)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    try:
        raise SystemExit(assignments(parser.parse_args().directory))
    except (KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
