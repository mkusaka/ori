import os

from . import seed, step


def trees(r):
    yield step('write-tree')
    seed(r)
    r.write('one/two/three', b'blob\0')
    r.setup('add', 'one')
    yield step('write-tree', '--prefix=one/two/')
    yield step('write-tree')
    yield step('write-tree', '--prefix', 'one')
    yield step('write-tree', '--prefix=absent')
    r.write('one/two/three', b'changed')
    r.setup('add', 'one')
    r.write('.git/index.lock', b'held')
    yield step('write-tree')


def refs(r):
    seed(r)
    yield step('symbolic-ref', 'HEAD')
    yield step('symbolic-ref', '--short', 'HEAD')
    yield step('update-ref', '-m', 'create side', 'refs/heads/side', 'HEAD', '')
    yield step('symbolic-ref', '-m', 'alias', 'refs/heads/alias', 'refs/heads/side')
    yield step('symbolic-ref', '--no-recurse', 'refs/heads/alias')
    yield step('symbolic-ref', '-q', 'refs/heads/side')
    yield step('symbolic-ref', '-d', 'refs/heads/alias')
    yield step('update-ref', '-m', 'tag', '--create-reflog', 'refs/tags/test', 'HEAD')
    yield step('update-ref', '-d', 'refs/tags/test', 'HEAD')
    yield step('update-ref', '-d', 'refs/heads/side', 'HEAD')


def ref_hooks(r):
    seed(r)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    (r.root / '.git/hooks/reference-transaction').chmod(0o755)
    yield step('update-ref', 'refs/heads/next', 'HEAD')
    yield step('symbolic-ref', '-m', 'switch', 'HEAD', 'refs/heads/next')
    yield step('update-ref', '--no-deref', '-m', 'detach', 'HEAD', 'HEAD')
    yield step('symbolic-ref', '-q', 'HEAD')


def read_head(r):
    seed(r)
    r.write('z', b'not committed')
    r.setup('add', 'z')
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>trace\n').chmod(0o755)
    yield step('read-tree', 'HEAD')
    yield step('read-tree', '--reset', 'HEAD')
    yield step('read-tree', '-mi', 'HEAD')
    yield step('write-tree')


def read_tree(r):
    seed(r)
    r.write('z', b'not committed')
    r.setup('add', 'z')
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>trace\n').chmod(0o755)
    yield step('read-tree', '-n', '--empty')
    yield step('read-tree', 'HEAD')
    yield step('read-tree', '--empty')
    yield step('read-tree', '-mi', 'HEAD')
    yield step('read-tree', '--reset', 'HEAD')
    yield step('write-tree')
    r.write('.git/index.lock', b'held')
    yield step('read-tree', '--empty')


def checkout_index(r):
    seed(r)
    r.write('a', b'changed')
    yield step('checkout-index', 'a')
    yield step('checkout-index', '-f', 'a')
    yield step('checkout-index', 'absent')
    (r.root / 'a').unlink()
    yield step('checkout-index', '-n', 'a')
    yield step('checkout-index', '-u', 'a')
    r.write('.git/index.lock', b'held')
    (r.root / 'a').unlink()
    yield step('checkout-index', '-u', 'a')
    yield step('checkout-index', 'a')


def index_refresh(r):
    seed(r)
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>trace\n').chmod(0o755)
    yield step('checkout-index', '-u', 'a')
    (r.root / 'a').unlink()
    yield step('checkout-index', '-u', 'a', 'missing')
    (r.root / 'a').unlink()
    yield step('checkout-index', './a', 'a')
    (r.root / 'a').unlink()
    yield step('checkout-index', '-u', './a', 'a')
    r.setup('update-index', '--skip-worktree', 'a')
    (r.root / 'a').unlink()
    yield step('checkout-index', 'a')
    yield step('checkout-index', '--ignore-skip-worktree-bits', 'a')


def restore(r):
    seed(r)
    r.write('a', b'local')
    yield step('restore', '--', 'a')
    r.write('a', b'staged')
    r.setup('add', 'a')
    r.write('a', b'modified')
    yield step('restore', '--source=HEAD', '--worktree', 'a')
    yield step('restore', '--staged', '--', 'a')
    r.write('a', b'both')
    r.setup('add', 'a')
    yield step('restore', '-SW', '--', 'a')
    yield step('restore', 'missing')
    r.write('dir/sub', b'child')
    r.setup('add', 'dir/sub')
    (r.root / 'dir/sub').unlink()
    yield step('restore', 'dir')
    r.write('.git/index.lock', b'held')
    yield step('restore', '--staged', 'a')


