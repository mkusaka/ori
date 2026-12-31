"""A successful batch removal must account for every selected hard link."""
import os

from . import step


def linked(r, kind):
    first = r.write('a', b'original\n')
    if kind == 'executable':
        first.chmod(0o755)
    if kind == 'symlink':
        first.unlink()
        first.symlink_to('target')
        r.write('target', b'untouched\n')
    second = r.root/'z'
    os.link(first, second, follow_symlinks=False)
    assert first.lstat().st_ino == second.lstat().st_ino
    r.setup('add', 'a', 'z')
    r.setup('commit', '-qm', 'linked')
    return first, second


def pair(r, kind):
    first, second = linked(r, kind)
    original = first.lstat().st_ino
    if kind in ('force', 'dirty'):
        first.write_bytes(b'changed\n')
    if kind == 'filter':
        r.write('.gitattributes', b'a filter=sample\nz filter=sample\n')
        r.setup('config', 'filter.sample.clean', 'cat')
    args = {'force': ['-f'], 'quiet': ['-q'], 'cached': ['--cached']}.get(kind, [])
    before = r.setup('ls-files', '-s')
    yield step('rm', '-n', *args, 'a', 'z')
    assert r.setup('ls-files', '-s') == before
    assert first.lstat().st_ino == second.lstat().st_ino == original
    yield step('rm', *args, 'a', 'z')
    if kind in ('cached', 'dirty'):
        assert first.lstat().st_ino == second.lstat().st_ino == original
        assert first.read_bytes() == (b'changed\n' if kind == 'dirty' else b'original\n')
    else:
        assert not os.path.lexists(first) and not os.path.lexists(second)
    if kind == 'symlink':
        assert (r.root/'target').read_bytes() == b'untouched\n'
    assert r.setup('ls-files', '-s') == (before if kind == 'dirty' else b'')
    yield step('status', '--porcelain=v2')


def chain(r, kind):
    first = r.write('dir/a', b'one\n')
    second = r.write('dir/b', b'two\n')
    for name, source in [('dir/c', first), ('dir/d', second), ('dir/e', first), ('other', first)]:
        os.link(source, r.root/name)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'links')
    peer = r.root/'other'
    inode = peer.stat().st_ino
    if kind == 'recursive':
        yield step('rm', '-r', 'dir')
    elif kind == 'list':
        yield step('rm', '--pathspec-from-file=-', '--pathspec-file-nul', data=b'dir/e\0dir/a\0dir/c\0dir/d\0dir/b\0')
    else:
        yield step('rm', '-r', 'dir', ':!dir/c')
        middle = r.root/'dir/c'
        assert middle.stat().st_ino == inode and middle.stat().st_nlink == 2
        assert r.setup('ls-files') == b'dir/c\nother\n'
        yield step('rm', 'dir/c')
    assert not first.parent.exists() and r.setup('ls-files') == b'other\n'
    assert peer.stat().st_ino == inode and peer.stat().st_nlink == 1
    assert peer.read_bytes() == b'one\n'
    yield step('ls-files', '-s')


def absent(r):
    first, second = linked(r, 'file')
    r.write('dir/gone', b'gone\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'directory')
    (r.root/'dir/gone').unlink()
    (r.root/'dir').rmdir()
    yield step('rm', '-r', 'a', 'dir', 'z')
    assert not first.exists() and not second.exists() and not r.setup('ls-files')
    yield step('status', '--porcelain=v2')


cases = {
    'rm.links-file': lambda r: pair(r, 'file'),
    'rm.links-executable': lambda r: pair(r, 'executable'),
    'rm.links-symlink': lambda r: pair(r, 'symlink'),
    'rm.links-filter': lambda r: pair(r, 'filter'),
    'rm.links-quiet': lambda r: pair(r, 'quiet'),
    'rm.links-cached': lambda r: pair(r, 'cached'),
    'rm.links-dirty': lambda r: pair(r, 'dirty'),
    'rm.links-force': lambda r: pair(r, 'force'),
    'rm.links-recursive': lambda r: chain(r, 'recursive'),
    'rm.links-list': lambda r: chain(r, 'list'),
    'rm.links-exclude': lambda r: chain(r, 'exclude'),
    'rm.links-absent': absent,
}
