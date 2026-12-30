"""Replay the private-volume archive from a checkout with the tested writer list."""
import argparse
from pathlib import Path
import re
from zipfile import ZipFile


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
    if len(kernel) != len(writers) or not writers:
        raise ValueError('missing or extra kernel trials')
    for writer, row in zip(writers, kernel):
        if not re.fullmatch(rf'PASS kernel ENOSPC {re.escape(writer)} retry 0 \{{.*\}}', row):
            raise ValueError(f'expected kernel ENOSPC and successful retry for {writer}')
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
    return totals


def audit(path, writers):
    with ZipFile(path) as z:
        if sorted(z.namelist()) != ['blobs.log', 'volume.log']:
            raise ValueError('expected exactly blobs.log and volume.log')
        return review(z.read('volume.log').decode().splitlines(), z.read('blobs.log').decode().splitlines(), writers)


if __name__ == '__main__':
    import writers

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    args = parser.parse_args()
    if not hasattr(writers, 'LOCAL_WRITERS'):
        parser.error('run from the tested checkout with full_volume.py and its local writer list')
    kernel = [*writers.LOCAL_WRITERS, 'module-absorb']
    print(len(kernel), 'kernel recoveries; blob trials:', audit(args.archive, kernel))
