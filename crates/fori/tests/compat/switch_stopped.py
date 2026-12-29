"""Stop either writer while a branch checkout races a destination change."""
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic


def destination(base, trace, algorithm, table, checkout_first, peer):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    r.git('branch dest HEAD~')
    original = (r.dot / 'index').read_bytes()
    command = 'checkout dest' if '-D' in peer else 'switch dest'
    if checkout_first:
        result = r.overlap(command, 'after-create index.lock', peer, pause_candidate=True,
                           held=['index.lock'], success=(False, True))
    else:
        lock = 'reftable/tables.list.lock' if table else 'refs/heads/dest.lock'
        result = r.overlap(peer, 'after-create ' + lock, command, held=[lock], success=(True, False))
    check((r.dot / 'index').read_bytes() == original, 'checkout changed index')
    check((r.root / 'two').read_bytes() == b'two\n', 'checkout removed tracked file')
    check(r.git('symbolic-ref HEAD') == b'refs/heads/main' and r.oid() == r.b, 'HEAD moved')
    if 'update-ref' in peer:
        check(r.oid('dest') == r.b, 'lost new destination tip')
    else:
        check(r.run('show-ref --verify --quiet refs/heads/dest').returncode == 1, 'destination survived')
        if 'renamed' in peer:
            check(r.oid('renamed') == r.a, 'lost renamed branch')
    r.verify()
    check(not r.errors, r.errors)
    print(algorithm, 'reftable' if table else 'files', command, peer,
          'checkout first' if checkout_first else 'peer first', result)


def before_head(base, trace, algorithm, table):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    r.git('branch dest HEAD~')
    r.overlap('switch dest', 'after-rename /index', 'branch -D dest', pause_candidate=True, success=(False, True))
    check(r.git('symbolic-ref HEAD') == b'refs/heads/main' and r.oid() == r.b, 'published a stale HEAD')
    r.verify()
    check(not r.errors, r.errors)


def main():
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        trace = build_trace(root)
        for exe in (FORI, GIT):
            require_dynamic(exe, trace, root)
        for algorithm in ('sha1', 'sha256'):
            for table in (False, True):
                base = root / f'{algorithm}-{table}'
                before_head(base / 'late', trace, algorithm, table)
                for first in (True, False):
                    peers = ('branch -D dest', 'branch -m dest renamed', 'update-ref refs/heads/dest HEAD')
                    for i, peer in enumerate(peers):
                        destination(base / f'{first}-{i}', trace, algorithm, table, first, peer)
        print('Stopped checkouts passed in all four formats')


if __name__ == '__main__':
    main()
