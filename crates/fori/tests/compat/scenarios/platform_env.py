"""Environment booleans are consulted by their consumer, not every command."""

from . import seed, step


def booleans(r):
    seed(r)
    r.env['GIT_OPTIONAL_LOCKS'] = 'invalid'
    yield step('rev-parse', 'HEAD')
    yield step('status', '--porcelain=v2', '-z')
    yield step('--no-optional-locks', 'status', '--porcelain=v2', '-z')
    del r.env['GIT_OPTIONAL_LOCKS']
    r.env['GIT_LITERAL_PATHSPECS'] = 'invalid'
    yield step('ls-files', '-z', 'a')
    del r.env['GIT_LITERAL_PATHSPECS']


def timezones(r):
    r.env['GIT_AUTHOR_DATE'] = '2020-07-03 13:07:00'
    for zone in ('UTC', 'Asia/Kathmandu', 'America/St_Johns', 'Europe/Paris'):
        r.env['TZ'] = zone
        yield step('var', 'GIT_AUTHOR_IDENT')


def git_paths(r):
    r.env['GIT_GRAFT_FILE'] = 'custom'
    yield step('rev-parse', '--git-path', 'info////grafts')
    del r.env['GIT_GRAFT_FILE']
    # Use a complete common repository so both observers can read the index.
    r.setup('init', '--bare', '-q', '--object-format='+r.algo, 'common')
    r.env['GIT_COMMON_DIR'] = 'common'
    for path in ('index', 'logs/HEAD.lock', 'logs/refs/', 'refs/bisect/a',
                 'info//sparse-checkout', 'objects/file', 'config'):
        yield step('rev-parse', '--git-path', path)
    del r.env['GIT_COMMON_DIR']


cases = {'platform.booleans': booleans, 'platform.timezones': timezones, 'platform.git-paths': git_paths}
