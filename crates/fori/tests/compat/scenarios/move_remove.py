"""Option order and literal operands for moves and removals."""
import os

from . import step


def tracked(r, *names):
    for name in names:
        os.utime(r.write(name, name.encode() + b'\n'), (1600000000,) * 2)
    r.setup('add', '--', *names)
    r.setup('commit', '-qm', 'base')


def move_dash(r):
    tracked(r, '-', '-q', 'a')
    yield step('mv', '-n', '-', 'moved')
    # Force clean renames to refresh even when Git compares ctime in whole seconds.
    os.utime(r.root / '-', (1550000000,) * 2)
    yield step('mv', '-', 'moved')
    os.utime(r.root / '-q', (1550000000,) * 2)
    yield step('mv', '--end-of-options', '-q', '-')
    assert (r.root / '-').read_bytes() == b'-q\n'
    assert (r.root / 'moved').read_bytes() == b'-\n'
    yield step('ls-files', '--stage')


def move_batch(r):
    tracked(r, '-', 'a', 'b')
    (r.root / 'dest').mkdir()
    yield step('mv', '-nv', '-', 'a', 'dest/')
    assert not any((r.root / 'dest').iterdir())
    for name in ('-', 'a'):
        os.utime(r.root / name, (1550000000,) * 2)
    yield step('mv', '--verb', '-', 'a', 'dest/')
    assert (r.root / 'dest/-').read_bytes() == b'-\n'
    assert (r.root / 'dest/a').read_bytes() == b'a\n'
    yield step('ls-files', '-z')


def move_literal(r):
    tracked(r, 'a*', 'abc', 'x[1]', 'x1', 'wild?/a', 'wild2/a')
    r.write('a*', b'local edits\n')
    yield step('mv', '--dry', 'a*', 'b?')
    yield step('mv', '--ver', 'a*', 'b?')
    assert r.setup('show', ':b?') == b'a*\n'
    assert (r.root / 'b?').read_bytes() == b'local edits\n'
    os.utime(r.root / 'x[1]', (1550000000,) * 2)
    yield step('mv', 'x[1]', 'literal[2]')
    yield step('mv', 'wild?', 'moved*')
    assert r.setup('ls-files', '-z') == b'abc\0b?\0literal[2]\0moved*/a\0wild2/a\0x1\0'


def move_prefix(r):
    tracked(r, 'sub/start', 'other')
    yield step('-C', 'sub', 'mv', '-nv', 'start', '--no-ver', '../end*')
    os.utime(r.root / 'sub/start', (1550000000,) * 2)
    yield step('-C', 'sub', 'mv', '-nv', 'start', '--no-dr', '../end*')
    os.utime(r.root / 'end*', (1540000000,) * 2)
    yield step('-C', 'sub', 'mv', '--no-spar', '../end*', ':file')
    assert (r.root / 'sub/:file').read_bytes() == b'sub/start\n'
    yield step('ls-files', '--stage')


def move_order(r):
    tracked(r, 'a', 'b')
    yield step('mv', '--fo', '--no-f', 'a', 'b')
    assert (r.root / 'b').read_bytes() == b'b\n'
    yield step('mv', '-nf', '--no-force', 'a', 'b')
    yield step('mv', '--no-fo', '-fv', '--dr', 'a', 'b')
    assert (r.root / 'a').exists()
    os.utime(r.root / 'a', (1550000000,) * 2)
    yield step('mv', '-n', '--no-dry', '--force', 'a', 'b')
    assert not (r.root / 'a').exists()
    assert r.setup('show', ':b') == b'a\n'


def move_replace_link(r):
    tracked(r, 'source', 'keep')
    (r.root / 'link').symlink_to('keep')
    r.setup('add', 'link')
    os.utime(r.root / 'source', (1550000000,) * 2)
    yield step('mv', '-fv', 'source', 'link')
    assert not (r.root / 'link').is_symlink()
    assert (r.root / 'link').read_bytes() == b'source\n'
    assert (r.root / 'keep').read_bytes() == b'keep\n'
    yield step('ls-files', '--stage')


