"""Check lazy maintenance selection separately from repository settings needed by writers."""
import argparse
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import private_stamp
from upkeep_repo_settings import BAD, RUN, fixture
from upkeep_worktrees import inventory


QUERY = ['maintenance', 'is-needed', '--auto']
AUTO = [*RUN, '--auto']
PACK = '--task=pack-refs'
WORK = '--task=worktree-prune'


def unchanged(r, tool, args, status, hook=False, veto=False):
    calls = r.root / 'calls'
    calls.unlink(missing_ok=True)
    marker = r.root / 'veto'
    if veto:
        marker.touch()
    else:
        marker.unlink(missing_ok=True)
    before = inventory(r.dot)
    p = r.run(args, exe=tool)
    check(p.returncode == status and not p.stdout, (tool.name, args, p.returncode, status))
    check(bool(p.stderr) == (status == 128 or status == 1 and 'run' in args), (args, 'diagnostic'))
    check((calls.read_bytes() if calls.exists() else b'') == (b'locked\n' if hook else b''), (args, 'hook'))
    check(inventory(r.dot) == before, (tool.name, args, 'changed repository'))


def selection(r, tool, table):
    # Manual run, then (query, run, hook) at forced, disabled, low and high thresholds.
    fatal = (128, 128, False)
    idle = (1, 0, False)
    forced = (0, 128, True)
    child = (0, 1, True)
    cases = {
        'commit-graph': (128, forced, idle, fatal, fatal),
        'geometric-repack': (128, forced, idle, fatal, fatal),
        'loose-objects': (1, child, idle, child, idle),
        'incremental-repack': (128, fatal, fatal, fatal, fatal),
        'worktree-prune': (1, child, idle, idle, idle),
        'pack-refs': (0, idle) if table else (1, fatal),
    }
    count = 0
    for bad in (BAD, 'gc.writeCommitGraph=bad'):
        for name, (manual, *thresholds) in cases.items():
            task = '--task=' + name
            unchanged(r, tool, ['-c', bad, *RUN, task], manual)
            count += 1
            for limit, (query, run, hook) in zip((-1, 0, 1, 99), thresholds):
                opts = ['-c', bad, '-c', f'maintenance.{name}.auto={limit}']
                unchanged(r, tool, [*opts, *QUERY, task], query)
                unchanged(r, tool, [*opts, *AUTO, task], run, hook)
                count += 2
                if hook:
                    unchanged(r, tool, [*opts, *AUTO, task], 0, True, True)
                    count += 1
    for cmd in (QUERY, AUTO, RUN):
        unchanged(r, tool, ['-c', BAD, '-c', 'core.multiPackIndex=false', *cmd, '--task=incremental-repack'], 128)
    # A query stops at its first due task; an existing reservation precedes writer validation.
    opts = ['-c', BAD, '-c', 'maintenance.loose-objects.auto=-1']
    first, second = '--task=loose-objects', '--task=incremental-repack'
    unchanged(r, tool, [*opts, *QUERY, first, second], 0)
    unchanged(r, tool, [*opts, *QUERY, second, first], 128)
    lock = r.dot / 'objects/maintenance.lock'
    lock.write_bytes(b'peer')
    unchanged(r, tool, [*opts, *AUTO, first], 0)
    lock.unlink()
    # A file-backed valueless setting must not leak diagnostics from an idle probe.
    with (r.dot / 'config').open('ab') as stream:
        stream.write(b'[fetch]\n negotiationAlgorithm\n')
    unchanged(r, tool, ['-c', 'maintenance.loose-objects.auto=0', *AUTO, first], 0)
    unchanged(r, tool, ['-c', 'maintenance.loose-objects.auto=-1', *AUTO, first], 1, True)
    print('PASS', tool.name, count + 8, 'settings, scheduling and locked veto controls')


def stale(r, tool):
    r.git('worktree add -q --detach ../stale')
    shutil.rmtree(r.base / 'stale')
    admin = r.dot / 'worktrees/stale'
    check((admin / 'HEAD').is_file(), 'missing registration')
    opts = ['-c', BAD, '-c', 'gc.worktreePruneExpire=now']
    unchanged(r, tool, [*opts, *QUERY, WORK], 0)
    unchanged(r, tool, [*opts, *RUN, WORK], 1)
    unchanged(r, tool, [*opts, *AUTO, WORK], 1, True)
    unchanged(r, tool, [*opts, *AUTO, WORK], 0, True, True)
    (r.root / 'veto').unlink()
    (r.root / 'calls').unlink()
    p = r.run([*opts, '-c', 'commitGraph.generationVersion=2', *AUTO, WORK], exe=tool)
    check(not p.returncode and not admin.exists() and (r.root / 'calls').read_bytes() == b'locked\n', 'repair')
    r.git('fsck --strict --full')
    print('PASS', tool.name, 'offline registration retained until repair')


