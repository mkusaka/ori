"""Reject options from the wrong config command before changing any file."""
from . import step


DATA = b'[demo]\nkey=old\npeer=keep\n[other]\nflag=yes\n'


def reject(r, command, operands, flags):
    r.write('cfg', DATA)
    r.env['GIT_EDITOR'] = ': >editor-ran; :'
    for flag in flags:
        yield step('config', command, '--file=cfg', flag, *operands)
    yield step('config', '--file=cfg', '--list')


def legacy_value(r, action, operands):
    r.write('cfg', DATA)
    for flags in (('--value=old', *action), (*action, '--value', 'old')):
        yield step('config', '--file=cfg', *flags, *operands)
    yield step('config', '--file=cfg', '--get', 'demo.key')


def arity(r, actions):
    r.write('cfg', DATA)
    for action, low, high in actions:
        if low:
            yield step('config', action, '--file=cfg', *(['demo.key'] * (low - 1)))
        yield step('config', action, '--file=cfg', *(['demo.key'] * (high + 1)))


def fixed(r):
    r.write('cfg', DATA)
    for action in ('--get', '--get-all', '--get-regexp', '--unset', '--unset-all'):
        yield step('config', '--file=cfg', '--fixed-value', action, 'demo.key')
    for action in ('--replace-all', '--add'):
        yield step('config', '--file=cfg', action, '--fixed-value', 'demo.key', 'new')
    for action in ('unset', 'get'):
        yield step('config', action, '--file=cfg', '--fixed-value', 'demo.key')
    yield step('config', 'set', '--file=cfg', '--fixed-value', 'demo.key', 'new')
    yield step('config', 'set', '--file=cfg', '--append', '--value=old', 'demo.key', 'new')
    yield step('config', '--file=cfg', '--fixed-value', 'demo.key', 'new')
    yield step('config', '--file=cfg', '--list')


def valid(r):
    r.write('cfg', DATA)
    yield step('config', 'set', '--file=cfg', '--all', '--append', 'demo.key', 'second')
    yield step('config', 'set', '--file=cfg', '--append', '--all', 'demo.key', 'third')
    yield step('config', '--file=cfg', '--fixed-value', '--replace-all', 'demo.key', 'first', 'old')
    yield step('config', '--file=cfg', '--get-all', 'demo.key')
    yield step('config', 'unset', '--file=cfg', '--fixed-value', '--value', 'second', 'demo.key')
    yield step('config', '--file=cfg', '--fixed-value', '--unset', 'demo.key', 'third')
    yield step('config', '--file=cfg', 'demo.key', 'last', '^first$')
    yield step('config', 'set', '--file=cfg', '--value=last', 'demo.key', '--bool')
    yield step('config', 'get', '--file=cfg', '--value', '--bool', '--fixed-value', 'demo.key')
    yield step('config', '--file=cfg', '--list')


def short(r):
    r.write('cfg', b'[demo]\nkey=1\n')
    r.write('=cfg', b'[demo]\nkey=0\n')
    yield step('config', 'get', '-f=cfg', '-tbool', 'demo.key')
    yield step('config', '-fcfg', '-t', 'bool', '--get', 'demo.key')
    yield step('config', 'set', '-f=cfg', '-tint', 'demo.key', '2k')
    yield step('config', '-fcfg', '--list')
    yield step('config', '-f=cfg', '--list')
    yield step('config', 'unset', '-fcfg', '-tbool', 'demo.key')
    yield step('config', 'unset', '-f=cfg', 'demo.key')
    yield step('config', 'get', '-fcfg', '-t=bool', 'demo.key')


def missing_sections(r):
    r.write('existing', DATA)
    yield step('config', '--file=remove.cfg', '--remove-section', 'demo')
    yield step('config', 'rename-section', '--file=rename.cfg', 'demo', 'next')
    yield step('config', 'remove-section', '--file=existing', 'missing')


def required(r):
    for flag in ('-f', '--file', '--blob', '-t', '--type', '--default', '--comment'):
        yield step('config', flag)
    for action in ('get', 'set', 'unset'):
        yield step('config', action, '--value')
    yield step('config', 'get', '--url')
    yield step('config', 'set', '--bool=bad', 'demo.key', 'new')


def priority(r):
    r.write('cfg', DATA)
    for args in (('--unset', '--show-origin', 'demo.key'), ('--rename-section', '--show-origin', 'demo', 'next'),
                 ('--get-urlmatch', '--name-only', '--show-origin'), ('--get-urlmatch', '--default=x'),
                 ('--unset', '--fixed-value', '--default=x', 'demo.key'), ('demo.key', 'new', 'old', 'extra')):
        yield step('config', '--file=cfg', *args)
    yield step('config', 'set', '--file=cfg', '--fixed-value', 'demo.key')
    yield step('config', 'get', '--file=cfg', '--all', '--url=x')
    yield step('config', 'get', '--file=cfg', '--fixed-value', '--default=x', 'demo.key', 'extra')


def usage(r, flag):
    for action in ('get', 'set', 'list', 'unset', 'rename-section', 'remove-section', 'edit'):
        yield step('config', action, flag)


TYPES = ('--bool', '--type=int', '--no-type', '--path', '--expiry-date', '--bool-or-str')
SECTIONS = ('--all', '--no-fixed-value', '--value=old', '--type=color', '--show-origin')
cases = {
    'config.action-unset-types': lambda r: reject(r, 'unset', ('demo.key',), TYPES),
    'config.action-rename': lambda r: reject(r, 'rename-section', ('demo', 'new'), SECTIONS),
    'config.action-remove': lambda r: reject(r, 'remove-section', ('demo',), SECTIONS),
    'config.action-edit': lambda r: reject(r, 'edit', (), SECTIONS),
    'config.action-set': lambda r: reject(r, 'set', ('demo.key', 'new'), ('--regexp', '--includes', '--url=a', '-z')),
    'config.action-unset': lambda r: reject(r, 'unset', ('demo.key',), ('--append', '--show-scope', '--comment=x')),
    'config.action-list': lambda r: reject(r, 'list', (), ('--all', '--url=a', '--value=old', '--fixed-value')),
    'config.action-get': lambda r: reject(r, 'get', ('demo.key',), ('--append', '--comment=x')),
    'config.action-legacy-set': lambda r: legacy_value(r, (), ('demo.key', 'new')),
    'config.action-legacy-unset': lambda r: legacy_value(r, ('--unset',), ('demo.key',)),
    'config.action-legacy-replace': lambda r: legacy_value(r, ('--replace-all',), ('demo.key', 'new')),
    'config.action-modern-arity': lambda r: arity(r, (('list', 0, 0), ('get', 1, 1), ('set', 2, 2), ('unset', 1, 1),
                                                    ('rename-section', 2, 2), ('remove-section', 1, 1), ('edit', 0, 0))),
    'config.action-read-arity': lambda r: arity(r, (('--get', 1, 2), ('--get-all', 1, 2), ('--get-regexp', 1, 2),
                                                  ('--list', 0, 0), ('--get-urlmatch', 2, 2))),
    'config.action-write-arity': lambda r: arity(r, (('--add', 2, 2), ('--replace-all', 2, 3), ('--unset', 1, 2),
                                                   ('--unset-all', 1, 2), ('--remove-section', 1, 1))),
    'config.action-fixed': fixed,
    'config.action-valid': valid,
    'config.action-required': required,
    'config.action-missing-section-file': missing_sections,
    'config.action-short': short,
    'config.action-priority': priority,
    'config.action-help': lambda r: usage(r, '-h'),
    'config.action-help-all': lambda r: usage(r, '--help-all'),
}
