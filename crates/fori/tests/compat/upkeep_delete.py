"""Compare ordered reflog deletions and stop a writer between selection and locking."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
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
        'main@{1 day 2 months ago}',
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
    log = repo.git('reflog show --format=%gs main').splitlines()
    check(repo.oid() == peer and log == [b'peer', b'commit: two', b'commit (initial): one'],
          ('reselected peer entry or lost original selection', log))
    verify(repo, names, receipts(repo, GIT, names))
    repo.git('fsck --strict --full')
    check(not list(repo.dot.rglob('*.lock')), 'left race lock')
    print('PASS concurrent append preserved', flush=True)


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
    if race:
        refusals(base, seed, table, names, initial)
        append_race(base, seed, table, names)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--race', action='store_true', help='also stop the dynamic native writer')
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        compare(Path(temp).resolve(), args.kind, args.race)
