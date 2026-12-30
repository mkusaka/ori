"""Separate warm process and history costs on the short packed count fixture."""

import argparse
import contextlib
import json
import os
from pathlib import Path
import random
import re
from statistics import median
import subprocess as sp
import tempfile

import bench
import cases
import client_receipt
import hour_compare
import join
from revision_count import PAIRS, REPLICAS


COMMANDS = {'version': ['--version'], 'head': ['rev-parse', 'HEAD']}
COUNT = ['rev-list', '--count', 'HEAD']
DEPTHS = ('one', 'middle', 'full')
LABELS = [*COMMANDS, *DEPTHS]


def schedule(replica):
    # Each adjacent pair of blocks reverses both the operation order and
    # which client starts. Keep that pair intact during resampling.
    rng = random.Random(replica)
    for _ in range(PAIRS // 2):
        order = rng.sample(LABELS, len(LABELS))
        first = rng.choice('ab')
        yield order, first
        yield order[::-1], 'b' if first == 'a' else 'a'


def collect(root, cache, candidate, replica):
    bench.environment(root)
    host = bench.machine(candidate)
    bench.fixture('linux', root, cache)
    marker = Path('.git/shallow')
    if bench.TINY:
        marker.write_bytes(bench.git('rev-parse', 'HEAD'))
    cases.history(bench.git, bench.TINY)
    ids = bench.git('rev-list', 'HEAD').splitlines()
    if (len(ids) != (25 if bench.TINY else 129) or len(set(ids)) != len(ids)
            or marker.read_bytes() != ids[-1] + b'\n'
            or not bench.TINY and ids[-1].decode() != bench.SOURCES['linux'][1]
            or bench.git('rev-parse', '--show-object-format', '--show-ref-format').split() != [b'sha1', b'files']
            or not any(Path('.git/objects/pack').glob('*.idx')) or any(Path('.git/objects').glob('??/*'))):
        raise ValueError('expected packed shallow count history')
    depths = dict(zip(DEPTHS, (1, len(ids) // 2 + 1, len(ids))))
    restore = bench.snapshot(root, 'original')
    programs = {'a': bench.A, 'b': candidate}
    controls = {'version': bench.git('--version') if bench.TINY else b'git version 2.98.0\n', 'head': ids[0] + b'\n'}

    def prepare(label):
        restore()
        # Keep the actual tip, argv, refs, pack layout and one shallow line.
        depth = depths.get(label, len(ids))
        marker.write_bytes(ids[depth - 1] + b'\n')
        return COMMANDS.get(label, COUNT)

    def check():
        for label in LABELS:
            argv = prepare(label)
            depth = depths.get(label, len(ids))
            expected = controls.get(label, f'{depth}\n'.encode())
            for binary in programs.values():
                if sp.check_output([binary, *argv]) != expected:
                    raise ValueError(f'{label}: wrong control output')
                if label in depths and sp.check_output([binary, 'rev-list', 'HEAD']).splitlines() != ids[:depth]:
                    raise ValueError(f'{label}: wrong reachable commits')

    check()
    if replica is None:
        print('Git and native version, HEAD, counts and exact histories equal:', depths)
        return
    launcher = bench.launcher(root)
    bench.arm_control(host, launcher)
    blocks = []
    for order, first in schedule(replica):
        pairs = {}
        for label in order:
            pair = pairs[label] = {}
            for side in (first, 'b' if first == 'a' else 'a'):
                argv = prepare(label)
                pair[side] = bench.measure(launcher, [programs[side], *argv], Path(os.devnull), 2, False,
                                           keep_starts=True)
        blocks.append(dict(order=order, first=first, pairs=pairs))
    check()
    return dict(replica=replica, host=host, ids=[oid.decode() for oid in ids], depths=depths, blocks=blocks)


def validate(jobs):
    if (len(jobs) != REPLICAS or any(type(job['replica']) is not int for job in jobs)
            or {job['replica'] for job in jobs} != set(range(1, REPLICAS + 1))):
        raise ValueError('need five distinct depth replicas')
    if hour_compare.candidate(jobs) == 'not recorded':
        raise ValueError('missing candidate digest')
    ids = jobs[0]['ids']
    if (not isinstance(ids, list) or len(ids) != 129
            or any(not isinstance(i, str) or not re.fullmatch('[0-9a-f]{40}', i) for i in ids)
            or len(set(ids)) != 129 or ids[-1] != bench.SOURCES['linux'][1]):
        raise ValueError('wrong count history')
    for job in jobs:
        if (not hour_compare.model([job]) or job['ids'] != ids or job['depths'] != dict(one=1, middle=65, full=129)
                or any(type(n) is not int for n in job['depths'].values()) or len(job['blocks']) != PAIRS):
            raise ValueError('inconsistent depth job')
        for block, (order, first) in zip(job['blocks'], schedule(job['replica']), strict=True):
            if block['order'] != order or block['first'] != first or block['pairs'].keys() != set(LABELS):
                raise ValueError('invalid depth block')
            for pair in block['pairs'].values():
                if pair.keys() != {'a', 'b'}:
                    raise ValueError('incomplete depth pair')
                for arm in pair.values():
                    hour_compare.check_count_arm(arm)


def contrasts(pairs, metric):
    scale = 1e-3 if metric == 'wall_ns' else 1e6
    a, b = ({label: pairs[label][side][metric] * scale for label in LABELS} for side in 'ab')
    # Compare corresponding increments within the same block. The four
    # contributions telescope before resampling, not after taking medians.
    gap = {label: b[label] - a[label] / 1.2 for label in LABELS}
    return {
        'Git 129 − 1': a['full'] - a['one'],
        'fori version': b['version'],
        'fori HEAD − version': b['head'] - b['version'],
        'fori 1 − HEAD': b['one'] - b['head'],
        'fori 65 − 1': b['middle'] - b['one'],
        'fori 129 − 65': b['full'] - b['middle'],
        'fori 129 − 1': b['full'] - b['one'],
        'budget gap: version': gap['version'],
        'budget gap: HEAD − version': gap['head'] - gap['version'],
        'budget gap: 1 − HEAD': gap['one'] - gap['head'],
        'budget gap: 129 − 1': gap['full'] - gap['one'],
        'fori 129 − Git 129 / 1.2': gap['full'],
        'residual if 129 − 1 halved': gap['full'] - (b['full'] - b['one']) / 2,
        'fori 1 − Git 129 / 1.2': b['one'] - a['full'] / 1.2,
    }


def cached(root):
    expected = {f'revision-depth-{i}': i for i in range(1, REPLICAS + 1)}
    run, files = hour_compare.archives(root, 'revision-depth-', expected)
    jobs = []
    for replica, path in zip(expected.values(), files, strict=True):
        job = json.loads(join.read_archive(path, 'depth.json'), object_pairs_hook=client_receipt.unique_fields)
        if job['replica'] != replica:
            raise ValueError('depth replica differs from artifact name')
        jobs.append(job)
    return run, jobs


def report(jobs, run=None):
    validate(jobs)
    if run:
        print(f'Run {run[0]} at {run[1]}: {len(jobs)} depth ZIP digests verified.')
    print(f"Candidate SHA-256: {hour_compare.candidate(jobs)}. Warm controls only; not a DESIGN panel.")
    print('Budget gap = fori increment − Git increment / 1.2. Do not add the medians. '
          'Halving the incremental walk is a model, not a measured speedup. '
          'Positive final residual: even matching one-commit cost misses the full-count budget. '
          'A single job captures no between-job variation.')
    for cpu in sorted({hour_compare.model([j]) for j in jobs}):
        group = [j for j in jobs if hour_compare.model([j]) == cpu]
        rows = [dict(pairs=[b['pairs']['full'] for b in j['blocks']], count_first=[b['first'] for b in j['blocks']])
                for j in group]
        print(f'\n### {join.cell(cpu)} — jobs: {len(group)}, blocks: {len(group) * PAIRS}')
        ratio = median(x for row in rows for x in join.ratio(row))
        a, b, ac, bc, *_ = join.metrics(rows)
        print(f'Full count: {ratio:.4f}× Git/fori; median wall {a:.3f}/{b:.3f} ms, CPU {ac:.3f}/{bc:.3f} ms.')
        hour_compare.count_report('Full', 'count', [{'count': row} for row in rows])
        print('\n|Within-block diagnostic|Wall µs [95%]|CPU µs [95%]|')
        print('|---|---:|---:|')
        rng = random.Random(42)
        # A draw selects jobs, then reversed block pairs within each selected job.
        # Reuse those indices for every contrast and both resource measurements.
        draws = [[(j, i + d) for j in rng.choices(range(len(group)), k=len(group))
                  for i in rng.choices(range(0, PAIRS, 2), k=PAIRS // 2) for d in (0, 1)] for _ in range(2000)]
        cells = {}
        for metric in ('wall_ns', 'cpu_s'):
            values = [[contrasts(b['pairs'], metric) for b in j['blocks']] for j in group]
            for key in values[0][0]:
                point = median(block[key] for job in values for block in job)
                boot = sorted(median(values[j][i][key] for j, i in draw) for draw in draws)
                cells.setdefault(key, []).append(f'{point:+.2f} [{boot[50]:+.2f}, {boot[1950]:+.2f}]')
        for label, (wall, cpu_time) in cells.items():
            print(f'|{label}|{wall}|{cpu_time}|')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--check', action='store_true')
    mode.add_argument('--replica', type=int, choices=range(1, REPLICAS + 1))
    mode.add_argument('--summary', type=Path)
    mode.add_argument('--cached', type=Path, help='verify and summarize locally cached depth ZIPs and artifacts.json')
    parser.add_argument('--fori', type=Path)
    args = parser.parse_args()
    if args.cached:
        run, jobs = cached(args.cached)
        return report(jobs, run)
    if args.summary:
        return report([json.loads(p.read_bytes(), object_pairs_hook=client_receipt.unique_fields)
                       for p in sorted(args.summary.glob('*/depth.json'))])
    if not args.fori:
        parser.error('supply --fori')
    if bench.TINY and not args.check:
        parser.error('use --check for the tiny fixture')
    bench.TINY = args.check
    bench.A = Path(os.environ['FORI_GIT']).resolve()
    candidate = args.fori.resolve()
    cache = Path.home() / '.cache/fori-packs'
    with tempfile.TemporaryDirectory() as tmp, contextlib.chdir(tmp):
        result = collect(Path.cwd(), cache, candidate, args.replica)
    if result:
        Path('depth.json').write_text(json.dumps(result) + '\n')


if __name__ == '__main__':
    main()
