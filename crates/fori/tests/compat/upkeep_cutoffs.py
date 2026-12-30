"""Exercise ordered expiry arguments, including entries dated beyond the caller's clock."""
import argparse
import os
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


def compare(base, kind):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.env['GIT_COMMITTER_DATE'] = '@4100000000 +0000'
    seed.commit('future')
    check(len(seed.git('reflog show --format=%gs main').splitlines()) == 3, 'missing fixture rows')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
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
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), parser.parse_args().kind)