def move_replace_batch(r):
    tracked(r, 'first/a', 'second/b', 'out/a', 'out/b', 'out/keep')
    r.write('first/a', b'unstaged\n')
    yield step('mv', '-nfv', 'first/a', 'second/b', 'out')
    assert (r.root / 'out/a').read_bytes() == b'out/a\n'
    os.utime(r.root / 'second/b', (1550000000,) * 2)
    yield step('mv', '-fv', 'first/a', 'second/b', 'out')
    assert (r.root / 'out/a').read_bytes() == b'unstaged\n'
    assert r.setup('show', ':out/a') == b'first/a\n'
    assert r.setup('show', ':out/b') == b'second/b\n'
    assert (r.root / 'out/keep').read_bytes() == b'out/keep\n'
    yield step('diff', '--name-only')


def move_siblings(r):
    tracked(r, 'left/a', 'left/b', 'right/c', 'right/d')
    (r.root / 'out').mkdir()
    for name in ('left/a', 'left/b'):
        os.utime(r.root / name, (1550000000,) * 2)
    yield step('mv', '-v', 'left/a', 'left/b', 'right', 'out')
    assert r.setup('ls-files') == b'out/a\nout/b\nout/right/c\nout/right/d\n'
    yield step('ls-files', '--stage')


def move_skip(r):
    tracked(r, 'a', 'b', 'c', 'out/a', 'out/b/child')
    r.write('loose', b'untracked\n')
    args = ('a', 'missing', 'b', 'c', 'loose', 'out')
    yield step('mv', '-nk', *args)
    yield step('mv', '-nkfv', *args)
    for name in ('a', 'c'):
        os.utime(r.root / name, (1550000000,) * 2)
    yield step('mv', '-kfv', *args)
    assert r.setup('show', ':out/a') == b'a\n'
    assert r.setup('show', ':out/c') == b'c\n'
    assert (r.root / 'b').read_bytes() == b'b\n'
    assert (r.root / 'out/b/child').read_bytes() == b'out/b/child\n'
    assert (r.root / 'loose').read_bytes() == b'untracked\n'
    yield step('ls-files', '--stage')


def move_duplicate(r):
    tracked(r, 'left/a', 'right/a', 'other/b')
    (r.root / 'out').mkdir()
    args = ('left/a', 'right/a', 'other/b', 'out')
    yield step('mv', '-n', *args)
    yield step('mv', *args)
    assert not any((r.root / 'out').iterdir())
    yield step('mv', '-nk', *args)
    r.write('left/a', b'dirty\n')
    os.utime(r.root / 'other/b', (1550000000,) * 2)
    yield step('mv', '-kv', *args)
    assert r.setup('show', ':out/a') == b'left/a\n'
    assert (r.root / 'out/a').read_bytes() == b'dirty\n'
    assert (r.root / 'right/a').read_bytes() == b'right/a\n'
    yield step('diff', '--name-only')


def move_skip_directory(r):
    tracked(r, 'dir/file', 'tree/child', 'out/dir/keep')
    (r.root / 'empty').mkdir()
    args = ('empty', 'tree', 'dir', 'missing', 'out')
    yield step('mv', '-n', 'dir', 'out')
    yield step('mv', '-n', 'empty', 'out')
    yield step('mv', '-nkf', *args)
    yield step('mv', '-kvf', *args)
    assert (r.root / 'dir/file').read_bytes() == b'dir/file\n'
    assert (r.root / 'out/tree/child').read_bytes() == b'tree/child\n'
    assert (r.root / 'empty').is_dir()
    yield step('ls-files', '-z')


