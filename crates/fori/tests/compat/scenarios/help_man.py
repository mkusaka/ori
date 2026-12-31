"""Exercise configured manual viewers without opening a system manual reader."""
import os

from . import step


CAPTURE = 'printf "%s\\n"'


def custom(r, case):
    r.setup('config', 'man.viewer', 'Capture')
    r.setup('config', 'man.capture.cmd', CAPTURE)
    if case == 'pages':
        for topic in ('status', 'revisions', 'gitignore', 'scalar', 'commit-tree', 'unknownpage'):
            yield step('help', topic)
    elif case == 'formats':
        yield step('help', '-m', 'status')
        yield step('-c', 'help.format=web', 'help', '--man', 'add')
        yield step('-c', 'help.format=info', 'commit', '--help', '-m')
        yield step('-c', 'help.format=man', '--help', 'log')
    elif case == 'alias':
        r.setup('config', 'alias.safealias', '!: >invoked')
        r.setup('config', 'alias.inspectalias', 'add -A')
        yield step('safealias', '--help')
        yield step('help', 'inspectalias')
        yield step('inspectalias', '--help')
        yield step('-c', 'help.autocorrect=immediate', 'statsu', '--help')
    elif case == 'helper':
        r.write('bin/git-manualprobe', b'#!/bin/sh\n: >invoked\n').chmod(0o755)
        r.env['PATH'] = 'bin:' + r.env['PATH']
        yield step('manualprobe', '--help')
        yield step('help', 'manualprobe')
    elif case == 'directory':
        r.write('sub/keep', b'unchanged')
        r.setup('config', 'man.capture.cmd', CAPTURE + ' "$GIT_PREFIX" >>record')
        yield step('-C', 'sub', 'help', 'status')
        assert (r.root / 'record').read_bytes() == b'sub/\ngit-status\n'
        assert not (r.root / 'sub/record').exists()
    elif case == 'path':
        r.setup('config', 'man.capture.cmd', CAPTURE + ' "${MANPATH#*:}"')
        for path in (None, '', 'one:two:', os.fsdecode(b'raw-\xff:three')):
            if path is None:
                r.env.pop('MANPATH', None)
            else:
                r.env['MANPATH'] = path
            yield step('help', 'status')
    elif case == 'parameters':
        r.setup('config', 'man.capture.cmd', CAPTURE + ' "$GIT_CONFIG_PARAMETERS"')
        r.env['SAMPLE'] = 'two words'
        yield step('-c', 'sample.a=one', '--config-env=sample.b=SAMPLE', 'help', 'log')
        yield step('-c', 'sample.bare', '-c', "sample.c=can't", 'add', '--help')
    elif case == 'overrides':
        yield step('-c', 'man.CAPTURE.cmd=echo last', 'help', 'add')
        yield step('-c', 'man.capture.cmd=echo first', '-c', 'man.Capture.cmd=echo second', 'help', 'add')
        yield step('-c', 'man.viewer=other', '-c', 'man.other.cmd=: >invoked', 'help', 'add')
    elif case == 'exit':
        r.setup('config', '--add', 'man.viewer', 'second')
        r.setup('config', 'man.second.cmd', ': >invoked')
        for code in (1, 7, 127):
            yield step('-c', f'man.capture.cmd=exit {code}; :', 'help', 'add')
    elif case == 'warnings':
        for key in ('man.man.cmd', 'man.woman.cmd', 'man.Konqueror.cmd', 'man.wom.cmd',
                    'man.Other.path', 'man.custom.tool.path', 'man.unrelated.option'):
            yield step('-c', key + '=: >invoked', 'help', 'status')
    else:
        r.setup('config', 'man.capture.cmd', ': >invoked')
        for key in ('help.format=bad', 'man.viewer', 'man.other.cmd', 'man.man.path'):
            yield step('-c', 'man.other.path=ignored', '-c', key, 'help', 'status')
        yield step('-c', 'man.other.path=ignored', 'help', '--guides')
        yield step('-c', 'man.other.path=ignored', 'help')
    assert not (r.root / 'invoked').exists()


def readers(r, case):
    r.write('reader path', b'#!/bin/sh\nprintf "reader:%s\\n" "$@"\n').chmod(0o755)
    r.setup('config', 'man.man.path', './reader path')
    r.setup('config', 'man.extra.cmd', CAPTURE + ' extra')
    r.env.pop('GIT_MAN_VIEWER', None)
    if case == 'default':
        yield step('help', 'status')
        yield step('-c', 'man.viewer=MAN', 'help', 'revisions')
        yield step('-c', 'man.viewer=other', 'log', '--help')
    elif case == 'environment':
        for name in ('extra', 'EXTRA', 'badviewer', '', os.fsdecode(b'raw\xff')):
            r.env['GIT_MAN_VIEWER'] = name
            yield step('help', 'add')
    elif case == 'order':
        r.env['GIT_MAN_VIEWER'] = 'man'
        yield step('-c', 'man.viewer=missing', '-c', 'man.viewer=extra', 'help', 'status')
        yield step('-c', 'man.viewer=extra', '-c', 'man.viewer=missing', 'help', 'status')
        yield step('-c', 'man.viewer=missing', '-c', 'man.viewer=missing', 'help', 'status')
    elif case == 'failure':
        r.env['GIT_MAN_VIEWER'] = 'extra'
        r.write('denied', b'#!/bin/sh\n: >invoked\n').chmod(0o644)
        for file in ('./missing', './denied'):
            yield step('-c', 'man.viewer=man', '-c', 'man.man.path=' + file, 'help', 'status')
    else:
        r.setup('config', 'man.viewer', 'man')
        r.env['GIT_MAN_VIEWER'] = 'extra'
        r.write('reader path', b'#!/bin/sh\nexit 9\n').chmod(0o755)
        yield step('help', 'status')
    assert not (r.root / 'invoked').exists()


def outside(r):
    r.cwd = r.base
    try:
        args = ('-c', 'man.viewer=outside', '-c', 'man.outside.cmd=' + CAPTURE)
        yield step(*args, 'help', 'revisions')
        yield step(*args, 'status', '--help')
    finally:
        r.cwd = r.root


cases = {
    'tools.man-pages': lambda r: custom(r, 'pages'),
    'tools.man-formats': lambda r: custom(r, 'formats'),
    'tools.man-alias': lambda r: custom(r, 'alias'),
    'tools.man-helper': lambda r: custom(r, 'helper'),
    'tools.man-directory': lambda r: custom(r, 'directory'),
    'tools.man-path': lambda r: custom(r, 'path'),
    'tools.man-parameters': lambda r: custom(r, 'parameters'),
    'tools.man-overrides': lambda r: custom(r, 'overrides'),
    'tools.man-exit': lambda r: custom(r, 'exit'),
    'tools.man-warnings': lambda r: custom(r, 'warnings'),
    'tools.man-invalid': lambda r: custom(r, 'invalid'),
    'tools.man-default': lambda r: readers(r, 'default'),
    'tools.man-environment': lambda r: readers(r, 'environment'),
    'tools.man-order': lambda r: readers(r, 'order'),
    'tools.man-failure': lambda r: readers(r, 'failure'),
    'tools.man-child-status': lambda r: readers(r, 'status'),
    'tools.man-outside': outside,
}
