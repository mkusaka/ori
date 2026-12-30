"""Filename options bind before path selection; option-like operands stay literal."""
import os

from . import step


def tracked(r):
    for name in ('a', 'b'):
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'base')
    for name in ('a', 'b'):
        r.write(name, b'changed\n')
    r.write('list', b'a\n')
    r.write('other', b'b\n')


def shadow(r):
    tracked(r)
    r.write(':(optional)list', b'b\n')
    yield step('add', '--pathspec-from-file=:(optional)list')
    assert r.setup('show', ':a') == b'changed\n'
    assert r.setup('show', ':b') == b'base\n'


def replace(r):
    tracked(r)
    r.write('nul', b'b\0')
    yield step('stage', '--pathspec-fr=list', '--pathspec-fr', ':(optional)nul', '--pathspec-fi',
               '--pathspec-fr=:(optional)absent', '--no-pathspec-fr')
    assert r.setup('show', ':a') == b'base\n'
    assert r.setup('show', ':b') == b'changed\n'


def nested(r):
    tracked(r)
    r.write('sub/list', b'../b\n')
    yield step('-C', 'sub', 'add', '--pathspec-from-file=:(optional)list')
    assert r.setup('show', ':a') == b'base\n'
    assert r.setup('show', ':b') == b'changed\n'


def clear(r):
    tracked(r)
    yield step('add', '--pathspec-fr=list', '--pathspec-fr=', 'b')
    yield step('add', '--pathspec-fr=:(optional)missing', '--pathspec-file-nul', data=b'a\0')
    assert r.setup('show', ':a') == b'base\n'
    assert r.setup('show', ':b') == b'changed\n'


def missing(r):
    tracked(r)
    (r.root / 'dangling').symlink_to('missing')
    yield step('add', '--pathspec-fr=-', '--pathspec-fr=:(optional)dangling', data=b'a\n')
    assert r.setup('show', ':a') == b'changed\n'
    assert r.setup('show', ':b') == b'base\n'


def dash(r):
    tracked(r)
    r.write('sub/-', b'../b\n')
    yield step('-C', 'sub', 'add', '--pathspec-fr=:(optional)-', '../a')
    r.write('-', b'a\n')
    yield step('-C', 'sub', 'add', '--pathspec-fr=:(optional)-', data=b'../b\n')
    assert r.setup('show', ':a') == b'changed\n'
    assert r.setup('show', ':b') == b'changed\n'


def missing_only(r):
    tracked(r)
    yield step('add', '-u', '--pathspec-from-file=:(optional)absent')
    for name in ('a', 'b'):
        assert r.setup('show', ':' + name) == b'changed\n'
    yield step('stash', 'push', '-q', '--pathspec-from-file=:(optional)absent')
    for name in ('a', 'b'):
        assert r.setup('show', 'stash:' + name) == b'changed\n'
        assert (r.root / name).read_bytes() == b'base\n'


def stat_error(r):
    tracked(r)
    for cmd in [('add',), ('rm', '-f'), ('stash', 'push')]:
        yield step(*cmd, '--pathspec-from-file=list', '--pathspec-from-file=:(optional)a/not-a-file')
        assert r.setup('show', ':a') == b'base\n'
        assert (r.root / 'a').read_bytes() == b'changed\n'
    assert not r.setup('stash', 'list')


def stash(r):
    tracked(r)
    r.write(':(optional)list', b'b\n')
    yield step('stash', 'push', '-q', '--pathspec-fr=other', '--pathspec-fr=:(optional)list')
    assert r.setup('show', 'stash:a') == b'changed\n'
    assert (r.root / 'a').read_bytes() == b'base\n'
    assert (r.root / 'b').read_bytes() == b'changed\n'


def stash_missing(r):
    tracked(r)
    yield step('stash', 'push', '--pathspec-fr=list', '--pathspec-fr=:(optional)absent')
    assert (r.root / 'a').read_bytes() == b'base\n'
    assert (r.root / 'b').read_bytes() == b'changed\n'


def stash_clear(r):
    tracked(r)
    yield step('stash', 'push', '--pathspec-fr=list', '--pathspec-fr=', '--', 'b')
    assert (r.root / 'a').read_bytes() == b'changed\n'
    assert (r.root / 'b').read_bytes() == b'base\n'


def typos(r):
    tracked(r)
    for cmd in [('add', '-update'), ('stage', '-no-unknown'), ('add', '-int'), ('add', '-warn-emb'),
                ('rm', '-cached'), ('rm', '-for'), ('mv', '-ver'), ('mv', '-no-'), ('mv', '-sparse'),
                ('stash', 'push', '-qui'), ('stash', 'save', '-staged'), ('stash', '-keep')]:
        yield step(*cmd, 'a')
        assert r.setup('show', ':a') == b'base\n'
        assert (r.root / 'a').read_bytes() == b'changed\n'


def literal(r):
    tracked(r)
    r.write('-update', b'a\n')
    r.write('-force', b'content\n')
    yield step('add', '--pathspec-from-file', '-update')
    yield step('stage', '--end-of-options', '-force')
    yield step('mv', '-n', '--', '-force', '-verbose')
    yield step('rm', '-nf', '--', '-force')
    yield step('stash', 'push', '-message', '--', 'b')
    assert r.setup('show', ':a') == b'changed\n'
    assert r.setup('show', ':-force') == b'content\n'
    assert r.setup('log', '-1', '--format=%s', 'stash').strip().endswith(b': essage')


cases = {
    'ordinary.source-shadow': shadow,
    'ordinary.source-replace': replace,
    'ordinary.source-nested': nested,
    'ordinary.source-clear': clear,
    'ordinary.source-missing': missing,
    'ordinary.source-dash': dash,
    'ordinary.source-missing-only': missing_only,
    'ordinary.source-stat-error': stat_error,
    'ordinary.source-stash': stash,
    'ordinary.source-stash-missing': stash_missing,
    'ordinary.source-stash-clear': stash_clear,
    'ordinary.source-typos': typos,
    'ordinary.source-literal': literal,
}
