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


cases = {'platform.directory-case': directory_case}
