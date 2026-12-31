"""Correct a command only after policy validation and an unambiguous match."""
import os

from . import step


TYPO = 'recordexmaple'
KEY = 'help.autocorrect'


def policy(r, values, run=False):
    r.setup('config', 'alias.recordexample', '!printf "%s\\n" >record')
    for value in values:
        setting = KEY if value is None else KEY + '=' + value
        yield step('-c', setting, TYPO, 'one argument', 'a; b')
        record = r.root / 'record'
        if run:
            assert record.read_bytes() == b'one argument\na; b\n'
            record.unlink()
        else:
            assert not record.exists()


def ordered(r, source):
    r.setup('config', 'alias.recordexample', '!: >invoked')
    r.write('sub/keep', b'keep\n')
    config = r.root / '.git/config'
    original = config.read_bytes()
    if source == 'local':
        config.write_bytes(original + b'[help]\n autocorrect = IMMEDIATE\n autocorrect = yes\n')
    elif source == 'include':
        r.write('settings', b'[help]\n autocorrect = 2g\n')
        r.setup('config', 'include.path', '../settings')
    elif source == 'environment':
        r.env.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0=KEY, GIT_CONFIG_VALUE_0='invalid')
    before = config.read_bytes()
    lock = r.write('.git/config.lock', b'peer')
    identity = lock.stat().st_ino
    args = ('-c', KEY + '=invalid') if source == 'command' else ()
    for prefix in ((), ('-C', 'sub')):
        yield step(*prefix, *args, '-c', KEY + '=immediate', TYPO)
        yield step(*prefix, *args, '-c', KEY + '=never', TYPO, '--help')
    assert lock.stat().st_ino == identity and lock.read_bytes() == b'peer'
    assert config.read_bytes() == before and not (r.root / 'invoked').exists()
    lock.unlink()
    if source in ('local', 'include'):
        config.write_bytes(original)
    if source == 'environment':
        for key in ('GIT_CONFIG_COUNT', 'GIT_CONFIG_KEY_0', 'GIT_CONFIG_VALUE_0'):
            del r.env[key]


def inventory(r, case):
    r.setup('config', 'alias.markerone', '!: >invoked')
    r.setup('config', 'alias.CustomName.command', '!: >invoked')
    r.setup('config', 'alias.lgf', 'log --format=%s --first-parent')
    for name in ('bin/git-markerono.exe', 'bin/git-distimdistim', 'extra/git-distimdistim',
                 'extra/git-unrelated', 'extra/git-markerone'):
        r.write(name, b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.write('bin/git-groupthing', b'#!/bin/sh\n: >invoked\n').chmod(0o654)
    r.write('bin/git-reported', b'#!missing-interpreter\n').chmod(0o755)
    old = r.env.copy()
    r.env.update(PATH='bin:extra:bin', GIT_EXEC_PATH='missing')
    try:
        if case == 'tie':
            for policy in ('show', 'immediate', '2'):
                yield step('-c', KEY + '=' + policy, 'markeroni')
            yield step('--list-cmds=others')
        elif case == 'broken':
            for policy in ('show', 'never', 'immediate'):
                yield step('-c', KEY + '=' + policy, 'reported')
        elif case == 'helper':
            for word in ('groupthign', 'distimdist', 'markerono', 'CustomNmae', 'lfg'):
                yield step('-c', KEY + '=show', word)
        elif case == 'prefix':
            for word in ('st', 'sta', 'statu', 'di', 'com', 'sw', 'lgo', 'submoduel'):
                yield step('-c', KEY + '=show', word)
        elif case == 'bytes':
            yield step(os.fsdecode(b'markerone\xff'))
            yield step('-c', os.fsdecode(b'alias.raw\xff.command=version'), 'raww')
        elif case == 'override':
            yield step('--exec-path=extra', '-c', KEY + '=show', 'unreltaed')
            yield step('-c', KEY + '=immediate', '-c', KEY + '=never', 'markeronz')
            yield step('-c', KEY + '=immediate', '-c', KEY + '=show', 'markeronz')
        else:
            yield step('-c', KEY + '=immediate', 'distimdist')
            assert (r.root / 'invoked').read_bytes() == b''
            (r.root / 'invoked').unlink()
    finally:
        r.env.clear()
        r.env.update(old)
    assert not (r.root / 'invoked').exists()


def help_only(r):
    r.setup('config', 'alias.recordexample', '!: >invoked')
    r.setup('config', 'help.format', 'web')
    r.setup('config', 'help.htmlpath', 'https://example.invalid/docs')
    r.setup('config', 'help.browser', 'capture')
    r.setup('config', 'browser.capture.cmd', 'printf "%s\\n"')
    for value in ('01', 'never', 'IMMEDIATE', 'prompt', '2'):
        yield step('-c', KEY + '=' + value, TYPO, '--help')
    assert not (r.root / 'invoked').exists()


cases = {
    'tools.correct-text': lambda r: policy(r, ('immediate', 'yes', 'YES', 'on', 'True', None), True),
    'tools.correct-number': lambda r: policy(r, ('1', '01', '+1', '0x1', '-1', '-1k', '-2G'), True),
    'tools.correct-delay': lambda r: policy(r, ('2',), True),
    'tools.correct-show': lambda r: policy(r, ('show', 'no', 'off', 'FALSE', '', '0', '-0', '0x0')),
    'tools.correct-disabled': lambda r: policy(r, ('never', 'prompt')),
    'tools.correct-case': lambda r: policy(r, ('IMMEDIATE', 'SHOW', 'NEVER', 'PROMPT')),
    'tools.correct-invalid': lambda r: policy(r, ('not-a-mode', '08', '2gb', '1 ', '++1')),
    'tools.correct-overflow': lambda r: policy(r, ('2147483648', '-2147483649', '2g', '999999999999999999999x')),
    'tools.correct-local': lambda r: ordered(r, 'local'),
    'tools.correct-include': lambda r: ordered(r, 'include'),
    'tools.correct-env': lambda r: ordered(r, 'environment'),
    'tools.correct-command': lambda r: ordered(r, 'command'),
    'tools.correct-tie': lambda r: inventory(r, 'tie'),
    'tools.correct-broken': lambda r: inventory(r, 'broken'),
    'tools.correct-helper': lambda r: inventory(r, 'helper'),
    'tools.correct-prefix': lambda r: inventory(r, 'prefix'),
    'tools.correct-bytes': lambda r: inventory(r, 'bytes'),
    'tools.correct-override': lambda r: inventory(r, 'override'),
    'tools.correct-launch': lambda r: inventory(r, 'launch'),
    'tools.correct-help': help_only,
}
