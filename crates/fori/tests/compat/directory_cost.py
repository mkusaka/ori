"""Measure one parent-directory fsync after a successful recording command.

Both arms open and close the same directory descriptor. Setup and disposal
are excluded. Nothing is inserted into the client or its publication order.
"""
import argparse
import os
from pathlib import Path
import resource
import shutil
import statistics
import tempfile
import time

import overlap
import power_loss


def cpu():
    return sum(usage.ru_utime + usage.ru_stime
               for usage in (resource.getrusage(resource.RUSAGE_SELF), resource.getrusage(resource.RUSAGE_CHILDREN)))


def sample(root, args, env, sync):
    fd = os.open(root/'.git', os.O_RDONLY | os.O_DIRECTORY)
    try:
        start, start_cpu = time.perf_counter(), cpu()
        power_loss.command(root, [overlap.FORI, *args], env)
        barrier_start, barrier_cpu = time.perf_counter(), cpu()
        if sync:
            os.fsync(fd)
        end, end_cpu = time.perf_counter(), cpu()
        return tuple(x*1000 for x in (end-start, end_cpu-start_cpu, end-barrier_start, end_cpu-barrier_cpu))
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--scratch', required=True, type=Path)
    parser.add_argument('--trials', type=int, default=21)
    opts = parser.parse_args()
    if opts.trials < 1:
        parser.error('--trials must be positive')
    env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_TEST_FSYNC='1', GIT_AUTHOR_DATE='1700000000 +0000', GIT_COMMITTER_DATE='1700000000 +0000')
    with tempfile.TemporaryDirectory(dir=opts.scratch.resolve()) as tmp:
        base = Path(tmp)
        for operation in ('commit', 'stash push'):
            seed = base/'seed'
            args = power_loss.fixture(seed, env, 'files', operation)
            root = base/'test'
            batches = [[], []]
            for n in range(opts.trials):
                for arm in (n%2, 1-n%2):
                    shutil.copytree(seed, root)
                    batches[arm].append(sample(root, args, env, arm == 1))
                    shutil.rmtree(root)
            shutil.rmtree(seed)
            medians = [tuple(statistics.median(values) for values in zip(*batch)) for batch in batches]
            for j, name in enumerate(('wall', 'user+system')):
                before, after = (row[j] for row in medians)
                paired = statistics.median(y[j]-x[j] for x, y in zip(*batches))
                barrier = medians[1][j+2] - medians[0][j+2]
                print(f'{operation} {name}: {before:.3f} -> {after:.3f} ms; '
                      f'paired delta {paired:+.3f} ms; isolated barrier {barrier:+.3f} ms', flush=True)


if __name__ == '__main__':
    main()
