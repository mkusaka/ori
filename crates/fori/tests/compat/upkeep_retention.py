"""CI-only macOS work counts on identical young unreachable objects."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import zlib

from run import Repo, binary
from scenarios import seed

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'bench'))
import count


def fixture(repo, size):
    seed(repo)
    repo.setup('repack', '-ad')
    root = repo.root / '.git/objects'
    for i in range(size):
        data = f'pending-{i}'.encode()
        raw = f'blob {len(data)}\0'.encode() + data
        oid = hashlib.sha1(raw).hexdigest()
        repo.write(f'.git/objects/{oid[:2]}/{oid[2:]}', zlib.compress(raw, 1))
    repo.setup('config', 'gc.auto', '6700')
    loose = repo.base / 'loose'
    shutil.copytree(repo.root, loose)
    repo.setup('repack', '--cruft', '-d')
    table, = (root / 'pack').glob('*.mtimes')
    assert len(repo.setup('show-index', data=table.with_suffix('.idx').read_bytes()).splitlines()) == size
    for fanout in (loose / '.git/objects').glob('??'):
        shutil.copytree(fanout, root / fanout.name, dirs_exist_ok=True)
    repo.setup('fsck', '--full', '--no-dangling')
    return loose, repo.root


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for tool in ('upstream', 'before', 'fori'):
        parser.add_argument('--' + tool, type=binary, required=True)
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        repo = Repo(base, args.upstream, 'sha1-files')
        loose, retained = fixture(repo, 10000)
        inventory = ['cat-file', '--batch-all-objects', '--batch-check=%(objectname)']
        expected = repo.setup(*inventory)
        subprocess.run(['cc', '-O2', '-dynamiclib', count.bench.HERE / 'darwin.c', '-o', base/'count.dylib'], check=True)
        os.environ.update(repo.env)
        work = base/'work'
        for label, source, command in [('first', loose, 'gc --no-detach'), ('repeat', retained, 'gc --no-detach'),
                                       ('auto', retained, 'gc --auto --no-detach'), ('prune', retained, 'prune-packed'),
                                       ('cruft', retained, 'repack --cruft -d'), ('all', retained, 'repack -ad')]:
            for side in ('upstream', 'before', 'fori'):
                if work.exists():
                    shutil.rmtree(work)
                shutil.copytree(source, work)
                cmd = [getattr(args, side), '-C', work, *command.split()]
                try:
                    row = count.darwin(cmd, Path(os.devnull), lambda: None, base, calls_only=True)
                except subprocess.CalledProcessError as exc:
                    if side != 'before' or label != 'auto' or b'loose copy of cruft object' not in exc.stderr:
                        raise
                    print(json.dumps(dict(case=label, side=side, refused=exc.returncode)), flush=True)
                    continue
                calls = row['syscalls']
                starts = len((base/'calls').read_text().splitlines())
                assert starts and row['allocations']
                remaining = sum(1 for _ in (work/'.git/objects').glob('??/*'))
                repo.setup('-C', str(work), 'fsck', '--full', '--no-dangling')
                assert repo.setup('-C', str(work), *inventory) == expected, (label, side, 'object loss')
                print(json.dumps(dict(case=label, side=side, allocations=row['allocations'], starts=starts,
                                      reads=sum(calls[k] for k in ('read', 'pread', 'readv')),
                                      bytes_read=row['bytes_read'], loose=remaining)), flush=True)


if __name__ == '__main__':
    main()
