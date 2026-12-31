"""Resolve config sources and reset options before opening a file or editor."""
from . import step


DATA = b'[demo]\nkey=first\nkey=last\n'


def conflict(r, scope):
    r.setup('config', 'demo.key', 'local')
    files = [r.root/'.git/config', r.write('cfg', DATA), r.write('global', DATA), r.write('system', DATA)]
    before = [p.read_bytes() for p in files]
    r.env.update(GIT_CONFIG='cfg', GIT_CONFIG_GLOBAL='global', GIT_CONFIG_SYSTEM='system',
                 GIT_EDITOR=': >editor-ran; :')
    for args in [('get', scope, 'demo.key'), ('set', scope, 'demo.key', 'new'),
                 ('unset', scope, 'demo.key'), ('edit', scope), (scope, '--edit'),
                 (scope, '--remove-section', 'demo'), (scope, 'demo.key', 'new')]:
        yield step('config', *args)
        assert [p.read_bytes() for p in files] == before and not (r.root/'editor-ran').exists()


def stdin(r):
    dash = r.write('-', DATA)
    r.env.update(GIT_CONFIG='-', GIT_EDITOR=': >editor-ran; :')
    for args in [('get', '--show-scope', '--show-origin', 'demo.key'), ('--list',),
                 ('--get-all', 'demo.key'), ('--edit',), ('edit',), ('set', 'demo.key', 'new'),
                 ('--unset-all', 'demo.key'), ('remove-section', 'demo'), ('--local', 'demo.key')]:
        yield step('config', *args, data=b'[demo]\nkey=input\n')
        assert dash.read_bytes() == DATA and not (r.root/'editor-ran').exists()
    yield step('config', '--file=./-', '--get-all', 'demo.key')
    yield step('config', '-fcfg', '--no-file', 'demo.key', data=b'[demo]\nkey=input\n')


def files(r):
    first = r.write('first', DATA)
    second = r.write('second', b'[demo]\nkey=second\n')
    r.env['GIT_CONFIG'] = 'first'
    for flags in [('-ffirst', '-fsecond'), ('--file=second', '--no-file'),
                  ('--file=-', '--file', 'second'), ('--no-file', '-fsecond'),
                  ('--global', '--no-global'), ('--file=second', '--local', '--no-file')]:
        yield step('config', 'get', *flags, '--show-origin', '--all', 'demo.key')
    yield step('config', 'set', '--file=first', '-fsecond', 'demo.key', 'changed')
    assert first.read_bytes() == DATA and b'changed' in second.read_bytes()
    yield step('config', '--file=second', '--no-file', '--replace-all', 'demo.key', 'inherited')
    assert b'inherited' in first.read_bytes() and b'changed' in second.read_bytes()


def scopes(r, name):
    r.setup('config', 'demo.key', 'local')
    r.env.update(GIT_CONFIG_GLOBAL='global', GIT_CONFIG_SYSTEM='system')
    r.write('global', b'[demo]\nkey=global\n')
    r.write('system', b'[demo]\nkey=system\n')
    r.write('cfg', DATA)
    flag, clear = '--' + name, '--no-' + name
    for flags in [(flag, flag), (flag, '--file=cfg', clear), ('--file=cfg', flag, '--no-file'),
                  (flag, clear, flag), ('--blob=missing', flag, '--no-blob'), (flag, clear)]:
        yield step('config', *flags, '--show-scope', '--show-origin', '--get-all', 'demo.key')
    yield step('config', 'set', flag, flag, 'demo.key', 'changed')
    yield step('config', 'get', flag, 'demo.key')


def blobs(r):
    r.write('cfg', DATA)
    r.setup('add', 'cfg')
    r.setup('commit', '-qm', 'config')
    for flags in [('--blob=missing', '--blob=HEAD:cfg'), ('--blob=HEAD:cfg', '--blob=missing'),
                  ('--file=-', '--blob=HEAD:cfg', '--no-file'), ('--blob=missing', '--file=cfg', '--no-blob')]:
        yield step('config', 'get', *flags, '--show-origin', '--all', 'demo.key')


def reset(r):
    r.write('cfg', DATA)
    for name in ('all', 'regexp', 'show-names', 'show-origin', 'show-scope', 'null', 'name-only',
                 'fixed-value', 'value=first', 'url=invalid', 'type=int'):
        yield step('config', 'get', '-fcfg', '--' + name, '--no-' + name.split('=')[0], 'demo.key')
    yield step('config', '-fcfg', '--get-regexp', '--no-show-names', 'demo')
    yield step('config', '-fcfg', '--no-show-names', '--get-regexp', 'demo')
    yield step('config', '-fcfg', '--default=missing', '--no-default', 'demo.absent')
    yield step('config', 'get', '-fcfg', '--default=missing', '--no-default', '--all', 'demo.key')
    yield step('config', 'set', '-fcfg', '--value=first', '--no-value', '--append', 'demo.key', 'more')
    yield step('config', 'set', '-fcfg', '--append', '--no-append', '--comment=unused', '--no-comment',
               '--value=first', 'demo.key', 'changed')
    yield step('config', 'unset', '-fcfg', '--all', '--no-all', 'demo.key')
    yield step('config', '-fcfg', '--get-all', 'demo.key')


def rejected(r):
    cfg = r.write('cfg', DATA)
    for flag in ('--unknown', '--unknown=x', '--get', '--no-file=x', '--no-blob=x', '--no-value=x',
                 '--no-all=x', '--local=x', '--append=x',
                 '--no-local=x', '--no-type=x', '--no-bool', '--no-regexp', '--no-null', '--no-no-file'):
        yield step('config', 'set', '-fcfg', flag, 'demo.key', 'new')
    for flag in ('--no-edit', '--no-unset', '--no-add', '--no-all', '--no-value'):
        yield step('config', '-fcfg', flag, 'demo.key', 'new')
    assert cfg.read_bytes() == DATA


cases = {
    'config.source-conflict-local': lambda r: conflict(r, '--local'),
    'config.source-conflict-global': lambda r: conflict(r, '--global'),
    'config.source-conflict-system': lambda r: conflict(r, '--system'),
    'config.source-conflict-worktree': lambda r: conflict(r, '--worktree'),
    'config.source-conflict-blob': lambda r: conflict(r, '--blob=missing'),
    'config.source-stdin': stdin,
    'config.source-files': files,
    'config.source-local': lambda r: scopes(r, 'local'),
    'config.source-global': lambda r: scopes(r, 'global'),
    'config.source-system': lambda r: scopes(r, 'system'),
    'config.source-worktree': lambda r: scopes(r, 'worktree'),
    'config.source-blobs': blobs,
    'config.source-reset': reset,
    'config.source-rejected': rejected,
}
