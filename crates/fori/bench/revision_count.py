"""Matched unrestricted and filtered revision counts. Only --check is for local use."""

import argparse
import contextlib
import json
import os
from pathlib import Path
import random
import subprocess as sp
import tempfile

import bench
import join
import log_walk


LENGTH = 1 + 3 * 6666
REPLICAS = 5
PAIRS = 20


def diamond(length):
    # Two children of the previous tip and one merge per round. All three
    # timestamps tie, and each shared parent must be counted only once.
    bench.git('init', '-q', '-b', 'main', '--object-format=sha1')
    stream = []
    for i in range(length):
        branch = 'side' if i % 3 == 1 else 'main'
        parents = ''
        if branch == 'side':
            parents = f'from :{i}\n'
        elif i and i % 3 == 0:
            parents = f'from :{i}\nmerge :{i - 1}\n'
        stream.append(f'commit refs/heads/{branch}\nmark :{i + 1}\n'
                      f'committer A <a@b> {1700000000 + (i + 2) // 3} +0000\n'
                      f'data 8\n{i:08}\n{parents}\n')
    sp.run([bench.A, 'fast-import', '--quiet'], input=''.join(stream).encode(), check=True)


def operations(shape, length):
    yield 'unrestricted', ['rev-list', '--count', 'HEAD'], length
    yield 'limit', ['rev-list', '--count', f'--max-count={length + 1}', 'HEAD'], length
    yield 'first-parent', ['rev-list', '--count', '--first-parent', 'HEAD'], (
        length if shape == 'linear' else length - (length - 1) // 3)
    yield 'exclude', ['rev-list', '--count', 'HEAD~12..HEAD'], 12 if shape == 'linear' else 18
    yield 'ids', ['rev-list', 'HEAD'], length


def collect(args, root):
    length = 25 if args.check else LENGTH
    if not args.check:
        args.exe = bench.launcher(root)
        args.pairs = PAIRS
    for shape, setup in [('linear', log_walk.fixture), ('diamonds', diamond)]:
        folder = root / shape
        folder.mkdir()
        with contextlib.chdir(folder):
            setup(length)
            bench.git('repack', '-adq', '--no-write-bitmap-index')
            if bench.git('rev-parse', '--show-object-format', '--show-ref-format').split() != [b'sha1', b'files']:
                raise ValueError('expected SHA-1 and files')
            for graph in ('pack', 'graph'):
                if graph == 'graph':
                    bench.git('commit-graph', 'write', '--reachable', '--no-changed-paths')
                    bench.git('commit-graph', 'verify')
                if Path('.git/objects/info/commit-graph').exists() != (graph == 'graph'):
                    raise ValueError('unexpected graph state')
                # Place each control first once across the five replicas.
                controls = list(operations(shape, length))
                start = 0 if args.check else args.replica - 1
                for label, argv, expected in controls[start:] + controls[:start]:
                    name = f'{shape}-{graph}/{label}/plain'
                    output = bench.git(*argv)
                    if label == 'ids':
                        lines = output.splitlines()
                        if len(lines) != expected or len(set(lines)) != expected:
                            raise ValueError(f'{name}: incomplete upstream walk')
                    elif output != f'{expected}\n'.encode():
                        raise ValueError(f'{name}: expected {expected}, got {output!r}')
                    if args.check:
                        if output != sp.check_output([args.fori, *argv]):
                            raise ValueError(f'{name}: output differs')
                        print(name, expected, 'equal')
                        continue
                    row = dict(name=name, group='Revision controls', reference='plain', starts=1,
                               cold=False, state='ok', argv=argv, commits=expected, replica=args.replica)
                    bench.run(row, [[exe, *argv] for exe in (bench.A, args.fori)], Path(os.devnull),
                              (lambda: None,) * 2, args, faults=True)
                    if row['state'] != 'ok':
                        raise ValueError(f"{name}: {row['error']}")
                    yield row


def summary(directory):
    jobs = join.load_jobs(sorted(directory.glob('*/samples.json')))
    replicas = set()
    expected = {f'{shape}-{graph}/{label}/plain': (argv, commits)
                for shape in ('linear', 'diamonds') for graph in ('pack', 'graph')
                for label, argv, commits in operations(shape, LENGTH)}
    for job in jobs:
        if job.keys() != expected.keys():
            raise ValueError('incomplete count panel')
        replica, = {r['replica'] for r in job.values()}
        replicas.add(replica)
        for name, row in job.items():
            if ((row['argv'], row['commits']) != expected[name] or row['state'] != 'ok'
                    or row['starts'] != 1 or row['cold'] or len(row['pairs']) != PAIRS
                    or any(p[s]['wall_ns'] <= 0 for p in row['pairs'] for s in 'ab')):
                raise ValueError(f'invalid count row: {name}')
    if len(jobs) != REPLICAS or replicas != set(range(1, REPLICAS + 1)):
        raise ValueError('need five distinct count replicas')
    print('Five jobs × 20 warm pairs per row. Diagnostic controls, not a DESIGN group.\n')
    print('|Walk|Git/fori|95% interval|Git ms|fori ms|Git CPU ms|fori CPU ms|Git MiB|fori MiB|Result|')
    print('|---|---:|---:|---:|---:|---:|---:|---:|---:|---|')
    rng, panels = random.Random(42), {}
    for name in expected:
        rows = [job[name] for job in jobs]
        point, boot = join.estimate(rows, 'count', panels, rng)
        join.show(name, point, boot, join.metrics(rows))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--fori', type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--check', action='store_true')
    mode.add_argument('--replica', type=int, choices=range(1, REPLICAS + 1))
    mode.add_argument('--summary', type=Path)
    args = parser.parse_args()
    if args.summary:
        return summary(args.summary)
    if not args.fori:
        parser.error('supply --fori')
    args.fori = args.fori.resolve()
    bench.A = Path(os.environ['FORI_GIT']).resolve()
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        root = Path.cwd()
        bench.environment(root)
        rows = list(collect(args, root))
    if not args.check:
        Path('samples.json').write_text(json.dumps(rows) + '\n')


if __name__ == '__main__':
    main()
