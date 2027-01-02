#!/usr/bin/env python3
"""Alternate Git and Fori in one checkout; compare stdout and a Git-only twin."""
import argparse
from pathlib import Path
import tempfile

from run import KINDS, binary
from sequence_writes import execute, fixture, git, put, snapshot


def routine(n):
    topic = f'daily-{n}'
    yield from (
        put('a', f'edit {n}\n'), git('status', '--porcelain=v2', '-b'), git('diff', '--name-status'),
        git('add', '-A'), git('diff', '--cached', '--name-status'), git('commit', '-qm', f'edit {n}'),
        git('rev-parse', 'HEAD'), put('b', f'stash {n}\n'), git('stash', 'push', '-q'),
        git('stash', 'list', '--format=%H'), git('stash', 'pop', '-q'), git('restore', 'b'),
        git('switch', '-qc', topic), put('a', f'topic {n}\n'), git('add', 'a'),
        git('commit', '-qm', f'topic {n}'), git('switch', '-q', 'main'),
        git('merge', '--ff-only', '-q', topic), git('branch', '-d', topic),
        git('tag', f'snapshot-{n}'), git('show', '-s', '--format=%H%n%P%n%s', 'HEAD'),
        git('log', '-3', '--format=%H'), git('blame', '--porcelain', 'HEAD', '--', 'a'),
        git('reflog', '-3', '--format=%H %gs'), git('ls-files', '-s'),
        git('mv', 'dir/item', 'dir/renamed'), git('reset', '-q', 'HEAD', '--', 'dir'),
        git('restore', '-q', 'dir/item'), git('clean', '-fq', '--', 'dir/renamed'),
        put('temporary', 'staged\n'), git('add', 'temporary'), git('rm', '-qf', 'temporary'),
        git('checkout', '-q', '--', 'b'), git('reset', '--soft', 'HEAD^'), git('commit', '-qm', f'final {n}'),
        git('push', '-q', 'origin', 'main'), git('fetch', '-q', 'origin'), git('pull', '-q', '--ff-only', 'origin', 'main'),
        git('merge-base', 'HEAD', 'fast'), git('for-each-ref', '--count=3', '--format=%(refname) %(objectname)'),
    )
    if n % 10 == 0:
        yield from (git('switch', '-qc', 'daily-pick'), put('picked', 'side change\n'), git('add', 'picked'),
                    git('commit', '-qm', 'side change'), git('switch', '-q', 'main'),
                    git('cherry-pick', '--no-commit', 'daily-pick'), git('commit', '-qm', 'pick side change'),
                    git('revert', '--no-commit', 'HEAD'), git('commit', '-qm', 'revert side change'),
                    git('branch', '-D', 'daily-pick'), git('worktree', 'add', '-q', '--detach', '../linked', 'HEAD'),
                    git('-C', '../linked', 'status', '--porcelain=v2'), git('worktree', 'remove', '../linked'),
                    git('rebase', '-q', 'main'), git('gc', '--quiet'), git('maintenance', 'run', '--task=commit-graph'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=binary)
    parser.add_argument('--fori', required=True, type=binary)
    parser.add_argument('--kind', choices=KINDS, default='sha1-files')
    parser.add_argument('--steps', type=int, default=5000)
    args = parser.parse_args()
    if args.steps < 1:
        parser.error('--steps must be positive')
    with tempfile.TemporaryDirectory(prefix='daily-life-') as scratch:
        root = Path(scratch).resolve()
        twin, mixed = (fixture(root/name, args.upstream, args.kind) for name in ('git', 'mixed'))
        for repo in (twin, mixed):
            assert execute(repo, args.upstream, git('config', 'core.abbrev', '12'))[0] == 0
        peers = (args.upstream, args.fori)
        step = cycle = 0
        while step < args.steps:
            for command in routine(cycle):
                expected = execute(twin, args.upstream, command)
                actual = execute(mixed, peers[step % 2], command)
                if command[0] != 'git':
                    continue
                step += 1
                if expected[:2] != actual[:2] or expected[0] != 0:
                    raise AssertionError((step, command, expected, actual))
                if step % 500 == 0 or step == args.steps:
                    a, b = snapshot(twin), snapshot(mixed)
                    differences = [key for key in a if a[key] != b[key]]
                    if differences or any(finding[0] for finding in b['fsck'].values()):
                        raise AssertionError((step, differences, b['fsck']))
                    fori_fsck = execute(mixed, args.fori, git('fsck', '--full', '--strict', '--no-dangling'))
                    if fori_fsck != (0, b'', b''):
                        raise AssertionError((step, fori_fsck))
                    print(f'{args.kind} {step}: state matches; strict fsck passed', flush=True)
                if step == args.steps:
                    break
            cycle += 1


if __name__ == '__main__':
    main()
