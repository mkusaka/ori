"""Exercise ordered expiry arguments, including entries dated beyond the caller's clock."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, check
from upkeep_expiry import stack
from upkeep_faults import locks, private_stamp, receipts, verify


# A malformed first value must not disappear behind a valid last value.
INVALID = {
    'bad-first': ['--expire=invalid-date', '--expire=all', 'main'],
    'bad-first-split': ['--expire', 'invalid-date', 'main', '--expire=all'],
    'bad-unreachable': ['--expire-unreachable=invalid-date', '--expire-unreachable=never', '--expire=all', '--all'],
    'bad-second': ['--expire=all', 'main', '--expire', 'invalid-date'],
    'empty': ['--expire=', '--expire=all', '--all'],
    'option-value': ['--expire', '--all', '--expire=all', 'main'],
    'missing-total': ['main', '--expire=all', '--expire'],
    'missing-unreachable': ['--expire=all', '--all', '--expire-unreachable'],
    'year-2100': ['--expire=4102444800', 'main'],
    'epoch-2100': ['--expire=@4102444800', '--all'],
    'overflow-first': ['--expire=9999999999', '--expire=all', 'main'],
    'overflow-unit': ['--expire=9999999999.days.ago', '--expire=all', 'main'],
    'overflow-unreachable': ['--expire=all', '--expire-unreachable', '4294967296', 'main'],
    'unsigned-max': ['--expire=18446744073709551615', 'main'],
    'unsigned-overflow': ['--expire=18446744073709551616', 'main'],
    'header-max': ['--expire=@18446744073709551615 +0000', 'main'],
    'no-prefix': ['--expire=4102444800 +0000', 'main'],
    'extra-space': ['--expire=@4102444800  +0000', 'main'],
    'dot-separator': ['--expire=@4102444800.+0000', 'main'],
}

EXPIRE = {
    'now': ['--expire=now', 'main'],
    'split': ['--expire', 'all', 'main'],
    'both': ['--expire', 'never', '--expire-unreachable', 'never', 'main'],
    'raw': ['--expire', '@1750000100 +0000', '--expire-unreachable=never', 'main'],
    'last-second': ['--expire=4102444799', 'main'],
    'header-future': ['--expire=@4102444800 -1130', 'main'],
    'header-large': ['--expire=@18446744073709551614 +0000', 'main'],
    'header-early': ['--expire=@99999999 +0000', '--expire-unreachable=never', 'main'],
    'header-equal': ['--expire=@4100000000 +1200', '--expire-unreachable=never', 'main'],
    'plain-equal': ['--expire=4100000000 -0300', '--expire-unreachable=never', 'main'],
    'last-total': ['--expire=all', 'main', '--expire', 'never', '--expire-unreachable=never'],
    'last-cut': ['main', '--expire', 'never', '--expire=now'],
    'last-unreachable': ['--expire=never', '--expire-unreachable=all', '--expire-unreachable', 'never', 'main'],
    'preview': ['--verbose', '--expire', 'all', '--no-dry-run', '-n', '--', 'main'],
    'no-preview': ['--dry-run', '--expire=all', '--no-dry-run', '--', 'main'],
    'no-verbose': ['--verbose', '--no-verbose', '--expire', 'all', 'main'],
    'end': ['--expire', 'never', '--', '--expire=all'],
    'all': ['--all', '--expire', 'now'],
}

DELETE = {
    'no-rewrite': ['--rewrite', '--no-rewrite', '--', 'main@{1}'],
    'no-update': ['--updateref', '--no-updateref', '--', 'main@{0}'],
    'preview-delete': ['--verbose', '--no-verbose', '--dry-run', '--', 'main@{0}'],
    'apply-delete': ['-n', '--no-dry-run', '--', 'main@{0}'],
}


def physical(r, table):
    if table:
        return stack(r)
    return {p.relative_to(r.dot): p.read_bytes() for p in (r.dot / 'logs').rglob('*') if p.is_file()}


def observe(base, seed, tool, table, case, cmd, names, initial):
    r = Repo(base, tool, {}, table, seed=seed)
    unchanged = case in INVALID or case in ('preview', 'preview-delete', 'end')
    if unchanged:
        # Include a foreign writer. A late parse error must not reach any lock.
        (r.dot / 'info/exclude.lock').write_bytes(b'other writer')
        before = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
    held = locks(r)
    p = r.run(['reflog', *cmd], exe=tool)
    status = 0
    if case in INVALID:
        status = 129 if case.startswith('missing-') else 128
    if case == 'end':
        status = 255
    check(p.returncode == status, (case, tool.name, p.returncode, p.stderr))
    if status:
        check(p.stderr and not p.stdout, ('silent failure or unexpected output', case, p))
    else:
        check(not p.stderr, (case, p.stderr))
    if unchanged:
        check(before == {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()},
              (case, 'wrote before validation or during preview'))
    check(locks(r) == held, (case, 'changed writer lock'))
    state = receipts(r, GIT, names)
    check(state[:2] == initial[:2] and state[3] == initial[3], (case, 'changed reference or object'))
    if unchanged or case in ('both', 'last-total', 'last-unreachable', 'header-early'):
        check(initial == state, (case, 'unexpected removal'))
    if case in ('now', 'split', 'last-cut', 'no-preview', 'no-verbose', 'all',
                'last-second', 'header-future', 'header-large'):
        check(not r.git('reflog show main'), (case, 'kept clock-skewed entry'))
    if case in ('raw', 'header-equal', 'plain-equal'):
        check(r.git('reflog show --format=%gs main') == b'commit: future', 'lost raw cutoff')
    verify(r, names, state)
    r.git('fsck --strict --full')
    return p.returncode, p.stdout, state, physical(r, table)


def configured(base, seed, tool, table, case, names, initial):
    r = Repo(base, tool, {}, table, seed=seed)
    r.git('config gc.reflogExpire now')
    r.git('config gc.reflogExpireUnreachable never')
    r.git('config gc.pruneExpire never')
    r.git('config gc.writeCommitGraph false')
    r.git('config maintenance.reflog-expire.auto 3')
    if case == 'gc':
        cmd = 'gc --quiet --no-detach'
    else:
        args = '--auto --task=reflog-expire'
        q = r.run('maintenance is-needed ' + args, exe=tool)
        check(not q.returncode and not q.stdout and not q.stderr, ('future row not counted', q))
        verify(r, names, initial)
        cmd = 'maintenance run --no-detach ' + args
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, (case, p))
    check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'leaked writer')
    after = receipts(r, GIT, names)
    check(not after[2] and after[:2] == initial[:2] and after[3] == initial[3], 'wrong configured cut')
    verify(r, names, after)
    r.git('fsck --strict --full')
    return after, physical(r, table)


def pending(base, seed, table, tool):
    r = Repo(base, tool, {}, table, seed=seed)
    content = b'pending publication\n'
    oid = r.git('hash-object -w --stdin', data=content).decode()
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(loose, (1750000000, 1750000000))
    (r.dot / 'info/exclude.lock').write_bytes(b'other writer')
    original = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
    cases = (
        'prune --expire=@4102444800',
        'prune --expire=@18446744073709551615',
        'prune --expire=@4102444800 --expire=now',
        'gc --no-detach --prune=@4102444800',
        '-c gc.pruneExpire=@4102444800 gc --no-detach',
        '-c gc.pruneExpire=@4100000000 gc --no-detach',
        '-c gc.pruneExpire=2099-12-03T16:53:20Z gc --no-detach --prune=now',
        '-c gc.pruneExpire=2099-12-03T16:53:20Z maintenance run --no-detach --task=pack-refs',
        '-c gc.pruneExpire=4102444799 gc --no-detach --no-prune',
        '-c gc.worktreePruneExpire=@4100000000 gc --no-detach --no-prune',
        '-c gc.logExpiry=@4100000000 maintenance run --no-detach --task=pack-refs',
        '-c gc.pruneExpire=all maintenance is-needed --auto --task=gc',
        '-c gc.pruneExpire=false gc --no-detach --auto',
        '-c gc.pruneExpire=0.days.ago gc --no-detach --auto',
        ['-c', 'gc.pruneExpire=@4102444800 +0000', 'gc', '--prune=now', '--no-detach'],
        '-c gc.reflogExpire=4102444800 gc --no-detach',
        '-c gc.reflogExpire=4102444800 maintenance run --no-detach --task=reflog-expire',
        '-c gc.reflogExpire=4102444800 reflog expire --expire=never main',
        '-c gc.refs/heads/*.reflogExpire=4102444800 reflog expire --all',
        '-c gc.reflogExpireUnreachable=4102444800 reflog expire --all',
    )
    for cmd in cases:
        p = r.run(cmd, exe=tool)
        check(p.returncode == 128 and p.stderr and not p.stdout, (cmd, tool.name, p.returncode))
        check(original == {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()},
              (cmd, 'changed generation before validating the cutoff'))
    for value in ('now', 'never', '1.day.ago', '@100000000', '@99999999 +0000'):
        p = r.run(['-c', 'gc.auto=0', '-c', 'gc.pruneExpire=' + value, 'gc', '--auto', '--no-detach'], exe=tool)
        check(not p.returncode and not p.stdout and not p.stderr, ('idle gc', value, tool.name, p.returncode))
        check(original == {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()},
              (value, 'idle collection changed a file'))
    for reader in (GIT, FORI):
        p = r.run(['cat-file', 'blob', oid], exe=reader)
        check(not p.returncode and p.stdout == content, ('lost pending blob', reader.name))
    r.git(['update-ref', 'refs/pending', oid])
    r.git('fsck --strict --full')
    print('PASS pending cutoff', tool.name, len(cases), 'refusals and late publication', flush=True)


def prune(base, seed, table, tool):
    r = Repo(base, tool, {}, table, seed=seed)
    objects = []
    for timestamp in (1749999999, 1750000000, 1750000001):
        oid = r.git('hash-object -w --stdin', data=str(timestamp).encode()).decode()
        path = r.dot / 'objects' / oid[:2] / oid[2:]
        os.utime(path, (timestamp, timestamp))
        objects.append(path)
    for cutoff, expected in (
        ('@99999999 +0000', [True, True, True]),
        ('1750000000', [False, False, True]),
        ('@4102444800 -1130', [False, False, False]),
    ):
        p = r.run(['prune', '--expire=' + cutoff], exe=tool)
        check(not p.returncode and not p.stdout and not p.stderr, ('prune', cutoff, tool.name, p.returncode))
        check([path.exists() for path in objects] == expected, ('prune age boundary', cutoff, tool.name))
    r.git('fsck --strict --full')
    print('PASS prune cutoff', tool.name, 'early, equal and future', flush=True)


def collect_objects(base, seed, table, tool, cmd, stamps, *, clock=None, zone='EST5'):
    r = Repo(base, tool, {}, table, seed=seed)
    r.env['TZ'] = zone
    if clock is not None:
        r.env['GIT_TEST_DATE_NOW'] = str(clock)
    held = r.dot / 'info/exclude.lock'
    held.write_bytes(b'other writer')
    before = locks(r)
    objects = []
    for stamp in stamps:
        content = f'pending {stamp}\n'.encode()
        oid = r.git('hash-object -w --stdin', data=content).decode()
        loose = r.dot / 'objects' / oid[:2] / oid[2:]
        os.utime(loose, (stamp, stamp))
        objects.append((oid, content))
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not p.stderr and not p.stdout, ('collection failed', cmd, tool.name, p.returncode))
    check(locks(r) == before and not (r.dot / 'gc.pid').exists(), 'changed lock during collection')
    # A surviving blob may now be in a cruft pack. Verify contents, not loose paths.
    for reader in (GIT, FORI):
        for oid, _ in objects[:2]:
            p = r.run(['cat-file', '-e', oid], exe=reader)
            check(p.returncode == 1, ('kept expired blob', cmd, reader.name, p.returncode))
        oid, content = objects[-1]
        p = r.run(['cat-file', 'blob', oid], exe=reader)
        check(not p.returncode and p.stdout == content, ('lost newer blob', cmd, reader.name))
    r.git(['update-ref', 'refs/pending', objects[-1][0]])
    r.git('fsck --strict --full')
    return r.git('show-ref'), r.git('reflog show --all --format=%H')


def zoned_logs(base, seed, table, tool, cmd, expected, names, initial):
    r = Repo(base, tool, {}, table, seed=seed)
    r.env['TZ'] = 'JST-9'
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, ('zoned expiry failed', cmd, tool.name, p.returncode))
    check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'leaked writer during zoned expiry')
    state = receipts(r, GIT, names)
    check(state[:2] == initial[:2] and state[3] == initial[3], 'changed reference or object during expiry')
    rows = r.git('reflog show --format=%gs main').splitlines()
    check(len(rows) == expected and (not rows or rows[0] == b'commit: future'), ('wrong zoned log cut', cmd, rows))
    verify(r, names, state)
    r.git('fsck --strict --full')
    return state, physical(r, table)


def zoned(base, seed, kind, table, names, initial):
    # These all denote 1750000000, including the next-day local date.
    for case, cmd in {
        'prune-z': ['prune', '--expire=2025-06-15T15:06:40Z'],
        'prune-east': ['prune', '--expire', '2025-06-15 20:51:40 +0545'],
        'prune-last-offset': ['prune', '--expire=2025-06-16T15:05:40+23:59'],
        'gc-west': ['gc', '--quiet', '--no-detach', '--prune=2025-06-15T11:36:40-03:30'],
        'gc-east': ['-c', 'gc.pruneExpire=2025-06-16T00:06:40+0900', 'gc', '--quiet', '--no-detach'],
        'task-z': ['-c', 'gc.pruneExpire=2025-06-15T15:06:40Z', 'maintenance', 'run', '--no-detach', '--task=gc'],
    }.items():
        stamps = (1749999999, 1750000000, 1750000001)
        a = collect_objects(base / (case + '-git'), seed, table, GIT, cmd, stamps)
        b = collect_objects(base / (case + '-candidate'), seed, table, FORI, cmd, stamps)
        check(a == b, (case, 'different refs after late publication'))
        print('PASS cutoff', kind, case, flush=True)
    expire = ['reflog', 'expire', '--expire-unreachable=never', 'main']
    task = ['maintenance', 'run', '--no-detach', '--task=reflog-expire']
    for case, (cmd, expected) in {
        'log-epoch': (expire + ['--expire=1970-01-01T00:00:00Z'], 3),
        'log-equal': (expire + ['--expire=2025-06-15T11:36:40-03:30'], 3),
        'log-last-offset': (expire + ['--expire=2025-06-16T15:05:40+2359'], 3),
        'log-next': (expire + ['--expire', '2025-06-15 20:51:41 +0545'], 1),
        'log-future': (expire + ['--expire=2099-12-03T16:53:20Z'], 1),
        'log-all': (expire + ['--expire=2099-12-03T16:53:21Z'], 0),
        'log-task': (['-c', 'gc.reflogExpire=2025-06-16T00:06:41+0900', *task], 1),
        'log-pattern': (['-c', 'gc.refs/heads/main.reflogExpire=2025-06-15T15:06:41Z', *task], 1),
    }.items():
        a = zoned_logs(base / (case + '-git'), seed, table, GIT, cmd, expected, names, initial)
        b = zoned_logs(base / (case + '-candidate'), seed, table, FORI, cmd, expected, names, initial)
        check(a == b, (case, 'different zoned reflog state'))
        print('PASS cutoff', kind, case, flush=True)


def durations(base, seed, kind, table):
    # The youngest witness must survive a nine-day policy but not an eight-day one.
    # Keep every boundary hours from the real clock, including during GC repacking.
    now = int(time.time())
    stamps = [now - hours * 3600 for hours in (300, 220, 204)]
    gc = ['gc', '--quiet', '--no-detach']
    task = ['maintenance', 'run', '--quiet', '--no-detach', '--task=gc']
    for case, cmd in {
        'prune-pair': ['prune', '--expire=1.week.2.days.ago'],
        'prune-space': ['prune', '--expire', '2 days 1 week'],
        'prune-three': ['prune', '--expire=1 week 1 day 24 hours ago'],
        'gc-units': [*gc, '--prune=8.days.24.hours.ago'],
        'gc-config': ['-c', 'gc.pruneExpire=1 week 48 hours', *gc],
        'task-config': ['-c', 'gc.pruneExpire=1.week.1.day.1440.minutes.ago', *task],
    }.items():
        a = collect_objects(base / (case + '-git'), seed, table, GIT, cmd, stamps)
        b = collect_objects(base / (case + '-candidate'), seed, table, FORI, cmd, stamps)
        check(a == b, (case, 'different refs after late publication'))
        print('PASS compound collection', kind, case, flush=True)

    logs = Repo(base / 'logs', GIT, {}, table, seed=seed)
    for stamp, label in zip(stamps, ('old', 'middle', 'young')):
        logs.env['GIT_COMMITTER_DATE'] = f'@{stamp} +0000'
        logs.commit(label)
    names = logs.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(logs, GIT, names)
    expire = ['reflog', 'expire', '--expire-unreachable=never', 'main']
    for case, cmd in {
        'expire-pair': [*expire, '--expire=1.week.2.days.ago'],
        'expire-three': [*expire, '--expire', '1 week 1 day 24 hours'],
        'expire-zero': [*expire, '--expire=0.weeks.9.days.ago'],
        'gc-pattern': ['-c', 'gc.refs/heads/main.reflogExpire=1 week 48 hours ago', *gc],
        'task-pattern': ['-c', 'gc.reflogExpire=1.week.2.days.ago', *task],
    }.items():
        results = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=logs)
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode))
            check(not locks(r) and not (r.dot / 'gc.pid').exists(), (case, 'leaked lock'))
            messages = r.git('reflog show --format=%gs main').splitlines()
            check(messages == [b'commit: young', b'commit: future'], (case, 'wrong log cut', messages))
            state = receipts(r, GIT, names)
            check(state[:2] == before[:2] and state[3] == before[3], (case, 'changed tips or objects'))
            verify(r, names, state)
            r.git('fsck --strict --full')
            results.append((state, physical(r, table)))
        check(results[0] == results[1], (case, 'different log images'))
        print('PASS compound expiry', kind, case, flush=True)


def calendar_options(base, seed, table):
    # A supported compound age must also parse when a later option supersedes it.
    age = '1 day 2 months ago'
    expire = ['reflog', 'expire', '--expire=' + age]
    gc = ['gc', '--no-detach', '--quiet']
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    for case, cmd, rows in (
        ('total', [*expire, '--expire-unreachable=never', 'main'], 3),
        ('unreachable', ['reflog', 'expire', '--expire-unreachable=' + age, '--expire=all', 'main'], 0),
        ('override', [*expire, '--expire=all', 'main'], 0),
        ('prune', ['prune', '--expire=' + age, '--expire=now'], 3),
        ('gc', [*gc, '--prune=' + age], 3),
        ('config', ['-c', 'gc.pruneExpire=' + age, *gc, '--prune=now'], 3),
        ('task', ['-c', 'gc.reflogExpire=' + age, 'maintenance', 'run', '--no-detach', '--quiet', '--task=gc'], 3),
        ('pattern', ['-c', 'gc.refs/heads/main.reflogExpire=' + age, 'reflog', 'expire', '--all'], 3),
    ):
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=seed)
            r.env['GIT_TEST_DATE_NOW'] = '1750000100'
            r.git('config gc.reflogExpire never')
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode))
            check(len(r.git('reflog show main').splitlines()) == rows, (case, 'wrong calendar cut'))
            check(not locks(r) and not (r.dot / 'gc.pid').exists(), (case, 'left a reservation'))
            state = receipts(r, GIT, names)
            check(state[:2] == initial[:2] and state[3] == initial[3], (case, 'changed refs or objects'))
            verify(r, names, state)
            r.git('fsck --strict --full')
            states.append((state, physical(r, table)))
        check(states[0] == states[1], (case, 'different calendar receipts'))
        print('PASS calendar option', case, flush=True)


def unsupported_ages(base, seed, table):
    r = Repo(base, FORI, {}, table, seed=seed)
    # A quantity which looks like a timestamp can alter the interpretation of
    # earlier terms. Do not authorize a cut on either side of the ambiguity.
    r.env['GIT_COMMITTER_DATE'] = '@1000000000 +0000'
    r.commit('middle')
    messages = r.git('reflog show --format=%gs main').splitlines()
    check(len(messages) == 4 and messages[0] == b'commit: middle', 'missing old log witness')
    oid = r.git('hash-object -w --stdin', data=b'pending duration check\n').decode()
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(loose, (1000000000, 1000000000))
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    before = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
    count = 0
    for age in ('0 days 500000000 seconds ago', '50.days.100000000.seconds.ago',
                '1 hour 2 minutes 1500000000 seconds ago', '20200101 seconds 120000 seconds ago',
                '2020 seconds 01 hours 02 minutes 120000 seconds ago', '1 day 0002 hours ago',
                '0002.days.1.hour.ago', '1 day 2 hours ago 3 seconds', '1 day 0002 months ago',
                '1 month 120000 seconds', '1 month 0 hours', '1 year 2 months 3 days',
                '1 day 99999999 weeks ago'):
        for cmd in (
            ['reflog', 'expire', '--expire=' + age, '--expire-unreachable=never', 'main'],
            ['reflog', 'expire', '--expire-unreachable=' + age, '--expire=all', 'main'],
            ['reflog', 'expire', '--expire=' + age, '--expire=all', 'main'],
            ['prune', '--expire=' + age, '--expire=now'],
            ['gc', '--no-detach', '--prune=' + age],
            ['-c', 'gc.pruneExpire=' + age, 'gc', '--no-detach', '--prune=now'],
            ['-c', 'gc.reflogExpire=' + age, 'maintenance', 'run', '--no-detach', '--task=gc'],
            ['-c', 'gc.refs/heads/main.reflogExpire=' + age, 'reflog', 'expire', '--all'],
        ):
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and p.stderr and not p.stdout, ('unsafe age', cmd, p.returncode))
            check(before == {path: private_stamp(path) for path in r.dot.rglob('*') if path.is_file()},
                  ('published before validating age', cmd))
            count += 1
    check(messages == r.git('reflog show --format=%gs main').splitlines(), 'lost log witness')
    r.git(['update-ref', 'refs/pending', oid])
    for reader in (GIT, FORI):
        p = r.run(['cat-file', 'blob', 'refs/pending'], exe=reader)
        check(not p.returncode and p.stdout == b'pending duration check\n', 'lost late publication')
    r.git('fsck --strict --full')
    print('PASS compound cutoff refusals', count, 'and late publication', flush=True)


def unsupported_zones(base, seed, table):
    # Do not guess a destructive cutoff from a normalized or approximate date.
    r = Repo(base, FORI, {}, table, seed=seed)
    content = b'pending calendar check\n'
    oid = r.git('hash-object -w --stdin', data=content).decode()
    path = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(path, (100000000, 100000000))
    (r.dot / 'info/exclude.lock').write_bytes(b'other writer')
    before = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
    count = 0
    for date in ('2100-01-01T00:00:00+0100', '1970-01-01T00:00:00+0100', '2025-06-15T15:06:40-0001',
                 '2025-06-15T15:06:40+24:00', '2025-06-15T15:06:40Z\nnow', '2025-02-29T00:00:00Z',
                 '2025-06-15T15:06:40', '2025-06-15T15:06:40.5Z'):
        for cmd in (
            ['prune', '--expire=' + date],
            ['gc', '--no-detach', '--prune=' + date],
            ['reflog', 'expire', '--expire=' + date, '--expire=all', 'main'],
            ['-c', 'gc.reflogExpire=' + date, 'maintenance', 'run', '--no-detach', '--task=gc'],
        ):
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and p.stderr and not p.stdout, ('unsafe calendar cutoff', cmd, p.returncode))
            check(before == {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()},
                  ('changed generation before calendar validation', cmd))
            count += 1
    for reader in (GIT, FORI):
        p = r.run(['cat-file', 'blob', oid], exe=reader)
        check(not p.returncode and p.stdout == content, ('lost pending blob', reader.name))
    r.git(['update-ref', 'refs/pending', oid])
    r.git('fsck --strict --full')
    print('PASS zoned cutoff refusals', count, 'and late publication', flush=True)


def compare(base, kind, *, native=False):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.env['GIT_COMMITTER_DATE'] = '@4100000000 +0000'
    seed.commit('future')
    check(len(seed.git('reflog show --format=%gs main').splitlines()) == 3, 'missing fixture rows')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    calendar_options(base / 'calendar-options', seed, table)
    durations(base / 'ages', seed, kind, table)
    zoned(base, seed, kind, table, names, initial)
    if native:
        unsupported_ages(base / 'bad-ages', seed, table)
        unsupported_zones(base / 'unsupported', seed, table)
    for index, tool in enumerate((GIT, FORI)):
        pending(base / f'pending-{index}', seed, table, tool)
        prune(base / f'prune-{index}', seed, table, tool)
    for verb, cases in [('expire', INVALID), ('expire', EXPIRE), ('delete', DELETE), ('drop', {'drop': ['--', 'main']})]:
        for case, options in cases.items():
            args = (table, case, [verb, *options], names, initial)
            a = observe(base / (case + '-git'), seed, GIT, *args)
            b = observe(base / (case + '-candidate'), seed, FORI, *args)
            check(a == b, (kind, case, 'different status, output, receipts or physical logs'))
            print('PASS cutoff', kind, case, a[0], flush=True)
    for case in ('gc', 'maintenance'):
        args = (table, case, names, initial)
        a = configured(base / (case + '-git'), seed, GIT, *args)
        b = configured(base / (case + '-candidate'), seed, FORI, *args)
        check(a == b, (kind, case, 'different configured cut'))
        print('PASS cutoff', kind, case, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='check conservative date refusals')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, native=args.native)
