"""Top-level parser tables and maintenance's nested display requests."""
from . import step


GROUPS = ('maintenance', 'bisect', 'bundle', 'commit-graph', 'history', 'repo', 'reflog',
          'sparse-checkout', 'worktree', 'submodule--helper', 'notes', 'remote', 'multi-pack-index', 'refs')
ACTIONS = ('run', 'start', 'stop', 'register', 'unregister', 'is-needed')
COMPLETE = '--git-completion-helper'


def groups(r, *flags):
    for command in GROUPS:
        yield step(command, *flags)


def nested(r, *flags):
    config = r.root / '.git/config'
    before = config.read_bytes()
    lock = r.write('.git/objects/maintenance.lock', b'peer')
    for action in ACTIONS:
        yield step('maintenance', action, *flags)
        assert config.read_bytes() == before and lock.read_bytes() == b'peer'
    lock.unlink()


def outside(r):
    r.cwd = r.base
    try:
        yield from groups(r, '-h')
        yield step('bundle', COMPLETE)
        yield step('bundle', COMPLETE + '-all')
        yield step('bundle', '--help-all', '--bad')
    finally:
        r.cwd = r.root


def setup_errors(r):
    original = r.env['GIT_CONFIG_GLOBAL']
    r.write('broken', b'[bad\n')
    r.env['GIT_CONFIG_GLOBAL'] = 'broken'
    try:
        for args in [('-h',), ('--help-all',), ('-h', 'run'), (COMPLETE,), ('run', '-h'),
                     ('register', '--help-all'), ('is-needed', COMPLETE + '-all')]:
            yield step('maintenance', *args)
    finally:
        r.env['GIT_CONFIG_GLOBAL'] = original


def gentle(r):
    r.setup('config', 'alias.localonly', 'status')
    r.setup('config', 'completion.commands', 'localword')
    for selector in ('--bare', '--git-dir=missing', '--git-dir=.git'):
        yield step(selector, 'maintenance', '-h')
        yield step(selector, 'refs', '--help-all')
        yield step(selector, '--list-cmds=alias,config')
    assert not (r.root / 'missing').exists()


def operands(r):
    # Display-looking operands are still data after a subcommand starts parsing.
    for name in ('-h', '--help-all', COMPLETE, COMPLETE + '-all'):
        yield step('remote', 'get-url', '--', name)
        yield step('worktree', 'lock', '--', name)
    yield step('maintenance', 'run', '--task=-h')
    yield step('maintenance', 'run', '--task=' + COMPLETE)
    yield step('maintenance', 'bogus', '-h')


def prune(r):
    oid = r.setup('hash-object', '-w', '--stdin', data=b'keep\n').strip().decode()
    loose = r.root/'.git/objects'/oid[:2]/oid[2:]
    before = loose.stat().st_ino, loose.read_bytes()
    for flag in ('-h', '--help-all'):
        yield step('prune', flag)
        assert (loose.stat().st_ino, loose.read_bytes()) == before


cases = {
    'tools.prune-help': prune,
    'tools.group-short': lambda r: groups(r, '-h'),
    'tools.group-full': lambda r: groups(r, '--help-all'),
    'tools.group-complete': lambda r: groups(r, COMPLETE),
    'tools.group-complete-all': lambda r: groups(r, COMPLETE + '-all'),
    'tools.group-bundle': lambda r: groups(r, '-help'),
    'tools.group-first': lambda r: groups(r, '-h', '--bad'),
    'tools.group-outside': outside,
    'tools.group-setup': setup_errors,
    'tools.group-gentle': gentle,
    'tools.group-operands': operands,
    'tools.group-maintenance-short': lambda r: nested(r, '-h'),
    'tools.group-maintenance-long': lambda r: nested(r, '--help'),
    'tools.group-maintenance-full': lambda r: nested(r, '--help-all'),
    'tools.group-maintenance-first': lambda r: nested(r, '--help-all', '--bad'),
    'tools.group-maintenance-complete': lambda r: nested(r, COMPLETE),
    'tools.group-maintenance-complete-all': lambda r: nested(r, COMPLETE + '-all'),
}
