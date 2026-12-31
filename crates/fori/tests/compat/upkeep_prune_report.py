"""Prune plans must survive stalled output and refuse unreported failures."""

import argparse
import errno
import os
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_gc_report import unwritable
from upkeep_worktrees import inventory


EXPIRE = 'prune -v --expire=1700000000'


def loose(r, oid):
    return r.dot / 'objects' / oid[:2] / oid[2:]


def stale(r, case):
    if case == 'blob':
        path = loose(r, r.git('hash-object -w --stdin', b'pending').decode())
    elif case == 'directory':
        path = r.dot / 'objects/tmp_objdir-old'
        path.mkdir()
        (path / 'child').write_bytes(b'old')
    else:
        check(case == 'file', case)
        path = r.dot / 'objects/tmp_old'
        path.write_bytes(b'old')
    os.utime(path, (100, 100))
    return path


def compare(r, case):
    path = stale(r, case)
    before = inventory(r.dot)
    expected = r.run(EXPIRE + ' -n')
    check(expected.returncode == 0 and expected.stdout and not expected.stderr, case)
    dry = r.run(EXPIRE + ' -n', exe=FORI)
    check((dry.returncode, dry.stdout, dry.stderr) == (0, expected.stdout, b'') and inventory(r.dot) == before, case)
    done = r.run(EXPIRE, exe=FORI)
    check((done.returncode, done.stdout, done.stderr) == (0, expected.stdout, b'') and not path.exists(), case)
    print('PASS prune report preview and removal', case, flush=True)


def closed_output(r, case):
    path = stale(r, case)
    before = inventory(r.dot)
    peer, sink = socket.socketpair(type=socket.SOCK_DGRAM)
    peer.close()
    with sink:
        p = subprocess.run(argv(FORI, EXPIRE), cwd=r.root, env=r.env, stdout=sink, stderr=subprocess.PIPE, timeout=20)
    check(p.returncode == 128 and b"cannot write 'stdout'" in p.stderr, (case, p.returncode))
    check(path.exists() and inventory(r.dot) == before, (case, 'removed despite failed output'))
    print('PASS prune closed stdout', case, flush=True)


def publish(r, case, oid):
    if case == 'tag':
        r.git('update-ref refs/tags/peer ' + oid)
    elif case == 'log':
        r.git('update-ref --create-reflog refs/tags/peer ' + oid)
        r.git('update-ref refs/tags/peer HEAD')
        check(r.git('rev-parse refs/tags/peer@{1}') == oid.encode(), 'missing log root')
    elif case == 'index':
        r.git('update-index --add --cacheinfo 100644,' + oid + ',peer')
    elif case == 'ref-lock':
        if r.git('rev-parse --show-ref-format') == b'reftable':
            (r.dot / 'reftable/tables.list.lock').touch()
        else:
            (r.dot / 'refs/tags/peer.lock').write_text(oid + '\n')
    elif case == 'draft':
        r.env['GIT_INDEX_FILE'] = str(r.dot / 'index.lock')
        try:
            r.git('update-index --add --cacheinfo 100644,' + oid + ',peer')
        finally:
            del r.env['GIT_INDEX_FILE']
    elif case == 'replacement':
        r.git('update-index --assume-unchanged one')
    elif case == 'linked':
        r.git('worktree add -q --detach ../linked')
        r.git('-C ../linked update-index --add --cacheinfo 100644,' + oid + ',peer')
    elif case == 'unindexed':
        (r.packs / 'peer.pack').write_bytes(b'not yet indexed')
    elif case == 'operation':
        (r.dot / 'FETCH_HEAD').write_text(oid + '\t\tpeer\n')
    elif case in ('tree', 'pack'):
        tree = r.git('mktree', f'100644 blob {oid}\tpeer\n'.encode()).decode()
        if case == 'pack':
            r.git('pack-objects -q .git/objects/pack/pack', (tree + '\n').encode())
            loose(r, tree).unlink()
            check(r.git('cat-file -t ' + tree) == b'tree', 'missing packed parent')
    elif case == 'keep':
        loose(r, oid).with_suffix('.keep').write_bytes(b'peer')
    elif case == 'unrelated':
        return r.git('hash-object -w --stdin', b'independent peer').decode()
    elif case == 'fresh':
        os.utime(loose(r, oid), (1750000000, 1750000000))
    elif case == 'shallow':
        (r.dot / 'shallow').write_bytes(r.git('rev-parse HEAD') + b'\n')
    elif case == 'sequencer':
        (r.dot / 'sequencer').mkdir()
        (r.dot / 'sequencer/todo').write_text('pick ' + oid + '\n')
    else:
        check(case == 'stable', case)


