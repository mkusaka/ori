"""Exercise ordered expiry arguments, including entries dated beyond the caller's clock."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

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
}

EXPIRE = {
    'now': ['--expire=now', 'main'],
    'split': ['--expire', 'all', 'main'],
    'both': ['--expire', 'never', '--expire-unreachable', 'never', 'main'],
    'raw': ['--expire', '@1750000100 +0000', '--expire-unreachable=never', 'main'],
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
    if unchanged or case in ('both', 'last-total', 'last-unreachable'):
        check(initial == state, (case, 'unexpected removal'))
    if case in ('now', 'split', 'last-cut', 'no-preview', 'no-verbose', 'all'):
        check(not r.git('reflog show main'), (case, 'kept clock-skewed entry'))
    if case == 'raw':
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


def compare(base, kind):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.env['GIT_COMMITTER_DATE'] = '@4100000000 +0000'
    seed.commit('future')
    check(len(seed.git('reflog show --format=%gs main').splitlines()) == 3, 'missing fixture rows')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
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
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), parser.parse_args().kind)
