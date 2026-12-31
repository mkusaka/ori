"""Command help must not run a shell alias, dashed helper or corrected command."""
import os

from . import step


def setup(r):
    r.setup('config', 'help.format', 'web')
    r.setup('config', 'help.htmlpath', 'https://example.invalid/docs')
    r.setup('config', 'help.browser', 'capture')
    r.setup('config', 'browser.capture.cmd', 'printf "%s\\n"')
    r.setup('config', 'alias.safealias', '!: >invoked')
    r.setup('config', 'alias.inspectalias', 'status --short')
    r.write('sub/keep', b'unchanged\n')


def queries(r, *commands):
    setup(r)
    for command in commands:
        yield step(*command.split())
    assert not (r.root / 'invoked').exists() and not (r.root / 'sub/invoked').exists()


def definitions(r, case):
    setup(r)
    if case == 'ordered':
        r.setup('config', '--add', 'alias.inspectalias', 'log')
        yield step('help', 'InspectAlias')
        yield step('-c', 'alias.inspectalias=diff', 'inspectalias', '--help')
        yield step('-c', 'alias.inspectalias=show', 'help', 'inspectalias')
    elif case == 'exact':
        r.setup('config', 'alias.Mixed.command', 'show')
        yield step('help', 'Mixed')
        yield step('Mixed', '--help')
        yield step('help', 'mixed')
        yield step('-c', 'alias.Mixed.key=log', 'help', 'mixed.key')
    elif case == 'bytes':
        yield step('-c', os.fsdecode(b'alias.X\xff.command=!raw\xfe'), 'help', os.fsdecode(b'X\xff'))
        yield step('-c', 'alias.multiline=show\nlog', 'help', 'multiline')
        yield step('-c', 'alias.nothing=', 'nothing', '--help')
    elif case == 'quotes':
        for body in ("'diff' --stat", '"status" -s', 'log "unfinished', 'show trailing\\'):
            yield step('-c', 'alias.quoted=' + body, 'quoted', '--help')
    elif case == 'targets':
        for body in ('inspectalias', '-c demo.example=value status', 'revisions', 'gitignore', 'scalar'):
            yield step('-c', 'alias.inspecttarget=' + body, 'inspecttarget', '--help')
    elif case == 'missing':
        yield step('-c', 'alias.unknown', 'help', 'safealias')
        for args in (('help', 'latealias'), ('latealias', '--help'), ('latealias',)):
            yield step('-c', 'alias.latealias', '-c', 'alias.latealias=!: >invoked', *args)
    else:
        config = r.root / '.git/config'
        original = config.read_bytes()
        broken = original + b'[alias]\n latealias\n latealias = !: >invoked\n'
        config.write_bytes(broken)
        yield step('help', 'latealias')
        yield step('-C', 'sub', 'latealias', '--help')
        yield step('-C', 'sub', 'latealias')
        assert config.read_bytes() == broken
        config.write_bytes(original)
    assert not (r.root / 'invoked').exists()


