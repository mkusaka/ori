"""A branch decision must survive a competing checkout or tip change."""
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, Repo, build_trace, check, require_dynamic


def cleanup_error(base):
    base.mkdir()
    trace = build_trace(base, io_errors=True)
    r = Repo(base, FORI, trace, False)
    lock = r.dot / 'refs/heads/main.lock'
    log, hit = base / 'log', base / 'hit'
    log.touch()
    r.env.update(trace, OV_IO_LOG=str(log), OV_IO_OP='unlink', OV_IO_LEAF=str(lock), OV_IO_NTH='1',
                 OV_IO_UNLINK='1', OV_IO_ERR=str(errno.EIO), OV_IO_HIT=str(hit))
    result = r.run(f'update-ref refs/heads/main {r.a} {r.a}', exe=FORI)
    check(hit.is_dir() and lock.is_file() and result.returncode == 128, result)
    check(result.stderr.count(os.fsencode(lock)) == 1 and b'warning:' in result.stderr, result.stderr)
    check(b'but expected' in result.stderr and r.oid() == r.b, 'lost original failure or tip')


def branch_races(base, trace, table, algorithm):
    gate = 'create ' + ('tables.list.lock' if table else 'refs/heads/topic.lock')
    for name, command, peer in (
        ('rename', 'branch -m topic moved', 'checkout -q topic'),
        ('delete', 'branch -D topic', 'checkout -q topic'),
        ('advance', 'branch -d topic', 'update-ref refs/heads/topic HEAD'),
    ):
        r = Repo(base / name, FORI, trace, table, algorithm=algorithm)
        r.git('branch topic HEAD~' if name == 'advance' else 'branch topic')
        r.overlap(command, gate, peer, pause_candidate=True, success=(False, True))
        check(not r.errors, r.errors)
        check(r.oid('topic') == r.b, 'lost peer branch')
        if name != 'advance':
            check(r.git('symbolic-ref HEAD') == b'refs/heads/topic' and r.oid() == r.b, 'lost checkout')
        check(r.run('show-ref --verify --quiet refs/heads/moved').returncode == 1, 'published stale rename')

    # Even when both names point at the same commit, the checkout destination can disappear.
    for name, command in (('move', 'branch -m topic moved'), ('drop', 'branch -D topic')):
        r = Repo(base / name, FORI, trace, table, algorithm=algorithm)
        r.git('branch topic')
        r.overlap('checkout -q topic', 'create index.lock', command, pause_candidate=True, success=(False, True))
        check(not r.errors, r.errors)
        check(r.git('symbolic-ref HEAD') == b'refs/heads/main' and r.oid() == r.b, 'stale checkout')
        check(r.run('show-ref --verify --quiet refs/heads/topic').returncode == 1, 'topic survived')
        if name == 'move':
            check(r.oid('moved') == r.b, 'lost peer rename')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        cleanup_error(root / 'cleanup')
        trace = build_trace(root)
        require_dynamic(FORI, trace, root)
        for algo in ('sha1', 'sha256'):
            for tables in (False, True):
                branch_races(root / f'{algo}-{tables}', trace, tables, algo)
        print('Stopped branch changes passed in all four formats')
