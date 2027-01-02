"""Nonverbose reflog edits must not consume a peer's late publication."""

import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from time import time

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_reflog_report import rows
from upkeep_worktrees import inventory


EXPIRE = 'reflog expire --expire=all'
KEEP = 'reflog expire --expire=never --expire-unreachable=never'
DROP = 'reflog drop'
DELETE = 'reflog delete --rewrite --updateref'
COMMANDS = {
    'expire': EXPIRE + ' main',
    'stale': EXPIRE + ' --stale-fix main',
    'rewrite': KEEP + ' --rewrite main',
    'stale-keep': KEEP + ' --stale-fix main',
    'update-all': EXPIRE + ' --updateref --all',
    'drop': DROP + ' main',
    'second-expire': EXPIRE + ' other main',
    'second-drop': DROP + ' other main',
    'tip': KEEP + ' --updateref main',
    'delete-tip': DELETE + ' main@{0}',
    'delete-missing': DELETE + ' main@{99}',
    'second-delete': DELETE + ' other@{0} main@{0}',
    'symbolic': KEEP + ' --updateref HEAD',
    'all-expire': EXPIRE + ' --all',
    'all-drop': DROP + ' --all',
    'all-keep': KEEP + ' --all',
}


def compare(base, seed, table, names):
    for case, cmd in COMMANDS.items():
        results = []
        for label, tool in (('oracle', GIT), ('candidate', FORI)):
            r = Repo(base / case / label, tool, {}, table, seed=seed)
            if case.startswith('all-'):
                r.git(['reflog', 'write', 'refs/heads/gone', r.a, r.b, 'log only'])
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr and not locks(r), (case, label, p.returncode))
            state = receipts(r, GIT, names)
            verify(r, names, state)
            results.append((r.git('reflog list'), state))
        check(results[0] == results[1], (case, 'different log names, tips or rows'))
    print('PASS nonverbose log pairs', len(COMMANDS), flush=True)


def contested(base, seed, trace, table, names, tip, case, cmd):
    r = Repo(base, FORI, trace, table, seed=seed)
    symbolic = case == 'symbolic'
    second = case.startswith('second-')
    target_only = case in ('tip', 'delete-tip', 'delete-missing', 'second-delete') or symbolic
    name = 'HEAD' if symbolic else 'main'
    gate = 'HEAD.lock' if symbolic else 'refs/heads/main.lock'
    if table:
        gate = 'reftable/tables.list.lock'
    original = rows(r, name)
    before = {}
    peer = 'update-ref -m peer refs/heads/main ' + tip
    if symbolic:
        peer = 'symbolic-ref HEAD refs/heads/other'
    elif case == 'replace':
        peer = 'reflog delete main@{0}'
    elif case in ('log-only', 'disconnected', 'wrong-tip'):
        old = r.a if case == 'disconnected' else r.b
        peer = f'reflog write refs/heads/main {old} {tip} peer'

    def receipt():
        if second:
            check(not rows(r, 'other'), 'first edit not published')
        if target_only:
            r.git('reflog delete ' + name + '@{0}')
            check(rows(r, name) == original, 'peer did not restore original rows')
            if symbolic:
                check(r.git('symbolic-ref HEAD') == b'refs/heads/other', 'target not redirected')
            else:
                check(r.oid() == tip, 'tip not advanced')
        elif case == 'replace':
            r.git(['reflog', 'write', 'refs/heads/main', r.a, r.b, 'commit: new'])
            updated = rows(r)
            check(updated[1:] == original[1:] and len(updated[0]) == len(original[0]) and updated != original,
                  'expected equal-length replacement')
        else:
            check(rows(r)[0].endswith(b':peer'), (case, 'no new peer entry'))
            log_only = case in ('log-only', 'disconnected', 'wrong-tip')
            check(r.oid('main') == (r.b if log_only else tip), 'wrong peer tip')
        before.update(inventory(r.dot))

    if table and second:
        # Exclude the optional compaction lock between the two edit locks.
        r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
        def publish():
            r.git(peer)
            receipt()
        code, other = r.overlap(cmd, 'create ' + gate, 'rev-parse HEAD', pause_candidate=True,
                                success=(False, True), expected_status=128, expected_stdout=b'', next_gate=(gate, publish))
    else:
        code, other = r.overlap(cmd, 'create ' + gate, peer, pause_candidate=True, receipt=receipt,
                                success=(False, True), expected_status=128, expected_stdout=b'')
    check(not r.errors and code == 128 and not other, (case, 'wrong conflict result', code, other, r.errors))
    reason = b'reflog target changed before update' if target_only or case == 'wrong-tip' else b'reflog changed before update'
    check(b'fatal: ' + reason in r.gated_stderr, (case, 'wrong error', r.gated_stderr[:200]))
    if second:
        warning = b"warning: reflog edit 2 of 2 for 'refs/heads/main' failed; inspect the logs before retrying\n"
        check(r.gated_stderr.startswith(warning), (case, 'missing partial warning'))
    if case == 'gc':
        del before[r.dot / 'gc.pid']
    if case == 'maintenance':
        del before[r.dot / 'objects/maintenance.lock']
    check(before == inventory(r.dot) and not locks(r), (case, 'changed peer state or ran subsequent tasks'))
    verify(r, names, receipts(r, GIT, names))
    r.git('fsck --full --strict')
    print('PASS nonverbose log conflict', case, flush=True)


