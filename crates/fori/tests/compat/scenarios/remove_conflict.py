"""Removing an unmerged path resolves it once and remembers the original stages."""
import os

from . import step


def base(r):
    clean = r.write('tracked', b'base\n')
    r.setup('add', 'tracked')
    r.setup('commit', '-qm', 'base')
    return clean


def conflict(r, name='item', stages='123', links=''):
    path = r.write(name, b'worktree resolution\n')
    rows = []
    for stage in stages:
        mode = '120000' if stage in links else '100755' if stage == '2' else '100644'
        oid = r.setup('hash-object', '-w', '--stdin', data=('side-' + stage).encode()).strip()
        rows.append(mode.encode() + b' ' + oid + b' ' + stage.encode() + b'\t' + name.encode() + b'\n')
    r.setup('update-index', '--index-info', data=b''.join(rows))
    return path


def image(path):
    if path.is_symlink():
        return path.lstat().st_ino, os.readlink(path)
    if path.exists():
        return path.stat().st_ino, path.read_bytes()
    return None


def resolve(r, stages='123', links='', kind='file', options=()):
    base(r)
    path = conflict(r, stages=stages, links=links)
    target = r.write('other', b'not selected\n')
    if kind == 'link':
        path.unlink()
        path.symlink_to('other')
    elif kind == 'missing':
        path.unlink()
    elif kind == 'filter':
        r.write('.gitattributes', b'item filter=sample\n')
        r.setup('config', 'filter.sample.clean', 'echo called >>invoked; exit 9')
        r.setup('config', 'filter.sample.required', 'true')
    elif kind == 'encoded':
        r.write('.gitattributes', b'item working-tree-encoding=UTF-16\n')
    before = image(path)
    original = image(target)
    entries = r.setup('ls-files', '-u')
    assert len(entries.splitlines()) == len(stages)
    yield step('rm', '-n', *options, 'item')
    assert image(path) == before and r.setup('ls-files', '-u') == entries
    assert not r.setup('ls-files', '--resolve-undo')
    yield step('rm', *options, 'item')
    assert image(path) == (before if '--cached' in options else None)
    assert image(target) == original and not (r.root/'invoked').exists()
    assert not r.setup('ls-files', '-s', '--', 'item')
    assert r.setup('ls-files', '--resolve-undo') == entries
    yield step('ls-files', '--stage', '--resolve-undo', '-z')


def batch(r, cached):
    tracked = base(r)
    first = conflict(r, 'dir/a', '13')
    second = conflict(r, 'dir/b', '23', '3')
    other = conflict(r, 'outside')
    selected = r.setup('ls-files', '-u', 'dir')
    untouched = r.setup('ls-files', '-u', 'outside')
    original = image(other)
    before = image(first), image(second)
    yield step('rm', 'dir')
    assert (image(first), image(second)) == before
    if cached:
        yield step('rm', '--cached', '--pathspec-from-file=-', '--pathspec-file-nul', data=b'dir/b\0dir/a\0')
        assert (image(first), image(second)) == before
    else:
        yield step('rm', '-r', 'dir')
        assert not first.parent.exists()
    assert r.setup('ls-files', '--resolve-undo') == selected
    assert r.setup('ls-files', '-u') == untouched and image(other) == original
    yield step('rm', 'outside', 'tracked')
    assert not other.exists() and not tracked.exists()
    assert r.setup('ls-files', '--resolve-undo') == selected + untouched
    yield step('ls-files', '--resolve-undo')


def patterns(r):
    base(r)
    first = conflict(r, 'dir/a')
    second = conflict(r, 'dir/b', '23')
    entries = r.setup('ls-files', '-u')
    before = image(first), image(second)
    for words in [('dir/a', 'dir/b'), ('dir/*',), ('dir', 'dir/a'), ('dir/*', ':!dir/b*')]:
        yield step('rm', '-rn', *words)
        assert (image(first), image(second)) == before
        assert r.setup('ls-files', '-u') == entries
    yield step('rm', '-r', 'dir/*', ':!dir/b*')
    assert not first.exists() and image(second) == before[1]
    assert r.setup('ls-files', '--resolve-undo') + r.setup('ls-files', '-u') == entries
    yield step('ls-files', '--stage', '--resolve-undo')


