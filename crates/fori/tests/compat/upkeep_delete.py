"""Compare ordered reflog deletions and stop a writer between selection and locking."""
import argparse
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_expiry import log_rows, stack
from upkeep_faults import private_stamp, receipts, verify


CASES = {
    'top': ['main@{0}', 'main@{0}'],
    'shift': ['main@{0}', 'main@{1}'],
    'oldest': ['main@{2}', 'main@{0}'],
    'full': ['--rewrite', '--updateref', 'main@{0}', 'refs/heads/main@{1}'],
    'rewrite': ['--rewrite', '--updateref', 'main@{1}', 'main@{0}'],
    'interleaved': ['--rewrite', 'main@{1}', 'HEAD@{0}', 'main@{1}', 'HEAD@{0}'],
    'date': ['--updateref', 'main@{0}', 'main@{2025-06-15 15:07:00 +0000}'],
    'early-date': ['--verbose', '--rewrite', 'main@{2001-01-01 00:00:00 +0000}', 'main@{0}'],
    'symbolic': ['--rewrite', '--updateref', 'HEAD@{0}', 'HEAD@{1}'],
    'three': ['--rewrite', '--updateref', 'main@{0}', 'main@{0}', 'main@{0}'],
    'verbose': ['--verbose', 'main@{0}', 'main@{0}'],
    'preview': ['--verbose', '--dry-run', '--rewrite', 'main@{1}', 'main@{0}'],
    'past-end': ['--updateref', 'main@{0}', 'main@{2}'],
    'empty': ['main@{0}'] * 4,
    'missing': ['missing@{0}', 'main@{0}'],
    'invalid': ['main@{0}', 'main'],
    'none': [],
    'locked': ['--rewrite', 'main@{0}', 'HEAD@{1}', 'main@{1}'],
    'suffix-shift': ['--updateref', 'main@{0}@{2025-06-15 15:07:00 +0000}', 'main@{0}~1'],
    'suffix-alias': ['--rewrite', 'main@{1}@{0}', 'refs/heads/main@{+1}'],
    'suffix-preview': ['--dry-run', '--verbose', 'main@{0}@{now}', 'main@{1}^{}'],
    'suffix-date': ['--updateref', 'main@{0}suffix', 'main@{@1750000050 +0000}'],
}


# The first two entries share second 1750000000; the tip is 100 seconds newer.
# Freeze the selector clock between them so now and the newest row are distinct.
NOW = 1750000050
SELECTORS = {
    # Selector text, removed message index (newest first) or no matching row.
    'ordinal-before-date': ('0}@{2025-06-15 15:07:00 +0000}', 0),
    'ordinal-before-time': ('0}@{now}', 0),
    'ordinal-before-index': ('1}@{0}', 1),
    'ordinal-before-peel': ('1}^{}', 1),
    'ordinal-before-parent': ('0}~1', 0),
    'padded': ('00001}', 1),
    'positive': ('+1}', 1),
    'space': ('  +01}', 1),
    'last': ('2}suffix', 2),
    'out-of-range': ('3}@{now}', None),
    'clock': ('now}', 1),
    'zero': ('@0}', 1),
    'zero-padded': ('@00}', 1),
    'zero-east': ('@0 +0000}', 1),
    'zero-west': ('@0 -0000}', 1),
    'never': ('never}', 0),
    'epoch': ('1970-01-01T00:00:00Z}', 0),
    'stamp': ('@1750000050}', 1),
    'stamp-zone': ('@1750000050 -0300}', 1),
    'stamp-equal': ('@1750000000 +0000}', None),
    'stamp-tip': ('@1750000100 +0000}', 1),
    'stamp-after': ('@1750000101 +0000}', 0),
    'seconds': ('49 seconds ago}', 1),
    'equal-age': ('50.seconds.ago}', None),
    'minute': ('1.minute.ago}', None),
    'hours': ('2 hours ago}', None),
    'day': ('1.day.ago}', None),
    'week': ('1 week ago}', None),
    'compound-before': ('20 seconds 29 seconds ago}', 1),
    'compound-equal': ('20.seconds.30.seconds.ago}', None),
    'compound-after': ('20 seconds 31 seconds}', None),
    'compound-zero': ('0 minutes 49 seconds ago}', 1),
    'compound-three': ('0.hours.1.second.48.seconds.ago}', 1),
    'compound-units': ('1 week 2 days ago}', None),
    'calendar-pair': ('1 day 2 months ago}', None),
}


