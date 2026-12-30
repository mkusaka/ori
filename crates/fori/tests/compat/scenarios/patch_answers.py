"""Interactive replies determine which bytes may be staged."""
import os

from . import step


COLOUR = ('-c', 'color.interactive=always')
CUSTOM = (*COLOUR, '-c', 'color.interactive.help=cyan', '-c', 'color.interactive.error=bold yellow')


def prepare(r, count=2):
    lines = [b'old %d\n' % i for i in range(count * 10)]
    os.utime(r.write('file', b''.join(lines)), (1600000000,) * 2)
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    for i in range(0, len(lines), 10):
        lines[i] = b'new %d\n' % i
    r.write('file', b''.join(lines))


def selected(r, *accepted):
    expected = r.setup('show', 'HEAD:file').splitlines(keepends=True)
    for i in accepted:
        expected[i] = b'new %d\n' % i
    assert r.setup('show', ':file') == b''.join(expected)


def decisions(r):
    prepare(r)
    yield step('add', '-p', data=b' y\ny \na\t\nyes\nQ\n')
    selected(r)
    yield step('stage', '-p', data=b'Y\r\nN\n')
    selected(r, 0)


def revisit(r):
    prepare(r, 3)
    yield step('add', '-p', data=b'Y\nK\nD\n')
    selected(r, 0)
    yield step('add', '-p', data=b'N\nK\nA\n')
    selected(r, 0, 20)


def search(r):
    prepare(r, 3)
    yield step('add', '-p', data=b'/new\nY\n/^\\+new 20$\nY\nQ\n')
    selected(r, 0, 20)


def wrap(r):
    prepare(r, 3)
    yield step('stage', '-p', data=b'g3\n/\nnew 10\n/\n\nY\nQ\n')
    selected(r, 10)


def jump(r):
    prepare(r, 3)
    yield step(*CUSTOM, 'add', '-p', data=b'g1\ng0\ng-1\ng4\ngfoo\n/missing\nG2\ng\n 2 \ny\nq\n')
    selected(r, 10)


def pages(r):
    prepare(r, 21)
    yield step('add', '-p', '-U0', data=b'g\n\n21\nq\n')
    selected(r)
    yield step('add', '-p', '-U1', data=b'g\n\n21\ny\nq\n')
    selected(r, 200)


def help_and_errors(r):
    prepare(r, 1)
    yield step(*COLOUR, 'add', '-p', data=b'?\nK\nJ\nj\nk\ng2\n/re\ns\n!\nn\n')
    selected(r)
    yield step(*CUSTOM, 'stage', '-p', '--no-auto-advance', data=b'>\n<\nY\n?\nQ\n')
    selected(r, 0)
    yield step(*CUSTOM, 'add', '-p')


def manual(r):
    prepare(r)
    yield step(*CUSTOM, 'add', '-p', '--no-auto-advance', data=b'?\ny\nj\n?\nn\n?\nQ\n')
    selected(r, 0)


def unavailable(r):
    r.write('empty', b'')
    r.setup('add', '-N', 'empty')
    yield step(*COLOUR, 'add', '-p', data=b'?\ne\nn\n')
    r.write('binary', b'\0old')
    r.setup('add', 'binary')
    r.write('binary', b'\0changed')
    yield step(*CUSTOM, 'add', '-p', 'binary')
    assert r.setup('show', ':binary') == b'\0old'


cases = {
    'ordinary.patch-decisions': decisions,
    'ordinary.patch-revisit': revisit,
    'ordinary.patch-search': search,
    'ordinary.patch-wrap': wrap,
    'ordinary.patch-jump': jump,
    'ordinary.patch-pages': pages,
    'ordinary.patch-help-errors': help_and_errors,
    'ordinary.patch-manual-help': manual,
    'ordinary.patch-unavailable': unavailable,
}
