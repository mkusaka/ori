"""Late outside-cone edits during a changed-tree am abort (dynamic clients)."""
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, Repo, build_trace, require_dynamic


def failed(r):
    (r.root / 'in').mkdir()
    (r.root / 'out').mkdir()
    for name in ('in/a', 'in/b', 'out/file'):
        (r.root / name).write_bytes(b'base\n')
    r.git('add .')
    r.git('commit -qm base')
    base = r.oid()
    for name in ('in/a', 'in/b'):
        (r.root / name).write_bytes(b'next\n')
        r.git('commit -qam ' + name)
    mail = r.run('format-patch --stdout -2')
    mail.check_returncode()
    r.git('reset -q --hard HEAD~2')
    r.git('sparse-checkout set --sparse-index in')
    original = (r.dot / 'index').read_bytes()
    (r.root / 'in/b').write_bytes(b'local\n')
    assert r.run('am', mail.stdout).returncode == 128
    assert r.oid() != base == r.oid('ORIG_HEAD')
    assert b'S out/' in r.git('ls-files --sparse -t').splitlines()
    # Only now populate the directory. No intervening index refresh.
    (r.root / 'out').mkdir(exist_ok=True)
    (r.root / 'out/file').write_bytes(b'unsaved\n')
    return base, original


def rewind(r, peer):
    base, original = failed(r)
    journal = r.dot / 'rebase-apply'
    path = r.root / 'in/a'
    if peer is None:
        result = r.run('am --abort', exe=r.exe)
        assert result.returncode == 0, result.stderr
        assert r.oid() == base and path.read_bytes() == b'base\n'
        assert not journal.exists() and not r.git('diff --cached --name-only')
    else:
        tip = r.oid()
        index = r.dot / 'index'
        rules = r.dot / 'info/sparse-checkout'
        before = {p.name: p.read_bytes() for p in journal.iterdir()}
        images = {index: index.read_bytes(), rules: rules.read_bytes(), path: b'next\n'}
        command = 'rev-parse HEAD'
        edit = None
        if peer == 'head':
            command = f'update-ref HEAD {base} {tip}'
        else:
            file, data = {'index': (index, original), 'rules': (rules, b'/*\n'), 'edit': (path, b'peer\n')}[peer]
            images[file] = data

            def edit():
                file.write_bytes(data)
        result = r.overlap('am --abort', 'after-create index.lock', command, pause_candidate=True,
                           held=['index.lock'], receipt=edit, success=(False, True))
        assert result == (128, 0), (peer, result)
        assert r.oid() == (base if peer == 'head' else tip)
        assert {p: p.read_bytes() for p in images} == images
        assert {p.name: p.read_bytes() for p in journal.iterdir()} == before
    assert (r.root / 'in/b').read_bytes() == b'local\n'
    assert (r.root / 'out/file').read_bytes() == b'unsaved\n'
    r.verify()
    assert not r.errors, r.errors
    print('am rewind', peer or 'late', 'passed')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        trace = build_trace(root)
        require_dynamic(FORI, trace, root)
        for algorithm, table in [('sha1', False), ('sha256', True)]:
            for peer in (None, 'rules', 'edit', 'index', 'head'):
                rewind(Repo(root / f'{algorithm}-{peer}', FORI, trace, table, algorithm=algorithm), peer)