def raw(repo, table):
    if table:
        return log_rows(stack(repo))
    return {name: (repo.dot / 'logs' / name).read_bytes() for name in ('HEAD', 'refs/heads/main')}


def observe(base, seed, tool, case, table, names, initial):
    repo = Repo(base, tool, {}, table, seed=seed)
    before = raw(repo, table)
    if case == 'locked':
        repo.git('config reftable.lockTimeout 1')
        lock = repo.dot / ('reftable/tables.list.lock' if table else 'refs/heads/main.lock')
        lock.write_bytes(b'other writer')
        held = private_stamp(lock)
    if case in SELECTORS:
        repo.env['GIT_TEST_DATE_NOW'] = str(NOW)
        tail, removed = SELECTORS[case]
        args = ['--rewrite', '--updateref', 'main@{' + tail]
        expected_messages = repo.git('reflog show --format=%gs main').splitlines()
        expected_tip = repo.oid('main~1' if removed == 0 else 'main')
        if removed is not None:
            expected_messages.pop(removed)
    else:
        args = CASES[case]
    p = repo.run(['reflog', 'delete', *args], exe=tool)
    expected = 255 if case in ('missing', 'invalid', 'none', 'locked') else 0
    if table and case == 'locked':
        expected = 251
    check(p.returncode == expected, (case, tool.name, p.returncode, p.stderr))
    if case == 'locked':
        check(private_stamp(lock) == held, 'lost peer lock')
        lock.unlink()
    check(not list(repo.dot.rglob('*.lock')), ('left lock', case))
    after = raw(repo, table)
    if case in SELECTORS:
        check(repo.git('reflog show --format=%gs main').splitlines() == expected_messages,
              (case, tool.name, 'deleted the wrong log row'))
        check(repo.oid('main') == expected_tip, (case, tool.name, 'wrong branch tip'))
    if case in ('none', 'preview', 'suffix-preview'):
        check(before == after, ('changed log without deletion', case))
    state = receipts(repo, GIT, names)
    check(state[0] == initial[0] and state[3] == initial[3], ('changed HEAD target or objects', case))
    verify(repo, names, state)
    repo.git('fsck --full --strict')
    return p.returncode, p.stdout, state, after


def calendar_sequence(base, seed, table, names, initial):
    # The first deletion moves the tip. Resolve the second selector on that shortened log.
    messages = seed.git('reflog show --format=%gs main').splitlines()
    check(len(messages) == 3, 'missing calendar sequence rows')
    for case, zone, age, selector, removed in (
        ('equal', 'UTC', 62 * 86400, '1 day 2 months ago', 1),
        ('after', 'UTC', 62 * 86400 + 1, '1 day 2 months ago', 2),
        # The original entries are at 11:06:40 summer time. A final month still uses winter time.
        ('elapsed-equal', 'America/New_York', 183 * 86400, '6 months 5 hours 11:06:40', 1),
        ('elapsed-after', 'America/New_York', 183 * 86400, '6 months 5 hours 11:06:41', 2),
        ('month-equal', 'America/New_York', 183 * 86400, '5 hours 6 months 10:06:40', 1),
        ('month-after', 'America/New_York', 183 * 86400, '5 hours 6 months 10:06:41', 2),
        ('leading-equal', 'America/New_York', 183 * 86400, '3:06:40 PM 6 months 5 hours', 1),
        ('leading-after', 'America/New_York', 183 * 86400, '3:06:41 PM 6 months 5 hours', 2),
    ):
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=seed)
            r.env.update(TZ=zone, GIT_TEST_DATE_NOW=str(1750000000 + age))
            cutoff = 1750000000 + removed - 1
            check(r.git(['rev-parse', '--since=' + selector]) == f'--max-age={cutoff}'.encode(), case)
            cmd = ['reflog', 'delete', '--rewrite', '--updateref', 'main@{0}', 'main@{' + selector + '}']
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (tool.name, case, p.returncode))
            check(r.git('reflog show --format=%gs main').splitlines() == messages[removed:], 'wrong calendar rows')
            check(r.oid('main') == seed.oid(f'main~{removed}'), 'wrong calendar tip')
            check(not list(r.dot.rglob('*.lock')), 'left calendar lock')
            state = receipts(r, GIT, names)
            check(state[0] == initial[0] and state[3] == initial[3], 'changed HEAD target or objects')
            verify(r, names, state)
            r.git('fsck --full --strict')
            states.append((state, raw(r, table)))
        check(states[0] == states[1], 'different calendar sequence receipts')
        print('PASS calendar sequence removed', removed, case, flush=True)


