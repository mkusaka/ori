"""Stop cleanup inside maintenance to verify the detach boundary and lock lifetime."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify


RR = '--task=rerere-gc'
WT = '--task=worktree-prune'
PACK = '--task=pack-refs'
RUN = 'maintenance run --quiet '


def seed(base, kind, tool, trace):
    r = Repo(base, tool, trace, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    r.git('config maintenance.rerere-gc.auto 256')
    r.git('config gc.worktreePruneExpire now')
    stale = r.dot / 'rr-cache' / ('17' + '1' * (len(r.a) - 2)) / 'preimage'
    stale.parent.mkdir(parents=True)
    stale.write_bytes(b'unresolved')
    os.utime(stale, (1000000000, 1000000000))
    fresh = stale.parent / 'preimage.1'
    fresh.write_bytes(b'pending')
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\nif test -f .git/objects/maintenance.lock; then echo locked; else echo unlocked; fi >>calls\n'
                    'test ! -f veto\n')
    hook.chmod(0o755)
    return r, stale, fresh


def completed(r, deadline):
    while (r.dot / 'objects/maintenance.lock').exists():
        check(time.monotonic() < deadline, 'maintenance worker did not release lock')
        time.sleep(.01)


def boundary(base, kind, tool, trace, tasks, detach, auto):
    r, stale, fresh = seed(base, kind, tool, trace)
    # A removed registration takes its private HEAD log with it. Require the
    # exact original receipts from before adding that disposable checkout.
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    before = receipts(r, GIT, names)
    gone = r.dot / 'worktrees/gone'
    if WT in tasks:
        r.git('worktree add --detach -q ../gone')
        shutil.rmtree(base / 'gone')
        os.utime(gone / 'index', (1000000000, 1000000000))
    saved = private_stamp(fresh)
    hit, go, events = (base / name for name in ('hit', 'go', 'events'))
    # A cleanup-only worktree run has no MERGE_RR. Stop at outer release instead.
    op, path = ('after-create', 'MERGE_RR.lock') if RR in tasks else ('unlink', 'maintenance.lock')
    env = dict(r.env, **trace, OV_OP=op, OV_PATH=path, OV_HIT=str(hit), OV_GO=str(go), GIT_TRACE2_EVENT=str(events))
    cmd = RUN + ('--detach ' if detach else '--no-detach ') + ('--auto ' if auto else '') + ' '.join(tasks)
    deadline = time.monotonic() + 20
    with subprocess.Popen(argv(tool, cmd), cwd=r.root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        try:
            while not hit.exists():
                check(time.monotonic() < deadline and p.poll() in (None, 0), ('missed stop', tool.name, cmd, p.poll()))
                time.sleep(.01)
            if detach:
                check(p.wait(timeout=5) == 0, 'parent failed before cleanup')
            else:
                check(p.poll() is None, 'foreground command returned before cleanup')
            held = locks(r)
            check(r.dot / 'objects/maintenance.lock' in held, 'worker lost maintenance exclusion')
            if RR in tasks:
                check(r.dot / 'MERGE_RR.lock' in held and stale.exists(), 'missed rerere lock')
            if PACK in tasks and kind.endswith('files'):
                check((r.dot / 'packed-refs').exists(), 'foreground packing not complete at detach')
            if WT in tasks:
                pending = RR in tasks and tasks.index(RR) < tasks.index(WT)
                check(gone.exists() == pending, 'wrong cleanup order')
            other = r.run(RUN + '--no-detach ' + RR, exe=GIT)
            check(not other.returncode and locks(r) == held and stale.exists(), 'peer crossed worker lock')
        finally:
            go.touch()
        out, err = p.communicate(timeout=10)
    check(not p.returncode and not out and not err, (tool.name, cmd, p.returncode, out, err))
    completed(r, deadline)
    check(not locks(r) and not gone.exists(), 'unfinished cleanup')
    check(stale.exists() == (RR not in tasks) and private_stamp(fresh) == saved, 'wrong variant cleanup')
    calls = r.root / 'calls'
    check((calls.read_bytes() if calls.exists() else b'') == b'locked\n' * auto, 'wrong hook ownership')
    regions = [e['label'] for e in map(json.loads, events.read_text().splitlines())
               if e['event'] == 'region_enter' and e.get('category') in ('maintenance', 'maintenance foreground')]
    expected = (['pack-refs'] if PACK in tasks else []) + (['detach'] if detach else [])
    expected += [t.split('=')[1] for t in tasks if t != PACK]
    check(regions == expected, (tool.name, cmd, 'wrong order', regions, expected))
    verify(r, names, before)
    r.git('fsck --strict --full')
    return before


def skipped(base, kind, tool, trace, case):
    r, stale, fresh = seed(base, kind, tool, trace)
    if case == 'idle':
        r.git('config maintenance.rerere-gc.auto 257')
    elif case == 'veto':
        (r.root / 'veto').touch()
    else:
        peer = r.dot / ('objects/maintenance.lock' if case == 'outer' else 'MERGE_RR.lock')
        peer.write_bytes(b'peer')
    before = locks(r), private_stamp(stale), private_stamp(fresh)
    p = r.run(RUN + '--detach --auto ' + RR, exe=tool)
    check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p))
    if case != 'outer':
        completed(r, time.monotonic() + 15)
    check((locks(r), private_stamp(stale), private_stamp(fresh)) == before, (case, 'changed peer or cache'))
    calls = r.root / 'calls'
    check((calls.read_bytes() if calls.exists() else b'') == (b'locked\n' if case in ('veto', 'inner') else b''),
          (case, 'unexpected hook'))


def fetch_lifetime(base, kind, trace, detach):
    # A successful fetch can return with a geometric pack still being staged.
    r = Repo(base, FORI, trace, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    r.git('repack -ad')
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm remote')
    tip = r.git('-C ../source rev-parse HEAD').decode()
    hit, go = base / 'hit', base / 'go'
    env = dict(r.env, **trace, OV_OP='link', OV_PATH='.idx', OV_HIT=str(hit), OV_GO=str(go))
    cmd = ('-c maintenance.auto=true -c maintenance.strategy=geometric -c maintenance.geometric-repack.auto=-1 '
           f'-c maintenance.autoDetach={str(detach).lower()} fetch -q ../source main:refs/remotes/source/main')
    deadline = time.monotonic() + 20
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        try:
            while not hit.exists():
                check(time.monotonic() < deadline and p.poll() in (None, 0), ('missed index publication', p.poll()))
                time.sleep(.01)
            if detach:
                check(p.wait(timeout=5) == 0, 'fetch did not return at detach')
            else:
                check(p.poll() is None, 'synchronous fetch returned with a live pack writer')
            check(r.oid('refs/remotes/source/main') == tip, 'missing tip at index publication')
            check((r.dot / 'objects/maintenance.lock').exists() and any(r.packs.glob('tmp_fori_*')),
                  'missing maintenance writer or staging file')
        finally:
            go.touch()
        out, err = p.communicate(timeout=10)
    check(not p.returncode and not out and not err, ('fetch', p.returncode, out, err))
    # A synchronous caller must be able to inspect or remove the fixture immediately.
    if detach:
        completed(r, deadline)
    check(not locks(r) and not list(r.dot.rglob('tmp_fori_*')), 'unfinished pack publication')
    check(r.oid('refs/remotes/source/main') == tip, 'lost fetch receipt')
    check((r.packs / 'multi-pack-index').exists(), 'missing geometric MIDX')
    r.git('multi-pack-index verify')
    r.git('fsck --strict --full')
    print('PASS fetch lifetime', kind, 'detach', detach, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='also stop the native fetch pack writer')
    args = parser.parse_args()
    kind = args.kind
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base)
        for tool in (GIT, FORI):
            require_dynamic(tool, trace, base)
        for i, (tasks, detach, auto) in enumerate([
            ([RR], False, False), ([RR], True, False), ([RR], True, True),
            ([WT], False, False), ([WT], True, False), ([WT], True, True),
            ([RR, WT], True, False), ([WT, RR], True, True), ([RR, PACK], True, False),
        ]):
            left = boundary(base / f'control-{i}', kind, GIT, trace, tasks, detach, auto)
            right = boundary(base / f'candidate-{i}', kind, FORI, trace, tasks, detach, auto)
            check(left == right, ('different receipts', tasks))
            print('PASS cleanup', kind, tasks, 'detach', detach, 'auto', auto, flush=True)
        for case in ('idle', 'veto', 'outer', 'inner'):
            skipped(base / (case + '-control'), kind, GIT, trace, case)
            skipped(base / (case + '-candidate'), kind, FORI, trace, case)
            print('PASS cleanup', kind, case, flush=True)
        if args.native:
            for detach in (False, True):
                fetch_lifetime(base / f'fetch-{detach}', kind, trace, detach)
