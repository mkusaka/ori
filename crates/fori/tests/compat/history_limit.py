#!/usr/bin/env python3
"""Compare limited revisions on a merge-heavy DAG, with and without generations."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import random
import subprocess
import tempfile


def fixture(git, repo, env, seed):
    rng = random.Random(seed)
    stream = []
    for i in range(1, 257):
        # Two roots, then explicit criss-cross pairs, then random merges.
        if i <= 6:
            parents = ([], [], [1, 2], [2, 1], [3, 4], [4, 3])[i - 1]
        else:
            parents = rng.sample(range(1, i), rng.choice([1, 1, 2, 2, 3]))
        date = 1700000000 + 120 * rng.randrange(12)
        stream.extend((f'commit refs/heads/r{i:03}', f'mark :{i}',
                       f'committer Test <test@example.org> {date} +0000', 'data 1', 'x'))
        stream.extend(f'{"from" if j == 0 else "merge"} :{parent}' for j, parent in enumerate(parents))
        stream.append('')
    subprocess.run([git, 'init', '-q', repo], env=env, check=True)
    subprocess.run([git, '-C', repo, 'fast-import', '--quiet'], env=env, check=True,
                   input=('\n'.join(stream)+'\n').encode())


def requests(seed, calls):
    for order in ((), ('--topo-order',), ('--date-order',)):
        yield (*order, '--boundary', 'r005...r006')
    rng = random.Random(seed)
    for _ in range(calls):
        order = rng.choice([(), ('--topo-order',), ('--date-order',)])
        flags = tuple(flag for flag in ('--first-parent', '--boundary', '--ancestry-path') if rng.randrange(3) == 0)
        tips = [f'r{i:03}' for i in rng.sample(range(1, 257), rng.randrange(1, 5))]
        negative = [f'^r{i:03}' for i in rng.sample(range(1, 257), rng.randrange(1, 5))]
        roots = tips + negative
        rng.shuffle(roots)
        yield (*order, *flags, *roots)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('git', 'fori'):
        parser.add_argument(name, type=lambda value: Path(value).resolve(strict=True))
    parser.add_argument('--seed', type=int, default=117)
    parser.add_argument('--calls', type=int, default=2000, help='cases per graph mode')
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    if args.calls < 1 or args.jobs < 1:
        parser.error('call and job counts must be positive')
    rng_cases = list(requests(args.seed, args.calls))
    env = dict(PATH=os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
    counts = Counter()
    failures = Counter()
    with tempfile.TemporaryDirectory(prefix='history-limit-') as scratch:
        repo = Path(scratch) / 'repo'
        env['HOME'] = scratch
        fixture(args.git, repo, env, args.seed)
        for graph in (False, True):
            if graph:
                subprocess.run([args.git, '-C', repo, 'commit-graph', 'write', '--reachable'], env=env, check=True)

            def compare(words):
                results = [subprocess.run([client, '-C', repo, 'rev-list', *words], env=env, capture_output=True)
                           for client in (args.git, args.fori)]
                a, b = results
                return (a.returncode, a.stdout) == (b.returncode, b.stdout) and a.returncode == 0, a, b

            with ThreadPoolExecutor(args.jobs) as pool:
                for words, (same, a, b) in zip(rng_cases, pool.map(compare, rng_cases)):
                    counts[graph] += 1
                    if not same:
                        failures[graph] += 1
                        if failures[graph] <= 12:
                            first = next((i for i, (x,y) in enumerate(zip(a.stdout.splitlines(), b.stdout.splitlines()))
                                          if x != y), min(len(a.stdout.splitlines()), len(b.stdout.splitlines())))
                            print(f'graph={graph}: rev-list {" ".join(words)}: exit {a.returncode}/{b.returncode}; '
                                  f'line {first+1}, {len(a.stdout.splitlines())}/{len(b.stdout.splitlines())} lines; '
                                  f'{a.stderr[:100]!r} / {b.stderr[:100]!r}', flush=True)
            print(f'graph={graph}: {counts[graph]} cases, {failures[graph]} differences', flush=True)
    return bool(sum(failures.values()))


if __name__ == '__main__':
    raise SystemExit(main())
