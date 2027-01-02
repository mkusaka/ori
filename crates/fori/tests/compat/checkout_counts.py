"""Count checkout work including child processes, not elapsed time. Linux CI only."""
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check


def linux(repo, args):
    log = repo.base/'strace'
    subprocess.run(['strace', '-f', '-c', '-o', log, *args], cwd=repo.root, env=repo.env, check=True)
    rows = [line.split() for line in log.read_text().splitlines()]
    calls = {row[-1]: int(row[3]) for row in rows if len(row) >= 5 and row[3].isdigit()}
    return {key: sum(calls.get(name, 0) for name in names.split()) for key, names in {
        'opens': 'open openat openat2 creat',
        'stats': 'stat lstat fstat newfstatat statx',
        'renames': 'rename renameat renameat2',
        'writes': 'write writev pwrite64 pwritev pwritev2',
    }.items()}


def exercise(root, size, measure):
    repo = Repo(root/'switch', FORI, {}, False)
    for branch in ('main', 'topic'):
        if branch == 'topic':
            repo.git('checkout -qb topic')
        for i in range(size):
            path = repo.root/f'd{i // 100}/f{i}'
            path.parent.mkdir(exist_ok=True)
            path.write_text(f'{branch} {i}\n')
        repo.git('add .')
        repo.git('commit -qm ' + branch)
    repo.git('repack -ad')
    for workers in ('1', '4', 'default'):
        opts = [] if workers == 'default' else ['-c', 'checkout.workers=' + workers]
        for client, binary in [('git', GIT), ('fori', FORI)]:
            repo.git('checkout -q main')
            counts = measure(repo, [binary, *opts, 'switch', '-q', 'topic'])
            check(repo.oid() == repo.oid('topic') and not repo.git('status --porcelain'), counts)
            for i in range(size):
                check((repo.root/f'd{i // 100}/f{i}').read_bytes() == f'topic {i}\n'.encode(), i)
            check(counts['opens'] >= size and counts['writes'] >= size and counts['stats'] >= size
                  and counts['renames'] > 0, ('incomplete trace', counts))
            print(json.dumps(dict(client=client, workers=workers, files=size, **counts)), flush=True)


def hard_reset(root, measure):
    repo = Repo(root/'reset', FORI, {}, False)
    repo.git('config core.ignorecase false')
    paths = []
    for i in range(10_000):
        path = repo.root/f'd{i % 100}/f{i}'
        path.parent.mkdir(exist_ok=True)
        path.write_text('before\n')
        os.utime(path, (1_600_000_000,)*2)
        if i < 100:
            paths.append(path)
    repo.git('add .')
    repo.git('commit -qm before')
    repo.git('tag before')
    for path in paths:
        path.write_text('after\n')
        os.utime(path, (1_600_000_001,)*2)
    repo.git('commit -qam after')
    repo.git('tag after')
    repo.git('repack -ad')
    for client, binary in [('git', GIT), ('fori', FORI)]:
        counts = measure(repo, [binary, 'reset', '-q', '--hard', 'before'])
        check(repo.oid() == repo.oid('before') and not repo.git('status --porcelain'), counts)
        check(all(path.read_bytes() == b'before\n' for path in paths), counts)
        check(9_900 <= counts['stats'] < 12_500, ('reset must scan tracked files once', counts))
        check(counts['opens'] < 1200 and counts['renames'] < 25, ('clean paths must not retire local inputs', counts))
        print(json.dumps(dict(client=client, operation='reset-hard', files=10_000, changed=100, **counts)), flush=True)
        repo.git('reset -q --hard after')
        for path in paths:
            os.utime(path, (1_600_000_001,)*2)
        repo.git('update-index --refresh')


if __name__ == '__main__':
    check(sys.platform == 'linux' and os.environ.get('CI') == 'true', 'large checkout requires Linux CI')
    with TemporaryDirectory() as tmp:
        exercise(Path(tmp), 20_000, linux)
        hard_reset(Path(tmp), linux)
