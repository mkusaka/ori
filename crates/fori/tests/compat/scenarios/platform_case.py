"""Keep the index directory's spelling without changing which file is read."""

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


cases = {'platform.directory-case': directory_case,
         'platform.directory-file': lambda r: directory_to_file(r, False),
         'platform.directory-obstructed': lambda r: directory_to_file(r, True),
         'platform.link-case': lambda r: link_directory(r, 'A', 'a'),
         'platform.link-composition': lambda r: link_directory(r, 'a\u0308', 'ä')}
