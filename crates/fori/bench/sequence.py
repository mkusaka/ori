"""Replay clean divergent histories. Each arm starts with no rewritten objects."""

import argparse
import json
import os
from pathlib import Path
import random
import re
import shutil
import statistics
import subprocess
import tempfile
import time


SIZES = (1, 20, 200)


def history(size):
    def commit(branch, label, path, parent=''):
        return (f'commit refs/heads/{branch}\ncommitter Test <a@example.com> 1700000000 +0000\n'
                f'data {len(label)}\n{label}\n{parent}M 100644 inline {path}\ndata {len(label)}\n{label}\n\n')

    text = commit('base', 'base', 'file')
    text += commit('onto', 'onto', 'other', 'from refs/heads/base\n')
    for n in range(size):
        text += commit('topic', f'step-{n}', 'file', '' if n else 'from refs/heads/base\n')
    return text.encode()


def counters(run, command, root, mode):
    if mode == 'processes':
        trace = root / 'trace'
        run('strace', '-f', '-e', 'trace=process', '-o', trace, *command)
        # Count successful child creation, not execs or CLONE_THREAD workers.
        lines = trace.read_text().splitlines()
        workers = set()
        processes = 1
        for line in lines:
            pid = line.split()[0]
            if 'CLONE_THREAD' in line:
                workers.add(pid)
            if re.search(r'(?:fork|clone3?)(?:\(| resumed>)', line) and '<unfinished ...>' not in line:
                if pid not in workers and re.search(r'= [1-9]\d*$', line):
                    processes += 1
                workers.discard(pid)
        return processes
    with tempfile.TemporaryDirectory(dir=root) as logs:
        run('valgrind', '--tool=cachegrind', '--trace-children=yes', '--cache-sim=no',
            '--cachegrind-out-file=/dev/null', f'--log-file={logs}/ir.%p', *command)
        counts = []
        for log in Path(logs).iterdir():
            events = re.findall(r'I\s+refs:\s+([\d,]+)', log.read_text())
            if not events:
                raise RuntimeError(log.read_text()[-1000:])
            counts.extend(int(n.replace(',', '')) for n in events)
        if not sum(counts):
            raise RuntimeError('no instructions counted')
        return sum(counts)


def measure(args, root):
    git, fori = args.a.resolve(), args.b.resolve()
    env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
    env.update(HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='a@example.com',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='a@example.com',
               GIT_AUTHOR_DATE='1700000100 +0000', GIT_COMMITTER_DATE='1700000100 +0000', GIT_EDITOR=':')
    repo = root / 'work'

    def run(*cmd, data=b''):
        proc = subprocess.run(cmd, env=env, cwd=repo, capture_output=True, input=data)
        if proc.returncode:
            raise RuntimeError((cmd, proc.returncode, proc.stderr[-1500:]))
        return proc.stdout

    rows = {}
    for size in args.sizes:
        repo.mkdir()
        run(git, 'init', '-qb', 'topic')
        run(git, 'config', 'gc.auto', '0')
        run(git, 'fast-import', '--quiet', data=history(size))
        run(git, 'reset', '--hard', '-q', 'topic')
        seed = root / f'seed-{size}'
        repo.rename(seed)
        for op, start, target in [('merge', 'onto', 'topic'), ('rebase', 'topic', 'onto'),
                                  ('cherry-pick', 'onto', 'base..topic'), ('revert', 'topic', 'base..topic')]:
            label = f'{op}-{size}'
            rows[label] = row = {'pairs': []}
            modes = ['check'] + ['time'] * args.rounds
            if args.count:
                modes.extend(['instructions', 'processes'])
            for n, mode in enumerate(modes):
                results, pair = [], {}
                for side in ('ab' if n % 2 else 'ba'):
                    shutil.copytree(seed, repo)
                    run(git, 'switch', '-q', start)
                    run(git, 'update-index', '--refresh')
                    command = [git if side == 'a' else fori, op, target]
                    if mode == 'time':
                        before = time.perf_counter_ns()
                        run(*command)
                        pair[side] = time.perf_counter_ns() - before
                    elif mode == 'check':
                        run(*command)
                        run(git, 'fsck', '--strict')
                    else:
                        pair[side] = counters(run, command, root, mode)
                    if run(git, 'status', '--porcelain') or any((repo / '.git' / name).exists() for name in
                                                               ('sequencer', 'rebase-merge', 'rebase-apply')):
                        raise RuntimeError(f'{label} {side}: unfinished operation')
                    results.append(run(git, 'rev-parse', 'HEAD'))
                    shutil.rmtree(repo)
                if results[0] != results[1]:
                    raise RuntimeError((label, results))
                if mode == 'time':
                    row['pairs'].append(pair)
                elif mode != 'check':
                    row[mode] = pair
            print(label, 'identical commits, clean, strict fsck', flush=True)
    return rows


def summary(directory):
    jobs = [json.loads(p.read_text()) for p in sorted(directory.glob('sequence-*.json'))]
    if len(jobs) != 5:
        raise ValueError('expected five jobs')
    rng = random.Random(52)
    print('|command|Git/fori|95% interval|1.2 lower bound|Ir Git/fori|processes Git/fori|')
    print('|---|---:|---:|---|---:|---:|')
    for label, row in jobs[0].items():
        ratios = [[p['a'] / p['b'] for p in job[label]['pairs']] for job in jobs]
        if any(len(group) < 20 for group in ratios):
            raise ValueError('too few pairs')
        boot = sorted(statistics.geometric_mean(statistics.median(rng.choices(group, k=len(group)))
                      for group in rng.choices(ratios, k=len(jobs))) for _ in range(4000))
        point = statistics.geometric_mean(map(statistics.median, ratios))
        counts = '|'.join(f"{row[key]['a']}/{row[key]['b']}" for key in ('instructions', 'processes'))
        print(f'|{label}|{point:.3f}|{boot[100]:.3f}–{boot[3900]:.3f}|{boot[100] >= 1.2}|{counts}|')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--a', type=Path)
    parser.add_argument('--b', type=Path)
    parser.add_argument('--out', type=Path)
    parser.add_argument('--sizes', type=int, nargs='+', choices=SIZES, default=SIZES)
    parser.add_argument('--rounds', type=int, default=20)
    parser.add_argument('--count', action='store_true')
    parser.add_argument('--summary', type=Path)
    options = parser.parse_args()
    if options.summary:
        summary(options.summary)
    else:
        if not all([options.a, options.b, options.out]) or options.rounds < 0:
            parser.error('provide --a, --b, --out and nonnegative rounds')
        with tempfile.TemporaryDirectory() as home:
            report = measure(options, Path(home))
        options.out.write_text(json.dumps(report, indent=2) + '\n')
