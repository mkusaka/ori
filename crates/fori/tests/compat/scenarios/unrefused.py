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


def configure_filter(r):
    r.setup('config', 'filter.mark.clean', "sed 's/^S://'")
    r.setup('config', 'filter.mark.smudge', "sed 's/^/S:/'")
    r.setup('config', 'filter.mark.required', 'true')
    r.write('.gitattributes', b'a filter=mark text eol=crlf\n')
    r.setup('add', '.gitattributes')
    r.setup('commit', '-qm', 'attributes')


def filtered_patch(r, mail):
    seed(r)
    configure_filter(r)
    r.write('a', b'S:second\r\n')
    r.setup('commit', '-qam', 'second')
    patch = (r.setup('format-patch', '-1', '--stdout') if mail
             else r.setup('diff', 'HEAD^', 'HEAD'))
    r.setup('reset', '-q', '--hard', 'HEAD^')
    r.setup('checkout-index', '-f', 'a')
    if mail:
        r.write('../mail', patch)
        yield step('am', '../mail')
    else:
        yield step('apply', '--check', data=patch)
        yield step('apply', '--index', data=patch)
    assert (r.root / 'a').read_bytes() == b'S:second\r\n'


def recursive_checkout(r, sparse):
    submodule(r)
    configure_filter(r)
    r.write('inside/keep', b'keep\n')
    r.write('outside/skip', b'skip\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directories')
    r.setup('branch', 'old')
    r.setup('-C', 'sub', 'commit', '-q', '--allow-empty', '-m', 'child update')
    r.write('a', b'S:updated\r\n')
    r.setup('add', 'sub', 'a')
    r.setup('commit', '-qm', 'update')
    if sparse:
        r.setup('sparse-checkout', 'set', '--sparse-index', '--skip-checks', 'inside', 'sub')
    yield step('switch', '--recurse-submodules', 'old')
    yield step('checkout', '--recurse-submodules', 'main')
    yield step('reset', '--quiet', '--hard', '--recurse-submodules', 'old')


def recursive_child_filter(r):
    submodule(r)
    r.setup('branch', 'old')
    r.setup('-C', 'sub', 'config', 'filter.mark.clean', "sed 's/^S://'")
    r.setup('-C', 'sub', 'config', 'filter.mark.smudge', "sed 's/^/S:/'")
    r.write('.git/modules/sub/info/attributes', b'a filter=mark\n')
    r.write('sub/a', b'S:new\n')
    r.setup('-C', 'sub', 'commit', '-qam', 'child change')
    r.setup('commit', '-qam', 'new link')
    yield step('switch', '--recurse-submodules', 'old')
    assert (r.root / 'sub/a').read_bytes() == b'S:first\n'


