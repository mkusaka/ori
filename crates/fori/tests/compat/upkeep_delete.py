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
    p = repo.run(['reflog', 'delete', *CASES[case]], exe=tool)
    expected = 255 if case in ('missing', 'invalid', 'none', 'locked') else 0
    if table and case == 'locked':
        expected = 251
    check(p.returncode == expected, (case, tool.name, p.returncode, p.stderr))
    if case == 'locked':
        check(private_stamp(lock) == held, 'lost peer lock')
        lock.unlink()
    check(not list(repo.dot.rglob('*.lock')), ('left lock', case))
    after = raw(repo, table)
    if case in ('none', 'preview'):
        check(before == after, ('changed log without deletion', case))
    state = receipts(repo, GIT, names)
    check(state[0] == initial[0] and state[3] == initial[3], ('changed HEAD target or objects', case))
    verify(repo, names, state)
    repo.git('fsck --full --strict')
    return p.returncode, p.stdout, state, after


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
    for case in CASES:
        left = observe(base / (case + '-reference'), seed, GIT, case, table, names, initial)
        right = observe(base / (case + '-candidate'), seed, FORI, case, table, names, initial)
        check(left == right, (kind, case, [(a, b) for a, b in zip(left, right) if a != b]))
        print('PASS reflog delete', kind, case, left[0], flush=True)
    if race:
        append_race(base, seed, table, names)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--race', action='store_true', help='also stop the dynamic native writer')
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        compare(Path(temp).resolve(), args.kind, args.race)
