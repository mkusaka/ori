"""Refresh selected index entries before deciding whether removal needs force."""
import os

from . import step


def prepare(r, kind, succeed=False):
    sibling = r.write('a', b'sibling\n')
    path = r.write('item', b'base\n')
    if kind == 'type':
        path.unlink()
        path.symlink_to('other')
    elif kind == 'drop-mode':
        path.chmod(0o755)
    if kind == 'transformed':
        r.write('.gitattributes', b'item filter=sample\n')
        r.setup('config', 'filter.sample.clean', 'cat >/dev/null; echo canonical')
    # Keep the timestamps away from the index write on both platforms.
    stamp = 2000000000 if kind == 'racy' else 100
    os.utime(path, (stamp, stamp), follow_symlinks=False)
    os.utime(sibling, (100, 100))
    r.setup('add', 'a', 'item')
    r.setup('commit', '-qm', 'base')
    if kind == 'transformed':
        assert r.setup('show', ':item') == b'canonical\n' and path.read_bytes() == b'base\n'
    if kind == 'type':
        path.unlink()
        path.write_bytes(b'other')
    elif kind == 'mode':
        path.chmod(0o755)
    elif kind == 'drop-mode':
        path.chmod(0o644)
    elif kind == 'assume':
        r.setup('update-index', '--assume-unchanged', 'item')
    elif kind == 'touch':
        os.utime(path, (200, 200))
    elif kind == 'dirty':
        path.write_bytes(b'new worktree bytes\n')
        os.utime(path, (200, 200))
    rule = b'working-tree-encoding=missing' if kind == 'encoding' else b'filter=sample'
    r.write('.gitattributes', b'item ' + rule + b'\n')
    r.setup('config', 'filter.sample.required', 'true')
    r.setup('config', 'filter.sample.clean', 'echo invoked >>calls; ' + ('cat' if succeed else 'exit 9'))
    return path, sibling


def dormant(r, kind, options=()):
    path, sibling = prepare(r, kind)
    entries = r.setup('ls-files', '-s')
    original = path.read_bytes(), path.stat().st_ino
    yield step('rm', '-n', *options, 'a', 'item')
    assert not (r.root/'calls').exists() and r.setup('ls-files', '-s') == entries
    assert (path.read_bytes(), path.stat().st_ino) == original and sibling.exists()
    yield step('rm', *options, 'a', 'item')
    assert not (r.root/'calls').exists()
    if kind in ('mode', 'type', 'drop-mode') and not options:
        assert r.setup('ls-files', '-s') == entries and sibling.exists()
        assert (path.read_bytes(), path.stat().st_ino) == original
    elif '--cached' in options:
        assert (path.read_bytes(), path.stat().st_ino) == original and sibling.exists()
        assert not r.setup('ls-files')
    else:
        assert not path.exists() and not sibling.exists() and not r.setup('ls-files')
    yield step('ls-files', '-s')


def required(r, kind, options):
    path, sibling = prepare(r, kind)
    index = r.root/'.git/index'
    calls = r.root/'calls'
    def state():
        return [(p.stat().st_ino, p.read_bytes()) for p in (path, sibling, index)]
    before = state()
    for args in [('-n', *options), options]:
        yield step('rm', *args, 'a', 'item')
        assert calls.read_bytes() == b'invoked\n'
        calls.unlink()
        assert state() == before and not (r.root/'.git/index.lock').exists()
    yield step('-c', 'filter.sample.clean=cat', 'rm', *options, 'a', 'item')
    assert not r.setup('ls-files')
    assert not calls.exists() and not (r.root/'.git/index.lock').exists()
    if '--cached' in options:
        assert state()[:2] == before[:2]
    else:
        assert not path.exists() and not sibling.exists()


def allowed(r, kind, options):
    path, sibling = prepare(r, kind, succeed=True)
    yield step('rm', *options, 'item')
    assert (r.root/'calls').read_bytes() == b'invoked\n'
    assert path.exists() == ('--cached' in options)
    assert sibling.exists() and r.setup('ls-files') == b'a\n'
    yield step('ls-files', '-s')


def dry_survivor(r):
    path, sibling = prepare(r, 'encoding')
    index = r.root/'.git/index'
    os.utime(index, (100, 100))
    before = index.read_bytes()
    # A racy survivor with an unavailable encoding is not an input to a dry run.
    yield step('rm', '-nf', 'a')
    assert index.read_bytes() == before and not (r.root/'.git/index.lock').exists()
    assert sibling.read_bytes() == b'sibling\n' and path.read_bytes() == b'base\n'


cases = {
    'rm.refresh-dry-survivor': dry_survivor,
    'rm.refresh-clean': lambda r: dormant(r, 'clean'),
    'rm.refresh-transformed': lambda r: dormant(r, 'transformed'),
    'rm.refresh-clean-force': lambda r: dormant(r, 'clean', ('-f',)),
    'rm.refresh-encoding-force': lambda r: dormant(r, 'encoding', ('-f',)),
    'rm.refresh-clean-cached': lambda r: dormant(r, 'clean', ('--cached',)),
    'rm.refresh-assume': lambda r: dormant(r, 'assume'),
    'rm.refresh-mode': lambda r: dormant(r, 'mode'),
    'rm.refresh-drop-mode': lambda r: dormant(r, 'drop-mode'),
    'rm.refresh-mode-force': lambda r: dormant(r, 'mode', ('-f',)),
    'rm.refresh-type': lambda r: dormant(r, 'type'),
    'rm.refresh-type-cached': lambda r: dormant(r, 'type', ('--cached',)),
    'rm.refresh-required-force': lambda r: required(r, 'dirty', ('-f',)),
    'rm.refresh-required-cached': lambda r: required(r, 'dirty', ('--cached',)),
    'rm.refresh-required-both': lambda r: required(r, 'dirty', ('--cached', '-f')),
    'rm.refresh-required-touch': lambda r: required(r, 'touch', ()),
    'rm.refresh-required-racy': lambda r: required(r, 'racy', ('-f',)),
    'rm.refresh-allow-touch': lambda r: allowed(r, 'touch', ()),
    'rm.refresh-allow-force': lambda r: allowed(r, 'dirty', ('-f',)),
    'rm.refresh-allow-cached': lambda r: allowed(r, 'dirty', ('--cached',)),
}
