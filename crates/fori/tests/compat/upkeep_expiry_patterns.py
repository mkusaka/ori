"""Compare ordered reflog expiry rules and the objects protected by their surviving rows."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_expiry import check_logs, stack
from upkeep_faults import locks, private_stamp
from upkeep_gc_limits import EXPIRE, GC, TASK, check_objects, fixture, packed
from upkeep_log_targets import rows


CACHE = 'refs/heads/cache'
GLOB = 'refs/heads/c*'
ALL = 'reflog expire --all'
# First matching subsection wins. Later assignments update that original slot.
# A missing field in a matching section means never, not the global setting.
CASES = {
    'exact-first': ([(CACHE, 'never'), (GLOB, 'all')], GC, True),
    'glob-first': ([(GLOB, 'never'), (CACHE, 'all')], TASK, True),
    'exact-late': ([(CACHE, 'all'), (GLOB, 'all'), (CACHE, 'never')], GC + ' --auto', True),
    'glob-late': ([(GLOB, 'never'), (CACHE, 'never'), (GLOB, 'all')], TASK + ' --auto', False),
    'two-globs': ([('refs/*/ca?he', 'all'), (GLOB, 'never'), (CACHE, 'never')], GC, False),
    'class': ([('refs/heads/c[[:alpha:]]che', 'never'), (CACHE, 'all')], EXPIRE, True),
    'escaped': ([(r'refs/heads/ca\che', 'all'), (CACHE, 'never')], ALL, False),
    'case': ([('refs/heads/Cache', 'all'), (CACHE, 'never')], GC, True),
    'miss': ([('refs/heads/other', 'all'), ('refs/heads/z*', 'all')], TASK, True),
    'missing-slot': ([(CACHE, 'never'), (GLOB, None, 'all')], GC, True),
    'split': ([(CACHE, 'never'), (GLOB, 'never'), (CACHE, None, 'all')], ALL, False),
    'split-glob': ([(GLOB, None, 'all'), (CACHE, 'all'), (GLOB, None, 'never')], EXPIRE, True),
    'total-override': ([(GLOB, 'all'), (CACHE, 'never')], ALL + ' --expire=never', True),
    'other-slot': ([(CACHE, 'never', 'all')], ALL + ' --expire=never', False),
    'unreachable-override': ([(GLOB, None, 'all')], ALL + ' --expire-unreachable=never', True),
    'both': ([(GLOB, 'all', 'all')], ALL + ' --expire=never --expire-unreachable=never', True),
}


def configure(r, rules):
    # Include nonmatching exact keys before and after the competing rules.
    with (r.dot / 'config').open('a') as file:
        for pattern, *values in [('refs/heads/before', 'all'), *rules, ('refs/heads/after', 'all')]:
            escaped = pattern.replace('\\', '\\\\')
            file.write(f'[gc "{escaped}"]\n')
            for field, value in zip(('reflogExpire', 'reflogExpireUnreachable'), values):
                if value is not None:
                    file.write(f'\t{field} = {value}\n')


def exercise(r, table, tool, data, case):
    rules, command, keep = CASES[case]
    if case == 'missing-slot':
        r.git('config gc.reflogExpireUnreachable all')
    configure(r, rules)
    sources = packed(r, *data[1:]) if command.endswith(' --auto') else set()
    refs = r.git('show-ref')
    before = rows(r, table)
    p = r.run(command, exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode, p.stderr[:160]))
    check(not sources.intersection(r.packs.glob('*.idx')), (case, 'source pack not rolled up'))
    check(not locks(r) and not (r.dot / 'gc.pid').exists() and refs == r.git('show-ref'), (case, 'changed refs'))
    after = rows(r, table)
    check(len(r.git('reflog show cache').splitlines()) == (2 if keep else 0), (case, 'wrong cache rows'))
    if keep:
        check(before == after, (case, 'unexpected log mutation'))
    check_objects(r, data, case, keep, command.startswith((GC, TASK)))
    return after


def automatic(r, table, tool, first):
    rules = [('HEAD', 'never'), ('H*', 'all')]
    configure(r, rules if first else rules[::-1])
    r.git('config maintenance.reflog-expire.auto 1')
    query = r.run('maintenance is-needed --auto --task=reflog-expire', exe=tool)
    check(query.returncode == int(first) and not query.stdout and not query.stderr, ('wrong auto query', first))
    before = rows(r, table)
    p = r.run(EXPIRE + ' --auto', exe=tool)
    check(before[b'HEAD'] and not p.returncode and not p.stdout and not p.stderr, ('auto run', first))
    if table:
        expired = check_logs(before, stack(r), complete=False)
        check(expired == ([] if first else [(b'HEAD', 1)]), 'wrong auto expiry marker')
    else:
        check(rows(r, table) == (before if first else {**before, b'HEAD': b''}), 'wrong auto expiry rows')
    check(not locks(r), 'stranded lock')


def invalid(r, tool):
    configure(r, [(CACHE, 'all'), ('refs/heads/not-matched*', 'invalid-date')])

    def image():
        return {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}

    before = image()
    p = r.run(ALL + ' --expire=all --expire-unreachable=all', exe=tool)
    check(p.returncode and p.stderr and not p.stdout and image() == before, 'skipped validation of unused rule')


def compare(base, kind):
    table = kind.endswith('reftable')
    data = fixture(base / 'seed', kind)
    seed = data[0]
    seed.git('config --unset gc.refs/heads/cache.reflogExpire')
    seed.git(['config', 'gc.reflogExpire', '@1 +0000'])
    seed.git('config gc.reflogExpireUnreachable never')
    for case in CASES:
        results = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=seed)
            results.append(exercise(r, table, tool, data, case))
        check(results[0] == results[1], (case, 'physical log mismatch'))
        print('PASS expiry rule', kind, case, flush=True)
    for i, tool in enumerate((GIT, FORI)):
        for first in (True, False):
            automatic(Repo(base / f'auto-{first}-{i}', tool, {}, table, seed=seed), table, tool, first)
        invalid(Repo(base / f'invalid-{i}', tool, {}, table, seed=seed), tool)
        print('PASS expiry auto order and invalid rule', kind, tool.name, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind)
