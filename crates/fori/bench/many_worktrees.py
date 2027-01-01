#!/usr/bin/env python3
"""Compare bursts of agents sharing one disposable clone; print median milliseconds."""

import argparse
import os
from pathlib import Path
import resource
from statistics import median
import subprocess as sp
import tempfile
import time

import bench

STATUS = 'status --porcelain=v2 -z'
DIFF = 'diff'
LOG = 'log -5'
ADD = 'add -- bench-input'
COMMIT = 'commit -qm record'
ROUNDS = {
    'start': ['--version'],
    'status': [STATUS],
    'diff': [DIFF],
    'log': [LOG],
    'branch': ['branch'],
    'head': ['rev-parse HEAD'],
    'add': [ADD],
    'commit': [COMMIT],
    'mixed': [STATUS, DIFF, ADD, COMMIT, LOG],
    'worktree-add': ['worktree add --quiet --detach'],
    'worktree-remove': ['worktree remove'],
}


def run(binary, jobs):
    """Start all agents, then release each agent's next command on exit."""
    running = {}

    def launch(cwd, commands):
        if command := next(commands, None):
            # Let the launcher use posix_spawn; a fork per agent distorts the startup floor.
            location = [] if cwd is None else ['-C', cwd]
            child = sp.Popen([binary, *location, *command], close_fds=False,
                             stdin=sp.DEVNULL, stdout=sp.DEVNULL)
            running[child.pid] = child, cwd, commands

    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter_ns()
    try:
        for cwd, commands in jobs:
            launch(cwd, iter(commands))
        while running:
            pid, status = os.wait()
            child, cwd, commands = running.pop(pid)
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                raise sp.CalledProcessError(child.returncode, child.args)
            launch(cwd, commands)
    finally:
        for child, _, _ in running.values():
            child.wait()
    elapsed = time.perf_counter_ns() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    return elapsed / 1e6, 1000 * ((after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime))


def measure(args, root):
    # An inherited index, config or object directory must not escape the clone.
    for key in tuple(os.environ):
        if key.startswith(('GIT_', 'FORI_')):
            del os.environ[key]
    bench.A = args.git
    bench.environment(root)
    repo = root / 'repo'
    sp.run([args.git, 'clone', '--quiet', '--no-hardlinks', '--dissociate', '--', args.source, repo], check=True)

    def git(cwd, *words):
        return sp.check_output([args.git, *words], cwd=cwd)

    git(repo, 'config', 'maintenance.auto', 'false')
    git(repo, 'config', 'gc.auto', '0')
    head = git(repo, 'rev-parse', 'HEAD').strip().decode()
    if (repo / 'bench-input').exists() or (repo / 'bench-input').is_symlink():
        raise ValueError('bench-input already exists in source')
    trees = [root / f'agent-{i}' for i in range(args.worktrees)]
    extra = [root / f'extra-{i}' for i in range(min(4, args.worktrees))]

    def worktrees(words, paths):
        return [(repo, [[*words, str(path)]]) for path in paths]

    for tree in trees:
        git(repo, 'worktree', 'add', '--quiet', '--detach', '--no-checkout', tree)
    for start in range(0, len(trees), 8):
        run(args.git, [(tree, [['reset', '--quiet', '--hard']]) for tree in trees[start:start + 8]])
    print(f'{len(trees)} agents, {len(extra)} concurrent worktree changes; median ms, Git/fori ratios', flush=True)
    print(f'{"cache":<6} {"operation":<16} {"Git wall":>10} {"fori wall":>10} {"ratio":>7} '
          f'{"Git CPU":>10} {"fori CPU":>10} {"ratio":>7}', flush=True)
    for cache in ('false', 'true'):
        git(repo, 'config', 'core.untrackedCache', cache)
        # Prime the normal clean index and the optional directory cache alike.
        run(args.git, [(tree, [STATUS.split()]) for tree in trees])
        for label, words in ROUNDS.items():
            if args.only and label not in args.only:
                continue
            recording = label in ('add', 'commit', 'mixed')
            changing_trees = label.startswith('worktree-')
            jobs = (worktrees(words[0].split(), extra) if changing_trees else
                    [(None if label == 'start' else tree, [word.split() for word in words]) for tree in trees])
            clients = [args.git, args.fori] + ([args.baseline] if args.baseline else [])
            samples = [[] for _ in clients]
            for i in range(args.rounds + 1):
                start = i % len(clients)
                for offset in range(len(clients)):
                    arm = (start + offset) % len(clients)
                    if recording:
                        # Reset restores the index, not the object store. Use fresh
                        # content for every arm and agent so neither can reuse blobs.
                        inputs = [f'{label}:{cache[0]}:{i}:{arm}:{slot}\n'.encode() for slot in range(len(trees))]
                        for tree, data in zip(trees, inputs):
                            (tree / 'bench-input').write_bytes(data)
                        if label == 'commit':
                            run(args.git, [(tree, [ADD.split()]) for tree in trees])
                    if label == 'worktree-remove':
                        run(args.git, worktrees(ROUNDS['worktree-add'][0].split(), extra))
                    sample = run(clients[arm], jobs)
                    if recording:
                        for tree, data in zip(trees, inputs):
                            if label != 'add':
                                assert git(tree, 'rev-parse', 'HEAD^').strip().decode() == head
                            prefix = 'HEAD' if label != 'add' else ''
                            assert git(tree, 'show', prefix + ':bench-input') == data
                        run(args.git, [(tree, [['reset', '--quiet', '--hard', head]]) for tree in trees])
                    if label == 'worktree-add':
                        run(args.git, worktrees(['worktree', 'remove', '--force'], extra))
                    if label == 'worktree-remove':
                        assert not any(path.exists() for path in extra)
                    if i:
                        samples[arm].append(sample)
            (gw, gc), (fw, fc), *baseline = [tuple(map(median, zip(*arm))) for arm in samples]
            prior = ''
            if baseline:
                bw, bc = baseline[0]
                prior = f'  before: {bw:.2f} wall {bc:.2f} CPU'
            print(f'{cache:<6} {label:<16} {gw:10.2f} {fw:10.2f} {gw/fw:7.2f} '
                  f'{gc:10.2f} {fc:10.2f} {gc/fc:7.2f}{prior}', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    def existing(path):
        return Path(path).resolve(strict=True)

    for name in ('git', 'fori', 'source'):
        parser.add_argument(name, type=existing)
    parser.add_argument('--baseline', type=existing, help='also time an earlier build')
    parser.add_argument('--worktrees', type=int, default=20)
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--only', choices=ROUNDS, nargs='+')
    args = parser.parse_args()
    if args.worktrees < 1 or args.rounds < 1:
        parser.error('worktree and round counts must be positive')
    with tempfile.TemporaryDirectory(prefix='many-worktrees-') as scratch:
        measure(args, Path(scratch).resolve())


if __name__ == '__main__':
    main()