def branches(r):
    seed(r)
    r.setup('branch', 'topic')
    r.write('a', b'main\n')
    r.write('nested/script', b'#!/bin/sh\n').chmod(0o755)
    os.symlink('a', r.root / 'link')
    r.setup('add', 'a', 'nested/script', 'link')
    r.setup('commit', '-qm', 'main')


def switch(r):
    branches(r)
    yield step('switch', 'topic')
    yield step('checkout', '-q', 'main')
    yield step('switch', '-q', '-')
    yield step('switch', '-q', '--detach', 'main')
    yield step('switch', '-q', '-c', 'new')
    yield step('checkout', '-q', 'topic')
    yield step('checkout', '-q', '-b', 'other')
    yield step('switch', '-q', '-C', 'new', 'main')


def blocks(r):
    branches(r)
    r.write('a', b'local')
    yield step('switch', '-q', 'topic')
    yield step('switch', '--discard-changes', '-q', 'topic')
    r.write('nested/script', b'untracked')
    yield step('checkout', '-q', 'main')
    yield step('checkout', '-qf', 'main')
    r.write('.git/index.lock', b'held')
    yield step('switch', 'topic')


def ignored(r):
    branches(r)
    r.setup('switch', '-q', 'topic')
    r.write('.gitignore', b'nested/\n')
    r.write('nested/script', b'ignored')
    yield step('switch', '-q', 'main')


def directory_change(r):
    seed(r)
    r.setup('branch', 'file')
    (r.root / 'a').unlink()
    r.write('a/b/c', b'nested')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'directory')
    yield step('switch', '-q', 'file')
    yield step('switch', '-q', 'main')
    r.write('a/untracked', b'stay')
    yield step('switch', '-q', 'file')


def same(r):
    seed(r)
    r.setup('branch', 'same')
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>trace\n').chmod(0o755)
    yield step('switch', '-q', 'same')
    yield step('switch', '-q', '-c', 'fresh')


def branch_hooks(r):
    branches(r)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>trace\n').chmod(0o755)
    yield step('switch', '-q', 'topic')
    yield step('switch', '-q', '-c', 'branch')


def conflict(r):
    seed(r)
    ids = [r.setup('hash-object', '-w', '--stdin', data=text).strip()
           for text in (b'base', b'ours', b'theirs')]
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(ids[0]) + b'\ta\n' + b''.join(
        b'100644 ' + oid + b' %d\ta\n' % i for i, oid in enumerate(ids, 1)))


def read_undo(r):
    conflict(r)
    r.write('a', b'resolved')
    r.setup('add', 'a')
    assert r.setup('ls-files', '--resolve-undo')
    yield step('read-tree', 'HEAD')


def restore_sides(r):
    conflict(r)
    yield step('restore', '--ours', 'a')
    yield step('restore', '--theirs', 'a')
    yield step('restore', 'a')


def index_attrs(r):
    seed(r)
    r.setup('config', 'checkout.workers', '2')
    r.setup('config', 'checkout.thresholdForParallelism', '1')
    r.write('.gitattributes', b'*.txt ident text eol=crlf\n*.wide working-tree-encoding=UTF-16LE\n')
    r.write('sub/test.txt', b'one\n$Id$\n')
    r.write('sub/test.wide', 'abcé'.encode('utf-16le'))
    r.write('sub/run', b'#!/bin/sh\n').chmod(0o755)
    os.symlink('sub/test.txt', r.root / 'link')
    r.setup('add', '.gitattributes', 'link', 'sub')
    for name in ['.gitattributes', 'link', 'sub/test.txt', 'sub/test.wide', 'sub/run']:
        (r.root / name).unlink()
    (r.root / 'sub').rmdir()
    yield step('checkout-index', '-af')


cases = {'write-tree.cache': trees, 'read-tree.index': read_tree, 'read-tree.head': read_head,
         'checkout-index.files': checkout_index, 'checkout-index.attrs': index_attrs,
         'checkout-index.refresh': index_refresh, 'restore.paths': restore,
         'read-tree.undo': read_undo, 'restore.sides': restore_sides,
         'switch.same': same, 'switch.directory': directory_change,
         'switch.branches': switch, 'switch.blocks': blocks, 'switch.hooks': branch_hooks, 'switch.ignored': ignored,
         'update-ref.direct': refs, 'symbolic-ref.hooks': ref_hooks}
