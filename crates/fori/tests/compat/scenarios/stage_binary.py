"""Check both menu diffstat classification and the paths offered for staging."""
import os

from . import edit_file, step


def mixed(r, case):
    middle = 'nested/b' if case == 'index' else 'b'
    names = ('a', middle, 'c')
    rules = {
        'attribute': '-diff', 'macro': 'binary', 'index': '-diff',
        'driver': 'diff=Photo', 'work': 'diff', 'manual-rule': '-diff',
        'manual-driver': 'diff=Photo', 'override': '-diff', 'reset': '-diff',
    }
    rule = rules.get(case)
    source = 'nested/.gitattributes' if case == 'index' else '.gitattributes'
    if rule:
        r.write(source, f'b {rule}\n'.encode())
    if rule == 'diff=Photo':
        r.setup('config', 'diff.Photo.binary', 'true')
    for name in names:
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    if case == 'index':
        (r.root / source).unlink()
    elif case == 'work':
        r.write(source, b'b -diff\n')
    elif case == 'override':
        r.write('.git/info/attributes', b'b diff\n')
    elif case == 'reset':
        r.write(source, b'b -diff\nb !diff\n')
    for name in names:
        r.write(name, b'changed\0bytes\n' if name == middle and not rule else b'changed\n')
    selected = ['a']
    answers = b'y\nn\n'
    options = []
    if case in ('override', 'reset'):
        answers = b'n\ny\nn\n'
        selected = ['b']
    if case.startswith('manual'):
        options = ['--no-auto-advance']
        if case == 'manual-last':
            names = names[:2]
            answers = b'y\n>\nn\nq\n'
        else:
            answers = b'n\n>\nn\n<\ny\nq\n'
            selected = ['c']
    yield step('add', '-p', *options, '--', *names, data=answers)
    assert r.setup('diff', '--cached', '--name-only').splitlines() == [p.encode() for p in selected]
    assert r.setup('show', ':' + middle) == (b'changed\n' if middle in selected else b'base\n')
    yield step('ls-files', '-s')


def text(r, case):
    # The NUL is outside the displayed hunk but inside the binary detection window.
    tail = b'context\n' * 10 + b'zero\0tail\n'
    old, new = b'base\n' + tail, b'changed\n' + tail
    edit_file.setup(r, b'cp "$1" guide\n', old, new)
    if case == 'driver':
        r.setup('config', 'diff.Photo.binary', 'false')
        r.write('.gitattributes', b'file diff=Photo\n')
    else:
        r.write('.gitattributes', b'file diff\n')
    if case == 'edit':
        yield step('add', '-e', 'file')
        assert b'+changed\n' in (r.root / 'guide').read_bytes()
    elif case == 'menu':
        yield step('stage', '-i', 'file', data=b'p\n*\ny\nq\n')
    else:
        yield step('add', '-p', 'file', data=b'y\n')
    assert r.setup('show', ':file') == new
    assert (r.root / 'file').read_bytes() == new
    yield step('diff-files', '--name-only')


def menu(r, case):
    rule = {'staged-old': '!diff', 'driver': 'diff=Photo', 'macro': 'binary'}.get(case, '-diff')
    r.write('.gitattributes', f'b {rule}\n'.encode())
    if case == 'driver':
        r.setup('config', 'diff.Photo.binary', 'true')
    base = b'base\0bytes\n' if case == 'staged-old' else b'base\n'
    path = r.write('b', base)
    os.utime(path, (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    if case in ('staged', 'staged-old', 'revert', 'both'):
        r.write('b', b'in index\n')
        r.setup('add', 'b')
    if case == 'mode':
        path.chmod(0o755)
    elif case == 'delete':
        path.unlink()
    elif case not in ('staged', 'revert'):
        r.write('b', b'working tree\n')
    before = r.setup('show', ':b')
    answers = {'update': b'u\n*\ns\nq\n', 'revert': b'r\n*\ns\nq\n',
               'driver': b'p\n*\nq\n'}.get(case, b'p\nq\n')
    yield step('add', '-i', 'b', data=answers)
    expected = {'update': b'working tree\n', 'revert': base}.get(case, before)
    assert r.setup('show', ':b') == expected
    yield step('ls-files', '-s')


cases = {
    'ordinary.stage-binary-attr': lambda r: mixed(r, 'attribute'),
    'ordinary.stage-binary-macro': lambda r: mixed(r, 'macro'),
    'ordinary.stage-binary-index': lambda r: mixed(r, 'index'),
    'ordinary.stage-binary-work': lambda r: mixed(r, 'work'),
    'ordinary.stage-binary-driver': lambda r: mixed(r, 'driver'),
    'ordinary.stage-binary-override': lambda r: mixed(r, 'override'),
    'ordinary.stage-binary-reset': lambda r: mixed(r, 'reset'),
    'ordinary.stage-binary-manual': lambda r: mixed(r, 'manual'),
    'ordinary.stage-binary-manual-rule': lambda r: mixed(r, 'manual-rule'),
    'ordinary.stage-binary-manual-driver': lambda r: mixed(r, 'manual-driver'),
    'ordinary.stage-binary-manual-last': lambda r: mixed(r, 'manual-last'),
    'ordinary.stage-binary-force-text': lambda r: text(r, 'attribute'),
    'ordinary.stage-binary-force-driver': lambda r: text(r, 'driver'),
    'ordinary.stage-binary-force-edit': lambda r: text(r, 'edit'),
    'ordinary.stage-binary-force-menu': lambda r: text(r, 'menu'),
    'ordinary.stage-binary-menu': lambda r: menu(r, 'work'),
    'ordinary.stage-binary-menu-macro': lambda r: menu(r, 'macro'),
    'ordinary.stage-binary-menu-driver': lambda r: menu(r, 'driver'),
    'ordinary.stage-binary-both': lambda r: menu(r, 'both'),
    'ordinary.stage-binary-staged': lambda r: menu(r, 'staged'),
    'ordinary.stage-binary-staged-old': lambda r: menu(r, 'staged-old'),
    'ordinary.stage-binary-mode': lambda r: menu(r, 'mode'),
    'ordinary.stage-binary-delete': lambda r: menu(r, 'delete'),
    'ordinary.stage-binary-update': lambda r: menu(r, 'update'),
    'ordinary.stage-binary-revert': lambda r: menu(r, 'revert'),
}