def accepted(base, seed, trace, table, names, tip, case, cmd, peer):
    r = Repo(base, FORI, trace, table, seed=seed)
    gate = 'reftable/tables.list.lock' if table else 'refs/heads/main.lock'
    code, other = r.overlap(cmd, 'create ' + gate, peer, pause_candidate=True, expected_status=0, expected_stdout=b'')
    check(not r.errors and not code and not other and not r.gated_stderr, (case, 'unexpected refusal', r.errors))
    if case == 'unrelated':
        check(r.oid('refs/tags/peer') == tip and not rows(r), 'lost unrelated tag')
    elif case == 'packed':
        check(r.oid() == seed.b and not rows(r), 'packing changed target')
    elif case == 'append':
        check(r.oid() == tip and r.git('reflog show --format=%gs main').splitlines() ==
              [b'peer', b'commit (initial): one'], 'lost appended row or removed wrong ordinal')
    else:
        check(case in ('keep', 'all-keep') and r.oid() == tip and rows(r)[0].endswith(b':peer'), 'lost no-op append')
    check(not locks(r), 'lock leak after success')
    verify(r, names, receipts(r, GIT, names))
    print('PASS nonverbose log control', case, flush=True)


def replan_age_cut(base, seed, trace, table, tip):
    r = Repo(base, FORI, trace, table, seed=seed)
    r.git('config gc.reflogExpire 2.weeks.ago')
    r.git('config gc.reflogExpireUnreachable never')
    r.env['GIT_COMMITTER_DATE'] = f'{int(time())} +0000'
    gate = 'reftable/tables.list.lock' if table else 'refs/heads/main.lock'
    peer = 'update-ref -m peer refs/heads/main ' + tip
    result = r.overlap('reflog expire main', 'create ' + gate, peer, pause_candidate=True,
                       expected_status=0, expected_stdout=b'')
    check(result == (0, 0) and not r.errors and not r.gated_stderr, (result, r.errors, r.gated_stderr))
    check(r.oid('main') == tip and r.git('reflog show --format=%gs main') == b'peer', 'lost the late row or retained an expired row')
    check(not locks(r), 'leaked expiry lock')
    r.git('fsck --full --strict')
    print('PASS age-based expiry replans a late append under lock', flush=True)


