"""Match configuration keys only. No URL is opened."""
import os

from . import step


ROOT = 'https://example.org'


def queries(r, patterns, targets):
    lines = ['[demo]', 'item=base', 'other=plain']
    for i, pattern in enumerate(patterns):
        lines.extend((f'[demo "{pattern}"]', f'item=choice{i}'))
    r.write('cfg', ('\n'.join(lines) + '\n').encode())
    for url in targets:
        yield step('config', '--file=cfg', '--get-urlmatch', 'Demo.Item', url)
        yield step('config', 'get', '--file=cfg', '--show-origin', '--show-scope', '-z', '--url=' + url, 'DEMO')


def paths(r, patterns, targets):
    yield from queries(r, [ROOT + p for p in patterns], [ROOT + t for t in targets])


def invalid(r, targets):
    r.write('cfg', b'[demo]\nitem=fallback\n')
    for url in targets:
        yield step('config', 'get', '--file=cfg', '--url=' + url, 'demo.item')


def options(r):
    r.write('cfg', b'[demo]\nitem=base\n')
    for flags in (('--all',), ('--regexp',), ('--value=x',), ('--fixed-value',),
                  ('--fixed-value', '--value=y'), ('--default=x', '--all'), ('--default=x', '--fixed-value')):
        yield step('config', 'get', '--file=cfg', *flags, '--url=' + ROOT, 'demo')
    for flag in ('--name-only', '--show-origin', '--show-scope', '--fixed-value', '--default=x'):
        yield step('config', '--file=cfg', flag, '--get-urlmatch', 'demo', ROOT)


def typed(r, kind, valid, bad):
    entry = 'b' if bad is None else 'b=' + bad
    r.write('cfg', (f'[demo]\na={valid}\nb={valid}\nc={valid}\n[demo "{ROOT}/%61"]\n{entry}\n').encode())
    for key in ('demo', 'demo.b', 'demo.unknown'):
        yield step('config', 'get', '--file=cfg', '--type=' + kind, '--show-origin', '-z', '--url=' + ROOT + '/a', key)
        yield step('config', '--file=cfg', '--type=' + kind, '--get-urlmatch', key, ROOT + '/a')
    yield step('config', 'get', '--file=cfg', '--type=' + kind, '--url=' + ROOT, 'demo')


def precedence(r):
    r.write('cfg', b'[demo]\nitem=base\n[demo "https://*.example.org/a/b"]\nitem=wild\n'
            b'[demo "https://s.example.org/a"]\nitem=host\n[demo "https://me@s.example.org/a"]\nitem=user\n'
            b'[demo "https://s.example.org/%61/b"]\nitem=path\n[demo "https://s.example.org/a/b/"]\nitem=tie\n')
    for part in ('s.example.org/a', 'me@s.example.org/a', 'me@s.example.org/a/b', 'me@s.example.org/a/b/c',
                 'other.example.org/a/b', 'two.other.example.org/a/b', 's.example.org/ax'):
        yield step('config', 'get', '--file=cfg', '--url=https://' + part, 'demo.item')


cases = {
    'config.url-boundaries': lambda r: paths(r, ('/foo', '/foo/bar/'),
                                            ('/foo', '/foobar', '/foo/bar', '/foo/bar/x', '/foo//bar', '/Foo')),
    'config.url-dots': lambda r: paths(r, ('/a', '/a/b', '/foo/../a/./b/c'),
                                      ('/a/.', '/a/x/..', '/x/../a/b', '/./a/b/c', '/a//../b', '/a/b/../..')),
    'config.url-escaped-dots': lambda r: paths(r, ('/a/%2e/b', '/a/c'),
                                              ('/a/b', '/a/%2E/b', '/a/b/.%2e/c', '/a/b/%2e%2E/c')),
    'config.url-escapes': lambda r: paths(r, ('/%61', '/a%2fb', '/a/b', '/a%252Fb'),
                                         ('/a', '/%61/b', '/a%2Fb', '/a%2fb/c', '/a/b', '/a%252Fb')),
    'config.url-bytes': lambda r: paths(r, ('/a b', '/%C3%a9', '/%FF', '/%00'),
                                       ('/a%20b', '/a b', '/é', '/%c3%A9', os.fsdecode(b'/\xff'), '/%00')),
    'config.url-suffix': lambda r: paths(r, ('/', '/a', '/a?q=one', '/a#part', '/a%3fb'),
                                        ('?x', '/a?x', '/a?q=%6Fne', '/a#part', '/a%3Fb', '/a/b?x/../z')),
    'config.url-ipv6': lambda r: queries(r, (ROOT, 'https://[::1]', 'https://[ABCD::1]:00444/a'),
                                         (ROOT, 'https://[::1]/', 'https://[::1]:443/a', 'https://[abcd::1]:444/a')),
    'config.url-ports': lambda r: queries(r, (ROOT, ROOT + ':8080', 'http://example.org:80', 'git://example.org:80'),
                                          (ROOT + ':', ROOT + ':00443', ROOT + ':08080', ROOT + ':80',
                                           'http://EXAMPLE.ORG', 'git://example.org', 'git://example.org:80')),
    'config.url-hosts': lambda r: queries(r, ('https://*.org', ROOT, 'https://*.*.org'),
                                          (ROOT + '.', 'https://other.org', 'https://sub.example.org.',
                                           'https://deep.sub.example.org', 'HTTPS://EXAMPLE.ORG')),
    'config.url-user': lambda r: queries(r, (ROOT, 'https://%6de@example.org', 'https://a%3Ab@example.org'),
                                         (ROOT, 'https://me@example.org', 'https://m%65@example.org',
                                          'https://Me@example.org', 'https://a%3ab@example.org')),
    'config.url-file': lambda r: queries(r, ('file:///', 'file:///one', 'file://host/one'),
                                         ('file://', 'file:///one', 'file:///x/../one', 'file://HOST/one')),
    'config.url-ignore-invalid': lambda r: queries(r, (ROOT, ROOT + '/%', ROOT + '/../a', ROOT + ':bad',
                                                       'bad', 'https://exa mple.org', 'https://%gg@example.org'),
                                                   (ROOT, ROOT + '/x', 'https://other.org')),
    'config.url-invalid-scheme': lambda r: invalid(r, ('', 'bad', '://host', '1test://host', 'a_b://host', 'https:/x')),
    'config.url-invalid-host': lambda r: invalid(r, ('https://', 'https:///x', 'https://:80', 'https://*.org',
                                                    'https://a b', 'https://a%20b', 'https://a@b@c', 'file://:4/x')),
    'config.url-invalid-port': lambda r: invalid(r, (ROOT + ':' + p for p in ('0', '000', '65536', '+80', '12a'))),
    'config.url-invalid-path': lambda r: invalid(r, (ROOT + p for p in ('/..', '/a/../..', '/%2E.', '/a%2',
                                                                        '/%yz', '/?q=%', '/#%xx'))),
    'config.url-precedence': precedence,
    'config.url-options': options,
    'config.url-color': lambda r: typed(r, 'color', 'red', 'bogus'),
    'config.url-expiry': lambda r: typed(r, 'expiry-date', 'never', 'nonsense'),
    'config.url-path': lambda r: typed(r, 'path', 'first', None),
    'config.url-optional': lambda r: typed(r, 'path', 'first', ':(optional)missing'),
    'config.url-int': lambda r: typed(r, 'int', '42', 'oops'),
    'config.url-bool': lambda r: typed(r, 'bool', 'true', 'oops'),
}
