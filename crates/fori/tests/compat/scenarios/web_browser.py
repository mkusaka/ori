"""Configured browsers only: no desktop or automatic browser discovery."""
import os

from . import step


CAPTURE = 'printf "<%s>\\n"'


def setup(r):
    r.setup('config', 'browser.capture.cmd', CAPTURE)
    r.setup('config', 'browser.second.cmd', 'printf "second:%s\\n"')
    r.setup('config', 'web.browser', 'capture')
    r.setup('config', 'sample.pick', 'second')
    r.setup('config', 'help.htmlpath', 'https://example.invalid/docs')
    r.write('sub/keep', b'keep')


def options(r, case):
    setup(r)
    if case == 'usage':
        for args in ((), ('-h',), ('-h', 'extra'), ('--help-all',), ('-x',), ('--browser',),
                     ('--tool',), ('-c',), ('-t', 'second'), ('-b', 'capture', '-h')):
            yield step('web--browse', *args)
    elif case == 'short':
        r.setup('config', 'browser.capture.cmd', ': >invoked')
        for arg in ('-b=capture', '-t=capture', '-c=web.browser', '-bcapture'):
            yield step('web--browse', arg, 'file')
    elif case == 'long':
        for option in ('--browser', '--tool', '--browser-choice', '--toolname'):
            yield step('web--browse', option, 'second', 'file')
            yield step('web--browse', option + '=second', 'file')
        yield step('web--browse', '--configuration=sample.pick', 'file')
    elif case == 'boundary':
        yield step('web--browse', '--')
        yield step('web--browse', '--', '-b', 'second', '--tool=second')
        yield step('web--browse', 'a', '--tool=second', 'b', '')
        yield step('web--browse', '-c', 'sample.pick', '--', '-h')
    elif case == 'precedence':
        yield step('web--browse', '-c', 'sample.pick', '-t', 'capture', 'a')
        yield step('web--browse', '--browser=second', '-b', 'capture', 'a')
        yield step('web--browse', '-t', 'capture', '--tool=second', 'a')
        yield step('web--browse', '-c', 'sample.pick', '--browser=', 'a')
        yield step('web--browse', '-c', 'sample.pick', '--config=', 'a')
        yield step('web--browse', '-c', 'missing.key', 'a')
    elif case == 'unknown':
        for browser in ('no-such-reader', 'other.name', '--', 'capture\n', os.fsdecode(b'raw\xff')):
            yield step('web--browse', '-b', browser, 'a')
        yield step('web--browse', '--tool=no-such-reader', '-c', 'sample.pick', 'a')
    elif case == 'keys':
        for key in ('sample', 'sample.', 'sample.2', 'SAMPLE.Pick'):
            yield step('web--browse', '--config', key, 'a')
        raw = os.fsdecode(b'sample.\xff.pick')
        yield step('-c', raw + '=second', 'web--browse', '--config', raw, 'a')
    else:
        for value in ('second\n', 'second\n\n'):
            yield step('-c', 'web.browser=' + value, 'web--browse', 'a')
            yield step('web--browse', '--browser=' + value, 'a')
            yield step('-c', 'sample.pick=' + value, 'web--browse', '-c', 'sample.pick', 'a')
        yield step('web--browse', '--config=sample.pick\n', 'a')
    assert not (r.root / 'invoked').exists()


