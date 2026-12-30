"""Keep the index directory's spelling without changing which file is read."""

import os
from . import step


def directory_case(r):
    r.setup('config', 'core.ignoreCase', 'true')
    r.write('dir1/dir2/a', b'first\n')
    r.setup('add', 'dir1/dir2/a')
    r.write('dir1/DIR2/b', b'second\n')
    yield step('add', 'dir1/DIR2/b')
    yield step('ls-files', '--stage', '-z')
    r.write('DIR1/Dir2/new/c', b'third\n')
    yield step('add', 'DIR1/Dir2/new/c')
    yield step('ls-files', '--stage', '-z')


def link_directory(r, directory, link):
    (r.root / 'target').mkdir()
    empty = r.setup('hash-object', '-w', '--stdin').strip()
    destination = r.setup('hash-object', '-w', '--stdin', data=b'target').strip()
    rows = [b'100644 ' + empty + b'\t' + (directory + '/' + leaf).encode() for leaf in 'xyz']
    rows.append(b'120000 ' + destination + b'\t' + link.encode())
    r.setup('update-index', '--index-info', data=b'\n'.join(rows) + b'\n')
    yield step('-c', 'core.precomposeUnicode=false', 'checkout-index', '-f',
               directory + '/x', directory + '/y', link, directory + '/z')
    assert not (r.root / 'target/z').exists()


def directory_to_file(r, obstructed):
    r.write('Gitweb', b'file\n')
    r.setup('add', 'Gitweb')
    r.setup('commit', '-qm', 'file')
    r.setup('branch', 'file-target')
    r.setup('checkout', '-qb', 'directory')
    r.setup('rm', '-q', 'Gitweb')
    r.write('gitweb/subdir/file', b'child\n')
    r.setup('add', 'gitweb')
    r.setup('commit', '-qm', 'directory')
    if obstructed:
        r.write('gitweb/subdir/extra', b'untracked\n')
    yield step('checkout', 'file-target')
    yield step('ls-files', '-s', '-z')
    if obstructed:
        assert (r.root / 'gitweb/subdir/extra').read_bytes() == b'untracked\n'


def nested_transition(r, reverse, dirty):
    file = r.write('outer/Fold', b'file\n')
    r.setup('add', 'outer')
    r.setup('commit', '-qm', 'file')
    r.setup('branch', 'file-target')
    r.setup('checkout', '-qb', 'directory')
    r.setup('rm', '-q', 'outer/Fold')
    child = r.write('outer/fold/deep/sub/file', b'child\n')
    r.setup('add', 'outer')
    r.setup('commit', '-qm', 'directory')
    if reverse:
        r.setup('checkout', '-q', 'file-target')
    source, target = (file, child) if reverse else (child, file)
    if dirty:
        source.write_bytes(b'unsaved edits\n')
    yield step('switch', 'directory' if reverse else 'file-target')
    if dirty:
        assert source.read_bytes() == b'unsaved edits\n'
    else:
        assert target.read_bytes() == (b'child\n' if reverse else b'file\n')
    yield step('status', '--porcelain')


def protected_links(r):
    r.write('keep', b'original\n')
    r.setup('add', 'keep')
    oid = r.setup('hash-object', '-w', '--stdin', data=b'target').strip()
    for name in ('.gitmodules', '.gitmodules .', 'gitmod~1', 'gi7eba~2', '.\u200cgitmodules'):
        tree = r.setup('mktree', data=b'120000 blob ' + oid + b'\t' + name.encode() + b'\n').strip().decode()
        yield step('-c', 'core.protectHFS=true', '-c', 'core.protectNTFS=true', 'read-tree', tree)
        assert r.setup('ls-files', '-z') == b'keep\0'


def protected_add(r):
    r.setup('config', 'core.protectHFS', 'true')
    r.setup('config', 'core.protectNTFS', 'true')
    oid = r.setup('hash-object', '-w', '--stdin', data=b'outside').strip()
    os.symlink('outside', r.root / '.gitmodules .')
    yield step('add', '.gitmodules .')
    yield step('update-index', '--add', '--cacheinfo', '120000', oid.decode(), 'gitmod~2')
    yield step('update-index', '--add', '.gitmodules .')
    rows = b''.join(b'120000 ' + oid + b'\t' + path.encode() + b'\n'
                    for path in ('.Gitmodules', 'dir/.\u200cgitmodules', '.gitmodules/link', 'valid'))
    yield step('update-index', '--index-info', data=rows)
    assert r.setup('ls-files', '-z') == b'valid\0'


def case_move(r):
    r.setup('config', 'core.ignoreCase', 'true')
    file = r.write('camelcase', b'tracked\n')
    os.utime(file, (1550000000, 1550000000))
    r.setup('add', 'camelcase')
    r.setup('commit', '-qm', 'base')
    yield step('mv', '-n', 'camelcase', 'CamelCase')
    # Force both moves to refresh rather than sometimes reuse the pre-rename ctime.
    os.utime(file, (1550000001,) * 2)
    yield step('mv', 'camelcase', 'CamelCase')
    assert 'CamelCase' in os.listdir(r.root)
    yield step('ls-files', '-s', '-z')
    r.write('CamelCase', b'local edits\n')
    yield step('mv', 'CamelCase', 'camelcase')
    assert (r.root / 'camelcase').read_bytes() == b'local edits\n'


cases = {'platform.directory-case': directory_case,
         'platform.case-move': case_move,
         'platform.protected-add': protected_add,
         'platform.protected-links': protected_links,
         'platform.directory-file': lambda r: directory_to_file(r, False),
         'platform.nested-directory-file': lambda r: nested_transition(r, False, False),
         'platform.nested-file-directory': lambda r: nested_transition(r, True, False),
         'platform.dirty-directory-file': lambda r: nested_transition(r, False, True),
         'platform.dirty-file-directory': lambda r: nested_transition(r, True, True),
         'platform.directory-obstructed': lambda r: directory_to_file(r, True),
         'platform.link-case': lambda r: link_directory(r, 'A', 'a'),
         'platform.link-composition': lambda r: link_directory(r, 'a\u0308', 'ä')}