def move_error_order(r):
    tracked(r, 'a', 'b', 'out/b')
    r.write('loose', b'loose\n')
    yield step('mv', '-n', 'a', 'b', 'missing', 'out')
    yield step('mv', '-n', 'a', 'missing', 'b', 'out')
    yield step('mv', '-n', 'missing', 'out')
    yield step('mv', '-n', 'loose', 'out')
    yield step('mv', '-n', 'a', 'b', 'absent/')
    yield step('mv', '-n', 'a', 'absent/')
    yield step('mv', '-nk', 'a', 'absent/')
    yield step('mv', '-nk', 'b', 'missing', 'loose', 'out')
    assert (r.root / 'out/b').read_bytes() == b'out/b\n'
    assert not (r.root / 'out/a').exists()


def move_destination_parent(r):
    tracked(r, 'a', 'block', 'dir/keep')
    (r.root / 'link').symlink_to('dir')
    for target in ('absent/file', 'block/file', 'link/file'):
        yield step('mv', '-n', 'a', target)
        yield step('mv', '-kv', 'a', target)
    assert (r.root / 'a').read_bytes() == b'a\n'
    assert not (r.root / 'dir/file').exists()
    assert not (r.root / 'absent').exists()
    yield step('ls-files', '-z')


def move_self(r):
    tracked(r, 'top', 'sub/file', 'sub/other')
    yield step('mv', '-n', 'top', '.')
    yield step('mv', '-n', 'sub', 'sub')
    yield step('mv', '-n', 'sub', 'sub/new')
    yield step('mv', '-nkf', 'sub/file', 'top', 'sub')
    os.utime(r.root / 'top', (1550000000,) * 2)
    yield step('mv', '-kvf', 'sub/file', 'top', 'sub')
    assert (r.root / 'sub/file').read_bytes() == b'sub/file\n'
    assert (r.root / 'sub/top').read_bytes() == b'top\n'
    yield step('ls-files', '-z')


def move_skip_conflict(r):
    tracked(r, 'conflict', 'a', 'b')
    (r.root / 'out').mkdir()
    oid = r.setup('rev-parse', ':conflict').strip()
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(oid) + b'\tconflict\n100644 ' + oid + b' 3\tconflict\n')
    stages = r.setup('ls-files', '-u')
    yield step('mv', '-n', 'conflict', 'out')
    yield step('mv', '-nk', 'a', 'conflict', 'b', 'out')
    for name in ('a', 'b'):
        os.utime(r.root / name, (1550000000,) * 2)
    yield step('mv', '-kv', 'a', 'conflict', 'b', 'out')
    assert stages and r.setup('ls-files', '-u') == stages
    assert (r.root / 'conflict').read_bytes() == b'conflict\n'
    assert (r.root / 'out/b').read_bytes() == b'b\n'
    yield step('ls-files', '--stage')


def remove_dash(r):
    tracked(r, '-', '-q', '--cached', 'keep')
    yield step('rm', '-n', '-', '-q', '--no-q')
    yield step('rm', '-', '--end-of-options', '--cached', '-q')
    assert r.setup('ls-files') == b'keep\n'
    assert not any((r.root / name).exists() for name in ('-', '-q', '--cached'))


def remove_order(r):
    tracked(r, 'a', 'b', 'sub/c')
    yield step('rm', '--ca', '--no-ca', '--dr', '-q', '--no-qu', 'a')
    assert (r.root / 'a').is_file()
    yield step('rm', '--no-cached', '--cac', '-nq', '--no-d', 'a')
    assert (r.root / 'a').is_file() and r.setup('ls-files', 'a') == b''
    yield step('rm', '-rq', 'sub', '--no-qu', '--spar', '--no-sp')
    yield step('rm', '--ignore-un', '--no-ig', 'missing')
    yield step('rm', '--ig', 'missing', 'b')
    assert r.setup('ls-files') == b''