def refusals(base, seed, table, names, initial):
    repo = Repo(base / 'refusals', FORI, {}, table, seed=seed)
    (repo.dot / 'info/exclude.lock').write_bytes(b'peer')
    before = {path: private_stamp(path) for path in repo.dot.rglob('*') if path.is_file()}
    selectors = (
        'main@{4294967296}',
        'main@{2147483648}@{2025-06-15 15:07:00 +0000}',
        'main@{@1 +0000}',
        'main@{@99999999 +0000}',
        'main@{@4102444800 +0000}',
        'main@{@@0 +0000}',
        'main@{0002.days.ago}',
        'main@{100000000.seconds.ago}',
        'main@{0 days 500000000 seconds ago}',
        'main@{1 day 0002 hours ago}',
        'main@{1 day 99999999 weeks ago}',
        'main@{1 day 0002 months ago}',
        'main@{1 month 0 days}',
        'main@{1 month 99999 weeks}',
        'main@{1 month 1 day 24:00}',
        'main@{1 day 0001 month noon}',
        'main@{noon 1 day 2 months 3pm}',
        'main@{3 PM 1 month 0 hours}',
        'main@{1 year 1 month 1 day}',
        'main@{20200101 seconds 120000 seconds ago}',
        'main@{2020 seconds 01 hours 02 minutes 120000 seconds ago}',
        'main@{2025-06-15 15:07:00 +0000}@{0}',
        'main@{2025-06-15 15:07:00 +0000}suffix',
        'main@{0}@{upstream}',
        'main@{+1',
    )
    for selector in selectors:
        # An unsafe selector must not permit the valid first deletion to commit.
        p = repo.run(['reflog', 'delete', '--rewrite', '--updateref', 'main@{0}', selector], exe=FORI)
        check(p.returncode == 128 and p.stderr and not p.stdout, ('unsafe selector', selector, p.returncode))
        check(before == {path: private_stamp(path) for path in repo.dot.rglob('*') if path.is_file()},
              ('changed a generation before refusing', selector))
    verify(repo, names, initial)
    repo.git('fsck --strict --full')
    print('PASS delete selector refusals', len(selectors), flush=True)


def partial(base, seed, table, names, native):
    # Git continues after a missing operand or a busy ref. Check both the
    # aggregate status and the rows actually removed, not stderr wording.
    cases = [
        ('missing-first', 'delete missing@{0} main@{0}', 1, 2),
        ('missing-last', 'delete main@{0} missing@{0}', 1, 2),
        ('missing-between', 'delete main@{0} missing@{0} main@{0}', 2, 1),
        ('malformed', 'delete main@{0} main', 1, 2),
        ('missing-only', 'delete missing@{0} another@{1}', 0, 3),
        ('preview', 'delete --dry-run main@{0} missing@{0}', 0, 3),
        ('no-match', 'delete main@{99} missing@{0}', 1, 3),
        ('duplicate-drop', 'drop main main', 1, 0),
        ('absent-drop', 'drop missing main', 1, 0),
    ]
    if not table:
        cases.extend([
            ('busy-first', 'delete HEAD@{0} main@{0}', 1, 2),
            ('busy-last', 'delete main@{0} HEAD@{0}', 1, 2),
            ('busy-between', 'delete main@{0} HEAD@{0} main@{0}', 2, 1),
            ('busy-only', 'delete HEAD@{0} HEAD@{1}', 0, 3),
            ('busy-expiry', 'expire --expire=all main HEAD', 1, 0),
        ])
    main = seed.git('reflog show --format=%gs main').splitlines()
    head = seed.git('reflog show HEAD')
    for case, command, completed, left in cases:
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=seed)
            lock = r.dot / ('HEAD.lock' if case.startswith('busy-') else 'info/exclude.lock')
            lock.write_bytes(b'peer')
            held = private_stamp(lock)
            p = r.run('reflog ' + command, exe=tool)
            check(p.returncode == 255 and not p.stdout and p.stderr, (case, tool.name, p.returncode))
            if native and i:
                expected = ([f'warning: reflog command failed (completed edits: {completed}); '
                             'inspect the logs before retrying'.encode()] if completed else [])
                check([line for line in p.stderr.splitlines() if line.startswith(b'warning: reflog')] == expected,
                      (case, 'wrong partial edit warning'))
                check(b'error:' in p.stderr and b'was published' not in p.stderr, (case, 'lost original error'))
            check(private_stamp(lock) == held and list(r.dot.rglob('*.lock')) == [lock], (case, 'changed peer lock'))
            check(r.git('reflog show HEAD') == head, (case, 'changed HEAD log'))
            check(r.git('reflog show --format=%gs main').splitlines() == main[len(main) - left:],
                  (case, 'wrong surviving rows'))
            state = receipts(r, GIT, names)
            verify(r, names, state)
            states.append(state)
            r.git('fsck --strict --full')
        check(states[0] == states[1], (case, 'different partial edits'))
        print('PASS partial reflog', case, completed, flush=True)


