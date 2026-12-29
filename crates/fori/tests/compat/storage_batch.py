"""CI work counts for whole objects and a striped cat-file request stream."""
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


def measure(args, base, repo, label, operation, data, expected, inflated=None):
    os.environ.update(repo.env)
    sides = ['upstream', 'fori']
    if args.before and label not in ('many', 'midx'):
        sides.append('before')
    cmds = {side: [getattr(args, side), '-C', repo.root, *operation] for side in sides}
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
        result = dict(layout=label, side=side, allocations=row['allocations'], reads=reads, bytes_read=row['bytes_read'])
        if operation[-1] == '--batch':
            result['objects'] = args.objects
        if args.probe and side != 'before':
            probe = cmd if side == 'upstream' else [args.probe, *cmd[1:]]
            result.update(count.inflated(probe, data, lambda: None, base, 'git' if side == 'upstream' else side))
            assert result.get('bytes_inflated'), result
            if inflated is not None and side == 'fori':
                assert result['bytes_inflated'] == inflated, result
        print(json.dumps(result), flush=True)
    for pair in range(args.pairs):
        elapsed = {}
        for side in (sides if pair % 2 == 0 else reversed(sides)):
            with data.open('rb') as src:
                start = perf_counter_ns()
                subprocess.run(cmds[side], stdin=src, stdout=subprocess.DEVNULL, check=True)
                elapsed[side] = perf_counter_ns()-start
        print(json.dumps(dict(layout=label, pair=pair, ns=elapsed)), flush=True)


def whole(args, base, size):
    label = f'blob-{size}'
    repo = Repo(base/label, args.upstream, 'sha1-files')
    body = (b'0123456789abcde\n' * (size//16))
    repo.write('payload', body)
    repo.setup('add', 'payload')
    repo.setup('commit', '-qm', 'payload')
    repo.setup('repack', '-ad')
    oid = repo.setup('rev-parse', 'HEAD:payload').strip().decode()
    assert not (repo.root/'.git/objects'/oid[:2]/oid[2:]).exists()
    data = base/'empty'
    data.touch()
    measure(args, base, repo, label, ['cat-file', 'blob', oid], data, body, size if size <= 32 << 20 else size*2)
    if size <= 1 << 20:
        measure(args, base, repo, 'show', ['show', oid], data, body)
        log = ['log', '-p', '--format=%H', '-1']
        measure(args, base, repo, 'log-p', log, data, repo.setup(*log))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for tool in ('upstream', 'fori', 'before', 'probe'):
        parser.add_argument('--'+tool, type=binary, required=tool in ('upstream', 'fori'))
    parser.add_argument('--objects', type=int, default=100000)
    parser.add_argument('--pairs', type=int, default=0)
    args = parser.parse_args()
    if args.objects < 50 or args.pairs < 0:
        parser.error('need at least 50 objects and nonnegative pairs')
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        if sys.platform == 'darwin':
            subprocess.run(['cc', '-O2', '-dynamiclib', count.bench.HERE/'darwin.c', '-o', base/'count.dylib'], check=True)
        if args.probe:
            for mib in (1, 20, 100):
                whole(args, base, mib << 20)
        bodies = [i.to_bytes(8, 'big') for i in range(args.objects)]
        ids = [hashlib.sha1(b'blob 8\0'+body).hexdigest().encode() for body in bodies]
        data = base/'requests'
        data.write_bytes(b'\n'.join(ids)+b'\n')
        expected = b''.join(oid+b' blob 8\n'+body+b'\n' for oid, body in zip(ids, bodies))
        for label, packs in [('one', 1), ('many', 50), ('midx', 50)]:
            if label != 'midx':
                repo = Repo(base/label, args.upstream, 'sha1-files')
                populate(repo, bodies, packs)
            else:
                repo.setup('multi-pack-index', 'write')
                repo.setup('multi-pack-index', 'verify')
            measure(args, base, repo, label, ['cat-file', '--batch'], data, expected, args.objects*8)


if __name__ == '__main__':
    main()