def remove_force(r):
    tracked(r, 'a', 'b')
    r.write('a', b'local changes\n')
    yield step('rm', '-f', '--no-fo', 'a')
    assert (r.root / 'a').read_bytes() == b'local changes\n'
    yield step('rm', '--no-f', '--for', '-q', 'a')
    assert not (r.root / 'a').exists()


def remove_file(r):
    tracked(r, 'a', 'b', 'c\nname')
    r.write('--help-all', b'a\n')
    yield step('rm', '--pathspec-fr', '--help-all', '--no-pathspec-fr')
    assert not (r.root / 'a').exists()
    yield step('rm', '--pathspec-fi', '--no-pathspec-fi', '--pathspec-fr=-', data=b'b\n')
    yield step('rm', '--pathspec-fr=-', '--pathspec-fi', data=b'c\nname\0')
    assert r.setup('ls-files') == b''


def remove_optional(r):
    tracked(r, 'sub/a', 'sub/b', 'sub/c')
    r.write('list', b'sub/a\n')
    r.write('replacement', b'sub/b\n')
    yield step('rm', '--pathspec-fr=list', '--pathspec-fr=:(optional)absent')
    yield step('rm', '--pathspec-fr=:(optional)replacement')
    yield step('-C', 'sub', 'rm', '--pathspec-fr=list', '--pathspec-fr=', 'c')
    assert r.setup('ls-files') == b''


def remove_prefix(r):
    tracked(r, 'sub/a', 'sub/nested/b', 'sub2/keep', 'outside')
    yield step('-C', 'sub', 'rm', '--pathspec-from-file=-', data=b'a\n')
    assert (r.root / 'sub/a').is_file()
    yield step('-C', 'sub', 'rm', '-n')
    yield step('-C', 'sub', 'rm', '-rn')
    yield step('-C', 'sub', 'rm', '-r')
    assert r.setup('ls-files') == b'outside\nsub2/keep\n'
    assert not (r.root / 'sub').exists()


def remove_invalid(r):
    tracked(r, 'a')
    for args in [('--pathspec-fr',), ('--pathspec-fi', 'a'), ('--pathspec-fr=-', 'a'),
                 ('--no-pathspec-fr=x',), ('--pa', 'a'), ('--no-pa', 'a'), ('--pathspec-fr=-', '--bogus')]:
        yield step('rm', *args, data=b'a\n')
    assert (r.root / 'a').is_file() and r.setup('ls-files') == b'a\n'


def usage(r, command):
    tracked(r, 'a')
    for flag in ('-h', '--help-all', '-nh', '--no-', '--dry=no', '--no-f=yes', '--unknown', '-nz'):
        yield step(command, flag)
    if command == 'mv':
        yield step('mv', 'a')
    yield step(command, '../outside', '--help-all')
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield step(command, '--dry', 'a')
    assert r.setup('ls-files') == b'a\n'


cases = {
    'mv.dash-operands': move_dash,
    'mv.dash-batch': move_batch,
    'mv.literal-names': move_literal,
    'mv.literal-prefix': move_prefix,
    'mv.option-order': move_order,
    'mv.replace-link': move_replace_link,
    'mv.replace-batch': move_replace_batch,
    'mv.sibling-parents': move_siblings,
    'mv.skip': move_skip,
    'mv.duplicate': move_duplicate,
    'mv.skip-directory': move_skip_directory,
    'mv.error-order': move_error_order,
    'mv.destination-parent': move_destination_parent,
    'mv.self': move_self,
    'mv.skip-conflict': move_skip_conflict,
    'mv.option-usage': lambda r: usage(r, 'mv'),
    'rm.dash-operands': remove_dash,
    'rm.option-order': remove_order,
    'rm.force-order': remove_force,
    'rm.file-order': remove_file,
    'rm.file-optional': remove_optional,
    'rm.file-errors': remove_invalid,
    'rm.option-prefix': remove_prefix,
    'rm.option-usage': lambda r: usage(r, 'rm'),
}
