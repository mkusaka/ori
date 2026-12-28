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
         'update-ref.direct': refs, 'symbolic-ref.hooks': ref_hooks}
