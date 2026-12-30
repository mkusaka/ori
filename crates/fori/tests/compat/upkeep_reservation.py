"""Check that losing the outer maintenance lock stops later work, not just cleanup."""
import argparse
import errno
import os
import signal
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import private_stamp, receipts, verify
from upkeep_gc_publication import generation
from upkeep_gc_then_graph import fixture


RUN = 'maintenance run --quiet --no-detach '
LOCK = 'objects/maintenance.lock'
EXPIRE = '--task=reflog-expire'
GC = '--task=gc'
GRAPH = '--task=commit-graph'


def copy(base, seed, tool=FORI, trace=None):
    r = Repo(base, tool, trace or {}, False, seed=seed)
    r.env['GIT_CONFIG_COUNT'] = '0'
    return r


def sources(r):
    return {p: private_stamp(p) for p in r.packs.iterdir() if p.is_file()}


def interfere(r, change):
    path = r.dot / LOCK
    check(private_stamp(path)[-1] == b'', 'missing private maintenance lock')
    saved = r.base / 'saved'
    if change == 'replace':
        path.rename(saved)
        path.touch()
    elif change == 'edit':
        path.write_bytes(b'other writer\n')
    elif change == 'link':
        os.link(path, saved)
    elif change == 'symlink':
        path.rename(saved)
        path.symlink_to(saved)
    elif change == 'remove':
        path.unlink()
    elif change == 'retime':
        os.utime(path, (1, 1))
    else:
        raise AssertionError(change)
    return {p: generation(p) if os.path.lexists(p) else None for p in (path, saved)}


def intact(r, peer, packs, names, expected):
    check(peer, 'missed lock intervention')
    for p, stamp in peer.items():
        check((generation(p) if os.path.lexists(p) else None) == stamp, ('changed peer file', p.name))
    check(set(r.dot.rglob('*.lock')) == {p for p, stamp in peer.items() if stamp and p.name == 'maintenance.lock'},
          'wrong remaining locks')
    check(sources(r) == packs and not (r.dot / 'gc.pid').exists(), 'competing collection')
    check(not list((r.dot / 'objects/info').glob('commit-graph*')), 'unexpected graph task')
    verify(r, names, expected)
    r.git('fsck --full --strict')


def hook(r, stop, veto=False):
    path = r.dot / 'hooks/pre-auto-gc'
    path.parent.mkdir(exist_ok=True)
    path.write_text('#!/bin/sh\nset -e\ntest -f .git/objects/maintenance.lock\n'
                    'echo locked >>../calls\n'
                    f'if test "$(wc -l <../calls)" -eq {stop}; then\n'
                    '  mkdir ../hit\n  n=0\n  while test ! -f ../go; do\n'
                    '    n=$((n+1)); test "$n" -lt 1500 || exit 2; sleep .02\n  done\nfi\n'
                    + ('exit 1\n' if veto else 'exit 0\n'))
    path.chmod(0o755)


def ordinary(base, seed, tool, names, initial, veto):
    r = copy(base, seed, tool)
    hook(r, 0, veto)
    p = r.run(RUN + '--auto ' + EXPIRE, exe=tool)
    check(not p.returncode and (base / 'calls').read_bytes() == b'locked\n', 'wrong scheduling hook')
    check(not (r.dot / LOCK).exists(), 'normal maintenance left a reservation')
    verify(r, names, initial if veto else initial[:2] + (b'', initial[3]))
    r.git('fsck --full --strict')
    print('PASS maintenance control', tool.name, 'veto' if veto else 'expire')


def at_hook(base, seed, task, change, stop, names, initial, *, veto=False, detach=False):
    r = copy(base, seed)
    hook(r, stop, veto)
    packs = sources(r)
    cmd = (RUN.replace('--no-detach', '--detach') if detach else RUN) + '--auto ' + task
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=r.env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            deadline = time.monotonic() + 20
            while not (base / 'hit').exists():
                check(child.poll() is None and time.monotonic() < deadline, ('missed scheduling hook', cmd, stop))
                time.sleep(.01)
            peer = interfere(r, change)
        finally:
            (base / 'go').touch()
            out, err = child.communicate(timeout=30)
    check(child.returncode == 128 and not out and b'maintenance lock changed' in err,
          ('lost exclusion without failure', task, change, stop, child.returncode))
    check((base / 'calls').read_bytes() == b'locked\n' * stop, 'repeated hook')
    # The collector hook runs after foreground expiry. Do not roll that back.
    intact(r, peer, packs, names, initial if stop == 1 else initial[:2] + (b'', initial[3]))
    print('PASS changed maintenance lock', task, change, stop, 'veto' if veto else 'run', 'detach' if detach else '')