def helpers(r, case):
    setup(r)
    r.write('bin/git-manualprobe', b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.setup('config', 'alias.manualprobe', '!: >invoked')
    r.env['PATH'] = 'bin:' + r.env['PATH']
    lock = r.write('.git/index.lock', b'peer')
    ino = lock.stat().st_ino
    config = (r.root / '.git/config').read_bytes()
    if case == 'precedence':
        yield step('manualprobe', '--help')
        yield step('help', 'manualprobe')
        yield step('-C', 'sub', 'manualprobe', '--help')
        yield step('-c', 'alias.status=!: >invoked', 'status', '--help')
    elif case == 'registered':
        r.write('bin/git-submodule', b'#!/bin/sh\n: >invoked\n').chmod(0o755)
        yield step('-c', 'alias.submodule=!: >invoked', 'submodule', '--help')
        yield step('-c', 'alias.nestedhelp=submodule status', 'nestedhelp', '--help')
    elif case == 'boundary':
        for name in ('manualprobe', 'safealias', 'inspectalias', 'add'):
            yield step(name, '--help', '-g')
            yield step(name, '--help', '--web', 'extra')
    else:
        yield step('-c', 'help.autocorrect=immediate', 'statsu', '--help')
        yield step('-c', 'help.autocorrect=immediate', 'manualporbe', '--help')
        yield step('-c', 'help.autocorrect=never', 'manualporbe', '--help')
    assert lock.stat().st_ino == ino and lock.read_bytes() == b'peer'
    assert (r.root / '.git/config').read_bytes() == config
    assert not (r.root / 'invoked').exists() and not (r.root / 'sub/invoked').exists()
    lock.unlink()


def settings(r, case):
    setup(r)
    r.setup('config', 'browser.capture.cmd', ': >invoked')
    if case == 'format':
        yield step('-c', 'help.format=bad', 'help', '-w', 'status')
        yield step('-c', 'help.format=bad', '-c', 'help.format=web', 'safealias', '--help')
        yield step('-c', 'help.format=bad', 'help', '--guides')
    elif case == 'bare':
        for key in ('help.format', 'help.htmlpath', 'man.viewer', 'man.example.cmd', 'man.example.path'):
            yield step('-c', key, 'help', '--web', 'status')
    else:
        config = r.root / '.git/config'
        original = config.read_bytes()
        broken = original + b'[help]\n format\n'
        config.write_bytes(broken)
        yield step('help', 'safealias')
        yield step('-C', 'sub', 'status', '--help')
        assert config.read_bytes() == broken
        config.write_bytes(original)
    assert not (r.root / 'invoked').exists()


def directory(r):
    setup(r)
    r.setup('config', 'browser.capture.cmd', 'printf "%s\\n" >record')
    yield step('-C', 'sub', 'help', 'status')
    assert (r.root / 'record').read_bytes() == b'https://example.invalid/docs/git-status.html\n'
    yield step('-C', 'sub', 'inspectalias', '--help')
    assert not (r.root / 'sub/record').exists()


def outside(r):
    r.cwd = r.base
    try:
        yield step('-c', 'alias.outsidealias=!: >invoked', 'outsidealias', '--help')
        yield step('-c', 'alias.outsidealias=log', 'help', 'outsidealias')
        assert not (r.base / 'invoked').exists()
    finally:
        r.cwd = r.root


cases = {
    'tools.topic-shell': lambda r: queries(r, 'safealias --help', 'help safealias', 'help --exclude-guides safealias'),
    'tools.topic-simple': lambda r: queries(r, 'inspectalias --help', 'help inspectalias',
                                           'help --exclude-guides inspectalias', 'inspectalias --help --web'),
    'tools.topic-pages': lambda r: queries(r, 'help git', 'help git-status', 'help gitignore', 'help gitk',
                                          'help scalar', 'help revisions', 'help customtopic'),
    'tools.topic-exclude': lambda r: queries(r, 'revisions --help', 'help --exclude-guides revisions'),
    'tools.topic-legacy': lambda r: queries(r, '--version --help', '--help --help', 'help --help', '-v --help'),
    'tools.topic-first': lambda r: queries(r, 'help status extra', 'add --help extra', 'status --help -c'),
    'tools.topic-order': lambda r: definitions(r, 'ordered'),
    'tools.topic-exact': lambda r: definitions(r, 'exact'),
    'tools.topic-bytes': lambda r: definitions(r, 'bytes'),
    'tools.topic-quotes': lambda r: definitions(r, 'quotes'),
    'tools.topic-target': lambda r: definitions(r, 'targets'),
    'tools.topic-missing': lambda r: definitions(r, 'missing'),
    'tools.topic-file': lambda r: definitions(r, 'file'),
    'tools.topic-helper': lambda r: helpers(r, 'precedence'),
    'tools.topic-registered': lambda r: helpers(r, 'registered'),
    'tools.topic-directory': directory,
    'tools.topic-tail': lambda r: helpers(r, 'boundary'),
    'tools.topic-correct': lambda r: helpers(r, 'correct'),
    'tools.topic-format': lambda r: settings(r, 'format'),
    'tools.topic-valueless': lambda r: settings(r, 'bare'),
    'tools.topic-format-file': lambda r: settings(r, 'file'),
    'tools.topic-outside': outside,
}