def diagnostic_failure(base, seed, table, names):
    # A datagram socket without its peer fails writes without delivering SIGPIPE.
    cases = [
        ('delete main@{0} missing@{0}', 128, 3),
        ('delete main@{0} main', 128, 3),
        ('delete main@{0} @{-1}@{0}', 128, 3),
        ('drop missing main', 128, 3),
        ('drop main main', 128, 3),
        ('expire --expire=all main missing', 128, 3),
        ('delete', 255, 3),
        ('drop --all main', 129, 3),
        ('expire --expire', 129, 3),
    ]
    if not table:
        cases.extend([
            ('delete HEAD@{0} main@{0}', 255, 3),
            ('delete main@{0} HEAD@{0} main@{0}', 255, 2),
            ('expire --expire=all main HEAD', 255, 0),
        ])
    for i, (command, status, left) in enumerate(cases):
        r = Repo(base / str(i), FORI, {}, table, seed=seed)
        lock = r.dot / 'HEAD.lock'
        lock.write_bytes(b'peer')
        before = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
        peer, sink = socket.socketpair(type=socket.SOCK_DGRAM)
        peer.close()
        with sink:
            p = subprocess.run(argv(FORI, 'reflog ' + command), cwd=r.root, env=r.env,
                               stdout=subprocess.PIPE, stderr=sink, check=False)
        check(p.returncode == status and not p.stdout, ('diagnostic failure', command, p.returncode))
        after = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
        # Only the files main log can already have been edited at the lock conflict.
        if left != 3:
            path = r.dot / 'logs/refs/heads/main'
            before.pop(path)
            after.pop(path)
        check(before == after, ('unreported edit or changed lock', command))
        check(r.git('reflog show --format=%gs main').splitlines() ==
              seed.git('reflog show --format=%gs main').splitlines()[3 - left:], ('wrong prefix', command))
        verify(r, names, receipts(r, GIT, names))
        r.git('fsck --strict --full')
    print('PASS unwritable reflog diagnostics', len(cases), flush=True)


def drop_lock(base, seed, names):
    # The files backend protects a drop with the ref lock as well as the log lock.
    for first in (False, True):
        r = Repo(base / str(first), FORI, {}, False, seed=seed)
        branch = "case'one"
        r.git(['branch', branch, 'HEAD'])
        lock = r.dot / 'refs/heads' / (branch + '.lock')
        lock.write_bytes(b'peer')
        held = private_stamp(lock)
        before = r.git(['reflog', 'show', branch])
        args = [branch, 'main'] if first else ['main', branch]
        p = r.run(['reflog', 'drop', *args], exe=FORI)
        check(p.returncode == 128 and not p.stdout and b'fatal:' in p.stderr, 'lost drop error')
        warnings = [line for line in p.stderr.splitlines() if line.startswith(b'warning: reflog')]
        expected = b"warning: reflog edit 2 of 2 for 'refs/heads/case\\'one' failed; inspect the logs before retrying"
        check(warnings == ([] if first else [expected]), 'wrong escaped drop warning')
        check(private_stamp(lock) == held and list(r.dot.rglob('*.lock')) == [lock], 'changed drop lock')
        check(before and r.git(['reflog', 'show', branch]) == before, 'changed blocked drop target')
        check(r.git('reflog show main') == (seed.git('reflog show main') if first else b''), 'wrong drop prefix')
        verify(r, names, receipts(r, GIT, names))
        r.git('fsck --strict --full')
    print('PASS blocked drop before and after publication', flush=True)