def expire_retired_worktree(base, seed, trace, table):
    r = Repo(base, FORI, trace, table, seed=seed)
    r.git('worktree add --detach -q ../peer')
    r.git('config gc.reflogExpire 2.weeks.ago')
    r.git('config gc.reflogExpireUnreachable never')
    gate = 'worktrees/peer/' + ('reftable/tables.list.lock' if table else 'HEAD.lock')
    result = r.overlap('reflog expire --all', 'create ' + gate, 'worktree remove ../peer', pause_candidate=True,
                       expected_status=0, expected_stdout=b'')
    check(result == (0, 0) and not r.errors and not r.gated_stderr, (result, r.errors, r.gated_stderr))
    check(not (r.dot / 'worktrees/peer').exists() and not locks(r), 'expiry resurrected a removed registration')
    r.git('fsck --full --strict')
    print('PASS expiry skips a retired worktree without recreating it', flush=True)


def invalid_path(base, seed, part):
    r = Repo(base, FORI, {}, False, seed=seed)
    r.git('branch nested/peer')
    log = r.dot / 'logs/refs/heads/nested/peer'
    link = log.parent if part == 'parent' else log
    outside = r.base / 'outside'
    link.rename(outside)
    if part == 'fifo':
        os.mkfifo(link)
    else:
        link.symlink_to(outside)

    def identity():
        st = link.lstat()
        return st.st_dev, st.st_ino, st.st_mode, st.st_ctime_ns, link.readlink() if link.is_symlink() else None

    stamp = identity()
    peer = outside / 'peer' if part == 'parent' else outside
    saved = private_stamp(peer)

    def files():
        return {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file() and not p.is_symlink()}

    before = files()
    for command in ('drop other nested/peer', 'expire --expire=all other nested/peer',
                    'delete other@{0} nested/peer@{0}'):
        p = r.run('reflog ' + command, exe=FORI)
        check(p.returncode == 128 and not p.stdout and b'warning: reflog edit' not in p.stderr,
              (command, 'late path rejection', p.returncode))
        check(identity() == stamp and private_stamp(peer) == saved, 'changed peer log')
        check(before == files(), (command, 'partial update before path rejection'))
    print('PASS nonverbose log path preflight', part, 3, flush=True)


def run(base, kind, native):
    algo, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algo)
    seed.git('branch other')
    tip = seed.git('commit-tree HEAD^{tree} -p HEAD -m third').decode()
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    compare(base / 'compare', seed, table, names)
    if not native:
        return
    if not table:
        for part in ('leaf', 'parent', 'fifo'):
            invalid_path(base / part, seed, part)
    trace = build_trace(base)
    require_dynamic(FORI, trace, base)
    replan_age_cut(base / 'age-replan', seed, trace, table, tip)
    expire_retired_worktree(base / 'retired-worktree', seed, trace, table)
    for case, cmd in COMMANDS.items():
        if case != 'all-keep':
            contested(base / case, seed, trace, table, names, tip, case, cmd)
    for case in ('replace', 'log-only'):
        contested(base / case, seed, trace, table, names, tip, case, COMMANDS['drop'])
    for case in ('disconnected', 'wrong-tip'):
        contested(base / case, seed, trace, table, names, tip, case, COMMANDS['delete-tip'])
    accepted(base / 'append', seed, trace, table, names, tip, 'append', COMMANDS['delete-tip'],
             'update-ref -m peer refs/heads/main ' + tip)
    accepted(base / 'unrelated', seed, trace, table, names, tip, 'unrelated', COMMANDS['expire'],
             'update-ref refs/tags/peer ' + tip)
    accepted(base / 'packed', seed, trace, table, names, tip, 'packed', COMMANDS['drop'], 'pack-refs --all')
    for case, cmd in (('keep', KEEP + ' main'), ('all-keep', COMMANDS['all-keep'])):
        accepted(base / case, seed, trace, table, names, tip, case, cmd, 'update-ref -m peer refs/heads/main ' + tip)
    seed.git('config gc.packRefs false')
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    for case, cmd in (('gc', 'gc --no-detach --quiet'),
                      ('maintenance', 'maintenance run --no-detach --task=reflog-expire --task=commit-graph')):
        contested(base / case, seed, trace, table, names, tip, case, cmd)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
