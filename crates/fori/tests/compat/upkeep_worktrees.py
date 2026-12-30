"""Compare automatic worktree-prune scheduling separately from authority to remove entries."""
import argparse
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import private_stamp


TASK = '--auto --task=worktree-prune'


def inventory(admin):
    return {p: private_stamp(p) for p in admin.rglob('*') if p.is_file()}


def compare(base, kind, native):
    r = Repo(base, GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    admin = r.dot / 'worktrees'
    outer = r.dot / 'objects/maintenance.lock'
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\n'
                    'test -f .git/objects/maintenance.lock || exit 2\n'
                    'echo scheduled >>calls\n'
                    'if test -f protect; then echo peer >.git/worktrees/stale/locked; fi\n'
                    'test ! -f veto\n')
    hook.chmod(0o755)
    calls = r.root / 'calls'
    veto = r.root / 'veto'
    trace = base / 'trace'

    def probe(label, limit, due, *, expiry='3.months.ago', allow=False, busy=False):
        config = f'-c maintenance.worktree-prune.auto={limit} -c gc.worktreePruneExpire={expiry}'
        if allow:
            veto.unlink(missing_ok=True)
        else:
            veto.touch()
        if busy:
            outer.write_bytes(b'peer')
        held = private_stamp(outer, optional=True)
        before = inventory(admin)
        for tool in (GIT, FORI):
            calls.unlink(missing_ok=True)
            query = r.run(f'{config} maintenance is-needed {TASK}', exe=tool)
            check((query.returncode, query.stdout, query.stderr) == (int(not due), b'', b''),
                  (label, tool.name, query))
            check(not calls.exists() and inventory(admin) == before, (label, 'query side effects'))
            trace.unlink(missing_ok=True)
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            result = r.run(f'{config} maintenance run --no-detach {TASK}', exe=tool)
            del r.env['GIT_TRACE2_EVENT']
            check(not result.returncode and not result.stdout and not result.stderr, (label, tool.name, result))
            scheduled = due and not busy
            check((calls.read_bytes() if calls.exists() else b'') == (b'scheduled\n' if scheduled else b''),
                  (label, tool.name, 'hook outside lock, missed or repeated'))
            events = map(json.loads, trace.read_text().splitlines()) if trace.exists() else []
            tasks = [e['label'] for e in events if e.get('event') == 'region_enter' and e.get('category') == 'maintenance']
            check(tasks == (['worktree-prune'] if scheduled and allow else []), (label, tool.name, tasks))
            check(private_stamp(outer, optional=True) == held and inventory(admin) == before, (label, 'peer changed'))
        if busy:
            outer.unlink()
        print('PASS worktree threshold', kind, label, int(due), flush=True)

    probe('forced-empty', -1, True, expiry='never', allow=True)
    probe('empty', 1, False, allow=True)
    admin.mkdir(exist_ok=True)
    (admin / 'abc').write_bytes(b'not a registration')
    probe('file', 1, True)
    (admin / 'missing').mkdir()
    (admin / 'blank').mkdir()
    (admin / 'blank/gitdir').write_bytes(b'\r\n')
    (admin / 'held').mkdir()
    (admin / 'held/locked').write_bytes(b'busy')
    probe('disabled', 0, False, allow=True)
    probe('below', 4, False, allow=True)
    probe('exact', 3, True)
    probe('never', 3, True, expiry='never')
    probe('outer-lock', 3, True, busy=True, allow=True)
    if native:
        # A scheduling signal alone must not authorize removal of foreign files.
        before = inventory(admin)
        veto.unlink(missing_ok=True)
        calls.unlink(missing_ok=True)
        result = r.run('maintenance run --no-detach ' + TASK, exe=FORI)
        check(not result.returncode and calls.read_bytes() == b'scheduled\n', result)
        check(inventory(admin) == before and (admin / 'missing').is_dir(), 'removed unverified registration')
        print('PASS native worktree debris retained', kind, flush=True)
    for name in ('abc', 'blank/gitdir', 'held/locked'):
        (admin / name).unlink()
    for name in ('blank', 'missing', 'held'):
        (admin / name).rmdir()
    if native:
        unsafe = admin / 'special'
        unsafe.mkdir()
        link = unsafe / 'gitdir'
        calls.unlink(missing_ok=True)
        for create in (lambda: os.mkfifo(link), lambda: link.symlink_to(r.dot / 'HEAD')):
            create()
            stamp = link.lstat()
            lookup = r.run('maintenance is-needed ' + TASK, exe=FORI)
            check(lookup.returncode == 128 and not calls.exists(), ('unsafe backlink', lookup))
            check(os.path.samestat(stamp, link.lstat()), 'changed special file')
            link.unlink()
        unsafe.rmdir()
        print('PASS native special backlinks refused', kind, flush=True)
    r.git('worktree add --detach -q ../live')
    r.git('worktree add --detach -q --relative-paths ../stale')
    stale = admin / 'stale'
    check(not Path((stale / 'gitdir').read_text().strip()).is_absolute(), 'expected relative backlink')
    probe('live', 1, False, expiry='now')
    (base / 'stale').rename(base / 'offline')
    probe('recent', 1, False, expiry='1.week.ago')
    probe('now', 1, True, expiry='now')
    os.utime(stale / 'index', (1000000000, 1000000000))
    probe('old', 1, True)
    probe('old-never', 1, False, expiry='never')
    (admin / 'extra').touch()
    probe('mixed', 2, True)
    (admin / 'extra').unlink()
    (stale / 'index').rename(base / 'saved-index')
    probe('no-index', 1, True, expiry='never')
    if native:
        before = inventory(admin)
        veto.unlink(missing_ok=True)
        calls.unlink(missing_ok=True)
        p = r.run('-c gc.worktreePruneExpire=never maintenance run --no-detach ' + TASK, exe=FORI)
        check(not p.returncode and calls.read_bytes() == b'scheduled\n' and inventory(admin) == before,
              ('zero cutoff must not remove an indexless checkout', p))
    (base / 'saved-index').rename(stale / 'index')
    (stale / 'locked').touch()
    probe('locked', 1, False, expiry='now', allow=True)
    (stale / 'locked').unlink()
    veto.unlink(missing_ok=True)
    if native and kind.endswith('reftable'):
        # A real removal must still preflight every linked ref store.
        broken = admin / 'broken'
        broken.mkdir()
        before = inventory(admin)
        for flag in ('--no-detach', '--detach'):
            p = r.run(f'maintenance run {flag} ' + TASK, exe=FORI)
            check(p.returncode == 128 and b'reftable stack' in p.stderr and b'broken' in p.stderr,
                  ('missed invalid peer store', flag, p))
            check(inventory(admin) == before and broken.is_dir() and not outer.exists(), 'partial prune')
        broken.rmdir()
        print('PASS native reftable preflight retained', kind, flush=True)
    (r.root / 'protect').touch()
    before = inventory(admin)
    for tool in (GIT, FORI):
        calls.unlink(missing_ok=True)
        result = r.run('maintenance run --no-detach ' + TASK, exe=tool)
        check(not result.returncode and calls.read_bytes() == b'scheduled\n', (tool.name, result))
        check((stale / 'locked').read_bytes() == b'peer\n', 'lost late worktree lock')
        (stale / 'locked').unlink()
        check(inventory(admin) == before and not outer.exists(), 'pruned after peer lock')
    (base / 'offline').rename(base / 'stale')
    check(r.git('-C ../stale rev-parse HEAD') == r.git('-C ../live rev-parse HEAD'), 'lost checkout')
    print('PASS worktree late lock and reconnect', kind, flush=True)
    (r.root / 'protect').unlink()
    before = inventory(admin)
    for i, tool in enumerate((GIT, FORI)):
        r.git('worktree add -q --detach ../gone')
        gone = admin / 'gone'
        os.utime(gone / 'index', (1000000000, 1000000000))
        (base / 'gone').rename(base / f'offline-{i}')
        calls.unlink(missing_ok=True)
        result = r.run('maintenance run --no-detach ' + TASK, exe=tool)
        check(not result.returncode and calls.read_bytes() == b'scheduled\n' and not gone.exists(),
              ('stale checkout not pruned', tool.name, result))
        check(inventory(admin) == before and not outer.exists(), 'changed sibling registration')
    r.git('fsck --strict --full')
    print('PASS worktree stale removal', kind, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true', help='also check conservative native cleanup without a veto')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
