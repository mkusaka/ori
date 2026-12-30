"""Check that GC plans and writes agree on whether to expire reflog-only roots."""
import argparse
import json
from itertools import permutations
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
    check_objects(r, fixture_data, case, cache_rows, collects)
    return after


def check_objects(r, fixture_data, case, cache_rows, collects, *, protected=False):
    seed, saved, control = fixture_data
    for oid, keep in [(saved, bool(cache_rows) or not collects), (control, protected or not collects)]:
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


def companion(base, table, tool, data, order, mode):
    seed, saved, control = data
    r = Repo(base, tool, {}, table, seed=seed)
    sources = packed(r, saved, control)
    r.git('config gc.HEAD.reflogExpire all')
    r.git('config gc.packRefs false')
    limit = {'disabled': 0, 'forced': -1, 'below': 4, 'append': 4}.get(mode, 3)
    r.git(f'config maintenance.reflog-expire.auto {limit}')
    action = 'maintenance run --quiet --no-detach --auto ' + ' '.join('--task=' + t for t in order)
    args = command(EPOCH, EPOCH, action)
    query = command(EPOCH, EPOCH, 'maintenance is-needed --auto --task=reflog-expire')
    before = rows(r, table)
    refs = r.git('show-ref')
    case = (order, mode, tool.name)
    due = mode not in ('disabled', 'below', 'append')
    q = r.run(query, exe=tool)
    check(q.returncode == int(not due) and not q.stdout and not q.stderr, (case, 'wrong pressure'))
    check(rows(r, table) == before, (case, 'query edited logs'))
    # Only the deferred condition is sensitive to changes from the scheduling hook.
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    edit = {
        'remove': 'git reflog expire --expire=all HEAD',
        'protect': 'git reflog expire --expire=all HEAD\n'
                   f'git reflog write refs/heads/main {control} "$(git rev-parse HEAD)" peer',
        'append': 'id=$(git rev-parse HEAD)\ngit reflog write HEAD "$id" "$id" extra',
        'veto': 'exit 1',
    }.get(mode, ':')
    hook.write_text('#!/bin/sh\nset -e\ntest -f .git/objects/maintenance.lock\n'
                    'if test -f calls; then echo background >>calls; exit 0; fi\n'
                    'echo foreground >calls\n' + edit + '\n')
    hook.chmod(0o755)
    held = mode == 'held'
    if held:
        (r.dot / 'objects/maintenance.lock').write_bytes(b'peer')
    if mode == 'busy':
        (r.dot / 'gc.pid').write_bytes(b'1 other-host')
    peer = locks(r), private_stamp(r.dot / 'gc.pid', optional=True)
    trace = base / 'events'
    r.env['GIT_TRACE2_EVENT'] = str(trace)
    p = r.run(args, exe=tool)
    del r.env['GIT_TRACE2_EVENT']
    check(not p.returncode and not p.stdout and not p.stderr, (case, 'status', p.returncode))
    check(peer == (locks(r), private_stamp(r.dot / 'gc.pid', optional=True)), (case, 'peer changed'))
    check(refs == r.git('show-ref'), (case, 'ref changed'))
    ran = mode not in ('held', 'veto')
    withdrawn = mode in ('remove', 'protect')
    cut = ran and not withdrawn and mode not in ('below', 'disabled')
    collects = ran and mode != 'busy'
    calls = r.root / 'calls'
    expected = b'' if held else b'foreground\n' + b'background\n' * ran
    check((calls.read_bytes() if calls.exists() else b'') == expected, (case, 'hook order'))
    regions = [(e['category'], e['label']) for e in map(json.loads, trace.read_text().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
    foreground = [label for category, label in regions if category == 'maintenance foreground']
    check(foreground == [t for t in order if t in foreground], (case, 'foreground order'))
    check(foreground.count('reflog-expire') == int(cut) and foreground.count('gc') == int(ran),
          (case, 'wrong foreground selection', foreground))
    check(regions.count(('maintenance', 'gc')) == int(ran), (case, 'background selection'))
    remaining = sources.intersection(r.packs.glob('*.idx'))
    check(remaining == (set() if collects else sources), (case, 'wrong pack retirement'))
    after = rows(r, table)
    if not cut and not withdrawn:
        check(after == before, (case, 'unexpected physical log change'))
    check(len(r.git('reflog show cache').splitlines()) == (0 if cut else 2), (case, 'cache rows'))
    protected = mode == 'protect'
    check(len(r.git('reflog show main').splitlines()) == 3 + protected, (case, 'main rows'))
    if withdrawn or mode == 'append':
        check(r.run(query, exe=tool).returncode == 1, (case, 'HEAD still due'))
    check_objects(r, data, case, not cut, collects, protected=protected)
    return after, regions


def companions(base, kind, data):
    table = kind.endswith('reftable')
    first = ('reflog-expire', 'gc')
    last = first[::-1]
    cases = [(order, 'threshold') for order in permutations((*first, 'pack-refs'))]
    cases += [(order, mode) for order in (first, last)
              for mode in ('threshold', 'forced', 'disabled', 'below', 'veto', 'held', 'busy')]
    cases += [(last, 'remove'), (last, 'append'), (last, 'protect')]
    for i, (order, mode) in enumerate(cases):
        expected = companion(base / f'git-{i}', table, GIT, data, order, mode)
        actual = companion(base / f'candidate-{i}', table, FORI, data, order, mode)
        check(expected == actual, (kind, order, mode, 'physical logs or task trace differ'))
        print('PASS automatic GC limits', kind, *order, mode, flush=True)


def blocked(base, table, data, first):
    seed, saved, control = data
    r = Repo(base, FORI, {}, table, seed=seed)
    packed(r, saved, control)
    r.git('config gc.packRefs false')
    r.git('config maintenance.reflog-expire.auto -1')
    action = EXPIRE + ' --task=gc' if first else TASK + ' --task=reflog-expire'
    args = command(EPOCH, EPOCH, action + ' --auto')
    lock = r.dot / ('reftable/tables.list.lock' if table else 'refs/heads/cache.lock')
    before = rows(r, table)[b'refs/heads/cache']
    lock.write_bytes(b'other writer')
    peer = locks(r)

    def packs():
        return {p: private_stamp(p) for p in r.packs.iterdir() if p.is_file()}

    original = packs()
    p = r.run(args, exe=FORI)
    check(p.returncode == 1 and b"task 'reflog-expire' failed" in p.stderr, ('expiry lock', p.returncode))
    check(locks(r) == peer and not (r.dot / 'gc.pid').exists(), 'changed peer or leaked collector')
    check(original == packs(), 'used unconfirmed cut')
    check(r.oid('cache@{1}') == saved, 'unreadable protected receipt')
    for oid in (saved, control):
        expected = seed.run(['cat-file', 'commit', oid]).stdout
        for reader in (GIT, FORI):
            p = r.run(['cat-file', 'commit', oid], exe=reader)
            check(not p.returncode and p.stdout and p.stdout == expected, 'changed packed object')
    check(locks(r) == peer, 'peer changed before release')
    lock.unlink()
    check(before == rows(r, table)[b'refs/heads/cache'], 'changed locked reflog')
    p = r.run(args, exe=FORI)
    check(not p.returncode and not locks(r) and not r.git('reflog show cache'), 'failed expiry retry')
    check_objects(r, data, 'retry', False, True)
    print('PASS automatic GC blocked expiry', 'first' if first else 'last', flush=True)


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


def compare(base, kind, native):
    data = fixture(base / 'seed', kind)
    table = kind.endswith('reftable')
    for index, tool in enumerate((GIT, FORI)):
        invalid(base / f'bad-{index}', table, tool, data[0])
    for case in CASES:
        expected = exercise(base / case / 'control', table, GIT, data, case)
        actual = exercise(base / case / 'candidate', table, FORI, data, case)
        check(expected == actual, (case, 'physical log mismatch'))
        print('PASS GC limits', kind, case, flush=True)
    companions(base / 'companions', kind, data)
    if native:
        for first in (True, False):
            blocked(base / f'blocked-{first}', table, data, first)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='also check failed expiry before collection')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
