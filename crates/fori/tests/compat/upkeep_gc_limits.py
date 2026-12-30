"""Check that GC plans and writes agree on whether to expire reflog-only roots."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, private_stamp
from upkeep_log_targets import rows


GC = 'gc --no-detach --quiet'
TASK = 'maintenance run --no-detach --task=gc'
EXPIRE = 'maintenance run --no-detach --task=reflog-expire'
PACK = 'maintenance run --no-detach --task=pack-refs'
QUERY = 'maintenance is-needed --auto --task=gc'
EPOCH = '@0 +0000'
# Total, unreachable, action, expected rows on main and cache.
CASES = {
    'epoch': (EPOCH, EPOCH, GC, 3, 2),
    'zoned-epoch': ('1970-01-01T00:00:00Z', '1970-01-01 05:45:00 +0545', GC, 3, 2),
    'zoned-packed': ('1970-01-01T09:00:00+09:00', 'never', TASK + ' --auto', 3, 2),
    'zoned-next': ('1970-01-01T09:00:01+0900', EPOCH, GC, 3, 0),
    'zoned-explicit': ('1970-01-01T00:00:00Z', EPOCH, EXPIRE + ' --task=gc', 3, 0),
    'negative-offset': ('@0 -0700', 'never', GC, 3, 2),
    'positive-offset': ('false', '@0 +0930', TASK, 3, 2),
    'task': (EPOCH, EPOCH, TASK, 3, 2),
    'packed-auto': (EPOCH, 'never', GC + ' --auto', 3, 2),
    'packed-task': ('never', EPOCH, TASK + ' --auto', 3, 2),
    'never': ('never', 'never', GC, 3, 2),
    'missing-unreachable': (EPOCH, None, GC, 3, 0),
    'first-second': ('@1 +0000', EPOCH, GC, 3, 0),
    'second-limit': (EPOCH, '@1 -0130', TASK, 3, 0),
    'zero': ('0', '0', GC, 1, 0),
    'prefixed-zero': ('@0', 'never', TASK, 1, 0),
    'zero-unreachable': ('never', '00', GC, 3, 0),
    'explicit': (EPOCH, EPOCH, EXPIRE, 3, 0),
    'explicit-zero': ('@00', EPOCH, 'reflog expire --all', 1, 0),
    'explicit-first': (EPOCH, EPOCH, EXPIRE + ' --task=gc', 3, 0),
    'explicit-last': (EPOCH, EPOCH, TASK + ' --task=reflog-expire', 3, 0),
    'short-circuit': ('all', 'invalid-date', PACK, 3, 2),
}


def fixture(base, kind):
    seed = Repo(base, GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    seed.git('config gc.pruneExpire now')
    seed.git('config gc.writeCommitGraph false')
    seed.git('config gc.refs/heads/cache.reflogExpire all')
    # Only the two records on cache refer to saved. The control has no log at all.
    saved, control = [seed.git('commit-tree HEAD^{tree} -p HEAD -m ' + msg).decode()
                      for msg in ('saved', 'control')]
    seed.git(['update-ref', '-m', 'save', 'refs/heads/cache', saved])
    seed.git('update-ref -m rewind refs/heads/cache HEAD')
    seed.env['GIT_COMMITTER_DATE'] = '@4100000000 +0000'
    seed.commit('future')
    check(seed.oid('cache@{1}') == saved and seed.oid('cache') == seed.b, 'bad log-only root')
    check(seed.git('reflog show --format=%gs main').splitlines() ==
          [b'commit: future', b'commit: two', b'commit (initial): one'], 'bad clock witnesses')
    return seed, saved, control


def command(total, unreachable, action):
    args = ['-c', 'gc.reflogExpire=' + total]
    if unreachable is not None:
        args.extend(['-c', 'gc.reflogExpireUnreachable=' + unreachable])
    return [*args, *action.split()]


def packed(r, saved, control):
    # Force a full automatic rollup with each witness stored only in its own pack.
    r.env['GIT_CONFIG_COUNT'] = '1'
    r.git('config gc.auto 1')
    r.git('config gc.autoPackLimit 1')
    r.git('config gc.autoDetach false')
    for oid in (saved, control):
        r.git('pack-objects .git/objects/pack/pack', data=(oid + '\n').encode())
    r.git('prune-packed')
    indexes = set(r.packs.glob('*.idx'))
    check(len(indexes) == 2, 'missing source packs')
    for oid in (saved, control):
        check(not (r.dot / 'objects' / oid[:2] / oid[2:]).exists(), 'unexpected loose fallback')
        check(not r.run(['cat-file', '-e', oid]).returncode, 'missing packed witness')
    return indexes


def exercise(base, table, tool, fixture_data, case):
    seed, saved, control = fixture_data
    total, unreachable, action, main_rows, cache_rows = CASES[case]
    r = Repo(base, tool, {}, table, seed=seed)
    sources = packed(r, saved, control) if action.endswith(' --auto') else set()
    original = rows(r, table)
    refs = r.git('show-ref')
    p = r.run(command(total, unreachable, action), exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode))
    check(refs == r.git('show-ref') and not locks(r) and not (r.dot / 'gc.pid').exists(),
          (case, 'changed ref or stranded lock'))
    check(not sources.intersection(r.packs.glob('*.idx')), (case, 'did not roll up source packs'))
    after = rows(r, table)
    if cache_rows:
        check(original == after, (case, 'unexpected physical log edit'))
    for name, count in [('main', main_rows), ('cache', cache_rows)]:
        messages = r.git('reflog show --format=%gs ' + name).splitlines()
        check(len(messages) == count, (case, name, len(messages), count))
        if name == 'main':
            check(messages[0] == b'commit: future', (case, 'lost future row'))
    # Task GC collects after the ordered foreground tasks. A separate expiry
    # must not be suppressed even when GC itself skips its internal pass.
    collects = action.startswith(GC) or '--task=gc' in action
    for oid, keep in [(saved, bool(cache_rows) or not collects), (control, not collects)]:
        expected = seed.run(['cat-file', 'commit', oid]).stdout if keep else None
        for reader in (GIT, FORI):
            p = r.run(['cat-file', 'commit', oid], exe=reader)
            if keep:
                check(not p.returncode and p.stdout and p.stdout == expected, (case, 'lost receipt', reader.name))
            else:
                check(p.returncode and not p.stdout, (case, 'did not collect', reader.name))
    if cache_rows:
        check(r.oid('cache@{1}') == saved, (case, 'wrong surviving receipt'))
        r.git(['update-ref', 'refs/heads/recovered', saved])
    r.git('fsck --strict --full --no-dangling')
    return after


def invalid(base, table, tool, seed):
    r = Repo(base, tool, {}, table, seed=seed)
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    before = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}
    count = 0
    for total, unreachable in [('invalid-date', EPOCH), (EPOCH, '4102444800')]:
        for action in (GC + ' --auto', QUERY, PACK, TASK, EXPIRE):
            p = r.run(command(total, unreachable, action), exe=tool)
            check(p.returncode == 128 and p.stderr and not p.stdout, (action, tool.name, p.returncode))
            check(before == {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()},
                  ('published before parsing GC limits', action))
            count += 1
    print('PASS GC limit preflight', tool.name, count, flush=True)


def compare(base, kind):
    data = fixture(base / 'seed', kind)
    table = kind.endswith('reftable')
    for index, tool in enumerate((GIT, FORI)):
        invalid(base / f'bad-{index}', table, tool, data[0])
    for case in CASES:
        expected = exercise(base / case / 'control', table, GIT, data, case)
        actual = exercise(base / case / 'candidate', table, FORI, data, case)
        check(expected == actual, (case, 'physical log mismatch'))
        print('PASS GC limits', kind, case, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), parser.parse_args().kind)