def blocked(r, case, ids):
    expected = r.git('prune -n') + b'\n'
    check(len(expected) > 6000 and sorted(expected.splitlines()) == sorted(i + b' blob' for i in ids), case)
    oid = expected.split()[0].decode()
    r.git("config gc.recentObjectsHook 'echo once >>hook-runs'")
    reader, writer = socket.socketpair()
    with reader, writer:
        reader.settimeout(20)
        writer.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1024)
        check(writer.getsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF) < len(expected), 'output can fit in socket')
        with subprocess.Popen(argv(FORI, 'prune -v'), cwd=r.root, env=r.env,
                              stdout=writer, stderr=subprocess.PIPE) as child:
            writer.close()
            try:
                prefix = reader.recv(len(expected), socket.MSG_PEEK)
                check(prefix and expected.startswith(prefix) and child.poll() is None, 'missed stalled output')
                other = publish(r, case, oid)
                before = inventory(r.dot)
                check(all(loose(r, i.decode()) in before for i in ids), 'removed before output drained')
                with reader.makefile('rb') as stream:
                    output = stream.read()
            finally:
                reader.close()
            status = child.wait(timeout=20)
            err = child.stderr.read()
    check(output == expected and (r.root / 'hook-runs').read_bytes() == b'once\n', (case, 'output or hook replay'))
    if case in ('stable', 'unrelated'):
        check(status == 0 and not err and all(not loose(r, i.decode()).exists() for i in ids), case)
        if other:
            check(r.git('cat-file blob ' + other) == b'independent peer', 'lost unrelated object')
    else:
        if case == 'ref-lock':
            check(status == 128 and b'reference transaction' in err, (case, status, err))
        elif case == 'draft':
            check(status == 128 and b'index is locked' in err, (case, status, err))
        else:
            check(status == 128 and (b'reachability changed' in err or b'shallow boundary changed' in err), (case, status))
        check(inventory(r.dot) == before, (case, 'changed peer or removed part of the plan'))
        for tool in (GIT, FORI):
            p = r.run('cat-file -t ' + oid, exe=tool)
            check(p.returncode == 0 and p.stdout == b'blob\n', (case, 'peer lost object'))
    print('PASS prune stalled output', case, flush=True)


def duplicate(r, trace, cmd, closed):
    r.git('repack -q -a')
    before = inventory(r.dot)
    log, hit = r.base / 'log', r.base / 'hit'
    log.touch()
    r.env.update(**trace, OV_IO_OP='unlink', OV_IO_UNLINK='1', OV_IO_NTH='1', OV_IO_LOG=str(log),
                 OV_IO_HIT=str(hit), OV_IO_ERR=str(errno.EIO))
    p = unwritable(r, cmd) if closed else r.run(cmd, exe=FORI)
    check(hit.is_dir() and not p.stdout, (cmd, 'missed unlink failure'))
    if closed:
        check(p.returncode == 128 and inventory(r.dot) == before, (cmd, 'silent continuation', p.returncode))
    else:
        check(p.returncode == 0 and p.stderr.count(b'warning: cannot remove ') == 1, (cmd, 'missing warning'))
        check(len(before.keys() - inventory(r.dot).keys()) == 5, (cmd, 'wrong duplicate count'))
    print('PASS prune failed unlink', cmd, 'closed' if closed else 'writable', flush=True)


def run(base, kind, native):
    algo, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algo)
    for case in ('blob', 'file', 'directory'):
        compare(Repo(base / case, FORI, {}, table, seed=seed), case)
    if not native:
        return
    for case in ('blob', 'file', 'directory'):
        closed_output(Repo(base / ('closed-' + case), FORI, {}, table, seed=seed), case)
    before = inventory(seed.dot)
    check(unwritable(seed, 'prune --expire').returncode == 129 and inventory(seed.dot) == before, 'missing expiry')
    print('PASS prune usage with unwritable stderr', flush=True)
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    for cmd in ('prune-packed', 'prune --expire=never'):
        for closed in (False, True):
            duplicate(Repo(base / (cmd + str(closed)), FORI, trace, table, seed=seed), trace, cmd, closed)
    # Exercise both the final flush and a write before the CLI buffer fills a second time.
    small = 145 if algo == 'sha1' else 95
    names = [str(i) for i in range(small + 40)]
    for name in names:
        (seed.root / name).write_text('pending ' + name)
    ids = seed.git('hash-object -w --stdin-paths', ('\n'.join(names) + '\n').encode()).splitlines()
    for name in names:
        (seed.root / name).unlink()
    blocked(Repo(base / 'tag', FORI, {}, table, seed=seed), 'tag', ids)
    for oid in ids[small:]:
        loose(seed, oid.decode()).unlink()
    ids = ids[:small]
    for case in ('stable', 'unrelated', 'log', 'index', 'linked', 'tree', 'operation', 'pack', 'unindexed',
                 'fresh', 'keep', 'shallow', 'sequencer', 'draft', 'replacement', 'ref-lock'):
        blocked(Repo(base / case, FORI, {}, table, seed=seed), case, ids)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