def table_lock(base, seed, trace, names):
    # A lock present from the start would block every edit in this backend.
    # Install it only after verifying the first publication with Git.
    gate = 'reftable/tables.list.lock'
    head = seed.git('reflog show HEAD')
    for action, targets, left in (
        ('delete', 'main@{0} HEAD@{0}', 2),
        ('expire', '--expire=all main HEAD', 0),
        ('drop', 'main HEAD', 0),
    ):
        r = Repo(base / action, FORI, trace, True, seed=seed)
        r.git('config reftable.lockTimeout 1')
        r.git('config reftable.autoCompact false')
        lock = r.dot / gate
        held = None

        def take():
            nonlocal held
            check(len(r.git('reflog show main').splitlines()) == left, 'first edit not visible at second lock')
            with lock.open('xb') as f:
                f.write(b'peer')
            held = private_stamp(lock)

        code, other = r.overlap(f'reflog {action} {targets}', 'create ' + gate, 'rev-parse HEAD',
                                pause_candidate=True, success=(False, True), next_gate=(gate, take), expected_status=251)
        check(not r.errors and code == 251 and not other, (action, 'wrong table lock status'))
        warnings = [line for line in r.gated_stderr.splitlines() if line.startswith(b'warning: reflog')]
        check(warnings == [b'warning: reflog command failed (completed edits: 1); inspect the logs before retrying'],
              (action, 'missing table lock warning'))
        check(private_stamp(lock) == held and list(r.dot.rglob('*.lock')) == [lock], 'changed table lock')
        check(r.git('reflog show HEAD') == head and len(r.git('reflog show main').splitlines()) == left,
              (action, 'changed log after lock conflict'))
        verify(r, names, receipts(r, GIT, names))
        r.git('fsck --strict --full')
        print('PASS late table lock', action, flush=True)


def append_race(base, seed, table, names):
    trace = build_trace(base)
    require_dynamic(FORI, trace, base)
    repo = Repo(base / 'race', FORI, trace, table, seed=seed)
    peer = repo.oid('HEAD~2')
    tip = repo.oid()
    gate = 'reftable/tables.list.lock' if table else 'refs/heads/main.lock'
    code, other = repo.overlap('reflog delete --rewrite --updateref main@{0} main@{0}', 'create ' + gate,
                               f'update-ref -m peer refs/heads/main {peer} {tip}', pause_candidate=True,
                               success=(False, True))
    check(not repo.errors and code == 128 and not other, (repo.errors, code, other))
    check(repo.gated_stderr.splitlines() == [
        b"warning: reflog edit 2 of 2 for 'refs/heads/main' failed; inspect the logs before retrying",
        b'fatal: reflog changed between deletions'], 'lost ordinal warning or original error')
    log = repo.git('reflog show --format=%gs main').splitlines()
    check(repo.oid() == peer and log == [b'peer', b'commit: two', b'commit (initial): one'],
          ('reselected peer entry or lost original selection', log))
    verify(repo, names, receipts(repo, GIT, names))
    repo.git('fsck --strict --full')
    check(not list(repo.dot.rglob('*.lock')), 'left race lock')
    print('PASS concurrent append preserved', flush=True)
    if table:
        table_lock(base / 'late-lock', seed, trace, names)


def compare(base, kind, race):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.env['GIT_COMMITTER_DATE'] = '1750000100 +0000'
    seed.commit('three')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    for case in (*CASES, *SELECTORS):
        left = observe(base / (case + '-reference'), seed, GIT, case, table, names, initial)
        right = observe(base / (case + '-candidate'), seed, FORI, case, table, names, initial)
        check(left == right, (kind, case, [(a, b) for a, b in zip(left, right) if a != b]))
        print('PASS reflog delete', kind, case, left[0], flush=True)
    calendar_sequence(base / 'calendar', seed, table, names, initial)
    partial(base / 'partial', seed, table, names, race)
    if race:
        diagnostic_failure(base / 'unwritable', seed, table, names)
        if not table:
            drop_lock(base / 'drop-lock', seed, names)
        refusals(base, seed, table, names, initial)
        append_race(base, seed, table, names)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--race', action='store_true', help='also stop the dynamic native writer')
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        compare(Path(temp).resolve(), args.kind, args.race)