def refs(r, tool, table, mode):
    if mode == 'empty':
        r.git('update-ref -d refs/heads/main')
    elif mode == 'packed':
        r.git('pack-refs --all')
    elif mode == 'threshold':
        for i in range(15):
            r.git(f'branch tip-{i}')
    opts = ['-c', BAD]
    if mode in ('empty', 'packed'):
        for cmd, status in ((QUERY, 1), (AUTO, 0)):
            unchanged(r, tool, [*opts, *cmd, PACK], status)
            graph = status if mode == 'empty' else 128
            unchanged(r, tool, [*opts, *cmd, '--task=commit-graph'], graph)
        if not table:
            path = r.dot / 'packed-refs'
            before = private_stamp(path, optional=True)
            p = r.run([*opts, *RUN, PACK], exe=tool)
            check(not p.returncode and not p.stderr and private_stamp(path) != before, (mode, 'missing rewrite'))
            if before:
                check(path.read_bytes() == before[-1], 'packed contents')
    elif not table:
        for command in (['pack-refs'], ['pack-refs', '--all'], ['pack-refs', '--auto'], ['refs', 'optimize', '--all']):
            unchanged(r, tool, [*opts, *command], 128)
        if mode == 'threshold':
            unchanged(r, tool, [*opts, *AUTO, PACK], 128)
            p = r.run(['pack-refs', '--all', '--auto'], exe=tool)
            check(not p.returncode and not p.stderr and not (r.dot / 'refs/heads/main').exists(), 'threshold repair')
            check(len(r.git('for-each-ref refs/heads').splitlines()) == 16, 'lost tip')
            r.git('fsck --full --strict')


def grouped(r):
    r.git('config gc.reflogExpire all')
    r.git('config gc.reflogExpireUnreachable never')
    for name, status in (('commit-graph', 128), ('geometric-repack', 128), ('incremental-repack', 128),
                         ('loose-objects', 1), ('worktree-prune', 1)):
        unchanged(r, FORI, ['-c', BAD, *RUN, '--task=reflog-expire', '--task=' + name], status)
    # The earlier task must actually be able to expire both logs after repair.
    p = r.run([*RUN, '--task=reflog-expire', WORK], exe=FORI)
    check(not p.returncode and not r.git('reflog show HEAD') and not r.git('reflog show main'), 'group repair')
    print('PASS five refused groups and repaired expiry')


def late_tip(base, seed):
    trace = build_trace(base)
    require_dynamic(FORI, trace, base)
    for i, cmd in enumerate(([*RUN, PACK], ['pack-refs', '--all'], ['pack-refs'])):
        r = Repo(base / str(i), FORI, trace, False, seed)
        r.git('pack-refs --all')
        saved = []
        packed = private_stamp(r.dot / 'packed-refs')
        tip = r.dot / 'refs/heads/new'
        status = 1 if i == 0 else 128
        got = r.overlap(['-c', BAD, *cmd], 'create packed-refs.lock', 'branch new', pause_candidate=True,
                        success=(False, True), receipt=lambda: saved.append(private_stamp(tip)))
        check(got == (status, 0) and not r.errors, (got, r.errors))
        check(saved == [private_stamp(tip)] and private_stamp(r.dot / 'packed-refs') == packed, 'late tip changed')
        check(not list(r.dot.rglob('*.lock')), 'lock residue')
        r.git('fsck --full --strict')
    print('PASS three late loose tips before packed reservation')


def run(base, kind, native):
    algorithm, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algorithm)
    hook = seed.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\ntest -f .git/objects/maintenance.lock || exit 2\necho locked >>calls\ntest ! -f veto\n')
    hook.chmod(0o755)
    for i, tool in enumerate((GIT, FORI)):
        selection(fixture(base / f'select-{i}', tool, seed), tool, table)
        stale(fixture(base / f'stale-{i}', tool, seed), tool)
        for mode in (('empty', 'packed') if table else ('empty', 'packed', 'ordinary', 'threshold')):
            refs(fixture(base / f'{mode}-{i}', tool, seed), tool, table, mode)
    print('PASS', kind, 'reference settings and empty graph controls')
    if native:
        grouped(fixture(base / 'group', FORI, seed))
        if not table:
            late_tip(base, seed)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
