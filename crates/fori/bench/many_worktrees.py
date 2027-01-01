#!/usr/bin/env python3
"""Compare bursts of agents sharing one disposable clone; print median milliseconds."""

import argparse
import json
import os
from pathlib import Path
import resource
import shutil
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


def run(binary, jobs, waits=None, quiet=False):
    """Start all agents, then release each agent's next command on exit."""
    running = {}

    def launch(cwd, commands):
        if command := next(commands, None):
            # Let the launcher use posix_spawn; a fork per agent distorts the startup floor.
            location = [] if cwd is None else ['-C', cwd]
            spawned = time.perf_counter_ns() if waits is not None else 0
            child = sp.Popen([binary, *location, *command], close_fds=False,
                             stdin=sp.DEVNULL, stdout=sp.DEVNULL,
                             stderr=sp.DEVNULL if quiet else None)
            spawn_ms = (time.perf_counter_ns() - spawned) / 1e6 if waits is not None else 0
            running[child.pid] = child, cwd, commands, command[0], spawned, spawn_ms

    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter_ns()
    try:
        for cwd, commands in jobs:
            launch(cwd, iter(commands))
        while running:
            if waits is None:
                pid, status = os.wait()
            else:
                pid, status, usage = os.wait4(-1, 0)
            child, cwd, commands, command, spawned, spawn_ms = running.pop(pid)
            if waits is not None:
                waits.append(dict(command=command, spawn_ms=spawn_ms,
                                  observed_ms=(time.perf_counter_ns() - spawned) / 1e6,
                                  user_ms=usage.ru_utime * 1000, system_ms=usage.ru_stime * 1000,
                                  minor_faults=usage.ru_minflt, major_faults=usage.ru_majflt,
                                  input_blocks=usage.ru_inblock, output_blocks=usage.ru_oublock,
                                  voluntary_switches=usage.ru_nvcsw, involuntary_switches=usage.ru_nivcsw))
            child.returncode = os.waitstatus_to_exitcode(status)
            if child.returncode:
                raise sp.CalledProcessError(child.returncode, child.args)
            launch(cwd, commands)
    finally:
        for child, *_ in running.values():
            child.wait()
    return bench.child_milliseconds(start, before)


def reference_sample(attempt, recover):
    for trial in range(4):
        try:
            return attempt(trial)
        except sp.CalledProcessError:
            recover()
    return None


