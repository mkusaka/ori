"""A binary notice may accompany a selectable deletion or mode change."""
import os

from . import step


def structural(r, kind, case):
    delete = kind == 'delete'
    name = {'quote': 'two\twords', 'spaces': 'two words'}.get(case, 'file')
    before, after = b'base\0bytes\n', b'changed\0bytes\n'
    if case == 'attribute':
        before, after = b'base\n', b'changed\n'
        r.write('.gitattributes', b'file -diff\n')
    path = r.write(name, before)
    os.utime(path, (1600000000,) * 2)
    for text in ('a', 'z'):
        os.utime(r.write(text, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    if delete:
        path.unlink()
    else:
        path.write_bytes(after)
        path.chmod(0o755)
    options = []
    flags = []
    answers = b'y\n'
    if case in ('full', 'known', 'manual-known', 'manual-no', 'manual-delete'):
        options = ['-c', 'core.abbrev=no']
    if case in ('known', 'manual-known', 'manual-no'):
        r.setup('hash-object', '-w', name)
    if case == 'color':
        options = ['-c', 'color.ui=always']
    if case == 'reject':
        answers = b'n\n'
    if case == 'repeat':
        answers = b'p\ny\n'
    if case.startswith('manual'):
        flags = ['--no-auto-advance']
        answers = b'y\nn\nq\n' if case == 'manual-no' else b'y\nq\n'
    if case == 'mixed':
        for text in ('a', 'z'):
            r.write(text, b'updated\n')
        answers = b'y\ny\ny\n'
    yield step(*options, 'stage' if case == 'quote' else 'add', '-p', *flags, data=answers)
    accepted = case in ('known', 'manual-known', 'manual-delete') or delete and case == 'full'
    if delete:
        assert not path.exists()
    else:
        assert path.read_bytes() == after
    if accepted and delete:
        assert not r.setup('ls-files', '--', name)
    else:
        assert r.setup('show', ':' + name) == (after if accepted else before)
        assert r.setup('ls-files', '-s', '--', name).startswith(b'100755 ' if accepted else b'100644 ')
    if case == 'mixed':
        assert r.setup('diff', '--cached', '--name-only') == b'a\nz\n'
    yield step('ls-files', '-s')
    yield step('diff-files', '--raw')


cases = {
    'ordinary.stage-structure-delete': lambda r: structural(r, 'delete', 'base'),
    'ordinary.stage-structure-delete-reject': lambda r: structural(r, 'delete', 'reject'),
    'ordinary.stage-structure-delete-manual': lambda r: structural(r, 'delete', 'manual'),
    'ordinary.stage-structure-delete-full': lambda r: structural(r, 'delete', 'full'),
    'ordinary.stage-structure-delete-manual-full': lambda r: structural(r, 'delete', 'manual-delete'),
    'ordinary.stage-structure-delete-repeat': lambda r: structural(r, 'delete', 'repeat'),
    'ordinary.stage-structure-delete-color': lambda r: structural(r, 'delete', 'color'),
    'ordinary.stage-structure-delete-quote': lambda r: structural(r, 'delete', 'quote'),
    'ordinary.stage-structure-delete-attr': lambda r: structural(r, 'delete', 'attribute'),
    'ordinary.stage-structure-delete-mixed': lambda r: structural(r, 'delete', 'mixed'),
    'ordinary.stage-structure-mode': lambda r: structural(r, 'mode', 'base'),
    'ordinary.stage-structure-mode-reject': lambda r: structural(r, 'mode', 'reject'),
    'ordinary.stage-structure-mode-manual': lambda r: structural(r, 'mode', 'manual'),
    'ordinary.stage-structure-mode-missing': lambda r: structural(r, 'mode', 'full'),
    'ordinary.stage-structure-mode-known': lambda r: structural(r, 'mode', 'known'),
    'ordinary.stage-structure-mode-manual-known': lambda r: structural(r, 'mode', 'manual-known'),
    'ordinary.stage-structure-mode-manual-no': lambda r: structural(r, 'mode', 'manual-no'),
    'ordinary.stage-structure-mode-repeat': lambda r: structural(r, 'mode', 'repeat'),
    'ordinary.stage-structure-mode-color': lambda r: structural(r, 'mode', 'color'),
    'ordinary.stage-structure-mode-quote': lambda r: structural(r, 'mode', 'quote'),
    'ordinary.stage-structure-mode-spaces': lambda r: structural(r, 'mode', 'spaces'),
    'ordinary.stage-structure-mode-attr': lambda r: structural(r, 'mode', 'attribute'),
    'ordinary.stage-structure-mode-mixed': lambda r: structural(r, 'mode', 'mixed'),
}
