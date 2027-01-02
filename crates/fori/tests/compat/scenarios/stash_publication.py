"""Verify ordinary stash publication, including no-op and repeated updates."""
import os

from . import seed, step


def prepare(r):
    seed(r)
    ids = []
    for name in ('first edit', 'second edit'):
        r.write('a', name.encode() + b'\n')
        r.setup('stash', 'push', '-qm', name)
        ids.append(r.setup('rev-parse', 'refs/stash').strip())
    return ids


def repeated(r):
    first, second = prepare(r)
    for oid in (second, first, first, second):
        yield step('stash', 'store', '-qm', 'repeat', oid.decode())
        assert r.setup('rev-parse', 'refs/stash').strip() == oid
        assert r.setup('rev-parse', 'stash@{0}').strip() == oid
    assert r.setup('reflog', 'show', '--format=%H', 'refs/stash').splitlines() == [second, first, second, first]
    yield step('stash', 'list', '--format=%H %gs')


def transfer(r, kind):
    first, second = prepare(r)
    r.setup('mktree')
    names = ['stash@{0}', 'stash@{1}']
    if kind == 'duplicate':
        names.insert(1, 'stash@{1}')
    r.setup('stash', 'export', '--to-ref', 'refs/heads/transfer', *names)
    r.setup('stash', 'clear')
    if kind == 'overlap':
        r.setup('stash', 'store', '-m', 'existing', first.decode())
    if kind == 'prefix':
        r.setup('stash', 'store', '-m', 'existing', second.decode())
    r.write('a', b'pending\n')
    yield step('stash', 'import', 'transfer')
    expected = [second, first]
    if kind == 'prefix':
        expected.append(second)
    assert r.setup('reflog', 'show', '--format=%H', 'refs/stash').splitlines() == expected
    assert r.setup('rev-parse', 'refs/stash').strip() == second
    assert (r.root/'a').read_bytes() == b'pending\n'
    yield step('stash', 'list', '--format=%H %gs')
    yield step('stash', 'show', '-p', 'stash@{1}')


def cleanup(r, options):
    seed(r)
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('a', b'working\n')
    r.write('extra', b'untracked\n')
    yield step('stash', 'push', *options, '-m', 'saved')
    assert r.setup('rev-parse', 'refs/stash') == r.setup('rev-parse', 'stash@{0}')
    assert r.setup('show', 'stash@{0}:a') == b'working\n'
    assert r.setup('show', 'stash@{0}^2:a') == b'staged\n'
    if '-u' in options:
        assert r.setup('show', 'stash@{0}^3:extra') == b'untracked\n'
    yield step('stash', 'list')
    yield step('status', '--porcelain=v2')


def pop_leaves_unrelated_encoding_alone(r):
    seed(r)
    r.write('untouched', b'original\n')
    os.utime(r.root/'untouched', (1234567890, 1234567890))
    r.setup('add', 'untouched')
    r.setup('commit', '-qm', 'keep a separate file')
    r.write('.gitattributes', b'untouched working-tree-encoding=unsupported-encoding\n')
    r.setup('add', '.gitattributes')
    r.setup('commit', '-qm', 'set encoding for other files')
    r.write('a', b'from stash\n')
    r.setup('stash', 'push', '-qm', 'save one path')
    yield step('stash', 'pop', '-q')
    assert (r.root/'a').read_bytes() == b'from stash\n'
    assert (r.root/'untouched').read_bytes() == b'original\n'


cases = {
    'stash.publication-unused-encoding': pop_leaves_unrelated_encoding_alone,
    'stash.publication-repeat': repeated,
    'stash.publication-import': lambda r: transfer(r, 'normal'),
    'stash.publication-duplicate': lambda r: transfer(r, 'duplicate'),
    'stash.publication-overlap': lambda r: transfer(r, 'overlap'),
    'stash.publication-prefix': lambda r: transfer(r, 'prefix'),
    'stash.publication-cleanup': lambda r: cleanup(r, ()),
    'stash.publication-keep': lambda r: cleanup(r, ('--keep-index',)),
    'stash.publication-extra': lambda r: cleanup(r, ('-q', '-u')),
}
