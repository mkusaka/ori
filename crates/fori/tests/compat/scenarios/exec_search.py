"""The exec directory is selected before setup can move a child to the repository root."""
import os

from . import step


def install(r):
    r.setup('config', 'alias.speak', '!speaker')
    r.setup('config', 'alias.showsearch', '!printf "%s\\n" "$GIT_EXEC_PATH" "${PATH%%:*}"')
    r.setup('config', 'man.viewer', 'capture')
    r.setup('config', 'man.capture.cmd', 'speaker')
    for directory, label in (('bin/', 'root'), ('sub/bin/', 'nested'), ('other/', 'fallback'),
                             ('sub/spaced dir/', 'space'), ('sub/', 'cwd'), ('', 'worktree')):
        body = f'#!/bin/sh\nprintf "%s\\n" {label} "$GIT_EXEC_PATH" "${{PATH%%:*}}" "$@"\n'
        for name in ('speaker', 'git-describeexec'):
            r.write(directory + name, body.encode()).chmod(0o755)
        r.write(directory + 'git-only' + label, b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.write('git-protectexec', b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.write('sub/git-protectexec', b'#!/bin/sh\n: >invoked\n').chmod(0o755)
    r.setup('config', 'alias.protectexec', '!echo alias')


def search(r, case):
    install(r)
    before = r.env.copy()
    r.env.update(PATH=str(r.root / 'other'), GIT_EXEC_PATH='bin', COLUMNS='72')
    lock = r.write('.git/config.lock', b'peer')
    ino = lock.stat().st_ino
    config = (r.root / '.git/config').read_bytes()
    sub = ('-C', 'sub')
    empty = (*sub, '--exec-path=')
    try:
        if case == 'empty':
            for command in ('--exec-path', 'describeexec', 'speak', 'showsearch', 'protectexec'):
                yield step(*empty, command)
            yield step('--exec-path=', 'protectexec')
        elif case in ('speak', 'describeexec', 'showsearch'):
            for value in ('bin', './bin', '../bin', 'spaced dir', 'missing', 'bin/'):
                yield step(*sub, '--exec-path=' + value, case)
            yield step('--exec-path=bin', *sub, case)
            yield step(*sub, '--exec-path=../bin', '--exec-path=bin', case)
        elif case == 'inherited':
            for value in ('bin', './bin', '../bin', 'spaced dir'):
                r.env['GIT_EXEC_PATH'] = value
                yield step(*sub, 'speak')
                yield step(*sub, 'describeexec')
                yield step(*sub, 'showsearch')
        elif case == 'arguments':
            for word in ('speak', 'describeexec'):
                yield step(*sub, '--exec-path=bin', word, 'two words', 'a;b', '')
                yield step(*sub, '--exec-path=bin', '--no-advice', '--no-lazy-fetch', word, 'literal')
        elif case == 'environment':
            r.env['GIT_EXEC_PATH'] = 'before'
            r.write('sub/bin/git-parameters', b'#!/bin/sh\nprintf "%s\\n" "$GIT_CONFIG_PARAMETERS"\n').chmod(0o755)
            yield step('--config-env=x.one=GIT_EXEC_PATH', '--exec-path=first', '--config-env=x.two=GIT_EXEC_PATH',
                       *sub, '--exec-path=bin', '--config-env=x.three=GIT_EXEC_PATH', 'parameters')
        elif case == 'absolute':
            for name in ('speak', 'describeexec', 'showsearch'):
                yield step(*sub, '--exec-path=' + str(r.root / 'bin'), name)
        elif case == 'list':
            for prefix in (empty, (*sub, '--exec-path=bin')):
                yield step(*prefix, '--list-cmds=main')
                yield step(*prefix, '--list-cmds=others')
        elif case in ('compact', 'verbose'):
            for value in ('bin', 'missing', '', '../bin', os.fsdecode(b'raw-\xff')):
                yield step(*sub, '--exec-path=' + value, 'help', '--all',
                           '--no-verbose' if case == 'compact' else '--verbose')
        elif case == 'overview':
            yield step(*empty, '--help')
            yield step(*empty, 'help', '-g')
            yield step(*sub, '--exec-path=bin', 'help', '--aliases-for-completion')
        elif case == 'topics':
            for topic in ('onlyroot', 'onlynested', 'onlyfallback', 'onlycwd', 'onlyworktree'):
                yield step(*sub, '--exec-path=bin', 'help', topic)
                yield step(*empty, 'help', topic)
        elif case == 'correct':
            yield step(*sub, '--exec-path=bin', '-c', 'help.autocorrect=immediate', 'onlynetsed', '--help')
            yield step(*sub, '--exec-path=bin', 'onlynested', '--help')
            yield step(*sub, '--exec-path=bin', 'onlyroot', '--help')
        elif case == 'reader':
            for value in ('bin', 'spaced dir', '../bin', ''):
                yield step(*sub, '--exec-path=' + value, 'help', 'status')
                yield step(*sub, '--exec-path=' + value, 'status', '--help')
        elif case == 'man':
            r.env['GIT_MAN_VIEWER'] = 'man'
            yield step(*sub, '--exec-path=bin', '-c', 'man.capture.cmd=echo preferred', 'help', 'status')
            yield step(*sub, 'help', 'status')
            yield step(*sub, 'help', 'onlynested')
        elif case == 'direct':
            args = ('-c', 'man.man.path=speaker', 'help', 'status')
            r.cwd = r.base
            yield step('--exec-path=repo/sub/bin', *args)
            yield step('--exec-path=', *args)
        else:
            r.cwd = r.base
            for path in ('repo/sub/bin', ''):
                yield step('--exec-path=' + path, '-c', 'man.viewer=test', '-c', 'man.test.cmd=speaker', 'help', 'log')
                yield step('--exec-path=' + path, 'help', '--all', '--no-verbose')
    finally:
        r.cwd = r.root
        r.env.clear()
        r.env.update(before)
    assert lock.stat().st_ino == ino and lock.read_bytes() == b'peer'
    assert (r.root / '.git/config').read_bytes() == config
    assert not any((p / 'invoked').exists() for p in (r.base, r.root, r.root / 'sub'))
    lock.unlink()


cases = {
    'tools.exec-empty': lambda r: search(r, 'empty'),
    'tools.exec-shell': lambda r: search(r, 'speak'),
    'tools.exec-dashed': lambda r: search(r, 'describeexec'),
    'tools.exec-spelling': lambda r: search(r, 'showsearch'),
    'tools.exec-inherit': lambda r: search(r, 'inherited'),
    'tools.exec-arguments': lambda r: search(r, 'arguments'),
    'tools.exec-order': lambda r: search(r, 'environment'),
    'tools.exec-absolute': lambda r: search(r, 'absolute'),
    'tools.exec-list': lambda r: search(r, 'list'),
    'tools.exec-compact': lambda r: search(r, 'compact'),
    'tools.exec-verbose': lambda r: search(r, 'verbose'),
    'tools.exec-overview': lambda r: search(r, 'overview'),
    'tools.exec-topics': lambda r: search(r, 'topics'),
    'tools.exec-correct': lambda r: search(r, 'correct'),
    'tools.exec-reader': lambda r: search(r, 'reader'),
    'tools.exec-reader-env': lambda r: search(r, 'man'),
    'tools.exec-direct': lambda r: search(r, 'direct'),
    'tools.exec-outside': lambda r: search(r, 'outside'),
}