def measure(args, root, waits=None):
    repo = bench.clone_checkout(args.git, args.source, root)

    def git(cwd, *words, quiet=False):
        return sp.check_output([args.git, *words], cwd=cwd, stderr=sp.DEVNULL if quiet else None)

    head = git(repo, 'rev-parse', 'HEAD').strip().decode()
    if (repo / 'bench-input').exists() or (repo / 'bench-input').is_symlink():
        raise ValueError('bench-input already exists in source')
    trees = [root / f'agent-{i}' for i in range(args.worktrees)]
    extra = [root / f'extra-{i}' for i in range(min(4, args.worktrees))]

    def worktrees(words, paths):
        return [(repo, [[*words, str(path)]]) for path in paths]

    def clear_extra():
        registered = {
            os.fsdecode(field.removeprefix(b'worktree '))
            for field in git(repo, 'worktree', 'list', '--porcelain', '-z').split(b'\0')
            if field.startswith(b'worktree ')
        }
        for path in extra:
            if str(path) in registered:
                git(repo, 'worktree', 'remove', '--force', path)
            elif path.exists():
                shutil.rmtree(path)

    for tree in trees:
        git(repo, 'worktree', 'add', '--quiet', '--detach', '--no-checkout', tree)
    for start in range(0, len(trees), 8):
        run(args.git, [(tree, [['reset', '--quiet', '--hard']]) for tree in trees[start:start + 8]])
    print(f'{len(trees)} agents, {len(extra)} concurrent worktree changes; median ms, Git/fori ratios', flush=True)
    print(f'{"cache":<6} {"operation":<16} {"Git wall":>10} {"fori wall":>10} {"ratio":>7} '
          f'{"Git CPU":>10} {"fori CPU":>10} {"ratio":>7}', flush=True)
    rows = {}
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
                    if samples[arm] is None:
                        continue

                    def recover():
                        if changing_trees:
                            clear_extra()
                        if recording:
                            run(args.git, [(tree, [['reset', '--quiet', '--hard', head]]) for tree in trees])
                            for tree in trees:
                                (tree / 'bench-input').unlink(missing_ok=True)

                    def attempt(trial):
                        if recording:
                            # A failed run can leave objects behind. Do not reuse
                            # the same payload even when retrying one arm.
                            inputs = [f'{label}:{cache[0]}:{i}:{arm}:{trial}:{slot}\n'.encode()
                                      for slot in range(len(trees))]
                            for tree, data in zip(trees, inputs):
                                (tree / 'bench-input').write_bytes(data)
                            if label == 'commit':
                                run(args.git, [(tree, [ADD.split()]) for tree in trees], quiet=arm == 0)
                        if label == 'worktree-remove':
                            # Prepare the fixture serially; only removal is timed.
                            for path in extra:
                                git(repo, *ROUNDS['worktree-add'][0].split(), str(path), quiet=arm == 0)
                        children = [] if waits is not None and recording else None
                        sample = run(clients[arm], jobs, children, quiet=arm == 0)
                        if recording:
                            for tree, data in zip(trees, inputs):
                                if label != 'add':
                                    assert git(tree, 'rev-parse', 'HEAD^', quiet=arm == 0).strip().decode() == head
                                prefix = 'HEAD' if label != 'add' else ''
                                assert git(tree, 'show', prefix + ':bench-input', quiet=arm == 0) == data
                        if label == 'worktree-remove':
                            assert not any(path.exists() for path in extra)
                        recover()
                        if children is not None:
                            waits.append(dict(cache=cache, operation=label, round=i,
                                              client=('git', 'fori', 'baseline')[arm], elapsed=sample,
                                              children=children))
                        return sample

                    sample = reference_sample(attempt, recover) if arm == 0 else attempt(0)
                    if sample is None:
                        samples[arm] = None
                    elif i:
                        samples[arm].append(sample)
            a, b, *baseline = [tuple(map(median, zip(*arm))) if arm else None for arm in samples]
            rows[f'{args.worktrees} worktrees, cache={cache}: {label}'] = dict(git=a, fori=b)
            if a is None:
                print(f'{cache:<6} {label:<16} Git missing; fori {b[0]:.2f} wall '
                      f'{median(user + system for _, user, system in samples[1]):.2f} CPU', flush=True)
                continue
            gw, fw = a[0], b[0]
            gc, fc = [median(user + system for _, user, system in arm) for arm in samples[:2]]
            prior = ''
            if baseline:
                bw = baseline[0][0]
                bc = median(user + system for _, user, system in samples[2])
                prior = f'  before: {bw:.2f} wall {bc:.2f} CPU'
            print(f'{cache:<6} {label:<16} {gw:10.2f} {fw:10.2f} {gw/fw:7.2f} '
                  f'{gc:10.2f} {fc:10.2f} {gc/fc:7.2f}{prior}', flush=True)
    return rows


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
    parser.add_argument('--json', type=Path, help='also save wall, user and system medians')
    parser.add_argument('--wait-json', type=Path, help='save writer burst spawn and wait4 observations')
    args = parser.parse_args()
    if args.worktrees < 1 or args.rounds < 1:
        parser.error('worktree and round counts must be positive')
    waits = [] if args.wait_json else None
    with tempfile.TemporaryDirectory(prefix='many-worktrees-') as scratch:
        rows = measure(args, Path(scratch).resolve(), waits)
    if args.wait_json:
        args.wait_json.write_text(json.dumps(waits) + '\n')
    if args.json:
        args.json.write_text(json.dumps(rows) + '\n')


if __name__ == '__main__':
    main()
