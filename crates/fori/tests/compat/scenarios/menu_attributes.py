"""Interactive lists use pathspecs, but each chosen row is a literal path."""
import os

from . import step


NAMES = ('a', 'b', 'dir/c', 'dir/d')
RULES = b'a pick\nc pick\n'


def setup(r):
    for name in NAMES:
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.write('.gitattributes', RULES)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in NAMES:
        r.write(name, b'changed\n')


def update(r, case):
    setup(r)
    args = ['add', '-i', ':(attr:pick)']
    paths = ('a', 'dir/c')
    if case == 'index':
        (r.root / '.gitattributes').unlink()
    elif case == 'work':
        r.write('.gitattributes', b'b pick\n')
        paths = ('b',)
    elif case == 'nested':
        r.write('dir/.gitattributes', b'c -pick\nd pick\n')
        paths = ('a', 'dir/d')
    elif case == 'exclude':
        args = ['stage', '-i', *NAMES, ':(exclude,attr:pick)']
        paths = ('b', 'dir/d')
    elif case == 'prefix':
        args = ['-C', 'dir', 'add', '-i', ':(attr:pick)']
        paths = ('dir/c',)
    elif case == 'mode':
        (r.root / 'b').chmod(0o755)
        args = ['add', '-i', ':(attr:builtin_objectmode=100755)']
        paths = ('b',)
    elif case == 'delete':
        (r.root / 'a').unlink()
    yield step(*args, data=b'u\n*\ns\nq\n')
    assert r.setup('diff', '--cached', '--name-only').splitlines() == [p.encode() for p in paths]
    yield step('diff', '--cached', '--raw')


def staged(r, case):
    setup(r)
    r.setup('add', *NAMES)
    if case == 'removed':
        r.setup('rm', '-qf', 'a')
    if case == 'both':
        r.write('dir/c', b'changed again\n')
    yield step('add', '-i', ':(attr:pick)', data=b'd\n1\nr\n*\ns\nq\n')
    assert r.setup('diff', '--cached', '--name-only') == b'b\ndir/d\n'
    yield step('ls-files', '-s')


def patch(r, manual):
    setup(r)
    args = ('--no-auto-advance',) if manual else ()
    answers = b'y\n>\nn\nq\n' if manual else b'y\nn\n'
    yield step('stage', '-i', *args, ':(attr:pick)', data=b'p\n*\n' + answers + b's\nq\n')
    assert r.setup('diff', '--cached', '--name-only') == b'a\n'
    yield step('diff', '--cached', '--raw')


def untracked(r, case):
    r.write('.gitattributes', b'*.txt pick\n' + (b'' if case == 'blocked' else b'dir pick\n'))
    r.write('.gitignore', b'ignored*\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('top.txt', 'skip', 'ignored.txt', 'dir/new.txt', 'dir/file'):
        r.write(name, b'new\n')
    args = ['add', '-i', ':(attr:pick)']
    expected = b'dir/new.txt\ntop.txt\n'
    if case == 'nested':
        r.write('dir/.gitattributes', b'new.txt -pick\nfile pick\n')
        expected = b'dir/file\ntop.txt\n'
    elif case == 'blocked':
        expected = b'top.txt\n'
    elif case == 'exclude':
        args = ['add', '-i', ':(attr:pick)', ':!dir']
        expected = b'top.txt\n'
    elif case == 'empty':
        args = ['add', '-i', ':(attr:noMatch)']
        expected = b''
    answers = b'a\n*\ns\nq\n' if expected else b'a\nq\n'
    yield step(*args, data=answers)
    assert r.setup('diff', '--cached', '--name-only') == expected
    yield step('ls-files', '-s')


cases = {
    'ordinary.menu-attr-update': lambda r: update(r, 'normal'),
    'ordinary.menu-attr-index': lambda r: update(r, 'index'),
    'ordinary.menu-attr-work': lambda r: update(r, 'work'),
    'ordinary.menu-attr-nested': lambda r: update(r, 'nested'),
    'ordinary.menu-attr-exclude': lambda r: update(r, 'exclude'),
    'ordinary.menu-attr-prefix': lambda r: update(r, 'prefix'),
    'ordinary.menu-attr-mode': lambda r: update(r, 'mode'),
    'ordinary.menu-attr-delete': lambda r: update(r, 'delete'),
    'ordinary.menu-attr-staged': lambda r: staged(r, 'normal'),
    'ordinary.menu-attr-removed': lambda r: staged(r, 'removed'),
    'ordinary.menu-attr-both': lambda r: staged(r, 'both'),
    'ordinary.menu-attr-patch': lambda r: patch(r, False),
    'ordinary.menu-attr-manual': lambda r: patch(r, True),
    'ordinary.menu-attr-untracked': lambda r: untracked(r, 'normal'),
    'ordinary.menu-attr-new-nested': lambda r: untracked(r, 'nested'),
    'ordinary.menu-attr-new-blocked': lambda r: untracked(r, 'blocked'),
    'ordinary.menu-attr-new-exclude': lambda r: untracked(r, 'exclude'),
    'ordinary.menu-attr-empty': lambda r: untracked(r, 'empty'),
}
