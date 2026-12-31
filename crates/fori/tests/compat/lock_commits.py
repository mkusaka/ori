"""Reject a changed direct-commit lock before it replaces a usable output."""
import errno
import os
from pathlib import Path

from index_preimages import trace_close
from io_errors import physical_tree, records
from marker_reservations import generation
from overlap import FORI, GIT, Repo, check
from writers import prepare


OUTPUT = {
    'stash-drop': '.git/logs/refs/stash',
    'bundle': 'out/head.bundle',
    'fast-export': 'out/marks',
    'graph': '.git/objects/info/commit-graph',
}


def setup(r, case):
    if case == 'graph':
        command = 'commit-graph write --reachable'
        r.git(command)
        r.commit('extra')
        return command, b''
    command, data = prepare(r, case)
    if case in ('bundle', 'fast-export'):
        r.git(command, data)
        r.commit('extra')
    return command, data


def clean(r, case):
    command, data = setup(r, case)
    result = r.run(command, data, exe=r.exe)
    check(not result.returncode and not result.stderr, (command, result))
    target = r.root/OUTPUT[case]
    check(not Path(str(target)+'.lock').exists(), ('stranded lock', command))
    if case == 'stash-drop':
        check(r.git('reflog show --format=%H stash') == r.older == r.git('rev-parse refs/stash'), 'wrong stash')
    elif case == 'bundle':
        r.git('bundle verify out/head.bundle')
        return result.stdout, r.git('bundle list-heads out/head.bundle')
    elif case == 'graph':
        r.git('commit-graph verify')
    return result.stdout, target.read_bytes()


def dispute(r, case, change, reference):
    command, data = setup(r, case)
    output = OUTPUT[case]
    target, lock = r.root/output, r.root/(output+'.lock')
    saved = r.base/'saved'
    original = physical_tree(r.root)
    history = r.git('stash list --format=%H')
    if case == 'stash-drop':
        check(history.splitlines() == [r.git('rev-parse refs/stash'), r.older], 'missing original stash entries')
    before = generation(target)
    trace_close(r)
    hit = r.base/'injected'
    error = {'eio': errno.EIO, 'enospc': errno.ENOSPC}.get(change)
    if error:
        r.trace = dict(r.trace, OV_IO_OP='close', OV_IO_LEAF=str(lock), OV_IO_NTH='1',
                       OV_IO_HIT=str(hit), OV_IO_ERR=str(error))
    expected = {}

    def intervene():
        draft = lock.read_bytes()
        check(generation(target) == before and lock.stat().st_nlink == 1 and draft != before[-1],
              ('wrong close boundary', case))
        if case == 'bundle':
            check(r.git('bundle list-heads '+output+'.lock') == reference[1], 'wrong bundle draft')
        else:
            check(draft == reference[1], ('wrong draft', case))
        if change == 'alias':
            os.link(lock, saved)
        elif change == 'replace':
            lock.rename(saved)
            lock.write_bytes(b'peer replacement\n')
        elif change == 'mode':
            lock.chmod(lock.stat().st_mode ^ 0o100)
        else:
            if case == 'graph':
                lock.chmod(0o600)  # Finished graph drafts are read-only.
            lock.write_bytes(b'peer edit\n')
        expected[lock] = generation(lock)
        if saved.exists():
            expected[saved] = generation(saved)

    result = r.overlap(command, 'index-close /'+output+'.lock', '--version', pause_candidate=True,
                       stdin=data, receipt=intervene, success=(False, True), expected_status=128,
                       expected_stdout=reference[0] if case == 'fast-export' else b'')
    check(result == (128, 0) and not r.errors, (case, change, result, r.errors, r.gated_stderr))
    check(generation(target) == before and all(generation(p) == image for p, image in expected.items()),
          ('changed target or peer', case, change))
    current = physical_tree(r.root)
    del current[lock.relative_to(r.root)]
    check(current == original, ('changed repository', case, change, [p for p in current.keys() | original.keys()
                                                                   if current.get(p) != original.get(p)]))
    check(r.git('stash list --format=%H') == history, ('changed stash history', case, change))
    if case == 'graph':
        r.git('commit-graph verify')
    elif case == 'bundle':
        r.git('bundle verify '+output)
        check(r.git('bundle list-heads '+output) == r.b.encode()+b' refs/heads/main', 'lost prior bundle')
    events = list(records(r.base/'events', r.root))
    close = ('close', output+'.lock')
    check(events.count(close) == 1 and not any(op in ('rename', 'link') for op, _ in events)
          and hit.is_dir() == bool(error), ('wrong publication trace', case, change, events))
    if error:
        check(events == [close] and b'cannot close' in r.gated_stderr
              and os.strerror(error).encode() in r.gated_stderr, ('missing close failure', r.gated_stderr))
    else:
        check(b'cannot check draft' in r.gated_stderr, ('missing draft refusal', r.gated_stderr))
    check(os.fsencode(lock) in r.gated_stderr and b'leaving it in place' in r.gated_stderr, r.gated_stderr)
    r.git('fsck --full --strict')


def check_lock_commits(base, trace):
    seed = Repo(base/'seed', GIT, {}, False, algorithm='sha1')
    for case in OUTPUT:
        root = base/case
        reference = clean(Repo(root/'git', GIT, trace, False, seed=seed), case)
        if FORI == GIT:
            continue
        check(clean(Repo(root/'native', FORI, trace, False, seed=seed), case) == reference, ('clean output', case))
        for change in ('edit', 'alias', 'replace', 'mode', 'eio', 'enospc'):
            dispute(Repo(root/change, FORI, trace, False, seed=seed), case, change, reference)
    if FORI != GIT:
        print('PASS direct lock commits clean 4 disputed 16 close 8', flush=True)