def at_writer(base, seed, trace, point, tasks, change, names, initial):
    log = base / 'events'
    r = copy(base, seed, trace=dict(trace, OV_IO_LOG=str(log), OV_INDEX_CLOSE='1'))
    log.touch()
    packs = sources(r)
    peer = {}
    code, other = r.overlap(RUN + tasks, point, 'rev-parse HEAD', pause_candidate=True,
                            receipt=lambda: peer.update(interfere(r, change)), success=(False, True))
    check(code == 128 and other == 0 and not r.errors, ('continued without lock', point, tasks, code, other))
    # A disputed reservation may already have been rejected during creation.
    check(b'fatal:' in r.gated_stderr, 'missing fatal maintenance error')
    intact(r, peer, packs, names, initial)
    print('PASS maintenance boundary', point, change, tasks)


def failed_close(base, seed, trace, names, initial):
    # The peer writes before sealing. Even a failed close must not rearm cleanup.
    hit = base / 'failed'
    trace = dict(trace, OV_IO_OP='close', OV_IO_NTH='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit),
                 OV_IO_LEAF=str(base / 'repo/.git' / LOCK))
    at_writer(base, seed, trace, 'after-create ' + LOCK, EXPIRE, 'edit', names, initial)
    check(hit.is_dir(), 'missing injected reservation close error')
    print('PASS disputed reservation close EIO')


def interrupted(base, seed, trace, names, initial):
    r = copy(base, seed)
    packs = sources(r)
    hit, go, log = base / 'hit', base / 'go', base / 'trace'
    log.touch()
    env = dict(r.env, **trace, OV_IO_LOG=str(log), OV_INDEX_CLOSE='1', OV_OP='index-close',
               OV_PATH=LOCK, OV_HIT=str(hit), OV_GO=str(go))
    with subprocess.Popen(argv(FORI, RUN + EXPIRE), cwd=r.root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            deadline = time.monotonic() + 20
            while not hit.exists():
                check(child.poll() is None and time.monotonic() < deadline, 'missed sealed reservation')
                time.sleep(.01)
            peer = interfere(r, 'edit')
            child.terminate()
            check(child.wait(timeout=10) == -signal.SIGTERM, 'worker did not terminate at close')
        finally:
            go.touch()
            if child.poll() is None:
                child.kill()
    intact(r, peer, packs, names, initial)
    print('PASS maintenance signal cleanup')


def run(base, kind, native):
    seed = fixture(base / 'seed', kind, GIT, {})
    for key, value in [('gc.reflogExpire', 'all'), ('gc.reflogExpireUnreachable', 'all'),
                       ('maintenance.reflog-expire.auto', '-1'), ('gc.packRefs', 'false')]:
        seed.git(['config', key, value])
    seed.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    seed.git('branch witness')
    seed.git('branch other')
    del seed.env['GIT_TEST_REFTABLE_AUTOCOMPACTION']
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    check(initial[2] and len(list(seed.packs.glob('*.pack'))) == 2, 'missing collection pressure')
    for i, tool in enumerate((GIT, FORI)):
        for veto in (False, True):
            ordinary(base / f'control-{i}-{veto}', seed, tool, names, initial, veto)
    if not native:
        return
    for change in ('edit', 'replace', 'link', 'remove', 'symlink', 'retime'):
        at_hook(base / change, seed, EXPIRE, change, 1, names, initial)
    at_hook(base / 'veto', seed, EXPIRE, 'edit', 1, names, initial, veto=True)
    at_hook(base / 'graph', seed, GRAPH, 'replace', 1, names, initial)
    at_hook(base / 'detach', seed, GC, 'edit', 1, names, initial, detach=True)
    for change in ('edit', 'replace', 'remove'):
        at_hook(base / ('second-' + change), seed, GC, change, 2, names, initial)
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    failed_close(base / 'failed-close', seed, trace, names, initial)
    interrupted(base / 'signal', seed, trace, names, initial)
    for i, task in enumerate((EXPIRE, '--task=loose-objects')):
        for gate in ('after-create', 'index-close'):
            at_writer(base / f'{i}-{gate}', seed, trace, gate + ' ' + LOCK, task, 'edit', names, initial)
    point = 'after-rename ' + ('reftable/tables.list' if kind.endswith('reftable') else 'packed-refs')
    for i, suffix in enumerate(('', ' ' + GC)):
        at_writer(base / f'group-{i}', seed, trace, point, '--task=pack-refs ' + EXPIRE + suffix,
                  'replace', names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
