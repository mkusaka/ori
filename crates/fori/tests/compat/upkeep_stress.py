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
    tools = (repo.git, fori)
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

    def writer(i):
        tool = tools[i % 2]
        successful = set()
        count = 0
        retry = Counter()
        start.wait()
        while monotonic() < end and not stop.is_set():
            name = f'w{i}-{count}'
            if i < 4:
                prefix = ['-C', f'../worker-{i}']
                repo.write(f'../worker-{i}/a', name.encode())
                repo.setup(*prefix, 'add', 'a')
                cmd = [*prefix, 'commit', '-qm', name]
                rev = f'worker-{i}'
            elif i < 8:
                rev = f'branch-{name}'
                cmd = ['branch', rev, f'worker-{i-4}']
            else:
                source = sources[i]
                source.write('a', name.encode())
                source.setup('commit', '-qam', name)
                rev = f'refs/remotes/source-{i}/main'
                cmd = ['fetch', '--no-tags', '--no-write-fetch-head', '--no-auto-maintenance',
                       str(source.root), f'refs/heads/main:{rev}']
            status, _, err = repo.call(tool, cmd)
            if status:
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
        return i, count, retry, successful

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
                status, _, err = repo.call(tool, cmd)
                if status:
                    failures.append((turn, status, err[:500]))
                else:
                    runs[(tool.name, cmd[0])] += 1
                turn += 1
                sleep(0.25)
        finally:
            stop.set()
    for job in jobs:
        if not job.exception():
            i, count, retry, ids = job.result()
            required.update(ids)
            print('writer', i, count, 'retries', retry, flush=True)
    print('collector', runs, 'errors', len(failures), failures[:3], flush=True)
    check(repo, required)
    for job in jobs:
        assert job.result()[1] > 0
    assert len(runs) == 6 and len(failures) < turn // 2, (runs, failures[:3])


# Signal on syscall entry, once per occurrence. The next boundary exercises
# interruption after the previous change. Do not require internal test hooks.
BOUNDARIES = ('rename', 'renameat', 'renameat2', 'link', 'linkat', 'unlink',
              'unlinkat', 'fsync', 'fdatasync', 'mkdir', 'mkdirat', 'rmdir')


def kill(repo, fori):
    configure(repo)
    repo.setup('config', 'core.fsync', 'all')
    repo.setup('repack', '-adn')
    repo.write('a', b'new tip\n')
    repo.setup('commit', '-qam', 'new')
    repo.setup('hash-object', '-w', '--stdin', data=b'recent loose object')
    repo.setup('pack-objects', '--all', '.git/objects/pack/pack')
    initial = objects(repo)
    saved = repo.base / 'saved'
    shutil.copytree(repo.root, saved)
    log = repo.base / 'trace'
    trace = ['-qq', '-o', str(log), '-e', 'trace=' + ','.join(BOUNDARIES)]
    cases = [('gc', '--no-detach'), ('repack', '-Ad'), ('repack', '--cruft', '-d'),
             ('prune', '--expire=2.weeks.ago'), ('multi-pack-index', 'write', '--bitmap'),
             ('commit-graph', 'write', '--reachable', '--split', '--changed-paths')]
    for cmd in cases:
        def run(extra):
            shutil.rmtree(repo.root)
            shutil.copytree(saved, repo.root)
            status, _, err = repo.call('strace', [*trace, *extra, str(fori), *cmd])
            check(repo, initial)
            return status, err
        status, err = run([])
        assert status == 0, (cmd, status, err)
        counts = Counter(re.findall(r'^(\w+)\(', log.read_text(), re.M))
        assert counts and counts.keys() <= set(BOUNDARIES), counts
        for syscall, count in counts.items():
            for n in range(1, count + 1):
                status, err = run(['-e', f'inject={syscall}:signal=SIGKILL:when={n}'])
                assert status in (-signal.SIGKILL, 128 + signal.SIGKILL), (cmd, syscall, n, status, err)
        print('kills', cmd, counts, flush=True)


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
