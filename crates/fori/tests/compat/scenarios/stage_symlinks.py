"""Patch selection operates on the link text, never the destination file."""
import os

from . import step
from .switch import pin_replaced


def link(r, case):
    intent = case in ('intent', 'menu-intent', 'intent-edit', 'manual-intent')
    remove = case in ('delete', 'delete-edit', 'manual-delete', 'menu-delete')
    name = 'dir/link' if case == 'nested' else 'link'
    path = r.root / name
    path.parent.mkdir(exist_ok=True)
    r.write('target', b'not the link text\n')
    if not intent:
        path.symlink_to('old')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    if not intent:
        path.unlink()
    new = {'nested': '../target', 'dangling': 'missing', 'multiline': 'first\nsecond',
           'fix': 'target  ', 'strict': 'target  '}.get(case, 'target')
    if case == 'emulated':
        r.setup('config', 'core.symlinks', 'false')
        r.write(name, new.encode())
    elif not remove:
        path.symlink_to(new)
    if intent:
        r.setup('add', '-N', name)
    if case in ('attributes', 'menu-attributes', 'attributes-edit'):
        r.write('.gitattributes', b'link -diff filter=unused working-tree-encoding=invalid\n')
        r.setup('config', 'filter.unused.clean', 'touch invoked; exit 1')
        r.setup('config', 'filter.unused.required', 'true')
    if case == 'nested':
        r.write('dir/.gitattributes', b'link pick\n')
    if case == 'incomplete':
        r.setup('config', 'core.whitespace', 'incomplete-line')
    if case in ('fix', 'strict', 'incomplete'):
        r.setup('config', 'apply.whitespace', 'fix' if case == 'fix' else 'error')
    if case.endswith('edit'):
        r.env['GIT_EDITOR'] = './editor'
        # Save the guide privately regardless of the editor draft's permissions.
        script = b'umask 077\ncp "$1" guide\n'
        if case == 'rewrite-edit':
            script += b'sed "s/^+target$/+reviewed/" guide >"$1"\n'
        r.write('editor', b'#!/bin/sh\nset -e\n' + script).chmod(0o755)
        yield step('add', '-e', '--', '--', name)
        assert b'120000' in (r.root / 'guide').read_bytes()
    elif case.startswith('menu'):
        yield step('stage', '-i', name, data=b'p\n*\ny\nq\n')
    elif case.startswith('manual'):
        data = b'y\nn\nq\n' if case == 'manual-no' else b'y\nq\n'
        yield step('add', '-p', '--no-auto-advance', name, data=data)
    else:
        spec = ':(attr:pick)' if case == 'nested' else name
        yield step('add', '-p', spec, data=b'n\n' if case == 'decline' else b'y\n')
    if remove:
        assert not path.is_symlink() and not r.setup('ls-files', '--', name)
    else:
        expected = {'decline': 'old', 'manual-no': 'old', 'strict': 'old',
                    'fix': 'target', 'rewrite-edit': 'reviewed'}.get(case, new)
        assert r.setup('show', ':' + name) == expected.encode()
        assert r.setup('ls-files', '-s', '--', name).startswith(b'120000 ')
        if case != 'emulated':
            assert os.readlink(path) == new
    assert not (r.root / 'invoked').exists()
    assert (r.root / 'target').read_bytes() == b'not the link text\n'
    yield step('ls-files', '-s')


def regular_intent(r):
    r.write('a', b'new\n')
    r.setup('add', '-N', 'a')
    yield step('add', '-i', data=b'p\n*\ny\nq\n')
    assert r.setup('show', ':a') == b'new\n'


def whitespace(command, ending):
    @pin_replaced
    def scenario(r):
        value = b'base' if ending is None else b'base  ' + ending
        if ending is None:
            r.setup('config', 'core.whitespace', 'incomplete-line')
        old, work = (b'changed\n', value) if command == 'add' else (value, b'changed\n')
        os.utime(r.write('a', old), (1600000000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        os.utime(r.write('a', work), (1600000010,) * 2)
        yield step('-c', 'apply.whitespace=warn', command, '-p', 'a', data=b'y\n')
        assert r.setup('show', ':a') == value
        assert (r.root / 'a').read_bytes() == value
    return scenario


cases = {
    'ordinary.stage-link-change': lambda r: link(r, 'change'),
    'ordinary.stage-link-decline': lambda r: link(r, 'decline'),
    'ordinary.stage-link-dangling': lambda r: link(r, 'dangling'),
    'ordinary.stage-link-delete': lambda r: link(r, 'delete'),
    'ordinary.stage-link-intent': lambda r: link(r, 'intent'),
    'ordinary.stage-link-multiline': lambda r: link(r, 'multiline'),
    'ordinary.stage-link-nested': lambda r: link(r, 'nested'),
    'ordinary.stage-link-emulated': lambda r: link(r, 'emulated'),
    'ordinary.stage-link-attributes': lambda r: link(r, 'attributes'),
    'ordinary.stage-link-fix': lambda r: link(r, 'fix'),
    'ordinary.stage-link-strict': lambda r: link(r, 'strict'),
    'ordinary.stage-link-incomplete': lambda r: link(r, 'incomplete'),
    'ordinary.stage-link-menu': lambda r: link(r, 'menu'),
    'ordinary.stage-link-menu-delete': lambda r: link(r, 'menu-delete'),
    'ordinary.stage-link-menu-attributes': lambda r: link(r, 'menu-attributes'),
    'ordinary.stage-link-menu-intent': lambda r: link(r, 'menu-intent'),
    'ordinary.stage-link-manual': lambda r: link(r, 'manual'),
    'ordinary.stage-link-manual-no': lambda r: link(r, 'manual-no'),
    'ordinary.stage-link-manual-delete': lambda r: link(r, 'manual-delete'),
    'ordinary.stage-link-manual-intent': lambda r: link(r, 'manual-intent'),
    'ordinary.stage-link-edit': lambda r: link(r, 'edit'),
    'ordinary.stage-link-edit-intent': lambda r: link(r, 'intent-edit'),
    'ordinary.stage-link-edit-delete': lambda r: link(r, 'delete-edit'),
    'ordinary.stage-link-edit-attributes': lambda r: link(r, 'attributes-edit'),
    'ordinary.stage-link-edit-rewrite': lambda r: link(r, 'rewrite-edit'),
    'ordinary.stage-link-menu-regular-intent': regular_intent,
    'ordinary.stage-link-add-incomplete': whitespace('add', None),
    'ordinary.stage-link-checkout-incomplete': whitespace('checkout', None),
    'ordinary.stage-link-restore-incomplete': whitespace('restore', None),
    'ordinary.stage-link-add-no-lf': whitespace('add', b''),
    'ordinary.stage-link-add-lf': whitespace('add', b'\n'),
    'ordinary.stage-link-checkout-no-lf': whitespace('checkout', b''),
    'ordinary.stage-link-checkout-lf': whitespace('checkout', b'\n'),
    'ordinary.stage-link-restore-no-lf': whitespace('restore', b''),
    'ordinary.stage-link-restore-lf': whitespace('restore', b'\n'),
}