def reject(r, kind):
    tracked = base(r)
    path = conflict(r)
    if kind == 'staged':
        tracked.write_bytes(b'staged\n')
        r.setup('add', 'tracked')
    tracked.write_bytes(b'not saved\n')
    before = image(path), image(tracked)
    index = r.setup('ls-files', '-s')
    yield step('rm', 'item', 'tracked')
    if kind == 'staged':
        yield step('rm', '--cached', 'item', 'tracked')
    yield step('rm', 'item', 'absent')
    assert image(path) == before[0] and image(tracked) == before[1]
    assert r.setup('ls-files', '-s') == index and not r.setup('ls-files', '--resolve-undo')
    yield step('rm', 'item')
    assert not path.exists() and image(tracked) == before[1]
    yield step('ls-files', '-s', '--resolve-undo')


def merge(r, cached):
    path = base(r)
    r.setup('branch', 'side')
    path.write_bytes(b'ours\n')
    r.setup('commit', '-qam', 'ours')
    r.setup('switch', '-q', 'side')
    path.write_bytes(b'theirs\n')
    r.setup('commit', '-qam', 'theirs')
    assert r.call(r.git, ['merge', 'main'])[0] == 1
    entries = r.setup('ls-files', '-u')
    assert len(entries.splitlines()) == 3
    before = image(path)
    merge_head = image(r.root/'.git/MERGE_HEAD')
    args = ['--cached'] if cached else []
    yield step('rm', *args, 'tracked')
    assert image(path) == (before if cached else None)
    assert image(r.root/'.git/MERGE_HEAD') == merge_head
    assert not r.setup('ls-files', '-s') and r.setup('ls-files', '--resolve-undo') == entries
    yield step('status', '--porcelain=v2')
    yield step('ls-files', '--resolve-undo')
    r.setup('checkout', '-m', '--', 'tracked')
    assert r.setup('ls-files', '-u') == entries
    yield step('ls-files', '-u')


cases = {
    'rm.conflict-file': resolve,
    'rm.conflict-cached': lambda r: resolve(r, options=('--cached',)),
    'rm.conflict-quiet': lambda r: resolve(r, options=('-q',)),
    'rm.conflict-add-add': lambda r: resolve(r, '23'),
    'rm.conflict-no-ours': lambda r: resolve(r, '13'),
    'rm.conflict-no-theirs': lambda r: resolve(r, '12'),
    'rm.conflict-link': lambda r: resolve(r, links='123', kind='link'),
    'rm.conflict-link-force': lambda r: resolve(r, links='123', kind='link', options=('-f',)),
    'rm.conflict-link-cached': lambda r: resolve(r, links='123', kind='link', options=('--cached',)),
    'rm.conflict-type': lambda r: resolve(r, links='2'),
    'rm.conflict-replaced': lambda r: resolve(r, kind='link'),
    'rm.conflict-missing': lambda r: resolve(r, kind='missing'),
    'rm.conflict-filter': lambda r: resolve(r, kind='filter'),
    'rm.conflict-filter-cached': lambda r: resolve(r, kind='filter', options=('--cached',)),
    'rm.conflict-encoded': lambda r: resolve(r, kind='encoded'),
    'rm.conflict-patterns': patterns,
    'rm.conflict-directory': lambda r: batch(r, False),
    'rm.conflict-list': lambda r: batch(r, True),
    'rm.conflict-dirty': lambda r: reject(r, 'dirty'),
    'rm.conflict-staged': lambda r: reject(r, 'staged'),
    'rm.conflict-merge': lambda r: merge(r, False),
    'rm.conflict-merge-cached': lambda r: merge(r, True),
}
