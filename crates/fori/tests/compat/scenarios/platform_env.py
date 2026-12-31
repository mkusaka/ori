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


def zone_lookup(r):
    # Boundaries of 1970, 2100 and summer time, for each way to name a zone.
    seconds = (0, 86400, 1585443599, 1585443600, 1603587599, 1603587600, 4102444799, 4102444800)
    for n in seconds:
        r.env['GIT_AUTHOR_DATE'] = r.env['GIT_COMMITTER_DATE'] = f'@{n} +0000'
        r.setup('commit', '-q', '--allow-empty', '-m', str(n))
    paris = '/usr/share/zoneinfo/Europe/Paris'
    zones = (None, '', ':', 'Europe/Paris', ':Europe/Paris', paris, ':' + paris, '../zoneinfo/Asia/Tokyo',
             'EST5EDT', 'EST5EDT,M3.2.0,M11.1.0', '<+0330>-3:30', 'JST-9', 'GMT+3', 'UTC0',
             'Nope/Zone', 'nonsense', '/nonexistent', '/etc/passwd', 'Asia', 'Asia/Tokyo ')
    for zone in zones:
        r.env.pop('TZ', None)
        if zone is not None:
            r.env['TZ'] = zone
        for form in ('iso-local', 'raw-local', 'format-local:%H:%M %z'):
            yield step('log', '--format=%ad', '--date=' + form)
        for date in ('2020-07-03 13:07:00', '2020-03-29 02:30:00', '1970-01-01 00:00:00', '1969-12-31 12:00:00'):
            r.env['GIT_AUTHOR_DATE'] = date
            yield step('var', 'GIT_AUTHOR_IDENT')


def expiry(r):
    seed(r)
    bad = '1 day 18446744073709551615 seconds ago'
    yield step('reflog', 'expire', '--all', '--dry-run', '--expire=' + bad)
    yield step('reflog', 'expire', '--all', '--expire-unreachable=' + bad)
    yield step('reflog', 'show', '--all')
    yield step('reflog', 'expire', '--all', '--expire=1 day 1 second ago')
    yield step('reflog', 'show', '--all')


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


def locales(r):
    r.env['GIT_AUTHOR_NAME'] = 'François 山田'
    r.env['GIT_AUTHOR_DATE'] = '2020-01-02 03:04:05'
    r.env['TZ'] = 'America/St_Johns'
    r.write('é', b'one\n')
    r.write('日本語', b'two\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'été 日本語')
    for locale in ('C', 'C.UTF-8'):
        r.env['LC_ALL'] = locale
        yield step('var', 'GIT_AUTHOR_IDENT')
        yield step('log', '-1', '--format=%an %aI %s')
        yield step('-c', 'core.quotePath=false', 'ls-files')
        yield step('ls-files', '-z')


cases = {'platform.booleans': booleans, 'platform.timezones': timezones, 'platform.zone-lookup': zone_lookup,
         'platform.git-paths': git_paths, 'platform.locales': locales,
         'platform.expiry': expiry}
