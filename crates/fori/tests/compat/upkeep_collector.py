"""Lose gc.pid at real phase boundaries and verify exactly which work completed."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_publication import generation
from upkeep_gc_state import stopped


GC = 'gc --no-detach'
MAINTENANCE = 'maintenance run --no-detach --task=gc --task=commit-graph'


def prepare(base, kind):
    r = Repo(base, GIT, {}, kind.endswith('reftable'), algorithm=kind.split('-')[0])
    r.git('config gc.reflogExpire all')
    r.git('config gc.reflogExpireUnreachable all')
    r.git('config gc.writeCommitGraph true')
    # Keep a second layer so pack-refs really replaces the manifest before expiry.
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    r.git('branch other')
    del r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
    if kind.endswith('reftable'):
        check(len((r.dot / 'reftable/tables.list').read_bytes().splitlines()) > 1, 'missing compaction pressure')
    for path in (r.dot / 'objects/tmp_abandoned', r.dot / 'gc.log'):
        path.write_bytes(b'old generation\n')
        os.utime(path, (1, 1))
    return r


def control(r, tool, names, expired):
    p = r.run(GC, exe=tool)
    check(p.returncode == 0, ('failed uncontested collection', tool.name, p.returncode))
    for name in ('objects/tmp_abandoned', 'gc.log', 'gc.pid'):
        check(not (r.dot / name).exists(), ('missed cleanup', name))
    check((r.dot / 'objects/info/commit-graph').is_file() and not locks(r), 'incomplete clean control')
    verify(r, names, expired)
    r.git('commit-graph verify')
    r.git('fsck --full --strict')
    print('PASS collector control', tool.name)


def change_pid(r, change):
    path = r.dot / 'gc.pid'
    saved = r.base / 'saved'
    data = private_stamp(path)[-1]
    check(data.split()[0].isdigit() and not saved.exists(), 'not a live collector marker')
    if change == 'edit':
        path.write_bytes(b'1 other-host\n')
    elif change == 'rewrite':
        before = path.stat()
        path.write_bytes(b'x' * len(data))
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
        check(path.stat().st_mtime_ns == before.st_mtime_ns, 'failed to restore PID mtime')
    elif change == 'alias':
        os.link(path, saved)
    elif change == 'replace':
        path.rename(saved)
        path.write_bytes(data)
    elif change == 'symlink':
        path.rename(saved)
        path.symlink_to(saved)
    elif change == 'remove':
        path.unlink()
    else:
        raise AssertionError(change)
    return {p: generation(p) if os.path.lexists(p) else None for p in (path, saved)}


def race(r, point, change, phase, names, original, expired, *, maintenance=False, blocked=False):
    old = r.dot / 'gc.log'
    temporary = r.dot / 'objects/tmp_abandoned'
    graph = r.dot / 'objects/info/commit-graph'
    blocker = graph.with_suffix('.lock')
    if blocked:
        blocker.write_bytes(b'graph writer')
    previous = private_stamp(old)
    stale = private_stamp(temporary)
    held = locks(r)
    peer = {}

    def intervene():
        check(private_stamp(old) == previous, 'diagnostic retired before collection completed')
        if phase == 'refs':
            listing = r.dot / 'reftable/tables.list'
            if listing.exists():
                check(len(listing.read_bytes().splitlines()) == 1, 'not the pack-refs publication')
            else:
                check(b'refs/heads/other' in (r.dot / 'packed-refs').read_bytes(), 'missing packed branch')
        if phase == 'close':
            draft = r.dot / 'gc.log.lock'
            check(draft.is_file() and bool(draft.stat().st_size) == blocked, 'wrong diagnostic before close')
        if maintenance:
            check((r.dot / 'objects/maintenance.lock').is_file(), 'missing outer lock')
        peer.update(change_pid(r, change))
        if phase == 'detach' and change == 'replace':
            draft = r.dot / 'gc.log.lock'
            draft.write_bytes(b'peer diagnostic')
            peer[draft] = generation(draft)

    if maintenance:
        status, other = r.overlap(MAINTENANCE, point, 'rev-parse HEAD', pause_candidate=True,
                                  receipt=intervene, success=(False, True))
        check(not other and not r.errors and b'gc.pid changed' in r.gated_stderr, 'missing collector failure')
    else:
        status, out, _ = stopped(r, r.trace, point, intervene)
        check(out == (b'' if phase in ('publish', 'refs', 'expiry', 'detach') else b'\x01'), ('wrong acknowledgement', phase))
    check(status == 128 and peer, ('accepted lost PID', point, change, status))
    for path, stamp in peer.items():
        check((generation(path) if os.path.lexists(path) else None) == stamp, ('changed peer', path.name))
    draft = r.dot / 'gc.log.lock'
    if draft in peer:
        held[draft] = private_stamp(draft)
    check(private_stamp(old) == previous and held == locks(r), 'changed diagnostic or left a lock')
    if phase in ('expiry', 'detach'):
        check(not list(r.packs.iterdir()), 'repacked before acknowledgement')
        verify(r, names, expired)
    elif phase in ('publish', 'refs'):
        check(not list(r.packs.iterdir()), 'repacked without ownership')
        verify(r, names, original)
    else:
        check(list(r.packs.glob('*.pack')), 'missed earlier repack')
        verify(r, names, expired)
    if phase == 'close':
        check(not temporary.exists() and graph.exists() != blocked, 'lost completed work')
    else:
        check(private_stamp(temporary) == stale and not graph.exists(), 'continued pruning or graph work')
    check(not (graph.parent / 'commit-graphs').exists(), 'ran later graph companion')
    r.git('fsck --full --strict')
    print('PASS collector boundary', phase, change, 'maintenance' if maintenance else 'direct',
          'diagnostic' if blocked else 'clean', flush=True)


def run(base, kind, native):
    seed = prepare(base / 'seed', kind)
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    original = receipts(seed, GIT, names)
    check(original[2], 'missing reflog pressure')
    expired = original[:2] + (b'', original[3])
    for i, tool in enumerate((GIT, FORI)):
        control(Repo(base / str(i), tool, {}, False, seed=seed), tool, names, expired)
    if not native:
        return
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    refs = 'reftable/tables.list' if kind.endswith('reftable') else 'packed-refs'

    def trial(phase, point, change, *, maintenance=False, blocked=False):
        root = base / f'{phase}-{change}-{maintenance}-{blocked}'
        log = root / 'events'
        env = dict(trace, OV_IO_LOG=str(log), OV_INDEX_CLOSE='1')
        r = Repo(root, FORI, env, False, seed=seed)
        log.touch()
        if phase == 'expiry':
            r.git('config gc.packRefs false')
        race(r, point, change, phase, names, original, expired, maintenance=maintenance, blocked=blocked)

    for change in ('alias', 'rewrite'):
        trial('publish', 'after-rename gc.pid', change)
    for change in ('edit', 'replace', 'symlink', 'remove', 'alias'):
        trial('refs', 'after-rename ' + refs, change)
    logs = 'reftable/tables.list' if kind.endswith('reftable') else 'logs/HEAD'
    trial('expiry', 'after-rename ' + logs, 'edit')
    for change in ('edit', 'replace'):
        trial('detach', 'after-create gc.log.lock', change)
    for change in ('edit', 'replace', 'remove'):
        for maintenance in (False, True):
            trial('repack', 'rename objects/info/packs', change, maintenance=maintenance)
    for blocked in (False, True):
        trial('close', 'index-close gc.log.lock', 'replace', blocked=blocked)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