def launch(r, case):
    setup(r)
    r.write('reader path', b'#!/bin/sh\nprintf "reader:%s\\n" "$@"\n').chmod(0o755)
    r.write('denied', b'#!/bin/sh\n: >invoked\n').chmod(0o644)
    if case == 'newlines':
        r.write('operand', b'#!/bin/sh\n: >invoked\n').chmod(0o755)
        for suffix in ('\n', '\n\n', '  \n', '\n\n\n'):
            yield step('-c', 'browser.capture.cmd=' + CAPTURE + suffix, 'web--browse', './operand', 'a b')
            assert not (r.root / 'invoked').exists()
        yield step('-c', 'browser.capture.cmd=echo first\n' + CAPTURE + '\n', 'web--browse', './operand')
    elif case == 'arguments':
        yield step('web--browse', 'a b', 'a;b', '$(false)', '*', '', 'x\ny', os.fsdecode(b'raw-\xff'))
        yield step('-c', 'browser.capture.cmd=printf "%s\\n" "$#"', 'web--browse', '1', '2')
    elif case == 'paths':
        for name in ('lynx', 'w3m', 'links', 'elinks'):
            yield step('-c', 'browser.' + name + '.path=./reader path\n', 'web--browse', '-b', name, 'a b', 'c;d')
    elif case == 'unavailable':
        for path in ('./missing', './denied'):
            yield step('-c', 'browser.lynx.path=' + path, 'web--browse', '-t', 'lynx', 'a')
    elif case == 'status':
        for code in (1, 17, 127):
            yield step('-c', f'browser.capture.cmd=exit {code}; :', 'web--browse', 'file')
    elif case == 'environment':
        r.setup('config', 'browser.capture.cmd', CAPTURE + ' "$GIT_CONFIG_PARAMETERS" "$GIT_PREFIX" "${PWD##*/}"')
        r.env['SAMPLE'] = "two words'!"
        for cmd in (('web--browse', 'file'), ('help', '-w', 'status')):
            yield step('-C', 'sub', '-c', 'sample.first=one', '--config-env=sample.second=SAMPLE', *cmd)
    elif case == 'html':
        for value in ('', '\n', 'second\n', 'second'):
            yield step('-c', 'help.browser=' + value, 'help', '--web', 'log')
        yield step('-c', 'help.browser', 'help', '--web', 'status')
    else:
        r.write('docs/git-status.html', b'page')
        (r.root / 'docs/git-log.html').mkdir()
        for name in ('status', 'add', 'log'):
            yield step('-c', 'help.htmlpath=docs', 'help', '--web', name)
    assert not (r.root / 'invoked').exists()


def reader_lookup(r, case):
    setup(r)
    r.setup('config', 'web.browser', 'lynx')
    r.setup('config', 'help.browser', 'lynx')
    denied = 'denied-test-reader'
    r.write('readers/' + denied, b'#!/bin/sh\n: >invoked\n').chmod(0o644)
    r.write('readers/broken', b'#!./missing-interpreter\n: >invoked\n').chmod(0o755)
    body = b'#!/bin/sh\nprintf "<%s>\\n" "$@"\nexit 17\n'
    path = "reader '$(touch invoked);*"
    r.write('readers/' + path, body).chmod(0o755)
    r.write('next/' + denied, body).chmod(0o755)
    if case == 'lookup':
        paths = ('./readers/missing', './readers/' + denied, './readers', './readers/' + denied + '/child',
                 './readers/broken', './readers/' + path)
    elif case == 'search':
        r.env['PATH'] = 'readers:' + r.env['PATH']
        paths = (denied, path)
    else:
        r.env['PATH'] = 'readers:next:' + r.env['PATH']
        paths = (denied,)
    for name in paths:
        args = ('-c', 'browser.lynx.path=' + name)
        yield step(*args, 'web--browse', '--', 'a b', '; touch invoked', '$(touch invoked)', '*', '')
        yield step(*args, 'help', '--web', 'status')
        assert not (r.root / 'invoked').exists()


def outside(r):
    r.cwd = r.base
    try:
        args = ('-c', 'web.browser=capture', '-c', 'browser.capture.cmd=' + CAPTURE + '\n')
        yield step(*args, 'web--browse', 'a b', 'x;y')
        yield step(*args, 'web--browse', '-h')
    finally:
        r.cwd = r.root


cases = {
    'tools.web-usage': lambda r: options(r, 'usage'),
    'tools.web-short': lambda r: options(r, 'short'),
    'tools.web-long': lambda r: options(r, 'long'),
    'tools.web-boundary': lambda r: options(r, 'boundary'),
    'tools.web-precedence': lambda r: options(r, 'precedence'),
    'tools.web-unknown': lambda r: options(r, 'unknown'),
    'tools.web-keys': lambda r: options(r, 'keys'),
    'tools.web-values': lambda r: options(r, 'values'),
    'tools.web-newlines': lambda r: launch(r, 'newlines'),
    'tools.web-arguments': lambda r: launch(r, 'arguments'),
    'tools.web-paths': lambda r: launch(r, 'paths'),
    'tools.web-unavailable': lambda r: launch(r, 'unavailable'),
    'tools.web-reader-lookup': lambda r: reader_lookup(r, 'lookup'),
    'tools.web-reader-search': lambda r: reader_lookup(r, 'search'),
    'tools.web-reader-later': lambda r: reader_lookup(r, 'later'),
    'tools.web-status': lambda r: launch(r, 'status'),
    'tools.web-environment': lambda r: launch(r, 'environment'),
    'tools.web-html': lambda r: launch(r, 'html'),
    'tools.web-local': lambda r: launch(r, 'local'),
    'tools.web-outside': outside,
}
