"""An object renewed and published after prune's last look at it survives.

Run with FORI and FORI_GIT set. fori is the collector; Git and fori write.
Git as the collector loses the object in the first schedule, as documented.
"""
from pathlib import Path
from tempfile import TemporaryDirectory
import os
import time

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic

DATA = b'old unreachable blob reused by a concurrent writer\n'
REF = 'refs/tags/late'


def old_blob(repo):
    oid = repo.git('hash-object -w --stdin', DATA).decode()
    path = repo.dot / 'objects' / oid[:2] / oid[2:]
    old = int(time.time()) - 30 * 86400
    os.utime(path, (old, old))
    return oid, path


def survives(repo, oid):
    check(repo.git(['cat-file', 'blob', REF]) == DATA.rstrip(b'\n') and repo.oid(REF) == oid,
          'the published ref cannot read its object')
    repo.git('fsck')
    check(not list(repo.dot.glob('objects/*/tmp_obj_fori_gone_*')), 'left a moved copy')
    check(not list(repo.dot.glob('objects/pack/*-retiring')), 'left a retiring pack')


def overlap(base, trace, writer, point):
    repo = Repo(base, FORI, trace, False)
    oid, path = old_blob(repo)
    repo.upstream = writer

    def publish():
        repo.git(['update-ref', REF, oid])

    repo.overlap('prune --expire=2.weeks.ago', point + ' tmp_obj_fori_gone_*', 'hash-object -w --stdin',
                 pause_candidate=True, other_input=DATA, receipt=publish)
    check(not repo.errors, repo.errors)
    survives(repo, oid)


def packed(base, trace, writer):
    # Reused between repack's last look at a pack's age and its removal. The
    # reference follows when the repack is over, as a command's would.
    repo = Repo(base, FORI, trace, False)
    oid = repo.git('hash-object -w --stdin', DATA).decode()
    repo.git('pack-objects -q .git/objects/pack/pack', (oid + '\n').encode())
    repo.git('prune-packed')
    pack, = repo.dot.glob('objects/pack/*.pack')
    old = int(time.time()) - 30 * 86400
    os.utime(pack, (old, old))
    repo.upstream = writer
    repo.overlap('repack --cruft -dq --cruft-expiration=2.weeks.ago', 'rename .idx-retiring',
                 'hash-object -w --stdin', pause_candidate=True, other_input=DATA)
    check(not repo.errors, repo.errors)
    repo.git(['update-ref', REF, oid])
    survives(repo, oid)


def stopped(base, trace, command):
    # What a collector killed right after its move leaves behind.
    repo = Repo(base, FORI, trace, False)
    oid, path = old_blob(repo)
    os.utime(path)
    repo.git(['update-ref', REF, oid])
    path.rename(path.with_name('tmp_obj_fori_gone_' + path.name))
    repo.run(command, exe=FORI).check_returncode()
    survives(repo, oid)


if __name__ == '__main__':
    with TemporaryDirectory() as scratch:
        base = Path(scratch).resolve()
        trace = build_trace(base)
        for binary in (FORI, GIT):
            require_dynamic(binary, trace, base)
        # Renewed before the move, between the move and the second look, and after it.
        for i, point in enumerate(('rename', 'after-rename', 'unlink')):
            for name, writer in (('git', GIT), ('fori', FORI)):
                overlap(base / f'{name}-{i}', trace, writer, point)
        for name, writer in (('git', GIT), ('fori', FORI)):
            packed(base / f'{name}-pack', trace, writer)
        for command in ('fsck', 'prune', 'gc --no-detach'):
            stopped(base / command.split()[0], trace, command)
    print('ok')
