"""CI work counts for the same cat-file request stream in three pack layouts."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter_ns
import zlib

from run import Repo, binary

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'bench'))
import count


def populate(repo, bodies, packs):
    # Stripe requests across packs. No loose copies, deltas or repack heuristics.
    for i in range(packs):
        group = bodies[i::packs]
        pack = b'PACK\0\0\0\2' + len(group).to_bytes(4, 'big')
        pack += b''.join(b'\x38' + zlib.compress(body) for body in group)
        repo.setup('index-pack', '--stdin', data=pack + hashlib.sha1(pack).digest())
    assert len(list((repo.root/'.git/objects/pack').glob('*.pack'))) == packs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for tool in ('upstream', 'fori'):
        parser.add_argument('--'+tool, type=binary, required=True)
    parser.add_argument('--objects', type=int, default=100000)
    parser.add_argument('--pairs', type=int, default=0)
    args = parser.parse_args()
    if args.objects < 50 or args.pairs < 0:
        parser.error('need at least 50 objects and nonnegative pairs')
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        bodies = [i.to_bytes(8, 'big') for i in range(args.objects)]
        ids = [hashlib.sha1(b'blob 8\0'+body).hexdigest().encode() for body in bodies]
        data = base/'requests'
        data.write_bytes(b'\n'.join(ids)+b'\n')
        expected = b''.join(oid+b' blob 8\n'+body+b'\n' for oid, body in zip(ids, bodies))
        if sys.platform == 'darwin':
            subprocess.run(['cc', '-O2', '-dynamiclib', count.bench.HERE/'darwin.c', '-o', base/'count.dylib'], check=True)
        for label, packs in [('one', 1), ('many', 50), ('midx', 50)]:
            if label != 'midx':
                repo = Repo(base/label, args.upstream, 'sha1-files')
                populate(repo, bodies, packs)
            else:
                repo.setup('multi-pack-index', 'write')
                repo.setup('multi-pack-index', 'verify')
            os.environ.update(repo.env)
            cmds = {side: [getattr(args, side), '-C', repo.root, 'cat-file', '--batch'] for side in ('upstream', 'fori')}
            for side, cmd in cmds.items():
                with data.open('rb') as src:
                    assert subprocess.check_output(cmd, stdin=src) == expected, (label, side)
                if sys.platform == 'darwin':
                    row = count.darwin(cmd, data, lambda: None, base, calls_only=True)
                else:
                    row = count.linux(cmd, data, lambda: None, base, static=count.static_image(cmd[0]))
                calls = row['syscalls']
                reads = sum(calls.get(k, 0) for k in ('read', 'readv', 'pread', 'pread64', 'preadv', 'preadv2'))
                assert row['allocations'] and reads, row
                print(json.dumps(dict(layout=label, objects=args.objects, side=side, allocations=row['allocations'],
                                      reads=reads, bytes_read=row['bytes_read'])), flush=True)
            for pair in range(args.pairs):
                elapsed = {}
                for side in (list(cmds) if pair % 2 == 0 else list(reversed(cmds))):
                    with data.open('rb') as src:
                        start = perf_counter_ns()
                        subprocess.run(cmds[side], stdin=src, stdout=subprocess.DEVNULL, check=True)
                        elapsed[side] = perf_counter_ns()-start
                print(json.dumps(dict(layout=label, pair=pair, ns=elapsed)), flush=True)


if __name__ == '__main__':
    main()
