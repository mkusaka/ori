"""Run with FORI and FORI_GIT pointing at dynamic builds, as for overlap.py."""
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from overlap import FORI, GIT, Repo, build_trace, check


def pruned_ref(r, log, replace=False):
    r.git('branch dir/peer')
    path = 'logs/refs/heads/dir/new' if log else 'refs/heads/dir/new.lock'
    if log and r.exe == FORI:
        path += '.lock'
    parent = (r.dot / path).parent
    outside = r.base / 'outside'

    def pruned():
        check(not parent.exists(), 'peer did not prune ' + path)
        if replace:
            outside.mkdir()
            parent.symlink_to(outside)

    r.overlap('update-ref refs/heads/dir/new HEAD', 'create ' + path,
              'update-ref -d refs/heads/dir/peer', pause_candidate=True,
              receipt=pruned, success=(not replace, True))
    check(not r.errors, r.errors)
    if replace:
        check(not list(outside.iterdir()), 'redirected write')
        return
    check(r.oid('refs/heads/dir/new') == r.b, 'wrong tip')
    check(r.git('reflog show --format=%H refs/heads/dir/new') == r.b.encode(), 'wrong log')


def pruned_object(r):
    data = b'fresh object\n'
    oid = r.git('hash-object --stdin', data).decode()
    parent = r.dot / 'objects' / oid[:2]
    parent.mkdir()
    r.overlap('hash-object -w --stdin', 'rename ' + oid, 'prune --expire=2.weeks.ago',
              pause_candidate=True, stdin=data, expected_stdout=oid.encode() + b'\n',
              receipt=lambda: check(not parent.exists(), 'fanout still present'))
    check(not r.errors, r.errors)
    check(r.git('cat-file blob ' + oid) == data.rstrip(b'\n'), 'wrong loose object')


def expired_stash(r):
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    (r.root / 'one').write_text('edit')
    r.git('stash push -qm original')

    def absent():
        for cmd in ('show-ref --quiet --verify refs/stash', 'reflog exists refs/stash'):
            check(r.run(cmd).returncode == 1, cmd)

    r.overlap('reflog expire --all --expire=never --expire-unreachable=never',
              'create tables.list.lock', 'stash pop -q', pause_candidate=True, receipt=absent)
    check(not r.errors, r.errors)
    absent()
    r.git('stash push -qm later')
    check(r.git('stash list --format=%H') == r.oid('refs/stash').encode(), 'unexpected stash history')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base)
        for tool in (GIT, FORI):
            for log in (False, True):
                pruned_ref(Repo(base / f'{tool.name}-{log}', tool, trace, False), log)
        for log in (False, True):
            pruned_ref(Repo(base / f'replaced-{log}', FORI, trace, False), log, replace=True)
        pruned_object(Repo(base / 'object', FORI, trace, False))
        expired_stash(Repo(base / 'expiry', FORI, trace, True))
        print('Stopped ref, log, object and expiry writers passed')
