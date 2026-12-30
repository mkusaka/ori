"""Menu replies can affect both the chosen rows and which prompt reads the next line."""
import os

from . import step


NAMES = ('alpha', 'alphabet', 'beta', 'delta')
COLOR = ('-c', 'color.interactive=always', '-c', 'color.interactive.error=green',
         '-c', 'color.interactive.prompt=yellow', '-c', 'color.interactive.help=cyan')


def setup(r):
    for name in NAMES:
        os.utime(r.write(name, b'old\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in NAMES:
        r.write(name, b'changed\n')


def update(r, replies, selected, color=False):
    setup(r)
    yield step(*(COLOR if color else ()), 'add', '-i', data=replies)
    expected = [NAMES[i - 1].encode() for i in selected]
    assert r.setup('diff', '--cached', '--name-only').splitlines() == expected
    yield step('ls-files', '--stage')


def untracked(r):
    setup(r)
    for name in ('extra', 'extras', 'more'):
        r.write(name, b'new\n')
    yield step('stage', '-i', data=b'add untracked\nextra\n\ns\nq\n')
    assert r.setup('diff', '--cached', '--name-only') == b'extra\n'


def revert(r):
    setup(r)
    r.setup('add', '.')
    yield step('add', '-i', data=b'r\n*,-alpha,-3\ns\nq\n')
    assert r.setup('diff', '--cached', '--name-only') == b'alpha\nbeta\n'


def patch(r):
    setup(r)
    yield step('add', '-i', data=b'p\nalpha\n\ny\ns\nq\n')
    assert r.setup('diff', '--cached', '--name-only') == b'alpha\n'


def review(r):
    setup(r)
    r.setup('add', '.')
    before = (r.root / '.git/index').read_bytes()
    yield step(*COLOR, 'add', '-i', data=b'd\n?\nalpha\nd\nwrong\nq\n')
    assert (r.root / '.git/index').read_bytes() == before


def punctuation(r):
    for name in ('+1', 'a', 'aa', 'b'):
        r.write(name, b'new\n')
    yield step('add', '-i', data=b'a\n+1,a\n\nq\n')
    assert r.setup('ls-files') == b'+1\na\n'


cases = {
    'ordinary.menu-input-exact': lambda r: update(r, b'u\nalpha\n\nq\n', (1,)),
    'ordinary.menu-input-ambiguous': lambda r: update(r, b'u\nal\nb\n\nq\n', (3,)),
    'ordinary.menu-input-mixed': lambda r: update(r, b'u\nalpha,3-4,-b\n\nq\n', (1, 4)),
    'ordinary.menu-input-stop': lambda r: update(r, b'u\n1,wrong,4\n\nq\n', (1,)),
    'ordinary.menu-input-open': lambda r: update(r, b'u\n2-,-3\n\nq\n', (2, 4)),
    'ordinary.menu-input-plus': lambda r: update(r, b'u\n+1\n\nq\n', ()),
    'ordinary.menu-input-range-error': lambda r: update(r, b'u\n1-+2\n1--\n\nq\n', ()),
    'ordinary.menu-input-space': lambda r: update(r, b'u\n1\n  \n-1,2\n\nq\n', (2,)),
    'ordinary.menu-input-leading': lambda r: update(r, b'u\n *\n-1\n\nq\n', (2, 3, 4)),
    'ordinary.menu-input-all-but': lambda r: update(r, b'u\n*,-2\ns\nq\n', (1, 3, 4)),
    'ordinary.menu-input-clear': lambda r: update(r, b'u\n1-3\n-*\n4\n\nq\n', (4,)),
    'ordinary.menu-input-crlf': lambda r: update(r, b'u\r\n?\r\n2\t3\r\n\r\nq\r\n', (2, 3)),
    'ordinary.menu-input-command': lambda r: update(r, b'update,ignored\n1\n\nq next\n', (1,)),
    'ordinary.menu-input-singleton': lambda r: update(r, b'2-3\n2-2\n2\n\n7-7\n', (2,)),
    'ordinary.menu-input-zero': lambda r: update(r, b'02\n03\n\n07\n', (3,)),
    'ordinary.menu-input-empty': lambda r: update(r, b',,\n,up\n,\nalpha\n\n,q\n', (1,)),
    'ordinary.menu-input-help': lambda r: update(r, b'?\nh\n? \nu\n?\n al\n\nq\n', (), True),
    'ordinary.menu-input-error': lambda r: update(r, b'unknown,foo\nu\n1,-bad,2\n\nq\n', (1,), True),
    'ordinary.menu-input-eof': lambda r: update(r, b'u\nalpha', (1,)),
    'ordinary.menu-input-untracked': untracked,
    'ordinary.menu-input-revert': revert,
    'ordinary.menu-input-patch': patch,
    'ordinary.menu-input-review': review,
    'ordinary.menu-input-punctuation': punctuation,
}
