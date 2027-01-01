"""Everyday states which used to be refused although Git accepts them."""
from . import seed, step


def submodule(r):
    seed(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', './', 'sub')
    r.setup('commit', '-qm', 'submodule')


def stash_submodule(r):
    submodule(r)
    r.setup('-C', 'sub', 'commit', '-q', '--allow-empty', '-m', 'moved')
    r.write('a', b'edit\n')
    yield step('stash', 'push')
    yield step('stash', 'pop')
    r.setup('add', 'sub')
    yield step('stash', 'push', '--', 'sub')
    r.write('a', b'edit again\n')
    yield step('merge', '--autostash', '--no-edit', 'HEAD')
    r.setup('rm', '-q', '--cached', 'sub')
    yield step('stash', 'push', '--staged')


def move_filter(r):
    seed(r)
    r.setup('config', 'filter.mark.clean', "sed 's/^S://'")
    r.setup('config', 'filter.mark.smudge', "sed 's/^/S:/'")
    r.write('.gitattributes', b'* filter=mark\n')
    yield step('mv', 'a', 'b')
    yield step('status', '--porcelain')


def stash_hook(r, options, status):
    seed(r)
    r.write('b', b'kept\n')
    r.setup('add', 'b')
    r.write('a', b'edit\n')
    r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho run >&2\nexit %d\n' % status).chmod(0o755)
    yield step('stash', 'push', *options, '--', 'a')


def stash_sparse(r):
    r.write('in/a', b'a\n')
    r.write('out/b', b'b\n')
    r.write('top', b'top\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', 'in')
    r.write('top', b'staged\n')
    r.setup('add', 'top')
    r.write('in/a', b'edit\n')
    yield step('stash', 'push')
    yield step('stash', 'pop')
    yield step('stash', 'push', '--', 'top', 'in/a')


def add_submodule(r):
    seed(r)
    r.setup('init', '-q', '--object-format=' + r.algo, 'more')
    r.setup('-C', 'more', 'commit', '-q', '--allow-empty', '-m', 'more')
    r.write('new', b'intent\n')
    r.setup('add', '-N', 'new')
    yield step('submodule', 'add', '-q', './more', 'more')


def update_obstructed(r):
    seed(r)
    r.setup('clone', '-q', '.', '../source')
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../source', 'sub')
    r.setup('commit', '-qm', 'submodule')
    r.write('../source/a', b'second\n')
    r.setup('-C', '../source', 'commit', '-qam', 'second')
    r.setup('-C', 'sub', 'fetch', '-q')
    r.write('sub/a', b'in the way\n')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'update', '--remote')


def stopped_mail(r):
    seed(r)
    r.setup('branch', 'side')
    for text in (b'theirs\n', b'more\n'):
        r.write('a', text)
        r.setup('commit', '-qam', text.decode().strip())
    r.write('../mail', r.setup('format-patch', '--stdout', 'side..main'))
    r.setup('checkout', '-q', 'side')
    r.write('a', b'ours\n')
    r.setup('commit', '-qam', 'ours')
    code, out, err = r.call(r.git, ('am', '../mail'))
    assert code, (out, err)


def amend_mail(r):
    stopped_mail(r)
    yield step('commit', '--amend', '-m', 'amended')
    yield step('am', '--skip')


cases = {
    'stash.submodule': stash_submodule,
    'mv.filter': move_filter,
    'stash.path-hook': lambda r: stash_hook(r, (), 0),
    'stash.keep-hook-fails': lambda r: stash_hook(r, ('--keep-index',), 1),
    'stash.sparse-staged': stash_sparse,
    'submodule.add-intent': add_submodule,
    'submodule.update-obstructed': update_obstructed,
    'am.skip-moved': amend_mail,
}
