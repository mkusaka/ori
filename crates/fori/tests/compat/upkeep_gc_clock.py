"""Check GC configuration, worktree retirement and detached diagnostics at one clock."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_relative import CUT, DAY, GC, TASK, WINTER_CLOCKS, timestamp
from upkeep_worktrees import inventory


PRUNE = [*TASK, '--task=worktree-prune']
QUERY = ['maintenance', 'is-needed', '--auto', '--task=worktree-prune']


def configure(key, value):
    return [] if value is None else ['-c', key + '=' + value]


def stamp(path, seconds):
    os.utime(path, (seconds, seconds))
    check(path.stat().st_mtime_ns == seconds * 10**9, 'mtime not representable')


def offline(r, name, seconds):
    r.git(['worktree', 'add', '--detach', '-q', '../' + name])
    (r.base / name).rename(r.base / ('away-' + name))
    directory = r.dot / 'worktrees' / name
    stamp(directory / 'index', seconds)
    return directory


def invalid(r, tool):
    r.env['GIT_TEST_DATE_NOW'] = str(CUT)
    oid = r.git('hash-object -w --stdin', data=b'pending publication\n').decode()
    stamp(r.dot / 'objects' / oid[:2] / oid[2:], CUT - 1)
    offline(r, 'recent', CUT - 1)
    (r.dot / 'gc.log').write_bytes(b'previous diagnostic\n')
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho ran >>calls\n')
    hook.chmod(0o755)
    before = inventory(r.dot)
    count = 0
    for key in ('gc.pruneExpire', 'gc.worktreePruneExpire', 'gc.logExpiry'):
        # A configured immediate limit must be literal now, even if the operation overrides it.
        for value in ('0.days.ago', '0 months', str(CUT), str(CUT + 1), f'@{CUT} +0000',
                      '2025-06-15', '2025-06-15T15:08:20Z', '15:08:20', '3:08:21pm', 'today tea'):
            for cmd in (GC, [*GC, '--no-prune'], [*TASK, '--task=pack-refs'], QUERY):
                p = r.run([*configure(key, value), *cmd], exe=tool)
                check(p.returncode == 128 and p.stderr and not p.stdout, (key, value, cmd, tool.name, p.returncode))
                check(inventory(r.dot) == before and not (r.root / 'calls').exists(), 'changed state before refusal')
                count += 1
    r.git(['update-ref', 'refs/pending', oid])
    for reader in (GIT, FORI):
        p = r.run(['cat-file', 'blob', 'refs/pending'], exe=reader)
        check(not p.returncode and p.stdout == b'pending publication\n', 'lost pending blob')
    r.git('fsck --strict --full')
    print('PASS configured clock refusals', tool.name, count, 'and late publication', flush=True)


def registrations(r, tool, case, value, age, action):
    r.env['GIT_TEST_DATE_NOW'] = str(CUT + age)
    args = configure('gc.worktreePruneExpire', value)
    young = offline(r, 'young', CUT + 1)
    saved = inventory(young)
    held = offline(r, 'held', CUT - 1)
    (held / 'locked').write_bytes(b'peer\n')
    protected = inventory(held)
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\nset -e\ntest -f .git/objects/maintenance.lock\n'
                    'touch -r .git/worktrees/young/index .git/worktrees/refreshed/index\n'
                    'echo scheduled >>calls\n')
    hook.chmod(0o755)
    calls = r.root / 'calls'

    def query(expected):
        before = inventory(r.dot)
        p = r.run([*args, *QUERY], exe=tool)
        check((p.returncode, p.stdout, p.stderr) == (expected, b'', b''), (case, tool.name, 'selection', p.returncode))
        check(inventory(r.dot) == before and not calls.exists(), 'query had side effects')

    query(1)
    equal = offline(r, 'equal', CUT)
    query(0)
    old = offline(r, 'old', CUT - 1)
    if '--auto' in action:
        # Initially eligible, then refreshed by the hook while another removal remains due.
        refreshed = offline(r, 'refreshed', CUT - 1)
        index = refreshed / 'index'
        original = private_stamp(index)
    refs = r.git('show-ref')
    p = r.run([*args, *action], exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, 'prune', p.returncode))
    check(not old.exists() and not equal.exists(), (case, tool.name, 'eligible registrations survived'))
    check(inventory(young) == saved and inventory(held) == protected, (case, tool.name, 'lost recent or locked checkout'))
    check((calls.read_bytes() if calls.exists() else b'') == (b'scheduled\n' if '--auto' in action else b''),
          (case, tool.name, 'wrong hook count'))
    if '--auto' in action:
        current = private_stamp(index)
        check(current[:2] == original[:2] and current[-1] == original[-1] and index.stat().st_mtime == CUT + 1,
              'lost a registration refreshed after scheduling')
        (r.base / 'away-refreshed').rename(r.base / 'refreshed')
        check(r.git('-C ../refreshed rev-parse HEAD') == r.git('rev-parse HEAD'), 'cannot reconnect refreshed checkout')
    check(not locks(r) and not (r.dot / 'gc.pid').exists() and r.git('show-ref') == refs, 'changed tips or reservations')
    (r.base / 'away-young').rename(r.base / 'young')
    check(r.git('-C ../young rev-parse HEAD') == r.git('rev-parse HEAD'), 'cannot reconnect recent checkout')
    r.git('fsck --strict --full')
    return refs, r.git('-C ../young ls-files --stage')


def diagnostic(r, tool, case, value, age, delta, blocked):
    r.env['GIT_TEST_DATE_NOW'] = str(CUT + age)
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(r, GIT, names)
    log = r.dot / 'gc.log'
    log.write_bytes(b'previous collector diagnostic\n')
    stamp(log, CUT + delta)
    before = inventory(r.dot)
    p = r.run([*configure('gc.logExpiry', value), 'gc', '--quiet', '--detach'], exe=tool)
    check(not p.returncode and not p.stdout, (case, tool.name, 'detached status', p.returncode))
    if blocked:
        check(before[log][-1] in p.stderr and inventory(r.dot) == before, (case, tool.name, 'lost diagnostic'))
    else:
        check(not p.stderr, (case, tool.name, 'stale diagnostic blocked worker'))
        # Parent success acknowledges startup, not completion. Require retirement and a real rollup.
        deadline = time.monotonic() + 15
        while log.exists() or (r.dot / 'gc.pid').exists() or (r.dot / 'gc.log.lock').exists():
            check(time.monotonic() < deadline, (case, tool.name, 'worker did not finish'))
            time.sleep(.02)
        check(list(r.packs.glob('*.idx')) and not locks(r), 'missing completed collection')
    verify(r, names, initial)
    r.git('fsck --strict --full')
    return r.git('show-ref'), private_stamp(log, optional=True) is not None


def run(base, kind):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.git('config gc.reflogExpire never')
    seed.git('config gc.reflogExpireUnreachable never')

    def pair(test, case, *args, zone='UTC'):
        results = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{test.__name__}-{case}-{i}', tool, {}, table, seed=seed)
            r.env['TZ'] = zone
            results.append(test(r, tool, case, *args))
        check(results[0] == results[1], (test.__name__, case, 'different results'))
        print('PASS GC clock', test.__name__, case, flush=True)

    for i, tool in enumerate((GIT, FORI)):
        invalid(Repo(base / f'invalid-{i}', tool, {}, table, seed=seed), tool)
    for case, value, age, action in (
        ('default', None, 92 * DAY, GC),  # June 15 to September 15
        ('day', '1.day.ago', DAY, GC),
        ('timed-month', 'one month two days 15:08:20', 32 * DAY + 60, GC),
        ('timed-year', '3:08:20pm one year one month', 395 * DAY + 60, [*TASK, '--task=gc']),
        ('timed-hour', '16:08:20 last month one hour', 30 * DAY + 60, [*PRUNE, '--auto']),
        ('pair-month', 'one month two days', 32 * DAY, GC),
        ('pair-year', 'one.year.one.month.ago', 395 * DAY, [*TASK, '--task=gc']),
        ('pair-day', '1 day 2 months ago', 62 * DAY, [*PRUNE, '--auto']),
        ('month', 'last month', 30 * DAY, PRUNE),
        ('date', '06-15-2025', DAY, [*PRUNE, '--auto']),
        ('weekday', 'last Sunday', 7 * DAY, [*PRUNE, '--auto']),
        ('compound', 'one week two days ago', 9 * DAY, [*TASK, '--task=gc']),
        ('compound-clock', '1 day 1 hour 15:08:20', DAY + 3600, GC),
        ('compound-dotted', '2.days.3.hours.ago.3:08:20pm', 2 * DAY, [*PRUNE, '--auto']),
        ('leading-clock', '16:08:20 1 day 1 hour ago', DAY, [*TASK, '--task=gc']),
        ('clock-first-month', '3:08:20pm last.month.ago', 30 * DAY, GC),
        ('clock-first-year', '15:08:20 one year', 365 * DAY, [*PRUNE, '--auto']),
        ('clock-first-weekday', '3:08:20 PM two Sundays', 14 * DAY, [*TASK, '--task=gc']),
        ('clock-first-yesterday', '15:08:20 yesterday', DAY, PRUNE),
        ('absolute', str(CUT), DAY, [*PRUNE, '--auto']),
        ('zoned', '2025-06-15T15:08:20Z', DAY, PRUNE),
        ('clock', '15:08:20', 1, [*PRUNE, '--auto']),
        ('yesterday', 'yesterday 3:08:20pm', DAY, GC),
        ('month-clock', 'one month ago 15:08:20', 30 * DAY + 60, GC),
        ('year-clock', 'last year 3:08:20 PM', 365 * DAY + 60, [*TASK, '--task=gc']),
        ('weekday-clock', 'last Sun 15:08:20', 7 * DAY + 60, [*PRUNE, '--auto']),
    ):
        pair(registrations, case, value, age, action)
    for case, value, age in (('default', None, DAY), ('word', 'yesterday', DAY), ('date', '2025-06-15', DAY),
                             ('timed-hour', '4:08:20 PM one hour one month', 30 * DAY + 60),
                             ('timed-year', '1.year.1.month.ago.15:08:20', 395 * DAY + 60),
                             ('timed-day', 'one day two months 3:08:20 PM', 62 * DAY + 60),
                             ('pair-hour', '1 month 24 hours', 31 * DAY),
                             ('pair-year', 'last year one month', 395 * DAY),
                             ('pair-day', 'one.day.two.months.ago', 62 * DAY),
                             ('month', '1.month.ago', 30 * DAY), ('weekday', 'last Sunday', 7 * DAY),
                             ('clock', 'today 03:08:20 PM', 60), ('yesterday', 'yesterday 15:08:20', DAY),
                             ('month-clock', 'last month 15:08:20', 30 * DAY + 60),
                             ('year-clock', 'one year 3:08:20pm', 365 * DAY + 60),
                             ('weekday-clock', 'two Sundays ago 15:08:20', 14 * DAY + 60),
                             ('compound-clock', '1 week 2 days ago 3:08:20 pm', 9 * DAY),
                             ('leading-clock', '4:08:20 PM last week one hour', 7 * DAY),
                             ('clock-first-month', '15:08:20 last month', 30 * DAY + 60),
                             ('clock-first-year', '3:08:20 PM one year ago', 365 * DAY + 60),
                             ('clock-first-weekday', '15:08:20 2.Sundays.ago', 14 * DAY + 60),
                             ('clock-first-yesterday', '15:08:20 yesterday', DAY + 60),
                             ('header', f'@{CUT} +0000', DAY)):
        pair(diagnostic, case + '-equal', value, age, 0, True)
        pair(diagnostic, case + '-stale', value, age, -1, False)
    for case, value, now in WINTER_CLOCKS:
        age = timestamp(now) - CUT
        pair(registrations, case, value, age, [*PRUNE, '--auto'], zone='America/New_York')
        pair(diagnostic, case + '-equal', value, age, 0, True, zone='America/New_York')
        pair(diagnostic, case + '-stale', value, age, -1, False, zone='America/New_York')
    pair(diagnostic, 'never', 'never', DAY, -1, True)
    pair(diagnostic, 'now', 'now', DAY, 1, False)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), parser.parse_args().kind)