def sparse_unselected(r):
    r.write('inside/a', b'a\n')
    r.write('inside/b', b'b\n')
    r.write('outside/c', b'c\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.write('inside/b', b'staged\n')
    r.setup('add', 'inside/b')
    r.write('inside/a', b'edit\n')
    yield step('stash', 'push', '--', 'inside/a')
    yield step('diff', '--cached', '--name-only')
    r.setup('rm', '-fq', 'inside/b')
    r.write('inside/untracked', b'save me\n')
    yield step('stash', 'push', '-u')
    assert (r.root / 'inside/b').read_bytes() == b'b\n'


def skip_rebase_mail(r):
    seed(r)
    r.setup('branch', 'side')
    r.write('a', b'ours\n')
    r.setup('commit', '-qam', 'ours')
    r.write('b', b'tail\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'tail')
    r.setup('switch', '-q', 'side')
    r.write('a', b'theirs\n')
    r.setup('commit', '-qam', 'theirs')
    r.setup('switch', '-q', 'main')
    code, out, err = r.call(r.git, ('rebase', '--apply', 'side'))
    assert code and (r.root / '.git/rebase-apply/original-commit').is_file(), (out, err)
    yield step('am', '--skip')


def bisect_during_rebase(r):
    seed(r)
    for i in range(3):
        r.write('a', f'{i}\n'.encode())
        r.setup('commit', '-qam', f'change {i}')
    r.write('.git/editor', b'''#!/bin/sh
sed '1s/^pick /edit /' <"$1" >"$1.new" && mv "$1.new" "$1"
''').chmod(0o755)
    r.env['GIT_SEQUENCE_EDITOR'] = './.git/editor'
    r.setup('rebase', '-i', 'HEAD~2')
    yield step('bisect', 'start', 'main', 'main~3')


def reconnect_occupied(r):
    seed(r)
    r.setup('branch', 'plain')
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', './', 'sub')
    r.setup('commit', '-qm', 'submodule')
    r.write('sub/local', b'keep this\n')
    r.setup('switch', '--recurse-submodules', 'plain')
    yield step('switch', '--quiet', '--recurse-submodules', 'main')
    assert (r.root / 'sub/local').read_bytes() == b'keep this\n'
    r.setup('reset', '--mixed', '-q', 'plain')
    r.write('sub/a', b'tracked edit\n')
    yield step('reset', '--quiet', '--hard', '--recurse-submodules', 'ORIG_HEAD')
    assert (r.root / 'sub/local').read_bytes() == b'keep this\n'
    r.write('sub/removable', b'child change\n')
    r.setup('-C', 'sub', 'add', 'removable')
    r.setup('-C', 'sub', 'commit', '-qm', 'child change')
    yield step('submodule', 'update', '--init')
    assert not (r.root / 'sub/removable').exists()
    assert (r.root / 'sub/local').read_bytes() == b'keep this\n'


def sparse_merge_refusal(r, pull):
    seed(r)
    r.setup('switch', '-qc', 'side')
    r.write('a', b'theirs\n')
    r.setup('commit', '-qam', 'theirs')
    r.setup('switch', '-q', 'main')
    r.write('inside/b', b'ours\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'ours')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.write('a', b'local\n')
    if pull:
        r.setup('remote', 'add', 'origin', '.')
        yield step('pull', '--no-rebase', 'origin', 'side')
    else:
        r.setup('add', 'a')
        yield step('merge', '--no-edit', 'side')


def repack_reachable(r):
    seed(r)
    r.setup('repack', '-adn')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('.git/editor', b'#!/bin/sh\nprintf "break\\n" >"$1"\n').chmod(0o755)
    r.env['GIT_SEQUENCE_EDITOR'] = './.git/editor'
    r.setup('rebase', '-i', 'HEAD^')
    yield step('repack', '-adn')


cases = {
    'unrefused.reconnect-occupied': reconnect_occupied,
    'unrefused.merge-sparse-refusal': lambda r: sparse_merge_refusal(r, False),
    'unrefused.pull-sparse-refusal': lambda r: sparse_merge_refusal(r, True),
    'unrefused.repack-reachable': repack_reachable,
    'unrefused.bisect-during-rebase': bisect_during_rebase,
    'unrefused.apply-filter': lambda r: filtered_patch(r, False),
    'unrefused.am-filter': lambda r: filtered_patch(r, True),
    'unrefused.recursive-filter': lambda r: recursive_checkout(r, False),
    'unrefused.recursive-child-filter': recursive_child_filter,
    'unrefused.recursive-sparse': lambda r: recursive_checkout(r, True),
    'unrefused.stash-sparse-unselected': sparse_unselected,
    'unrefused.am-skip-rebase': skip_rebase_mail,
    'stash.submodule': stash_submodule,
    'mv.filter': move_filter,
    'stash.path-hook': lambda r: stash_hook(r, (), 0),
    'stash.keep-hook-fails': lambda r: stash_hook(r, ('--keep-index',), 1),
    'stash.sparse-staged': stash_sparse,
    'submodule.add-intent': add_submodule,
    'submodule.update-obstructed': update_obstructed,
    'am.skip-moved': amend_mail,
}
