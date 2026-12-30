"""Match cached I/O archives to the exact matrix jobs, not their list positions."""
import argparse
import hashlib
import json
from contextlib import contextmanager
from pathlib import Path
import re

from mixed_jobs import io_jobs


def snapshot(directory, key):
    data = json.loads((directory / (key + '.json')).read_text())
    rows = data[key]
    if len(rows) != data['total_count'] or len({row['id'] for row in rows}) != len(rows):
        raise ValueError(f'incomplete or duplicate {key}')
    return rows


def owners(jobs):
    result = {}
    for job in jobs:
        if job['conclusion'] == 'skipped' or not job['name'].startswith('writer errors '):
            continue
        match = re.fullmatch(r'writer errors (\S+) (volume|\d+)(?: and (\d+))?', job['name'])
        if not match or (match[3] and match[1] != 'macos-26'):
            raise ValueError(f"unexpected matrix job: {job['name']}")
        names = {f'writer-errors-{match[1]}-{match[2]}'}
        if match[3]:
            names.add(f'writer-errors-{match[1]}-{match[3]}')
            if len(names) != 2:
                raise ValueError('repeated Mac shard')
        phases = {name: {} for name in names}
        for step in job['steps']:
            phase, _, name = step['name'].partition(' ')
            if phase not in ('Trial', 'Publish') or not name.startswith('writer-errors-'):
                continue
            # Linux snapshots can list the absent Mac peer before it is skipped.
            if (match[1] != 'macos-26' and name == f'writer-errors-{match[1]}-'
                    and step['conclusion'] in (None, 'skipped')):
                continue
            if name not in names or phase in phases[name]:
                raise ValueError(f"job {job['id']}: unexpected {step['name']}")
            phases[name][phase] = step['conclusion'] or 'open'
        named = any(phases.values())
        for name in names:
            if name in result:
                raise ValueError(f'duplicate owner for {name}')
            result[name] = job, phases[name] if named else None
    return result


def inputs(directory):
    jobs = snapshot(directory, 'jobs')
    identities = {(job['run_id'], job['run_attempt'], job['head_sha']) for job in jobs}
    if len(identities) != 1:
        raise ValueError('need one run, head and attempt')
    run, attempt, head = identities.pop()
    # Artifact metadata identifies a run but not which retry produced a ZIP.
    if attempt != 1 or not head:
        raise ValueError('need original attempt and exact head')
    by_name = owners(jobs)
    artifacts = {}
    for artifact in snapshot(directory, 'artifacts'):
        name = artifact['name']
        if not name.startswith('writer-errors-'):
            continue
        source = artifact['workflow_run']
        if source['id'] != run or source['head_sha'] != head or name in artifacts:
            raise ValueError(f'{name}: wrong run, head or duplicate artifact')
        artifacts[name] = artifact
    files = {path.stem: path for path in directory.glob('writer-errors-*.zip')}
    return run, attempt, head, by_name, artifacts, files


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
        # A concurrent cache refresh can replace the path after verification.
        stream.seek(0)
        yield 'verified-zip', stream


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
        if named and (not phases or phases.get('Publish') != 'success' or
                      (not name.endswith('-volume') and phases.get('Trial') != 'success')):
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
