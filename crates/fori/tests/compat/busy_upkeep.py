#!/usr/bin/env python3
"""Exercise repository upkeep while linked worktrees commit and come and go."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
from queue import Empty, SimpleQueue
from random import random
import subprocess
from tempfile import TemporaryDirectory
from threading import BoundedSemaphore, Lock
from time import monotonic, sleep


def exercise(reference, client, seconds, backend, workers, mode, base, garbage):
    env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.org',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.org')
    root = base / 'repo'
    root.mkdir()
    slots = BoundedSemaphore(5)
    attempted, errors, background = Counter(), Counter(), Counter()
    written, planted = Counter(), Counter()
    guard = Lock()
    pooled, reused = SimpleQueue(), []

    def run(cwd, args, exe=client, stdin=None):
        with slots:
            return subprocess.run([exe, '-c', 'maintenance.auto=false', '-c', 'gc.autoDetach=false', *args],
                                  cwd=cwd, env=env, input=stdin, capture_output=True, timeout=60)

    def setup(cwd, *args):
        run(cwd, args, reference).check_returncode()

    def drive(cwd, args, exe=client, *, upkeep=False):
        try:
            result = run(cwd, args, exe)
            detail = result.stderr.decode(errors='replace').strip().replace(str(base), '<repo>')
            failed = result.returncode != 0
        except subprocess.TimeoutExpired:
            detail, failed = 'timed out', True
        name = ' '.join(args[:2]) if args[0] == 'worktree' else args[0]
        with guard:
            if upkeep:
                attempted[name] += 1
            elif name in ('add', 'commit'):
                written['failed' if failed else 'ok'] += 1
            if failed:
                (errors if upkeep else background)[name, detail[:300]] += 1
        return not failed

    setup(root, 'init', '-q', '-b', 'main', '--ref-format=' + backend)
    (root / 'seed').write_text('seed\n')
    setup(root, 'add', 'seed')
    setup(root, 'commit', '-qm', 'seed')

    def old_blob(content):
        """A loose blob dated 2000, old enough for every expiry."""
        source = base / 'old'
        source.write_text(content)
        oid = run(root, ['hash-object', '-w', str(source)], reference).stdout.decode().strip()
        path = root / '.git/objects' / oid[:2] / oid[2:]
        os.utime(path, (946684800, 946684800))
        return oid, path

    def pool(content):
        """An expired unreachable blob in a pack of its own, for a writer to use again."""
        oid, path = old_blob(content)
        name = run(root, ['pack-objects', '-q', '.git/objects/pack/pack'], reference, oid.encode() + b'\n')
        name.check_returncode()
        path.unlink()
        os.utime(root / f'.git/objects/pack/pack-{name.stdout.decode().strip()}.pack', (946684800, 946684800))
        pooled.put((oid, content))

    # Old but referenced: upkeep must never lose it.
    live, _ = old_blob('old and live\n')
    setup(root, 'update-ref', 'refs/tags/old-live', live)
    for i in range(workers):
        setup(root, 'worktree', 'add', '-q', '-b', f'worker-{i}', f'../worker-{i}')
    stop = monotonic() + seconds

    def writer(i):
        path = base / f'worker-{i}'
        exe = reference if mode == 'upkeep' or mode == 'mixed' and i % 2 == 0 else client
        k = 0
        while monotonic() < stop:
            k += 1
            (path / 'payload').write_text(f'{k}\n')
            if drive(path, ['add', 'payload'], exe):
                drive(path, ['commit', '-qm', 'update'], exe)

    def reuser():
        """Write an old packed object again while gc runs, then refer to it."""
        k = 0
        while monotonic() < stop:
            try:
                oid, content = pooled.get(timeout=.1)
            except Empty:
                continue
            k += 1
            exe = reference if mode == 'upkeep' or mode == 'mixed' and k % 2 == 0 else client
            sleep(random())
            source = base / 'reused'
            source.write_text(content)
            if (drive(root, ['hash-object', '-w', str(source)], exe)
                    and drive(root, ['update-ref', f'refs/tags/reused-{k}', oid], exe)):
                reused.append(oid)

    def churn():
        exe = reference if mode == 'upkeep' else client
        k = 0
        while monotonic() < stop:
            k += 1
            name = f'../temporary-{k}'
            if drive(root, ['worktree', 'add', '-q', '--detach', name], exe):
                drive(root, ['worktree', 'remove', '--force', name], exe)
            sleep(.05)

    def maintain():
        k = 0
        while monotonic() < stop:
            k += 1
            branch = f'short-lived-{k}'
            if drive(root, ['branch', branch]):
                drive(root, ['branch', '-d', branch], upkeep=True)
            for args in (['reflog', 'expire', '--all'], ['gc', '-q', '--no-detach'], ['prune', '--expire=2.weeks.ago']):
                # Without something old to delete, prune never reaches its removal checks.
                victim = old_blob(f'garbage {k} {args[0]}\n')[1] if garbage and args[0] != 'reflog' else None
                if garbage and args[0] == 'gc':
                    pool(f'pooled {k}\n')
                if drive(root, args, upkeep=True) and victim:
                    planted[args[0], 'left' if victim.exists() else 'removed'] += 1

    with ThreadPoolExecutor(max_workers=workers + 3) as threads:
        jobs = [threads.submit(writer, i) for i in range(workers)]
        jobs += [threads.submit(churn), threads.submit(maintain), threads.submit(reuser)]
        for job in jobs:
            job.result()
    fsck = run(root, ['fsck', '--strict', '--full', '--no-dangling'], reference)
    missing = [oid for oid in [live, *reused] if run(root, ['cat-file', '-e', oid], reference).returncode]
    lost = bool(missing)
    count, failed = sum(attempted.values()), sum(errors.values())
    writes, refused = sum(written.values()), written['failed']
    print(f'{backend} {mode} {workers} worktrees: {failed}/{count} upkeep failures, {refused}/{writes} writer failures, '
          f'fsck {fsck.returncode}{f", LOST live objects {missing}" if lost else ""}', flush=True)
    print('  reused objects checked by name:', len(reused))
    print('  attempted:', dict(attempted), 'old garbage after successful gc or prune:', dict(planted))
    packs = root / '.git/objects/pack'
    print('  packs without an index:', sum(not p.with_suffix('.idx').exists() for p in packs.glob('*.pack')))
    for failures in (errors, background):
        for (name, detail), n in failures.most_common(15):
            print(f'  {n} {name}: {detail}')
    if fsck.returncode:
        print((fsck.stdout + fsck.stderr).decode(errors='replace')[:3000].replace(str(base), '<repo>'))
    return count, failed, writes, refused, fsck.returncode or lost


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('reference', type=lambda s: Path(s).resolve())
    parser.add_argument('client', type=lambda s: Path(s).resolve())
    parser.add_argument('seconds', type=float, nargs='?', default=8)
    parser.add_argument('--backend', action='append', choices=('files', 'reftable'))
    parser.add_argument('--workers', type=int, choices=(4, 8), default=4)
    parser.add_argument('--mode', action='append', choices=('reference', 'client', 'mixed', 'upkeep'),
                        help='who runs: reference or client for everything, mixed writers, '
                             'or client upkeep beside reference writers')
    parser.add_argument('--limit', type=float, default=10, help='maximum upkeep failure rate, as a percentage')
    parser.add_argument('--writer-limit', type=float, default=1,
                        help='maximum failure rate of the writers\' add and commit, as a percentage')
    parser.add_argument('--no-garbage', dest='garbage', action='store_false',
                        help='do not plant an old unreachable object before each gc and prune')
    args = parser.parse_args()
    failed = False
    for backend in args.backend or ('files', 'reftable'):
        for mode in args.mode or ('client',):
            with TemporaryDirectory(prefix='busy-upkeep-') as name:
                client = args.reference if mode == 'reference' else args.client
                count, errors, writes, refused, damaged = exercise(
                    args.reference, client, args.seconds, backend, args.workers, mode, Path(name).resolve(),
                    args.garbage)
                failed |= bool(damaged or not count or errors * 100 >= args.limit * count
                               or refused * 100 >= args.writer_limit * writes)
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
