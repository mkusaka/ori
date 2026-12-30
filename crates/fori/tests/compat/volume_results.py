"""Replay the private-volume archive from a checkout with the tested writer list."""
import argparse
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile

from full_volume import GIT_REFUSALS
from io_assignments import VOLUME_CHECKS, inputs, volume_complete, zip_evidence
from writers import LOCAL_WRITERS, NATIVE_RECOVERY


TARGETS = {'add': ('index',), 'commit': ('refs/heads/main', 'index'), 'stash': ('refs/stash', 'index')}


def blob_sites(command, workers):
    yield 'volume'
    for mode in ('error', 'kill'):
        for worker in range(1, workers + 1):
            for op in ('create', 'write', 'close'):
                yield f'{op}:{worker}:{mode}'
    chunk = (128 + workers - 1) // workers
    for mode in ('error', 'kill'):
        for start in range(0, 128, chunk):
            yield f'link:{start + 1}:{mode}'
    for target in TARGETS[command]:
        for mode in ('error', 'kill'):
            yield f'rename:{target}:{mode}'
    yield from ('write:0:full', 'gc-first', 'gc', 'gc-private', 'duplicate')


def review(kernel, blobs, writers):
    # Old summaries cannot distinguish an actual retry from a missing retry.
    rows = iter(kernel)
    refused = []
    git_retries = 0
    for writer in writers:
        candidate = next(rows, '')
        if not re.fullmatch(rf'kernel retry {re.escape(writer)} candidate initial (?:1|2|128|255) retry 0', candidate):
            raise ValueError(f'expected candidate failure and retry for {writer}')
        if writer not in NATIVE_RECOVERY:
            git = next(rows, '')
            if (writer in GIT_REFUSALS and candidate == f'kernel retry {writer} candidate initial 128 retry 0'
                    and git == f'Git retry refused {writer} initial 128 retry {GIT_REFUSALS[writer]} state verified'):
                refused.append(writer)
                continue
            if not re.fullmatch(rf'kernel retry {re.escape(writer)} Git initial (?:1|2|128|255) retry 0', git):
                raise ValueError(f'expected Git failure and retry for {writer}')
            git_retries += 1
        if next(rows, '') != f'PASS kernel ENOSPC {writer} retry 0 {{}}':
            raise ValueError(f'expected kernel ENOSPC and successful retry for {writer}')
    if not writers or next(rows, None) is not None:
        raise ValueError('missing or extra kernel trials')
    lines = iter(blobs)
    totals = {}
    for command in TARGETS:
        # The live trial chooses its worker count from CPU affinity on the runner.
        prefix = f'PASS {command} '
        workers = sum(row.startswith(prefix + 'create:') and row.endswith(':kill') for row in blobs)
        if not 2 <= workers <= 4:
            raise ValueError(f'invalid {command} worker count')
        count = 0
        for site in blob_sites(command, workers):
            if site in ('gc-first', 'gc', 'gc-private'):
                # The writer can refuse safely. The concurrent collector must succeed.
                if not re.fullmatch(r"writer/collector exits \['(?:0|1|2|128|129|255)', '0'\]", next(lines, '')):
                    raise ValueError(f'missing or failed collector at {command} {site}')
            if next(lines, '') != prefix + site:
                raise ValueError(f'expected {command} {site}')
            count += 1
        totals[command] = count
    if next(lines, None) is not None:
        raise ValueError('trailing blob evidence')
    print('kernel retries to zero: candidate', len(writers), 'Git', git_retries)
    if refused:
        print('Git retry refused:', ', '.join(refused))
    return totals


def audit(path, writers):
    with ZipFile(path) as z:
        if sorted(z.namelist()) != ['blobs.log', 'volume.log']:
            raise ValueError('expected exactly blobs.log and volume.log')
        if any(item.file_size > 1 << 20 for item in z.infolist()):
            raise ValueError('oversized volume log')
        return review(z.read('volume.log').decode().splitlines(), z.read('blobs.log').decode().splitlines(), writers)


KERNEL = [*LOCAL_WRITERS, 'module-absorb']
VOLUME = 'writer-errors-ubuntu-24.04-volume'


def saved_run(directory, expected_head):
    run, attempt, head, owners, artifacts, files = inputs(directory)
    if head != expected_head or str(run) != directory.name:
        raise ValueError('wrong volume run or head')
    job, phases = owners.get(VOLUME, ({}, None))
    # The matrix name is a logical platform, not proof of the runner architecture.
    setup = 'Run test "$RUNNER_OS/$RUNNER_ARCH" = Linux/X64'
    checks = [s['name'] for s in job.get('steps', []) if s['name'] in (setup, VOLUME_CHECKS[0])
              and s['conclusion'] == 'success']
    if (checks != [setup, VOLUME_CHECKS[0]] or not job['runner_id'] or job['status'] != 'completed'
            or job['conclusion'] != 'success' or not volume_complete(job, VOLUME)
            or not phases or phases.get('Trial', 'skipped') != 'skipped'):
        raise ValueError('need a successful x64 volume job with all four checks and publication')
    artifact = artifacts.get(VOLUME)
    with zip_evidence(VOLUME, files, artifact) as (state, stream):
        if stream is None:
            raise ValueError(f'{VOLUME}: {state}')
        totals = audit(stream, KERNEL)
    print(f"run={run} attempt={attempt} head={head} job={job['id']} artifact={artifact['id']}")
    return totals


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path, help='volume ZIP or cached run directory with --head')
    parser.add_argument('--head', help='full tested revision; require jobs, manifest and archive together')
    args = parser.parse_args()
    try:
        if args.head is not None:
            totals = saved_run(args.path, args.head)
        else:
            totals = audit(args.path, KERNEL)
            print('ZIP only: job, revision and digest not checked')
        print('blob trials (not retry counts):', totals)
    except (OSError, KeyError, TypeError, ValueError, BadZipFile) as error:
        parser.error(str(error))
