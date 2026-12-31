"""Compare maintenance and reflog option handling before publication."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import receipts, verify
from upkeep_gc_report import unwritable
from upkeep_worktrees import inventory


ACTIONS = ('run', 'is-needed', 'register', 'unregister')


def compare(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.git('branch loose')
    seed.git('hash-object -w --stdin', b'pending maintenance publication\n')
    # Keep an independent registry and a peer reservation in every comparison.
    (seed.dot / 'registry').write_bytes(b'[maintenance]\n\trepo = another\n')
    (seed.dot / 'info/exclude.lock').write_bytes(b'peer')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    repos = [Repo(base / str(i), tool, {}, table, seed=seed) for i, tool in enumerate((GIT, FORI))]
    images = [inventory(r.dot) for r in repos]

    def pair(args, status):
        outputs = []
        for r, tool, before in zip(repos, (GIT, FORI), images):
            p = r.run(args, exe=tool)
            check(p.returncode == status, (args, tool.name, p.returncode, p.stderr[:120]))
            check(bool(p.stdout) == (status == 0) and bool(p.stderr) == (status != 0), (args, 'wrong channel'))
            check(inventory(r.dot) == before, (args, tool.name, 'changed repository'))
            outputs.append((p.stdout, p.stderr))
        check(outputs[0] == outputs[1], (args, 'different usage or diagnostic', outputs))
        return outputs[0]

    for args in ([], ['bad'], ['--'], ['--', '-h'], ['--end-of-options'], ['-'], ['-q'], ['--auto'],
                 ['--task=gc'], ['--unknown'], ['--no-task']):
        pair(['maintenance', *args], 129)
    for option in ('-h', '--help-all'):
        pair(['maintenance', option, 'extra'], 0)
    print('PASS maintenance subcommand selection 13 pairs', flush=True)

    for action in ACTIONS:
        cmd = ['maintenance', action]
        help_text, _ = pair([*cmd, '-h'], 0)
        check(help_text.startswith(f'usage: git maintenance {action} '.encode()) and help_text.endswith(b'\n\n'),
              (action, 'incomplete help'))
        for option in ('--help', '--help-all'):
            check(pair([*cmd, option], 0)[0] == help_text, (action, option))
        for args in (['extra'], ['--', '-h'], ['--end-of-options', '--help'], ['-']):
            check(pair([*cmd, *args], 129)[1] == help_text, (action, args))
        for option in ('--unknown', '--unknown=value', '-x'):
            check(pair([*cmd, option, '-h'], 129)[1].endswith(help_text), (action, option))
        print('PASS maintenance usage', action, '10 pairs', flush=True)

    # A help token must be reached in parser order, not found by a scan of argv.
    for command in (
        'run --task=gc --detach -h', 'run --schedule=daily --task=gc --help-all',
        'run --auto --no-quiet --help', 'run -h --bad', 'is-needed --task=commit-graph -h',
        'register --config-file=.git/registry -h', 'register extra --help',
        'unregister --config-file .git/registry --force --help-all', 'unregister -fh',
        'unregister -ffh', 'register --config-file -h --help-all',
    ):
        pair(['maintenance', *command.split()], 0)
    for command in (
        'run --task -h', 'is-needed --task --help', 'run --task=gc --task=gc -h', 'run extra -h',
        'is-needed extra --help', 'run --task', 'run --schedule', 'register --config-file',
        'unregister --config-file', 'run --quiet=1', 'run --no-quiet=1', 'run --auto=true',
        'run --detach=no', 'run --no-schedule=1', 'run --no-task', 'run -q', 'run -quiet',
        'run -auto', 'run -task', 'is-needed --quiet', 'is-needed --schedule=daily',
        'is-needed --no-auto=1', 'register --force', 'register -config-file', 'register --no-config-file=x',
        'unregister -fx', 'unregister -force', 'unregister --force=1', 'unregister --no-force=true',
    ):
        pair(['maintenance', *command.split()], 129)
    for command in ('run --schedule -h', 'run --schedule=bad --help', 'run --auto --schedule=daily'):
        pair(['maintenance', *command.split()], 128)
    print('PASS maintenance option order and diagnostics 43 pairs', flush=True)
    if native:
        for command in ('--auto', 'run --bad', 'register --config-file', 'is-needed --auto=1', 'unregister -fx'):
            p = unwritable(repos[1], 'maintenance ' + command)
            check(p.returncode == 129 and not p.stdout, (command, 'failed stderr', p.returncode))
        check(inventory(repos[1].dot) == images[1], 'changed state after failed diagnostic')
        print('PASS maintenance usage closed stderr 5', flush=True)
    for action, operand in [('expire', 'main'), ('delete', 'main@{0}'), ('drop', 'main')]:
        cmd = ['reflog', action]
        help_text, _ = pair([*cmd, '-h'], 0)
        check(help_text.startswith(f'usage: git reflog {action} '.encode()) and help_text.endswith(b'\n\n'),
              (action, 'incomplete help'))
        for args in (['--help'], ['--help-all'], [operand, '-h'], ['-h', '--unknown']):
            check(pair([*cmd, *args], 0)[0] == help_text, (action, args))
        for option in ('--quiet', '--unknown=value', '-v', '-x'):
            check(pair([*cmd, operand, option, '-h'], 129)[1].endswith(help_text), (action, option))
        for args in (['--', '-h'], ['--end-of-options', '--help'], ['-']):
            pair([*cmd, *args], 255)
        print('PASS reflog usage', action, '12 pairs', flush=True)

    for command in (
        'expire --expire=now --all -h', 'expire --expire now HEAD --help-all',
        'expire --expire-unreachable never --rewrite --updateref -nh',
        'delete --rewrite --updateref HEAD@{0} --help', 'delete -nnh',
        'drop --all -h', 'drop --single-worktree --all --help',
    ):
        pair(['reflog', *command.split()], 0)
    for command in (
        'expire --expire', 'expire --expire-unreachable', 'expire --dry-run=true',
        'expire --no-stale-fix=1', 'expire --no-single-worktree=yes', 'expire --expire-bad=now',
        'expire --no-expire', 'expire -nq', 'delete --rewrite=1', 'delete --no-updateref=no',
        'delete --verbose=yes', 'delete --expire=now', 'delete --all', 'delete -nq',
        'drop --all=true', 'drop --no-all=1', 'drop --single-worktree=1', 'drop --dry-run',
        'drop --rewrite', 'drop -n', 'drop --all --end-of-options HEAD',
    ):
        pair(['reflog', *command.split()], 129)
    print('PASS reflog option order and diagnostics 28 pairs', flush=True)
    if native:
        for command in ('expire --expire -h', 'expire --expire-unreachable --help'):
            p = repos[1].run('reflog ' + command, exe=FORI)
            check(p.returncode == 128 and not p.stdout and p.stderr, (command, 'help consumed as value'))
        for command in ('expire --all --unknown', 'delete HEAD@{0} --bad', 'drop main -v', 'expire --verbose=1'):
            p = unwritable(repos[1], 'reflog ' + command)
            check(p.returncode == 129 and not p.stdout, (command, 'failed stderr', p.returncode))
        check(inventory(repos[1].dot) == images[1], 'changed reflogs after failed diagnostic')
        print('PASS reflog consumed values 2 and closed stderr 4', flush=True)
    for r in repos:
        verify(r, names, initial)
        r.git('fsck --full --strict')

    # After the terminator, real operands must still select the intended log.
    for i, command in enumerate(('delete --end-of-options main@{0}', 'drop --end-of-options main',
                                 'expire --expire=now --end-of-options main')):
        results = []
        for j, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'edit-{i}-{j}', tool, {}, table, seed=seed)
            p = r.run('reflog ' + command, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (command, p))
            rows = receipts(r, GIT, names)
            check(rows != initial, (command, 'no edit'))
            verify(r, names, rows)
            r.git('fsck --full --strict')
            results.append(rows)
        check(results[0] == results[1], (command, 'different log selection'))
    print('PASS reflog literal edits 3 pairs', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
