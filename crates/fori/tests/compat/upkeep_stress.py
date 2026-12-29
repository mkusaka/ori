"""Race independent writers or kill a collector at filesystem boundaries."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import shutil
import signal
from tempfile import TemporaryDirectory
from threading import Barrier, Event
from time import monotonic, sleep

from platform_full import WRITES, sites
from run import Repo
from scenarios import seed
from upkeep_storage import objects


def check(repo, required):
    lost = required - objects(repo)
    if lost:
        raise AssertionError(('OBJECT LOSS', sorted(lost)))
    repo.setup('fsck', '--full')


def configure(repo):
    seed(repo)
    for key in ('gc.reflogExpire', 'gc.reflogExpireUnreachable'):
        repo.setup('config', key, 'never')
    repo.setup('config', 'gc.autoDetach', 'false')
    repo.setup('config', 'repack.updateServerInfo', 'false')


def writers(repo, fori, seconds):
    configure(repo)
    # Only the foreground loop below schedules collection. Commits in the
    # linked worktrees share this config; fetch also opts out explicitly.
    repo.setup('config', 'maintenance.auto', 'false')
    tools = (repo.git, fori)
    staging = [Counter() for _ in range(10)]
    active = None
    required = objects(repo)
    start = Barrier(11, timeout=90)
    stop = Event()
    for i in range(4):
        repo.setup('worktree', 'add', '-q', '-b', f'worker-{i}', f'../worker-{i}')
    sources = {}
    for i in (8, 9):
        source = Repo(repo.base / f'source-{i}', repo.git, f'{repo.algo}-files')
        configure(source)
        sources[i] = source
    end = monotonic() + seconds
    # Preserve every acknowledged result even if the writer later raises.
    acknowledged = [set() for _ in range(10)]

    def writer(i):
        tool = tools[i % 2]
        successful = acknowledged[i]
        prepared = None
        count = 0
        retry = Counter()
        start.wait()
        while monotonic() < end and not stop.is_set():
            name = f'w{i}-{count}'
            # Adjacent edits must differ in size even on coarse timestamps.
            content = name.encode() + (b'\n\n' if count % 2 else b'')
            if i < 4:
                prefix = ['-C', f'../worker-{i}']
                repo.write(f'../worker-{i}/a', content)
                # A concurrent collector can remove an empty fanout while
                # Git is moving staged data into it. Retry only this setup
                # race, with identical bytes and before issuing the commit.
                for attempt in range(3):
                    before = active
                    status, _, err = repo.call(repo.git, [*prefix, 'add', 'a'])
                    if not status:
                        break
                    if (attempt == 2 or b'unable to migrate temporary objects' not in err
                            or not re.search(rb'unable to write file [^\n]*/objects/[0-9a-f]{2}/[0-9a-f]+: No such file or directory', err)):
                        raise AssertionError((name, 'add', status, err))
                    # Record overlap, not blame: a collector may have just
                    # exited or changed while add was running.
                    staging[i][before if before == active else None] += 1
                    print('retry staging', name, before, active, err[:500], flush=True)
                    sleep(0.1)
                cmd = [*prefix, 'commit', '-qm', name]
                rev = f'worker-{i}'
            elif i < 8:
                rev = f'branch-{name}'
                cmd = ['branch', rev, f'worker-{i-4}']
            else:
                source = sources[i]
                # Retry a contended fetch against the same source commit.
                # Recommitting the same bytes would fail with a clean tree.
                if prepared != name:
                    source.write('a', content)
                    source.setup('commit', '-qam', name)
                    prepared = name
                rev = f'refs/remotes/source-{i}/main'
                cmd = ['fetch', '--no-tags', '--no-write-fetch-head', '--no-auto-maintenance',
                       str(source.root), f'refs/heads/main:{rev}']
            status, _, err = repo.call(tool, cmd)
            if status:
                if not retry:
                    print('first retry', name, status, err[:500], flush=True)
                if b'not supported by fori' in err or sum(retry.values()) >= 20 + count:
                    raise AssertionError((tool, cmd, status, err))
                retry[status] += 1
            else:
                oid = repo.setup('rev-parse', '--verify', rev).strip()
                if i >= 8:
                    assert oid == source.setup('rev-parse', 'HEAD').strip()
                successful.add(oid)
                count += 1
            sleep(0.1)
        return i, count, retry

    failures = []
    commands = [('gc', '--no-detach'), ('repack', '-Ad'), ('prune', '--expire=2.weeks.ago')]
    runs = Counter()
    with ThreadPoolExecutor(max_workers=10) as pool:
        jobs = [pool.submit(writer, i) for i in range(10)]
        start.wait()
        turn = 0
        try:
            while monotonic() < end:
                if any(j.done() and j.exception() for j in jobs):
                    break
                tool, cmd = tools[turn % 2], commands[turn % 3]
                active = (tool.name, cmd[0])
                status, _, err = repo.call(tool, cmd)
                active = None
                if status:
                    failures.append((turn, status, err[:500]))
                else:
                    runs[(tool.name, cmd[0])] += 1
                turn += 1
                sleep(0.25)
        finally:
            stop.set()
    for job, ids in zip(jobs, acknowledged, strict=True):
        required.update(ids)
        if not job.exception():
            i, count, retry = job.result()
            print('writer', i, count, 'retries', retry, flush=True)
    races = sum(staging, Counter())
    print('staging retries', sum(races.values()), 'overlap', races, flush=True)
    print('collector', runs, 'errors', len(failures), failures[:3], flush=True)
    check(repo, required)
    for job in jobs:
        assert job.result()[1] > 0
    assert len(runs) == len(set(tools)) * len(commands) and len(failures) < turn // 2, (runs, failures[:3])


# Signal on syscall entry, once per occurrence. The next boundary exercises
# interruption after the previous change. Do not require internal test hooks.
DATA = (*WRITES.split(','), 'ftruncate')
BOUNDARIES = ('rename', 'renameat', 'renameat2', 'link', 'linkat', 'unlink',
              'unlinkat', 'mkdir', 'mkdirat', 'rmdir', *DATA)


def kill(repo, fori):
    configure(repo)
    repo.setup('config', 'core.fsync', 'all')
    repo.setup('repack', '-adn')
    repo.write('a', b'new tip\n')
    repo.setup('commit', '-qam', 'new')
    repo.setup('hash-object', '-w', '--stdin', data=b'recent loose object')
    repo.setup('pack-objects', '--all', '.git/objects/pack/pack')
    # A kill in the middle of pruning an expired chain must never leave
    # a surviving commit or tree pointing at an already deleted object.
    blob = repo.setup('hash-object', '-w', '--stdin', data=b'expired').strip()
    tree = repo.setup('mktree', data=b'100644 blob ' + blob + b'\told\n').strip()
    commit = repo.setup('commit-tree', tree.decode(), '-m', 'old').strip()
    expired = {blob, tree, commit}
    for oid in expired:
        path = repo.root / '.git/objects' / oid[:2].decode() / oid[2:].decode()
        os.utime(path, (1000000000, 1000000000))
    initial = objects(repo)
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    log = repo.base / 'trace'
    trace = ['-qq', '-y', '-o', str(log), '-e', 'trace=' + ','.join(BOUNDARIES)]
    cases = [('gc', '--no-detach'), ('maintenance', 'run', '--task=gc', '--no-detach'),
             ('repack', '-Ad'), ('repack', '-adb'), ('repack', '--cruft', '-d'),
             ('prune', '--expire=2.weeks.ago'), ('multi-pack-index', 'write', '--bitmap'),
             ('commit-graph', 'write', '--reachable', '--split', '--changed-paths')]
    for cmd in cases:
        required = initial - expired if cmd[0] in ('gc', 'maintenance', 'prune') else initial

        def run(extra):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            status, _, err = repo.call('strace', [*trace, *extra, str(fori), *cmd])
            check(repo, required)
            if not extra:
                assert objects(repo) == required, cmd
            return status, err
        status, err = run([])
        assert status == 0, (cmd, status, err)
        calls = list(sites(log.read_text(), repo.root))
        counts = Counter(name for name, _, _ in calls)
        assert counts and counts.keys() <= set(BOUNDARIES), counts
        assert any(name in DATA for name in counts) or cmd[0] == 'prune', cmd
        faults = Counter()
        for syscall, n, _ in calls:
            status, err = run(['-e', f'inject={syscall}:signal=SIGKILL:when={n}'])
            assert status in (-signal.SIGKILL, 128 + signal.SIGKILL), (cmd, syscall, n, status, err)
            if syscall not in DATA:
                continue
            for error in ('EIO', 'ENOSPC'):
                status, err = run(['-e', f'inject={syscall}:error={error}:when={n}'])
                assert any((name, nth) == (syscall, n) and '(INJECTED)' in line and error in line
                           for name, nth, line in sites(log.read_text(), repo.root)), (cmd, syscall, n, error)
                assert status in (0, 1, 128, 255), (cmd, syscall, n, status, err)
                if status == 0:
                    assert objects(repo) == required, (cmd, syscall, n, error)
                faults[error, status] += 1
        print('kills', cmd, counts, 'write faults', faults, flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('mode', choices=('kill', 'writers'))
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--kind', default='sha1-files')
    parser.add_argument('--seconds', type=int, default=600)
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        repo = Repo(Path(temp), args.upstream.resolve(), args.kind)
        if args.mode == 'writers':
            writers(repo, args.fori.resolve(), args.seconds)
        else:
            kill(repo, args.fori.resolve())


if __name__ == '__main__':
    main()
