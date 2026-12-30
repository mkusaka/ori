"""The menu, hunk selector and standalone editor see different intent preimages."""
import os

from . import step


def setup(r, kind):
    r.write('base', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    path = r.root / 'file'
    if kind in ('file', 'executable', 'empty-file', 'gone-link'):
        path.symlink_to('old')
    else:
        path.write_bytes(b'unstaged\n')
    r.setup('add', '-N', 'file')
    path.unlink()
    if kind == 'link':
        path.symlink_to('base')
    elif not kind.startswith('gone'):
        path.write_bytes(b'' if kind.startswith('empty') else b'changed\n')
        if kind in ('executable', 'empty-mode'):
            path.chmod(0o755)
    return path


def select(r, kind, case='accept'):
    path = setup(r, kind)
    before = r.setup('ls-files', '-s', '--debug', 'file')
    selected = case not in ('no', 'undo', 'menu-empty', 'menu-binary', 'binary')
    if case in ('binary', 'menu-binary'):
        r.write('.gitattributes', b'file -diff\n')
    if case == 'driver':
        r.write('.gitattributes', b'file -diff filter=unexpected working-tree-encoding=invalid\n')
        r.setup('config', 'filter.unexpected.clean', 'touch invoked; exit 1')
        r.setup('config', 'filter.unexpected.required', 'true')
    if case.startswith('menu'):
        answers = {'menu-empty': b'u\np\nq\n', 'menu-binary': b'p\nq\n',
                   'menu-revert': b'r\n*\ns\nq\n'}.get(case, b'p\n*\ny\nq\n')
        yield step('stage', '-i', 'file', data=answers)
    elif case.startswith('edit'):
        script = b'#!/bin/sh\nset -e\numask 077\ncp "$1" guide\n'
        if case == 'edit-delete':
            script += b'awk \'/^diff --git / && ++n == 2 {exit} {print}\' guide >"$1"\n'
        if case == 'edit-target':
            script += b'sed "s/^+base$/+other/" guide >"$1"\n'
        r.write('editor', script).chmod(0o755)
        r.env['GIT_EDITOR'] = './editor'
        yield step('add', '-e', '--', '--', 'file')
        guide = (r.root / 'guide').read_bytes()
        assert guide.count(b'diff --git ') == (1 if kind.startswith('gone') else 2)
        assert b'deleted file mode ' in guide
    else:
        flags = ('--no-auto-advance',) if case in ('manual', 'undo') else ()
        answers = {'no': b'n\n', 'manual': b'y\nq\n', 'undo': b'y\nn\nq\n',
                   'repeat': b'p\ny\n'}.get(case, b'y\n')
        yield step('add', '-p', *flags, 'file', data=answers)
    if not selected:
        assert r.setup('ls-files', '-s', '--debug', 'file') == before
    elif kind.startswith('gone') or case in ('edit-delete', 'menu-revert'):
        assert not r.setup('ls-files', '--', 'file')
    else:
        mode = b'120000' if kind == 'link' else b'100755' if kind in ('executable', 'empty-mode') else b'100644'
        assert r.setup('ls-files', '-s', 'file').startswith(mode + b' ')
        expected = b'base' if kind == 'link' else b'' if kind.startswith('empty') else b'changed\n'
        assert r.setup('show', ':file') == (b'other' if case == 'edit-target' else expected)
        assert r.setup('diff', '--cached', '--name-only') == b'file\n'
    if kind == 'link':
        assert os.readlink(path) == 'base'
    elif kind.startswith('gone'):
        assert not path.exists() and not path.is_symlink()
    else:
        assert path.read_bytes() == (b'' if kind.startswith('empty') else b'changed\n')
    assert (r.root / 'base').read_bytes() == b'base\n'
    assert not (r.root / 'invoked').exists()
    yield step('ls-files', '-s')


cases = {
    'ordinary.stage-intent-link': lambda r: select(r, 'link'),
    'ordinary.stage-intent-file': lambda r: select(r, 'file'),
    'ordinary.stage-intent-exec': lambda r: select(r, 'executable'),
    'ordinary.stage-intent-empty-file': lambda r: select(r, 'empty-file'),
    'ordinary.stage-intent-link-no': lambda r: select(r, 'link', 'no'),
    'ordinary.stage-intent-file-no': lambda r: select(r, 'file', 'no'),
    'ordinary.stage-intent-link-manual': lambda r: select(r, 'link', 'manual'),
    'ordinary.stage-intent-file-manual': lambda r: select(r, 'file', 'manual'),
    'ordinary.stage-intent-link-undo': lambda r: select(r, 'link', 'undo'),
    'ordinary.stage-intent-file-undo': lambda r: select(r, 'file', 'undo'),
    'ordinary.stage-intent-link-driver': lambda r: select(r, 'link', 'driver'),
    'ordinary.stage-intent-file-binary': lambda r: select(r, 'file', 'binary'),
    'ordinary.stage-intent-gone': lambda r: select(r, 'gone'),
    'ordinary.stage-intent-gone-link': lambda r: select(r, 'gone-link'),
    'ordinary.stage-intent-gone-no': lambda r: select(r, 'gone', 'no'),
    'ordinary.stage-intent-gone-repeat': lambda r: select(r, 'gone-link', 'repeat'),
    'ordinary.stage-intent-gone-manual': lambda r: select(r, 'gone', 'manual'),
    'ordinary.stage-intent-gone-undo': lambda r: select(r, 'gone-link', 'undo'),
    'ordinary.stage-intent-menu-link': lambda r: select(r, 'link', 'menu'),
    'ordinary.stage-intent-menu-file': lambda r: select(r, 'file', 'menu'),
    'ordinary.stage-intent-menu-gone': lambda r: select(r, 'gone', 'menu'),
    'ordinary.stage-intent-menu-empty': lambda r: select(r, 'empty', 'menu-empty'),
    'ordinary.stage-intent-menu-revert': lambda r: select(r, 'empty', 'menu-revert'),
    'ordinary.stage-intent-menu-empty-mode': lambda r: select(r, 'empty-mode', 'menu'),
    'ordinary.stage-intent-menu-binary': lambda r: select(r, 'empty', 'menu-binary'),
    'ordinary.stage-intent-menu-link-binary': lambda r: select(r, 'link', 'menu-binary'),
    'ordinary.stage-intent-menu-file-binary': lambda r: select(r, 'file', 'menu-binary'),
    'ordinary.stage-intent-edit-link': lambda r: select(r, 'link', 'edit'),
    'ordinary.stage-intent-edit-file': lambda r: select(r, 'file', 'edit'),
    'ordinary.stage-intent-edit-empty': lambda r: select(r, 'empty-file', 'edit'),
    'ordinary.stage-intent-edit-gone': lambda r: select(r, 'gone', 'edit'),
    'ordinary.stage-intent-edit-delete': lambda r: select(r, 'file', 'edit-delete'),
    'ordinary.stage-intent-edit-target': lambda r: select(r, 'link', 'edit-target'),
}
