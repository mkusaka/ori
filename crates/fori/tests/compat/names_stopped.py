"""A branch decision must survive a competing checkout or tip change."""
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, Repo, build_trace, check, require_dynamic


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
        trace = build_trace(root)
        require_dynamic(FORI, trace, root)
        for algo in ('sha1', 'sha256'):
            for tables in (False, True):
                branch_races(root / f'{algo}-{tables}', trace, tables, algo)
        print('Stopped branch changes passed in all four formats')
