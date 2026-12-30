"""CI only: exhaust a private loop filesystem, never the runner's scratch disk."""
import argparse
import errno
from inspect import signature
import os
from pathlib import Path
import subprocess
import tempfile

import overlap
import writers


def kernel_failure(trace):
    # A quoted syscall argument can contain the same text as an errno result.
    for row in trace:
        call, _, result = row.rpartition(b'= -1 ')
        if call.rstrip().endswith(b')') and result.startswith(b'ENOSPC (') and result.rstrip().endswith(b')'):
            return True
    return False


def run_full(base, root, args, env, data):
    volume = base.parent
    stats = os.statvfs(volume)
    device = volume.stat().st_dev
    loop = Path('/sys/dev/block') / f'{os.major(device)}:{os.minor(device)}' / 'loop'
    if (not volume.is_mount() or not loop.is_dir() or device == Path(tempfile.gettempdir()).stat().st_dev
            or stats.f_blocks * stats.f_frsize > 64 * 1024**2 or os.geteuid() == 0):
        raise RuntimeError('expected an isolated small unprivileged loop filesystem')
    # Keep the trace off the full filesystem. Release the filler before any
    # receipt checks, operator actions or the identical uninjected retry.
    with tempfile.NamedTemporaryFile() as trace, tempfile.TemporaryFile(dir=base) as filler:
        free = os.statvfs(volume).f_bavail
        if not free:
            raise RuntimeError('fixture already full')
        # Extent metadata can consume some of the reported available blocks.
        size = free * stats.f_frsize
        offset = 0
        while size >= stats.f_frsize:
            try:
                os.posix_fallocate(filler.fileno(), offset, size)
                offset += size
            except OSError as exc:
                if exc.errno != errno.ENOSPC:
                    raise
                size = size // (2 * stats.f_frsize) * stats.f_frsize
        if os.statvfs(volume).f_bavail:
            raise RuntimeError('volume did not fill')
        result = subprocess.run(['strace', '-f', '-o', trace.name, '-e', 'status=failed', *args],
                                env=env, cwd=root, input=data, capture_output=True, timeout=60)
        if result.returncode <= 0 or not kernel_failure(trace):
            raise RuntimeError(('missing kernel ENOSPC or silent failure', result.returncode, result.stderr[:160]))
    return result


GIT_REFUSALS = {'reset-keep': 128, 'reset-merge': 128, 'smudge': 1}


def recover(opts, writer):
    import faults

    # A status pair alone cannot prove the interrupted repository was preserved.
    diagnostics = []
    refusals = []
    results = {'candidate': faults.effect_trial(opts, writer, volume=opts.volume, diagnostics=diagnostics)}
    if writer not in writers.NATIVE_RECOVERY:
        # Older observers still run both clients, but cannot certify a refusal.
        proof = {}
        if writer in GIT_REFUSALS and 'volume_refusals' in signature(faults.effect_trial).parameters:
            proof['volume_refusals'] = refusals
        results['Git'] = faults.effect_trial(opts, writer, volume=opts.volume, oracle=True, **proof)
    if diagnostics:
        raise RuntimeError(('missing recovery location', diagnostics))
    failures = {client: (initial, retry) for client, (initial, retry) in results.items()
                if initial not in (1, 2, 128, 255) or retry != 0}
    if (writer in GIT_REFUSALS and results['candidate'] == (128, 0)
            and results['Git'] == (128, GIT_REFUSALS[writer]) and refusals == [(writer, *results['Git'])]):
        print('kernel retry', writer, 'candidate initial 128 retry 0')
        print('Git retry refused', writer, 'initial 128 retry', GIT_REFUSALS[writer], 'state verified')
        return
    if failures or refusals:
        raise RuntimeError(('failed volume recovery', failures, 'all initial/retry statuses', results))
    for client, (initial, retry) in results.items():
        print('kernel retry', writer, client, 'initial', initial, 'retry', retry)
    print('PASS kernel ENOSPC', writer, 'retry 0 {}')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--volume', type=Path, required=True)
    parser.add_argument('--fori', required=True)
    parser.add_argument('--upstream', required=True)
    opts = parser.parse_args()
    opts.io_errors = True
    failures = []
    with tempfile.TemporaryDirectory() as td:
        opts.io_seed = overlap.Repo(Path(td)/'seed', opts.upstream, {}, False, algorithm='sha1')
        for writer in (*writers.LOCAL_WRITERS, 'module-absorb'):
            try:
                recover(opts, writer)
            except Exception as exc:
                failures.append(writer)
                print('FAIL volume', writer, repr(exc))
    return int(bool(failures))


if __name__ == '__main__':
    raise SystemExit(main())
