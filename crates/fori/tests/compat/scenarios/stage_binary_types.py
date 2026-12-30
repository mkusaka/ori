"""A binary notice has no payload; a full index line can identify stored bytes."""
import os

from . import step


def conversion(r, to_link, case):
    name = 'two\twords' if case == 'quote' else 'file'
    path = r.root / name
    data = b'bytes\0here\n'
    if case == 'attribute':
        data = b'plain\n'
        r.write('.gitattributes', b'file -diff\n')
    r.write('target', b'untouched\n')
    if to_link:
        path.write_bytes(data)
        os.utime(path, (1600000000,) * 2)
    else:
        path.symlink_to('target')
    r.write('z', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    path.unlink()
    if to_link:
        path.symlink_to('target')
    else:
        path.write_bytes(data)
    full = case not in ('short', 'short-manual', 'short-mixed')
    if full:
        r.setup('config', 'core.abbrev', 'no')
    if case == 'known':
        r.setup('hash-object', '-w', name)
    if case.endswith('mixed'):
        r.write('z', b'later\n')
    if case == 'color':
        r.setup('config', 'color.ui', 'always')
    flags = ['--no-auto-advance'] if 'manual' in case else []
    answers = {'decline': 'nn', 'keep': 'ny', 'remove': 'yn', 'quit': 'yq', 'repeat': 'pyy',
               'manual-undo': 'y>y<nq', 'manual-redo': 'n>y<yq'}
    replies = answers.get(case, 'y>yq' if flags else 'yyy')
    yield step('add', '-p', *flags, data=b''.join(c.encode() + b'\n' for c in replies))
    removed = (full or not to_link) and case not in ('decline', 'keep', 'manual-undo')
    added = to_link and removed and case not in ('remove', 'quit')
    if removed and not added:
        assert not r.setup('ls-files', '--', name)
    else:
        link = added or not to_link
        assert r.setup('show', ':' + name) == (b'target' if link else data)
        assert r.setup('ls-files', '-s', '--', name).startswith(b'120000 ' if link else b'100644 ')
    if case.endswith('mixed'):
        assert r.setup('show', ':z') == b'later\n'
    if to_link:
        assert os.readlink(path) == 'target'
    else:
        assert path.read_bytes() == data
    assert (r.root / 'target').read_bytes() == b'untouched\n'
    yield step('ls-files', '-s')
    yield step('diff-files', '--raw')


def edit(r, case):
    name = 'two\twords' if case == 'quote' else 'file'
    path = r.root / name
    old, new = b'old\0data', b'new\0data'
    if case == 'attribute':
        r.write('.gitattributes', b'file -diff\n')
        old, new = b'old\n', b'new\n'
    r.write('stored', new)
    r.write('z', b'base\n')
    if case == 'from-link':
        path.symlink_to('stored')
    elif case != 'intent':
        path.write_bytes(old)
        os.utime(path, (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    path.unlink(missing_ok=True)
    if case == 'to-link':
        path.symlink_to('stored')
    elif case != 'delete':
        path.write_bytes(new)
        if case == 'mode':
            path.chmod(0o755)
        if case == 'intent':
            r.setup('add', '-N', name)
    script = b'#!/bin/sh\nset -e\numask 077\ncp "$1" guide\n'
    if case in ('mixed', 'omit', 'edit-text'):
        r.write('z', b'changed\n')
    if case == 'omit':
        script += b'sed -n "/^diff --git a\\/z /,\\$p" guide >"$1"\n'
    if case == 'edit-text':
        script += b'sed "s/^+changed$/+edited/" guide >"$1"\n'
    r.write('editor', script).chmod(0o755)
    r.env['GIT_EDITOR'] = './editor'
    yield step('-c', 'core.abbrev=no', 'stage', '-e')
    assert b'Binary files ' in (r.root / 'guide').read_bytes()
    if case == 'delete':
        assert not r.setup('ls-files', '--', name) and not path.exists()
    else:
        mode = b'120000' if case == 'to-link' else b'100755' if case == 'mode' else b'100644'
        assert r.setup('ls-files', '-s', '--', name).startswith(mode + b' ')
        assert r.setup('show', ':' + name) == (b'stored' if case == 'to-link' else old if case == 'omit' else new)
        if case == 'to-link':
            assert os.readlink(path) == 'stored'
        else:
            assert path.read_bytes() == new
    assert (r.root / 'stored').read_bytes() == new
    assert r.setup('show', ':z') == (b'edited\n' if case == 'edit-text' else (r.root / 'z').read_bytes())
    yield step('ls-files', '-s')
    yield step('diff-files', '--raw')


cases = {
    'ordinary.binary-type-short': lambda r: conversion(r, True, 'short'),
    'ordinary.binary-type-short-manual': lambda r: conversion(r, True, 'short-manual'),
    'ordinary.binary-type-short-mixed': lambda r: conversion(r, True, 'short-mixed'),
    'ordinary.binary-type-link': lambda r: conversion(r, True, 'full'),
    'ordinary.binary-type-remove': lambda r: conversion(r, True, 'remove'),
    'ordinary.binary-type-quit': lambda r: conversion(r, True, 'quit'),
    'ordinary.binary-type-decline': lambda r: conversion(r, True, 'decline'),
    'ordinary.binary-type-keep': lambda r: conversion(r, True, 'keep'),
    'ordinary.binary-type-manual': lambda r: conversion(r, True, 'manual'),
    'ordinary.binary-type-undo': lambda r: conversion(r, True, 'manual-undo'),
    'ordinary.binary-type-redo': lambda r: conversion(r, True, 'manual-redo'),
    'ordinary.binary-type-attribute': lambda r: conversion(r, True, 'attribute'),
    'ordinary.binary-type-repeat': lambda r: conversion(r, True, 'repeat'),
    'ordinary.binary-type-quote': lambda r: conversion(r, True, 'quote'),
    'ordinary.binary-type-color': lambda r: conversion(r, True, 'color'),
    'ordinary.binary-type-file': lambda r: conversion(r, False, 'short'),
    'ordinary.binary-type-file-keep': lambda r: conversion(r, False, 'keep'),
    'ordinary.binary-type-file-known': lambda r: conversion(r, False, 'known'),
    'ordinary.binary-type-file-attribute': lambda r: conversion(r, False, 'attribute'),
    'ordinary.binary-type-file-mixed': lambda r: conversion(r, False, 'mixed'),
    'ordinary.binary-type-file-manual': lambda r: conversion(r, False, 'manual'),
    'ordinary.binary-type-edit-replace': lambda r: edit(r, 'replace'),
    'ordinary.binary-type-edit-mode': lambda r: edit(r, 'mode'),
    'ordinary.binary-type-edit-delete': lambda r: edit(r, 'delete'),
    'ordinary.binary-type-edit-to-link': lambda r: edit(r, 'to-link'),
    'ordinary.binary-type-edit-from-link': lambda r: edit(r, 'from-link'),
    'ordinary.binary-type-edit-quote': lambda r: edit(r, 'quote'),
    'ordinary.binary-type-edit-attr': lambda r: edit(r, 'attribute'),
    'ordinary.binary-type-edit-intent': lambda r: edit(r, 'intent'),
    'ordinary.binary-type-edit-mixed': lambda r: edit(r, 'mixed'),
    'ordinary.binary-type-edit-omit': lambda r: edit(r, 'omit'),
    'ordinary.binary-type-edit-text': lambda r: edit(r, 'edit-text'),
}
