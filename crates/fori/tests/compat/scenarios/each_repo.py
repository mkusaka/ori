"""Parse the repository selector before running any command in the list."""
import os

from . import step


def options(r, *forms):
    r.setup('config', 'batch.paths', '.')
    for form in forms:
        yield step('for-each-repo', *form.split())


def help_outside(r):
    r.env['GIT_DIR'] = 'missing'
    try:
        yield step('for-each-repo', '-h')
        yield step('for-each-repo', '--help-all')
    finally:
        del r.env['GIT_DIR']


def stopped(r, *forms):
    r.setup('config', 'batch.paths', '.')
    before = (r.root / '.git/config').read_bytes()
    for form in forms:
        yield step('for-each-repo', '--config=batch.paths', *form.split(), 'config', 'batch.ran', 'yes')
        assert (r.root / '.git/config').read_bytes() == before
        assert not (r.root / '.git/config.lock').exists()


def ordered(r, case):
    r.setup('config', 'batch.paths', '.')
    r.setup('config', '--add', 'batch.paths', 'missing')
    r.setup('config', '--add', 'batch.paths', '.')
    flags = {
        'keep': ['--k'],
        'stop': ['--keep-going', '--no-ke'],
        'resume': ['--no-keep-going', '--keep'],
    }[case]
    yield step('for-each-repo', *flags, '--con=batch.paths', '--', 'config', '--add', 'batch.ran', 'yes')
    assert r.setup('config', '--get-all', 'batch.ran') == b'yes\n' * (1 if case == 'stop' else 2)
    yield step('config', '--get-all', 'batch.ran')


def valueless(r, key):
    before = (r.root / '.git/config').read_bytes()
    for args in (['-c', key], ['-c', key + '=.', '-c', key], ['-c', key, '-c', key + '=.']):
        yield step(*args, 'for-each-repo', '--config', key, 'config', 'batch.ran', 'yes')
        assert (r.root / '.git/config').read_bytes() == before
        assert not (r.root / '.git/config.lock').exists()


def names(r, subsection):
    key = 'batch.' + subsection + '.paths'
    other = 'batch.' + subsection.lower() + '.paths'
    args = ['-c', key + '=.', '-c', other + '=missing', '-c', key + '=.']
    yield step(*args, 'for-each-repo', '--config', 'Batch.' + subsection + '.Paths', 'version')
    yield step(*args, 'for-each-repo', '--config', key, '--', 'config', '--add', 'batch.ran', 'yes')
    assert r.setup('config', '--get-all', 'batch.ran') == b'yes\nyes\n'


def directories(r):
    r.write('sub/file', b'keep\n')
    for path in ('missing', os.fsdecode(b'bad-\xff'), 'sub/file', 'sub', ''):
        yield step('-C', 'sub', '-c', 'batch.paths=' + path, 'for-each-repo', '--config=batch.paths',
                   'rev-parse', '--show-prefix')
    assert (r.root / 'sub/file').read_bytes() == b'keep\n'


def locked(r):
    config = r.root / '.git/config'
    before = config.read_bytes()
    lock = r.write('.git/config.lock', b'peer\n')
    ino = lock.stat().st_ino
    for flags in (['--no-config'], ['--no-c=bad'], ['--conf=bad'], ['--ke', '-h']):
        yield step('-c', 'batch.paths=.', 'for-each-repo', '--config=batch.paths', *flags,
                   'config', 'batch.ran', 'yes')
        assert config.read_bytes() == before and lock.stat().st_ino == ino and lock.read_bytes() == b'peer\n'
    lock.unlink()
    yield step('-c', 'batch.paths=.', 'for-each-repo', '--conf=batch.paths', 'config', 'batch.ran', 'yes')
    assert r.setup('config', 'batch.ran') == b'yes\n'


def strict(r):
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield from stopped(r, '--con=batch.paths', '--ke', '--no-ke')
    yield step('for-each-repo', '--config=batch.paths', '--keep-going', 'version')


def standalone(r):
    r.cwd = r.base
    try:
        yield step('-c', 'batch.paths=.', 'for-each-repo', '--con=batch.paths', '--', '--version')
        yield step('for-each-repo', '--conf', 'missing.paths', 'version')
        yield step('for-each-repo', '--keep-going', '-h')
        yield step('for-each-repo', '--bad-option')
    finally:
        r.cwd = r.root


cases = {
    'tools.each-help-outside': help_outside,
    'tools.each-help': lambda r: options(r, '--config=batch.paths -h', '--keep-going --help-all', '--no-config --help'),
    'tools.each-value': lambda r: options(r, '--config', '--con', '--config -h', '--config --help-all', '--conf --'),
    'tools.each-unknown': lambda r: options(r, '--unknown', '--unknown=value', '-x', '-ke', '-config=x.y'),
    'tools.each-typo': lambda r: options(r, '-config', '-con', '-keep-going', '-no-config'),
    'tools.each-ambiguous': lambda r: options(r, '--n', '--no', '--no-'),
    'tools.each-missing-section': lambda r: options(r, '--config=', '--config=bad', '--config=.key', '--config=.'),
    'tools.each-invalid': lambda r: options(r, '--config=a.', '--config=a.b.', '--config=a.1', '--config=a$.b'),
    'tools.each-no-value': lambda r: stopped(r, '--no-c=yes', '--k=1', '--no-keep-going=0', '--no-config='),
    'tools.each-clear': lambda r: stopped(r, '--no-conf', '--no-config', '--config=missing.list', '--no-c --conf=bad'),
    'tools.each-no-run': lambda r: stopped(r, '--unknown', '-keep-going', '--no', '-h', '--help-all'),
    'tools.each-repeat': lambda r: options(r, '--config=missing.paths --con batch.paths version',
                                          '--config=batch.paths --no-c --c=batch.paths version'),
    'tools.each-boundary': lambda r: options(r, '--c=batch.paths --end-of-options version',
                                            '--c=batch.paths -- --version', '--conf batch.paths --end-of-options -v'),
    'tools.each-child-options': lambda r: options(r, '--config=batch.paths config --get batch.paths',
                                                 '--config=batch.paths -- config --get-all batch.paths'),
    'tools.each-keep': lambda r: ordered(r, 'keep'),
    'tools.each-stop': lambda r: ordered(r, 'stop'),
    'tools.each-resume': lambda r: ordered(r, 'resume'),
    'tools.each-valueless': lambda r: valueless(r, 'Batch.Paths'),
    'tools.each-raw-valueless': lambda r: valueless(r, os.fsdecode(b'Batch.A\xff.Paths')),
    'tools.each-raw': lambda r: names(r, os.fsdecode(b'A\xff')),
    'tools.each-case': lambda r: names(r, 'Team.One'),
    'tools.each-directories': directories,
    'tools.each-locked': locked,
    'tools.each-strict': strict,
    'tools.each-standalone': standalone,
}
