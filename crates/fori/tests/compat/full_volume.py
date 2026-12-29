"""CI only: exhaust a private loop filesystem, never the runner's scratch disk."""
import argparse
from collections import Counter
import errno
import os
from pathlib import Path
import subprocess
import tempfile

import io_errors
import overlap
import writers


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
        if result.returncode <= 0 or b'= -1 ENOSPC ' not in trace.read():
            raise RuntimeError(('missing kernel ENOSPC or silent failure', result.returncode, result.stderr[:160]))
    return result


def main():
    import faults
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
                diagnostics = []
                initial, retry = faults.effect_trial(opts, writer, volume=opts.volume, diagnostics=diagnostics)
                counts = Counter()
                if writer not in writers.NATIVE_RECOVERY:
                    oracle = faults.effect_trial(opts, writer, volume=opts.volume, oracle=True)
                    io_errors.compare(initial, retry, 'volume', oracle, counts)
                if diagnostics:
                    raise RuntimeError(('missing recovery location', diagnostics))
                print('PASS kernel ENOSPC', writer, 'retry', retry and retry[1] or 0, dict(counts))
            except Exception as exc:
                failures.append(writer)
                print('FAIL volume', writer, repr(exc))
    return int(bool(failures))


if __name__ == '__main__':
    raise SystemExit(main())
