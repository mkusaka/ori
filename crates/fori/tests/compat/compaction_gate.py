"""Match automatic compaction failures to an independently published, unmerged stack."""
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
import retry_tables as tables
import writers
from overlap import FORI, GIT, Repo, argv, check


ROOT = '.git/reftable/'
LIST = ROOT + 'tables.list'
LOCK = LIST + '.lock'
OLD = ROOT + '0x000000000001-0x000000000003-#.ref'
NEW = ROOT + '0x000000000004-0x000000000004-#.ref'
MERGED = ROOT + '0x000000000001-0x000000000004-#.ref'


def schedule(events, git):
    # Append ends with the first manifest rename. Do not pair by ordinal across clients:
    # Git installs tables by rename, and writes the list in a different number of calls.
    if git:
        new, merged = (p.removesuffix('.ref') + '.temp' for p in (NEW, MERGED))
        append = [('write', new)]*3 + [('close', new), ('rename', NEW),
                                       ('write', LOCK), ('close', LOCK), ('rename', LIST)]
        late = [('close', NEW+'.lock'), ('close', OLD+'.lock'), ('close', LOCK)]
        late += [('write', merged)]*3 + [('close', merged), ('rename', MERGED),
                                         ('write', LOCK), ('close', LOCK), ('rename', LIST)]
        check([event[::2] for event in events] == append + late, ('Git compaction trace', events))
        for i, (op, nth, path) in enumerate(events):
            expected = 1 if path.endswith('.ref.lock') else 1 + sum(e[0] == op for e in events[:i])
            check(nth == expected, ('shifted Git compaction target', events[i]))
    else:
        tmp = ROOT+'tmp'
        append = [('write', tmp)] + [('write', LOCK)]*3 + [('close', LOCK), ('close', tmp),
                                                           ('link', NEW), ('rename', LIST)]
        late = tables.final_compaction('update-ref', events)
        check([e[::2] for e in events[:len(append)]] == append and set(events[len(append):]) == late
              and len(events) == len(append) + len(late), ('native compaction trace', events))
    return events[len(append)-1], events[len(append):]


def command(r):
    return f'update-ref -m moved refs/heads/main {r.a} {r.b}'


def image(r, algorithm):
    writers.check_locks(r)
    writers.check_listed_tables(r)
    return writers.retry_state(r, algorithm)


def exact(actual, expected, site):
    changed = sorted(k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k))
    check(not changed, ('wrong compaction image', site, changed))


def pending(r, algorithm, initial):
    # Contend on an input, not the list: Git can append but cannot compact the pair.
    folder = r.dot / 'reftable'
    name, = (folder / 'tables.list').read_text().splitlines()
    lock = folder / (name + '.lock')
    lock.write_bytes(b'peer')
    ino = lock.stat().st_ino
    result = r.run(command(r), exe=r.exe)
    check(not result.returncode and not result.stdout and not result.stderr, result)
    check(lock.stat().st_ino == ino and lock.read_bytes() == b'peer', 'compactor touched input lock')
    lock.unlink()
    actual = image(r, algorithm)
    old, delta = tables.parts(actual)
    check(tables.parts(initial) == [old] and old['range'] == (1, 3), 'changed base')
    main = b'refs/heads/main'
    log = (r.b, r.a, *old['log', main, 3][2:-1], b'moved\n')
    expected = {'version': old['version'], 'width': old['width'], 'range': (4, 4),
                ('ref', main): (0, 1, (r.a,)), ('log', b'HEAD', 4): log, ('log', main, 4): log}
    check(delta == expected and r.oid() == r.oid('main') == r.a and r.git('symbolic-ref HEAD') == main, delta)
    refs = {b'HEAD': (main, r.a.encode(), b''), main: (b'', r.a.encode(), b'')}
    exact(actual, initial | tables.assemble(initial, [old, expected]) | {'references': refs}, 'append')
    return actual


def recover(r, algorithm, clean):
    # The failed transaction is visible. Only maintenance may run, never another update-ref.
    result = r.run('pack-refs --auto', exe=r.exe)
    check(not result.returncode and not result.stdout and not result.stderr, result)
    exact(image(r, algorithm), clean, 'maintenance')
    r.git('fsck --full --strict')


def trial(r, algorithm, site, full, expected, clean):
    p, events = io_errors.run(r.trace, r.base, r.root, argv(r.exe, command(r)), r.env, b'', site,
                              'update-ref', full=full)
    if site is None:
        check(not p.returncode and not p.stdout and not p.stderr, p)
        return image(r, algorithm), schedule(events, r.exe == GIT)
    check(p.returncode == 128 and not p.stdout and b'fatal: ' in p.stderr, (site, p))
    if r.exe == GIT:
        check(b'reftable: transaction failure:' in p.stderr, (site, p.stderr))
    else:
        check(os.strerror(site[3]).encode() in p.stderr, (site, p.stderr))
        if clean is not None:
            tables.compaction_diagnostic(p, 'update-ref', site)
        else:
            check(b'was published' not in p.stderr and b'pack-refs --auto' not in p.stderr, p.stderr)
    exact(image(r, algorithm), expected, site)
    if clean is not None:
        recover(r, algorithm, clean)


def check_compaction(base, trace, algorithm):
    seed = Repo(base / 'seed', GIT, {}, True, algorithm=algorithm)
    seed.git('pack-refs --all')
    # Rebuild without cached worktree stats: a copy must not depend on clock resolution.
    seed.git('read-tree --empty')
    seed.git('read-tree HEAD')
    initial = image(seed, algorithm)
    for tool in dict.fromkeys((GIT, FORI)):
        def repo(name):
            return Repo(base / tool.name / name, tool, trace, True, seed=seed)
        blocked = repo('contention')
        split = pending(blocked, algorithm, initial)
        clean, (append, late) = trial(repo('clean'), algorithm, None, False, None, None)
        check([t['range'] for t in tables.parts(clean)] == [(1, 4)], 'missing compacted base')
        if tool == GIT:
            oracle, merged = split, clean
        else:
            exact(split, oracle, 'contended append')
            exact(clean, merged, 'clean compaction')
        recover(blocked, algorithm, clean)
        for error in io_errors.ERRORS:
            trial(repo(f'early-{error}'), algorithm, (*append, error), False, initial, None)
        checks = 0
        for target in late:
            errors = [(e, False) for e in io_errors.ERRORS]
            if target[0] == 'write':
                errors.append((errno.ENOSPC, True))
            for error, full in errors:
                with TemporaryDirectory(dir=base) as tmp:
                    r = Repo(Path(tmp), tool, trace, True, seed=seed)
                    trial(r, algorithm, (*target, error), full, oracle, merged)
                checks += 1
        check(checks == (26 if tool == GIT else 23), checks)
        print('PASS compaction boundary', algorithm, 'Git' if tool == GIT else 'native',
              'early 2 contention 1 late', checks, 'exact [1-3,4] maintenance [1-4]', flush=True)
