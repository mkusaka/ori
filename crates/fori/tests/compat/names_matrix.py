"""Stopped names writers vs commit, fetch and maintenance, in both client orders."""
import os
import shutil
from itertools import product
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic


PEERS = ('commit -qm acknowledged --allow-empty', 'fetch -q origin', 'gc --quiet', 'pack-refs --all')


def receipt(r, writer):
    if writer.startswith('tag '):
        check(r.oid('mark') == r.a, 'lost tag')
    elif writer == 'update-ref --stdin':
        check(r.oid('refs/heads/batch') == r.a and r.oid('refs/tags/batch') == r.b, 'lost batch')
    elif writer.startswith('symbolic-ref '):
        check(r.git('symbolic-ref refs/heads/alias') == b'refs/heads/main', 'lost symref')
    elif writer.startswith('reflog '):
        expected = b'' if 'expire' in writer else r.b.encode()
        check(r.git('reflog show --format=%H topic') == expected, 'wrong reflog')
    elif writer.startswith('remote '):
        check(b'legacy' not in r.git('remote') and not r.git('for-each-ref refs/remotes/legacy'), 'stale remote')
        if 'rename' in writer:
            check(r.oid('refs/remotes/moved/main') == r.b and r.git('remote get-url moved') == b'../unused',
                  'lost remote')
    elif writer.startswith('worktree add'):
        check(r.git('-C ../linked rev-parse HEAD') == r.a.encode(), 'lost worktree')
    elif writer.startswith('worktree '):
        check(not (r.dot / 'worktrees/linked').exists() and not (r.base / 'linked').exists(), 'stale worktree')
    else:
        check(r.git('config get demo.key') == b'value', 'lost config')


def incomplete(base, trace):
    r = Repo(base, FORI, trace, True)
    oid = r.git('hash-object -w --stdin', b'pending').decode()
    blob = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(blob, (1, 1))
    admin = r.dot / 'worktrees/partial'
    admin.mkdir(parents=True)
    for reason, diagnostic in ((b'initializing\n', b'retry'), (b'saved\n', b'is broken')):
        (admin / 'locked').write_bytes(reason)
        result = r.run('gc --prune=now --quiet', exe=FORI)
        check(result.returncode == 128 and diagnostic in result.stderr and blob.is_file(), result)


def matrix(base, trace, table):
    seed = Repo(base, FORI, trace, table, algorithm='sha1')
    for key in ('gc.reflogExpire', 'gc.reflogExpireUnreachable'):
        seed.git(f'config {key} never')
    seed.git('branch topic HEAD~')
    seed.git('update-ref -m advance refs/heads/topic HEAD')
    seed.git('remote add legacy ../unused')
    seed.git('update-ref refs/remotes/legacy/main HEAD')
    seed.git('clone -q . ../source')
    seed.git('-C ../source commit -qm incoming --allow-empty')
    incoming = seed.git('-C ../source rev-parse HEAD').decode()
    seed.git(['remote', 'add', 'origin', str(base / 'source')])
    writers = (f'tag mark {seed.a}', 'update-ref --stdin', 'symbolic-ref refs/heads/alias refs/heads/main',
               'reflog expire --expire=all refs/heads/topic', 'reflog delete topic@{1}', 'remote rename legacy moved',
               'remote remove legacy', f'worktree add -q --detach ../linked {seed.a}', 'worktree remove ../linked',
               'worktree prune --expire=now', 'config set demo.key value')
    batch = f'start\ncreate refs/heads/batch {seed.a}\ncreate refs/tags/batch {seed.b}\nprepare\ncommit\n'.encode()
    for number, (writer, peer, candidate, reverse) in enumerate(product(writers, PEERS, (True, False), (False, True)), 1):
        with TemporaryDirectory(dir=base) as tmp:
            r = Repo(Path(tmp), FORI, trace, table, seed=seed)
            gate = 'create lock'
            if writer.startswith(('worktree remove', 'worktree prune')):
                r.git('worktree add -q --detach ../linked HEAD~')
                if 'prune' in writer:
                    shutil.rmtree(r.base / 'linked')
                gate = 'open gitdir'
            elif writer.startswith('worktree add') and not candidate:
                gate = 'after-create worktrees/linked/locked'
            data = batch if writer == 'update-ref --stdin' else b''
            if reverse:
                gate = {'commit': 'create index.lock', 'gc': 'after-rename gc.pid'}.get(peer.split()[0], 'create lock')
                maintenance, result = r.overlap(peer, gate, writer, pause_candidate=not candidate, other_input=data)
            else:
                result, maintenance = r.overlap(writer, gate, peer, pause_candidate=candidate, stdin=data)
            if table and writer.startswith('worktree add') and not candidate and not reverse and peer == 'gc --quiet':
                check(maintenance == 128 and not result, 'collector did not stop for initializing worktree')
                r.run('gc --quiet', exe=FORI).check_returncode()
            if not result:
                receipt(r, writer)
            if not maintenance and peer.startswith('commit'):
                check(r.git('log -1 --format=%s') == b'acknowledged' and r.oid('HEAD~') == r.b, 'lost commit')
            else:
                check(r.oid() == r.b, 'changed HEAD')
            if not maintenance and peer.startswith('fetch'):
                check(r.oid('refs/remotes/origin/main') == incoming, 'lost fetch')
            check(r.oid('topic') == r.b, 'lost topic')
            r.git('fsck --connectivity-only --no-dangling')
            if r.errors:
                print(table, number, r.errors, flush=True)
                check(table and not result and len(r.errors) == 1 and (
                    (peer == 'pack-refs --all' and maintenance == 255 and 'data concurrently modified' in r.errors[0])
                    or (peer == 'gc --quiet' and maintenance == 128 and writer.startswith('worktree add')
                        and 'is initializing; retry after worktree add finishes' in r.errors[0])), r.errors)
    print('reftable' if table else 'files', number, 'cases: all acknowledged updates retained', flush=True)


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root)
        for tool in (GIT, FORI):
            require_dynamic(tool, trace, root)
        incomplete(root / 'incomplete', trace)
        for tables in (False, True):
            matrix(root / str(tables), trace, tables)
