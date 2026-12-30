"""Recheck GC retention after scheduling, foreground writes and worker handoff."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, build_trace, check, require_dynamic
from upkeep_cleanup import completed
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_expire import logs, prepare
from upkeep_linked import verify as verify_objects
from upkeep_operation_graph import conflict, operation
from upkeep_roots import inventory, state


DIRECT = 'gc --quiet --no-detach --auto'
TASK = 'maintenance run --quiet --no-detach --auto --task=gc'


def snapshot(r):
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    return names, receipts(r, GIT, names)


def packs(r):
    return {p: private_stamp(p) for p in r.packs.iterdir() if p.is_file()}


def clean(r):
    check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'left lock or PID')
    r.git('fsck --strict --full')


def normal(base, kind, tool, cmd):
    r = prepare(base, kind, tool, 'manual')
    before = logs(r)
    check(all(before.values()), 'empty original logs')
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not p.stderr and not p.stdout, (tool.name, cmd, p))
    expected = b'unlocked\n' if cmd == DIRECT else b'locked\nlocked\n'
    check((r.root / 'calls').read_bytes() == expected, 'wrong scheduling hook')
    check(not any(logs(r).values()) and len(list(r.packs.glob('*.idx'))) == 1, 'ordinary GC skipped')
    clean(r)
    return snapshot(r)


def hook_change(base, kind, cmd, marker, *, second=False):
    r = prepare(base, kind, FORI, 'manual')
    hook = r.dot / 'hooks/pre-auto-gc'
    calls = r.root / 'calls'
    root = r.dot / marker
    if marker == 'shallow':
        change = f'echo {r.oid("HEAD^")} >.git/shallow'
    elif marker.endswith('.promisor'):
        root = next(r.packs.glob('*.pack')).with_suffix('.promisor')
        change = f'echo >.git/objects/pack/{root.name}'
    else:
        change = f'mkdir .git/{marker}'
    if second:
        # Leave the foreground phase enabled but make expiry a no-op. A completed
        # foreground cut cannot be undone when the background hook fires.
        r.git('config gc.reflogExpire never')
        r.git('config gc.refs/heads/old.reflogExpire never')
        change = f'if test -f calls; then {change}; fi'
    hook.write_text('#!/bin/sh\nset -e\n' + change + '\n' +
                    'if test -f .git/objects/maintenance.lock; then echo locked; else echo unlocked; fi >>calls\n')
    before = packs(r), logs(r)
    refs = {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file() and
            p.relative_to(r.dot).parts[0] in ('refs', 'packed-refs', 'reftable')}
    saved = snapshot(r)
    p = r.run(cmd, exe=FORI)
    diagnostic = b'source pack changed' if marker.endswith('.promisor') else b'gc roots changed'
    check(p.returncode == 128 and diagnostic in p.stderr and root.exists(), (cmd, marker, p))
    if marker.endswith('.promisor'):
        check(root.read_bytes() == b'\n', 'changed peer marker')
        root.unlink()
    expected = b'unlocked\n' if cmd == DIRECT else b'locked\n' * (1 + second)
    check(calls.read_bytes() == expected, ('hook phase', cmd, marker))
    check((packs(r), logs(r)) == before, ('retired pack or expired log', marker))
    if not second:
        check(all(private_stamp(path) == stamp for path, stamp in refs.items()), 'packed refs before refusal')
    check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'left lock or PID')
    if root.is_dir():
        root.rmdir()
    elif marker == 'shallow':
        root.unlink()
    verify(r, *saved)
    hook.unlink()
    retry = r.run(cmd, exe=FORI)
    if '--detach' in cmd:
        completed(r, time.monotonic() + 15)
    check(not retry.returncode and not retry.stderr and len(list(r.packs.glob('*.idx'))) == 1,
          ('failed clean retry', retry))
    clean(r)
    print('PASS late hook', kind, marker, 'second' if second else 'first', cmd, flush=True)


def peer_rebase(base, kind, trace, cmd, gate, linked):
    r = prepare(base, kind, FORI, 'manual')
    r.trace = trace
    r.git('config gc.auto 0')
    original = set(packs(r))
    saved = []

    def stop():
        cwd, directory, head = conflict(r, linked)
        check(set(packs(r)) == original, 'pack inventory changed before stop')
        saved.append((cwd, directory, head, operation(directory), logs(r), state(r, cwd), inventory(r, cwd), packs(r)))

    # Force the peer to finish an actual conflicting rebase before GC resumes.
    status = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, receipt=stop,
                       success=(False, True))
    check(status == (128, 0) and not r.errors, ('missed late operation', cmd, gate, status, r.errors))
    (cwd, directory, head, files, expected, refs, objects, before), = saved
    check(operation(directory) == files and state(r, cwd) == refs, 'changed conflict state')
    check(logs(r) == expected, 'expired peer logs')
    check(packs(r) == before, 'retired peer packs')
    r.algorithm = kind.split('-')[0]
    verify_objects(r, objects, cwd)
    clean(r)
    r.git('rebase --abort', cwd=cwd)
    check(r.git('rev-parse HEAD', cwd=cwd) == head, 'lost pending tip')
    retry = r.run(cmd, exe=FORI)
    check(not retry.returncode and not retry.stderr and not any(logs(r).values()), ('failed retry', retry))
    clean(r)
    print('PASS late rebase', kind, gate, 'linked', linked, flush=True)


def late_cleanup(base, kind, trace):
    # Disable expiration so the final cleanup guard is exercised independently
    # of the prune walk. A pack publication cannot be rolled back at this point.
    r = prepare(base, kind, FORI, 'manual')
    r.trace = trace
    r.git('config gc.reflogExpire never')
    r.git('config gc.refs/heads/old.reflogExpire never')
    r.git('config gc.worktreePruneExpire now')
    r.git('worktree add --detach -q ../offline')
    (base / 'offline').rename(base / 'away')
    admin = r.dot / 'worktrees/offline'
    pending = r.dot / 'sequencer'
    stale = r.dot / 'rr-cache' / ('17' + '1' * (len(r.a) - 2)) / 'preimage'
    stale.parent.mkdir(parents=True)
    stale.write_bytes(b'old')
    for path in (stale, admin / 'index'):
        os.utime(path, (1000000000, 1000000000))
    before = private_stamp(stale), private_stamp(admin / 'index')
    saved = snapshot(r)
    cmd = 'gc --no-detach --quiet'
    status = r.overlap(cmd, 'after-link .idx', 'rev-parse HEAD', pause_candidate=True,
                       receipt=pending.mkdir, success=(False, True))
    check(status == (128, 0) and not r.errors and pending.is_dir(), ('continued cleanup', status, r.errors))
    check((private_stamp(stale), private_stamp(admin / 'index')) == before, 'removed stale state during operation')
    check(snapshot(r) == saved, 'changed linked refs, logs or objects')
    r.algorithm = kind.split('-')[0]
    verify_objects(r, saved[0].splitlines())
    clean(r)
    pending.rmdir()
    retry = r.run(cmd, exe=FORI)
    check(not retry.returncode and not admin.exists() and not stale.exists(), ('cleanup retry', retry))
    clean(r)
    print('PASS late cleanup', kind, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    kind = args.kind
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        for i, cmd in enumerate((DIRECT, TASK)):
            check(normal(base / f'git-{i}', kind, GIT, cmd) == normal(base / f'candidate-{i}', kind, FORI, cmd),
                  ('ordinary GC mismatch', cmd))
            print('PASS ordinary GC', kind, cmd, flush=True)
        if args.native:
            for i, (cmd, marker) in enumerate([
                (DIRECT, 'rebase-merge'), (TASK, 'rebase-apply'), (TASK + ' --task=pack-refs', 'sequencer'),
                (TASK + ' --task=commit-graph', 'shallow'), (DIRECT, 'pack.promisor'),
                (TASK.replace('--no-detach', '--detach'), 'sequencer'),
            ]):
                hook_change(base / f'hook-{i}', kind, cmd, marker)
            hook_change(base / 'background', kind, TASK, 'sequencer', second=True)
            trace = build_trace(base)
            require_dynamic(FORI, trace, base)
            late_cleanup(base / 'cleanup', kind, trace)
            peer_rebase(base / 'manual', kind, trace, 'gc --quiet --no-detach', 'after-rename gc.pid', False)
            peer_rebase(base / 'worker', kind, trace, 'maintenance run --quiet --no-detach --task=gc',
                        'after-rename gc.pid', True)
            if kind.endswith('files'):
                peer_rebase(base / 'refs', kind, trace, 'gc --quiet --no-detach', 'after-rename packed-refs', True)
