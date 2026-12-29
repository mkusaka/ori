"""Darwin operation counts on fresh copies of the same synthetic store."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
from tempfile import TemporaryDirectory
import zlib

from upkeep_retention import Repo, binary, count, seed


COMMANDS = (
    'status --porcelain',
    'gc --auto',
    'maintenance run',
    'pack-refs --all',
)


def fixture(repo, packs):
    seed(repo)
    git = repo.setup
    git('config', 'gc.autoDetach', 'false')
    git('config', 'maintenance.autoDetach', 'false')
    git('config', 'gc.reflogExpire', 'never')
    git('repack', '-ad')
    head = git('rev-parse', 'HEAD').strip().decode()
    updates = [f'create refs/heads/b{i} {head}\n' for i in range(24 * packs)]
    for i in range(1, packs):
        oid = git('hash-object', '-w', '--stdin', data=f'packed-{i}'.encode()).strip()
        git('pack-objects', '.git/objects/pack/pack', data=oid + b'\n')
        updates.append(f'create refs/tags/pack-{i} {oid.decode()}\n')
    git('prune-packed')
    git('update-ref', '--stdin', data=''.join(updates).encode())
    for i in range(packs // 2):
        git('worktree', 'add', '--detach', '-q', f'../wt-{i}')
    root = repo.root / '.git/objects'
    for prefix in range(256):
        (root / f'{prefix:02x}').mkdir(exist_ok=True)
    for i in range(100 * packs):
        data = f'loose-{i}'.encode()
        raw = b'blob %d\0' % len(data) + data
        oid = hashlib.sha1(raw).hexdigest()
        (root / oid[:2] / oid[2:]).write_bytes(zlib.compress(raw, 1))
    git('config', 'gc.auto', '6700')
    refs = git('show-ref')
    sizes = (len(list(root.glob('??/*'))), len(list((root / 'pack').glob('*.pack'))), len(refs.splitlines()),
             len(list((repo.root / '.git/worktrees').iterdir())))
    assert sizes == (100 * packs, packs, 25 * packs, packs // 2), sizes
    return sizes, refs, git('cat-file', '--batch-all-objects', '--batch-check=%(objectname)')


def measure(base, packs, tools):
    base.mkdir()
    repo = Repo(base, tools['git'], 'sha1-files')
    start = time.monotonic()
    sizes, refs, expected = fixture(repo, packs)
    print('fixture', sizes, round(time.monotonic() - start, 2), 'seconds', file=sys.stderr, flush=True)
    os.environ.update(repo.env)
    subprocess.run(['cc', '-O2', '-dynamiclib', count.bench.HERE / 'darwin.c', '-o', base / 'count.dylib'], check=True)
    # Keep the original path so linked worktree back-pointers remain valid.
    saved = base / 'saved'
    repo.root.rename(saved)

    def reset():
        if repo.root.exists():
            shutil.rmtree(repo.root)
        # Native copy-on-write on the Mac runner, never shared writable inodes.
        subprocess.run(['cp', '-cRp', saved, repo.root], check=True)

    for command in COMMANDS:
        for name, tool in tools.items():
            start = time.monotonic()
            cmd = [tool, '-C', repo.root, *command.split()]
            row = count.darwin(cmd, Path(os.devnull), reset, base, calls_only=True)
            calls = row['syscalls']
            assert calls and row['allocations']
            reset()
            result = subprocess.run(['/usr/bin/time', '-l', *cmd], env=repo.env, capture_output=True, check=True)
            rss = int(re.search(rb'(\d+)\s+maximum resident set size', result.stderr)[1])
            assert repo.setup('show-ref') == refs
            assert repo.setup('cat-file', '--batch-all-objects', '--batch-check=%(objectname)') == expected
            repo.setup('fsck', '--full', '--no-dangling')
            print(json.dumps(dict(shape=sizes, command=command, client=name, rss=rss,
                                  elapsed_seconds=round(time.monotonic() - start, 2),
                                  opens=calls['open'] + calls['openat'],
                                  reads=sum(calls[k] for k in ('read', 'pread', 'readv')),
                                  stats=sum(calls[k] for k in ('stat', 'lstat', 'fstat', 'fstatat')),
                                  allocations=row['allocations'], bytes_read=row['bytes_read'])), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', type=binary, required=True)
    parser.add_argument('--fori', type=binary, required=True)
    parser.add_argument('--before', type=binary)
    parser.add_argument('--packs', type=int, nargs='+', default=[20, 200])
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        for size in args.packs:
            tools = {'git': args.upstream, 'fori': args.fori}
            if args.before:
                tools['before'] = args.before
            measure(Path(tmp).resolve() / str(size), size, tools)
