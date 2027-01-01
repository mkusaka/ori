"""Object plumbing and interchange of patches, mail and archives."""

import os
import re
import time

from . import step, _patch_payload as patch_payload, _patch_pairs


def hashing(r):
    r.write('a', b'plain\n')
    r.write('odd name', b'x\x00y')
    r.write('.gitattributes', b'*.txt text\n')
    r.write('input.txt', b'one\r\ntwo\r\n')
    yield step('hash-object', '--stdin', data=b'a\x00b')
    yield step('hash-object', '-w', '--stdin', 'a', data=b'first\n')
    yield step('hash-object', '--stdin-paths', data=b'a\n"odd\\040name"\n')
    yield step('hash-object', '-w', 'input.txt')
    yield step('hash-object', '--no-filters', 'input.txt')
    yield step('hash-object', '--literally', '-t', 'tree', '--stdin', data=b'raw')
    yield step('hash-object', '-w', '-t', 'tree', '--stdin', data=b'raw')
    yield step('hash-object', '-t', 'commit', '--stdin', data=b'bad\n')
    tree = r.setup('mktree').strip()
    yield step('hash-object', '-t', 'commit', '--stdin', data=b'tree ' + tree + b'\nauthor name <email> 1234\n')
    yield step('hash-object', '-t', 'tag', '--stdin', data=b'object ' + tree + b'\ntype tree\ntag foo\n')


def trees(r):
    blob = r.setup('hash-object', '-w', '--stdin', data=b'blob').strip()
    tree = r.setup('mktree').strip()
    file = b'100644 blob ' + blob + b'\t'
    sub = b'040000 tree ' + tree + b'\td\n'
    yield step('mktree', data=sub + file + b'd.\n' + file + b'"odd\\tname"\n')
    yield step('mktree', '--batch', '-z', data=file + b'one\ntwo\0\0\0' + file + b'last')
    yield step('mktree', '--missing', data=b'100755 blob ' + b'1' * len(blob) + b'\tmissing\n')
    yield step('mktree', data=file + b'a/b\n')
    yield step('mktree', '--missing', data=b'040000 tree ' + blob + b'\twrong\n')


def unpack(r):
    ids = [r.setup('hash-object', '-w', '--stdin', data=b'shared line\n' * 500 + suffix)
           for suffix in (b'first', b'second', b'third')]
    pack = r.setup('pack-objects', '--stdout', '--delta-base-offset', data=b''.join(ids))
    r.setup('prune', '--expire=now')
    yield step('unpack-objects', '-n', data=pack)
    yield step('unpack-objects', '-q', '--strict', data=pack + b'trailing data')
    yield step('cat-file', '--batch-check', data=b''.join(ids))
    yield step('unpack-objects', '--pack_header=2,3', data=pack[12:])
    yield step('unpack-objects', '-n', data=pack[:-1])
    modules = r.setup('hash-object', '-w', '--stdin', data=b'[submodule "lib"]\n path = lib\n url = ../lib\n')
    tree = r.setup('mktree', data=b'100644 blob ' + modules.strip() + b'\t.gitmodules\n')
    commit = r.setup('commit-tree', tree.strip().decode(), '-m', 'modules')
    source = r.setup('pack-objects', '--stdout', data=commit + tree + modules)
    r.setup('prune', '--expire=now')
    yield step('unpack-objects', '--pack_header=2,3', '--strict', data=source[12:])
    yield step('cat-file', '--batch-check', data=commit + tree + modules)


def descriptions(r):
    r.write('a', b'first\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'first')
    yield step('describe', '--always')
    r.setup('tag', '-a', 'release-1', '-m', 'release')
    yield step('describe', '--long')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', 'light')
    yield step('describe', '--tags', '--exact-match')
    yield step('describe', '--abbrev=0')
    r.write('a', b'third\n')
    r.setup('commit', '-qam', 'third')
    r.setup('repack', '-ad')
    yield step('describe', '--tags', '--abbrev=10')
    yield step('describe', '--all', 'HEAD')
    yield step('describe', '--match', 'release-*', '--first-parent', 'HEAD', 'HEAD~1')
    yield step('describe', '--tags', '--exclude=light')


def apply_text(r):
    original = b'one\ntwo\nthree\nfour\nfive\n'
    r.write('f', original)
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'root')
    r.write('f', b'one\ntwo\nchanged\nfour\nfive\n')
    patch = r.setup('diff', '--full-index', '-U1')
    r.setup('reset', '--hard', '-q')
    yield step('apply', '--stat', '--numstat', '--summary', data=patch)
    yield step('apply', '--check', data=patch)
    yield step('apply', '--index', data=patch)
    yield step('apply', '--index', '-R', data=patch)
    yield step('apply', '--cached', data=patch)
    yield step('apply', '--cached', '-R', data=patch)
    r.write('f', b'shifted\n'+original)
    yield step('apply', data=patch)
    yield step('apply', '-R', data=patch)
    yield step('apply', '--reject', data=patch.replace(b'-three', b'-bad'))
    r.write('f', b'other\ntwo\nthree\nfour\nfive\n')
    yield step('apply', '-C1', data=b'--- a/f\n+++ b/f\n@@ -1,5 +1,5 @@\n one\n two\n-three\n+new\n four\n five\n')
    yield step('apply', '--recount', '-p2', data=b'--- a/sub/f\n+++ b/sub/f\n@@ -2,9 +2,9 @@\n two\n-new\n+three\n four\n')
    yield step('apply', '--unidiff-zero', data=b'--- a/f\n+++ b/f\n@@ -3 +3 @@\n-three\n+edited\n')
    dirty = b'--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n two\n-edited\n+new  \n four\n'
    yield step('apply', '--whitespace=error', data=dirty)
    yield step('apply', '--whitespace=fix', data=dirty)


def apply_multiple(r):
    for name in ['first', 'd/middle', 'last']:
        r.write(name, b'before\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'several files')
    for name in ['first', 'd/middle', 'last']:
        r.write(name, b'after\n')
    patch = r.setup('diff')
    r.setup('reset', '--hard', '-q')
    yield step('apply', '--index', data=patch)
    yield step('apply', '--index', '-R', data=patch)


def apply_series(r):
    r.write('f', b'a\nb\nc\nd\ne\nf\ng\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'a\nb\nc\nX\ne\nf\ng\n')
    patch = r.setup('diff')
    r.setup('add', 'f')
    r.write('f', b'a\nb\nc\nX\nY\nf\ng\n')
    patch += r.setup('diff')
    r.setup('reset', '--hard', '-q')
    yield step('apply', '--index', data=patch)
    yield step('apply', '--index', '-R', data=patch)
    yield step('apply', '--index', data=b'--- missing.orig\n+++ missing\n@@ -0,0 +1,2 @@\n+a\n+b\n')
    r.write('.gitattributes', b'missing -whitespace\n')
    yield step('apply', '--whitespace=error-all', data=b'--- a/missing\n+++ b/missing\n@@ -1,2 +1,2 @@\n a\n-b\n+new \n')


def columns(r):
    data = b'one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\n'
    for mode in ('never', 'plain', 'row', 'column', 'row,dense', 'column,dense'):
        yield step('column', '--mode=' + mode, '--width=19', '--indent=:', data=data)
    yield step('column', '--raw-mode=17', '--padding=2', '--width=24', '--nl=!', data=data)


def apply_destination(r):
    r.write('base', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('new', b'incoming\n')
    r.setup('add', 'new')
    patch = r.setup('diff', '--cached')
    r.setup('reset', '-q', '--hard')
    r.write('new', b'local\n')
    yield step('apply', '--index', '-v', data=patch)
    yield step('apply', '--quiet', data=patch)
    r.setup('add', '-N', 'new')
    yield step('apply', '--index', data=patch)
    yield step('apply', '--cached', '--check', data=patch)
    r.setup('add', 'new')
    yield step('apply', '--index', data=patch)
    yield step('apply', '--cached', data=patch)
    assert (r.root / 'new').read_bytes() == r.setup('show', ':new') == b'local\n'


def apply_rename_preimage(r):
    old, new = 'before\tname', 'after\tname'
    r.write(old, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('mv', old, new)
    patch = r.setup('diff', '-M', '--cached')
    r.setup('reset', '-q', '--hard')
    r.write(new, b'occupied\n')
    yield step('apply', '-v', data=patch)
    r.write(old, b'unsaved edit\n')
    yield step('apply', '--index', '-v', data=patch)
    r.setup('rm', '-q', '--cached', old)
    yield step('apply', '--cached', '-v', data=patch)
    (r.root / old).unlink()
    yield step('apply', '-v', data=patch)
    assert (r.root / new).read_bytes() == b'occupied\n'
    r.setup('reset', '-q', '--hard')
    (r.root / old).unlink()
    yield step('apply', '--index', '-v', data=patch)
    assert (r.root / old).read_bytes() == b'base\n'
    assert (r.root / new).read_bytes() == b'occupied\n'
    (r.root / new).unlink()
    yield step('apply', '-v', data=patch)
    assert (r.root / new).read_bytes() == b'base\n'


def apply_rename_reject(r):
    old, new = 'before\tname', 'after\nname'
    r.write(old, b'a\nb\nc\nd\ne\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('mv', old, new)
    r.write(new, b'a\nb\nc\nd\nf\n')
    r.setup('add', '.')
    patch = r.setup('diff', '--cached', '-M')
    r.setup('reset', '-q', '--hard')
    r.write(old, b'local\n')
    yield step('apply', '-v', data=patch)
    assert (r.root / old).read_bytes() == b'local\n'
    yield step('apply', '--reject', data=patch)
    assert (r.root / new).read_bytes() == b'local\n'
    assert (r.root / (new + '.rej')).read_bytes().endswith(b'-e\n+f\n')


def apply_sparse_obstruction(r):
    sparse_patch_base(r)
    r.setup('rm', '-q', 'out/b')
    r.write('out/n', b'incoming\n')
    patch = sparse_patch_input(r)
    r.write('out/b', b'unsaved\n')
    r.write('out/n', b'untracked\n')
    yield step('apply', '--index', data=patch)
    assert (r.root / 'out/b').read_bytes() == b'unsaved\n'
    assert (r.root / 'out/n').read_bytes() == b'untracked\n'
    assert r.setup('show', ':out/b') == b'out/b\n'


def am_stat_preimage(r):
    r.write('p', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('p', b'next\n')
    r.setup('commit', '-qam', 'next')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '-q', '--hard', 'HEAD^')
    os.utime(r.root / 'p', (1700000000,) * 2)
    yield step('apply', '--index', '--check', data=mail)
    yield step('am', data=mail)
    assert r.setup('show', 'HEAD:p') == b'next\n'


def am_racy_failure(r):
    r.setup('config', 'core.trustctime', 'false')
    r.setup('config', 'core.checkstat', 'minimal')
    path = r.write('p', b'base\n')
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'base')
    path.write_bytes(b'next\n')
    r.setup('commit', '-qam', 'incoming')
    mail = r.setup('format-patch', '-1', '--stdout')
    r.setup('reset', '-q', '--hard', 'HEAD^')
    # Make the changed bytes stat-identical and the entry newer than the index.
    stamp = path.stat().st_mtime_ns
    path.write_bytes(b'user\n')
    os.utime(path, ns=(stamp, stamp))
    os.utime(r.root / '.git/index', (1700000000,) * 2)
    yield step('am', data=mail)
    assert path.read_bytes() == b'user\n' and r.setup('show', ':p') == b'base\n'
    assert b'size: 0\t' in r.setup('ls-files', '--debug', 'p')
    yield step('am', '--quit')


def am_intent_start(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('new', b'incoming\n')
    r.setup('add', 'new')
    r.setup('commit', '-qm', 'incoming')
    mail = r.setup('format-patch', '-1', '--stdout')
    r.setup('reset', '-q', '--hard', 'HEAD^')
    r.write('new', b'uncommitted\n')
    r.setup('add', '-N', 'new')
    before = r.setup('ls-files', '--stage')
    yield step('am', data=mail)
    assert (r.root / '.git/rebase-apply/dirtyindex').read_bytes() == b't\n'
    yield step('am', '--abort')
    assert r.setup('ls-files', '--stage') == before
    assert (r.root / 'new').read_bytes() == b'uncommitted\n'


def am_sparse_visible(r):
    sparse_patch_base(r)
    r.setup('mv', 'out/b', 'in/moved')
    mail = sparse_patch_input(r, mail=True)
    r.write('out/b', b'out/b\n')
    yield step('am', data=mail)
    assert not (r.root / 'out/b').exists()
    assert r.setup('show', 'HEAD:in/moved') == b'out/b\n'
    yield step('ls-files', '-st', '--sparse')


def am_sparse_dirty(r):
    sparse_patch_base(r)
    r.write('out/b', b'incoming\n')
    mail = sparse_patch_input(r, mail=True)
    r.write('out/b', b'local\n')
    yield step('am', data=mail)
    assert (r.root / 'out/b').read_bytes() == b'local\n'
    assert r.setup('show', ':out/b') == b'out/b\n'
    yield step('am', '--show-current-patch=diff')
    yield step('am', '--quit')
    assert (r.root / 'out/b').read_bytes() == b'local\n'


def am_sparse_abort(r):
    sparse_patch_base(r)
    r.setup('rm', '-q', 'out/b')
    mail = sparse_patch_input(r, mail=True)
    head = r.setup('rev-parse', 'HEAD')
    r.write('out/b', b'unsaved\n')
    yield step('am', data=mail)
    assert (r.root / '.git/rebase-apply/next').read_bytes() == b'1\n'
    yield step('am', '--abort')
    assert not (r.root / '.git/rebase-apply').exists()
    assert r.setup('rev-parse', 'HEAD') == head
    assert r.setup('show', ':out/b') == b'out/b\n'
    assert (r.root / 'out/b').read_bytes() == b'unsaved\n'


def am_sparse_full_index(r):
    sparse_patch_base(r)
    r.write('out/b', b'after\n')
    mail = sparse_patch_input(r, mail=True)
    r.setup('sparse-checkout', 'reapply', '--no-sparse-index')
    r.write('out/b', b'local\n')
    yield step('am', data=mail)
    assert r.setup('show', ':out/b') == b'out/b\n'
    assert (r.root / 'out/b').read_bytes() == b'local\n'
    yield step('am', '--quit')


def am_sparse_mode(r):
    sparse_patch_base(r)
    r.setup('rm', '-q', 'out/b')
    mail = sparse_patch_input(r, mail=True)
    path = r.write('out/b', b'out/b\n')
    path.chmod(0o755)
    yield step('am', data=mail)
    assert path.stat().st_mode & 0o100 and path.read_bytes() == b'out/b\n'
    path.chmod(0o644)
    yield step('am', '--retry')
    assert not path.exists() and not r.setup('ls-files', 'out/b')


def am_sparse_expected(r):
    sparse_patch_base(r)
    r.write('out/b', b'incoming\n')
    mail = sparse_patch_input(r, mail=True)
    r.setup('config', 'sparse.expectFilesOutsideOfPatterns', 'true')
    r.write('out/b', b'out/b\n')
    yield step('am', data=mail)
    assert (r.root / 'out/b').read_bytes() == b'out/b\n'
    assert b'S out/\n' in r.setup('ls-files', '-t', '--sparse')
    yield step('am', '--quit')


def am_sparse_siblings(r):
    sparse_patch_base(r)
    r.write('out/n', b'incoming\n')
    mail = sparse_patch_input(r, mail=True)
    r.write('out/b', b'out/b\n')
    r.write('other/e', b'local\n')
    yield step('am', data=mail)
    assert r.setup('show', 'HEAD:other/e') == b'other/e\n'
    assert (r.root / 'other/e').read_bytes() == b'local\n'
    yield step('ls-files', '-st', '--sparse')


def am_sparse_advice(r):
    sparse_patch_base(r)
    for name in ('in/added', 'new/path'):
        r.write(name, b'new\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
    mail = r.setup('format-patch', '-2', '--stdout')
    r.setup('reset', '-q', '--hard', 'HEAD~2')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('am', data=mail)
    assert r.setup('show', 'HEAD:new/path') == b'new\n'


def am_sparse_occupied(r):
    sparse_patch_base(r)
    r.write('out/n', b'incoming\n')
    mail = sparse_patch_input(r, mail=True)
    r.write('out/n', b'untracked\n')
    yield step('am', data=mail)
    assert (r.root / 'out/n').read_bytes() == b'untracked\n'
    (r.root / 'out/n').unlink()
    yield step('am', '--retry')
    assert r.setup('show', 'HEAD:out/n') == b'incoming\n'


def apply_missing(r):
    r.write('a', b'a\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    path = r.write('a', b'after\n')
    patch = r.setup('diff', '--full-index')
    hook = r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>hook.log\n')
    hook.chmod(0o755)
    path.unlink()
    yield step('apply', '--index', '--check', data=patch)
    path.unlink()
    yield step('apply', '--index', data=patch)
    yield step('apply', '--index', '--check', '--apply', '-R', data=patch)
    r.write('a', b'local edit\n')
    r.write('.git/index.lock', b'busy')
    yield step('apply', '--index', data=patch)


def archive(r):
    r.write('sub/text', b'one two three\n'*40)
    r.write('hidden', b'ignored\n')
    r.write('info', b'$Format:%H$ $Format:%s$\n')
    r.write('tool', b'#!/bin/sh\n').chmod(0o755)
    r.write('.gitattributes', b'hidden export-ignore\ninfo export-subst\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'archived')
    yield step('archive', '--list')
    yield step('-C', 'sub', 'archive', 'HEAD')
    yield step('-c', 'tar.invalid=baz', 'archive', '--mtime=@68719476737', 'HEAD')
    yield step('archive', 'HEAD', ':(attr:export-subst)')
    yield step('-c', 'core.autocrlf=true', 'archive', 'HEAD', 'sub/text')
    yield step('archive', '--prefix=dir/', 'HEAD')
    yield step('archive', '--format=zip', 'HEAD')
    yield step('archive', '--format=tgz', 'HEAD')
    yield step('archive', '--format=zip', '-0', 'HEAD')
    yield step('archive', '--format=tgz', '-0', 'HEAD')
    yield step('archive', '--format=tar', 'HEAD', 'sub')
    yield step('archive', '--list', 'HEAD')
    yield step('-c', 'tar.tar.foo.command=cat', 'archive', '--list')
    yield step('-c', 'tar.tar.foo.command=cat', 'archive', '--format=tar', 'HEAD')
    yield step('-c', 'tar.foo.command=cat', 'archive', '--format=foo', 'HEAD', 'sub/t*')
    r.write('extra', b'added\n')
    yield step('archive', '--prefix=one/', '--add-file=extra', '--prefix=',
               '--add-virtual-file="colon:name":data', 'HEAD')
    yield step('archive', '--remote=.', '--add-file=missing', 'HEAD')
    yield step('archive', '--remote=.', '--add-file=missing', '--no-add-file', 'HEAD')
    yield step('archive', '--remote=.', '--add-virtual-file=virtual:data', 'HEAD')
    r.write('.gitattributes', b'tool export-ignore\n')
    yield step('archive', '--worktree-attributes', 'HEAD')
    r.setup('restore', '.gitattributes')
    yield step('-c', 'core.maxTreeDepth=0', 'archive', 'HEAD')
    yield step('-C', 'sub', '-c', 'remote.local.url=.', 'archive', '--remote=local', 'HEAD')
    r.write('parent/ignored/file', b'ignored\n')
    r.setup('add', 'parent')
    r.setup('commit', '-qm', 'nested directory')
    r.write('.git/info/attributes', b'sub/text export-ignore\nparent/ignored/ export-ignore\n')
    yield step('archive', 'HEAD')


def tar_id(r):
    r.write('a', b'test')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'test')
    data = r.setup('archive', 'HEAD')
    yield step('get-tar-commit-id', data=data[:1024])
    yield step('get-tar-commit-id', data=bytes(1024))


def bundle(r):
    r.write('file', b'first\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.write('file', b'second\n')
    r.setup('commit', '-qam', 'next')
    r.setup('bundle', 'create', 'all.bundle', '--all')
    r.setup('bundle', 'create', 'part.bundle', 'HEAD~..HEAD')
    yield step('bundle', 'list-heads', 'all.bundle')
    yield step('bundle', 'list-heads', 'all.bundle', 'HEAD')
    yield step('bundle', 'verify', 'all.bundle')
    yield step('bundle', 'verify', 'part.bundle')
    yield step('bundle', 'unbundle', 'part.bundle')
    yield step('bundle', 'unbundle', 'all.bundle', 'HEAD')


def bundle_create(r):
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    r.setup('repack', '-ad')
    # A commit and its tree are stored in the order of the walk, and both clients copy the
    # stored records: the normal state check compares the file byte for byte.
    yield step('bundle', 'create', 'out.bundle', '--all')
    patch_payload.verify_bundle(r, (r.cwd / 'out.bundle').read_bytes())
    r.write('file', b'one\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'root')
    yield step('bundle', 'create', '--version=3', '-', 'HEAD')
    r.setup('repack', '-ad')
    # Now the order of the pack differs from that of the walk: compare the contents.
    yield step('bundle', 'create', '-', '--all')
    yield step('bundle', 'create', '--version=3', '-', 'HEAD')


archive.observe = bundle_create.observe = patch_payload.observe


def series(r):
    for i in range(4):
        r.write('file', f'version {i}\n'.encode())
        r.setup('add', 'file')
        r.setup('commit', '-qm', f'change {i}\n\nbody of {i}')
    mail = r.setup('format-patch', '--stdout', '-3')
    r.setup('reset', '--hard', '-q', 'HEAD~3')
    yield step('am', data=mail)


AM_EDIT = b'diff --git a/p b/p\n--- a/p\n+++ b/p\n@@ -1 +1 @@\n-base\n+changed\n'
AM_AUTHOR = b'Author: A <a@example.org>\nDate: Fri, 13 Feb 2009 23:31:30 +0000\n'
AM_HG = b'# User A <a@example.org>\n# Date 1234567890 25200\n# Node ID abc\n'


def foreign_base(r):
    r.write('p', b'base\n')
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'base')
    return AM_EDIT.replace(b'-base\n+changed', b'-changed\n+last')


def am_stgit_headers(r):
    second = foreign_base(r)
    r.write('one', b'\narea: first\n\n' + AM_AUTHOR.replace(b'Author: ', b'Author:') + b'\nbody\n\n' + AM_EDIT)
    r.write('two', AM_AUTHOR + b'\nsecond\n \nnext body\n\n' + second)
    yield step('am', '--patch-format=mbox', '--no-patch-format', 'one', 'two')
    yield step('cat-file', 'commit', 'HEAD^')
    yield step('cat-file', 'commit', 'HEAD')


def am_stgit_series(r):
    second = foreign_base(r)
    r.write('stack/series', b'# This series applies on GIT commit base\nfirst\n# more\nsub/second\n')
    r.write('stack/first', AM_AUTHOR + b'\nfirst\n\nBody\n\n' + AM_EDIT)
    r.write('stack/sub/second', b'second\n\n' + AM_AUTHOR + b'Body\n\n' + second)
    yield step('am', 'stack/series')
    yield step('cat-file', 'commit', 'HEAD')
    yield step('show', ':p')


def am_stgit_date(r):
    foreign_base(r)
    author, date = AM_AUTHOR.splitlines(keepends=True)
    r.write('in', b'first\n\n' + date + b'\n' + author + b'\nbody\n\n' + AM_EDIT)
    yield step('am', 'in')
    yield step('cat-file', 'commit', 'HEAD')


def am_hg_series(r):
    second = foreign_base(r)
    r.write('one', b'# HG changeset patch\n' + AM_HG + b'first\ncontinued\n\nBody\n\n' + AM_EDIT)
    r.write('two', AM_HG.replace(b'25200', b'-19800') + b'second\n\n' + second)
    yield step('am', 'one', 'two')
    yield step('cat-file', 'commit', 'HEAD^')
    yield step('cat-file', 'commit', 'HEAD')


def am_hg_recovery(r):
    foreign_base(r)
    mail = AM_HG + b'subject\ncontinued\n\nbody\n\n' + AM_EDIT.replace(b'-base', b'-wrong')
    yield step('am', '--patch-format=hg', data=mail)
    yield step('am', '--show-current-patch=raw')
    yield step('am', '--show-current-patch=diff')
    r.write('p', b'resolved\n')
    r.setup('add', 'p')
    yield step('am', '--continue')
    yield step('cat-file', 'commit', 'HEAD')


def am_stdin_format(r):
    foreign_base(r)
    for fmt, mail in [('stgit', b'first\n\n' + AM_AUTHOR), ('hg', b'# HG changeset patch\n' + AM_HG + b'first\n')]:
        data = mail + b'\nbody\n\n' + AM_EDIT
        yield step('am', data=data)
        yield step('show', ':p')
        yield step('am', '--show-current-patch=raw')
        yield step('am', '--abort')
        yield step('am', '--patch-format', fmt, data=data)
        r.setup('reset', '--hard', 'HEAD^')


def am_detect_errors(r):
    foreign_base(r)
    yield step('am', 'missing')
    yield step('am', '--patch-format=mbox', 'missing')
    yield step('am', '--patch-format=hg', 'missing')
    yield step('am', '--patch-format=unknown')
    yield step('am', '--patch-format')
    yield step('am', '--patch-format=stgit-series')
    yield step('am', '--patch-format=stgit-series', 'a', 'b')
    for prefix in (b'', b'X-Header: value\nbroken\n\n', b'not a message\n'):
        r.write('in', prefix + AM_EDIT)
        yield step('am', 'in')
    r.write('in', b'X-Header: value\n folded\nFrom: A <a@example.org>\nSubject: first\n' +
            AM_AUTHOR.splitlines(keepends=True)[1] + b'\n' + AM_EDIT)
    yield step('am', 'in')


def am_hg_dates(r):
    second = foreign_base(r)
    r.write('one', b'# HG changeset patch\n' + AM_HG + b'first\n\n' + AM_EDIT)
    for date in (b'bad', b'1234567890', b'1234567890.0 0', b'1234567890 bad', b'1234567890 60s'):
        r.write('two', AM_HG.replace(b'1234567890 25200', date) + b'second\n\n' + second)
        yield step('am', 'one', 'two')
    yield step('show', ':p')


def am_folded_headers(r):
    foreign_base(r)
    data = (b'From: A <a@example.org>\nSubject: first\n folded\nDate: Fri, 13 Feb 2009 23:31:30 +0000\n'
            b'\t\n\n\t\nBody\n\n' + AM_EDIT.replace(b'-base', b'-wrong'))
    yield step('mailinfo', 'msg', 'patch', data=data)
    yield step('am', data=data)
    yield step('am', '--show-current-patch=raw')
    yield step('am', '--abort')


def am_empty_conversion(r):
    foreign_base(r)
    for fmt, data in [('stgit', b' \n\n'), ('hg', b'# HG changeset patch\n')]:
        yield step('am', '--patch-format=' + fmt, data=data)
        yield step('am', '--abort')


def am_no_letters(r):
    yield step('am', data=b'')
    assert (r.root / '.git/index').is_file()
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('maildir/new/.hidden', b'ignored\n')
    for args, data in [((), b''), ((), b' \r\n\t'), (('maildir',), b'')]:
        r.setup('update-ref', '-d', 'ORIG_HEAD')
        yield step('am', *args, data=data)
        yield step('rev-parse', 'ORIG_HEAD')
    r.write('empty', b'')
    yield step('am', 'empty')
    yield step('am', '--patch-format=mbox', 'empty')
    yield step('am', 'maildir', 'empty')


def am_empty_dirty(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('staged', b'keep\n')
    r.setup('add', 'staged')
    yield step('am', data=b'')
    yield step('am', '--abort')
    yield step('show', ':staged')


def single_mail(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'next\n')
    r.setup('commit', '-qam', 'next\n\nbody')
    mail = r.setup('format-patch', '-1', '--stdout')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    return mail


def am_maildir_member(r):
    mail = single_mail(r)
    r.write('box/cur/one', mail + mail)
    yield step('am', 'box')
    yield step('show', '-s', '--format=%B')


def am_bare_member(r):
    mail = single_mail(r).split(b'\n', 1)[1]
    mail = mail.replace(b'body\n', b'body\nFrom abc Mon Sep 17 00:00:00 2001\nmore text\n')
    yield step('am', '--patch-format=mbox', data=mail)
    yield step('show', '-s', '--format=%B')


def am_messages(r):
    r.write('f', b'one\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'two\n')
    r.setup('commit', '-qam', 'first line\nsecond line\n\nFrom here')
    yield step('format-patch', '-1', '-k', '--stdout')
    mail = r.setup('format-patch', '-1', '-k', '--stdout').replace(b'Subject:', b'Message-ID: <patch@example.org>\nSubject:')
    r.setup('reset', '--hard', '-q', 'HEAD~')
    yield step('am', '-k', '-s', '--message-id', '--patch-format=mboxrd', '--committer-date-is-author-date',
               data=mail.replace(b'From here', b'>From here'))
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    empty = r.setup('format-patch', '--always', '--stdout', '-1')
    yield step('am', '--empty=drop', data=empty)
    yield step('am', '--empty=keep', data=empty)
    yield step('am', data=empty)
    yield step('am', '--allow-empty')
    r.write('staged', b'preserve\n')
    r.setup('add', 'staged')
    yield step('am', data=empty)
    yield step('am', '--abort')
    assert r.setup('show', ':staged') == b'preserve\n'


def am_attributes(r):
    r.setup('commit', '-qm', 'base', '--allow-empty')
    r.write('docs/.gitattributes', b'*.txt text\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'rules')
    r.write('src/f', b'outside rule scope\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    letters = r.setup('format-patch', '-2', '--stdout')
    r.setup('reset', '-q', '--hard', 'HEAD~2')
    yield step('am', data=letters)
    yield step('ls-files', '-s')


def am_rule_change(r, prefix='', *, old=None, new=b'*.txt ident\n', same=False, three=False):
    rules = prefix + '.gitattributes'
    name = prefix + 'f.txt'
    if old is not None:
        r.write(rules, old)
        r.setup('add', rules)
    r.setup('commit', '--allow-empty', '-qm', 'base')
    if new is None:
        r.setup('rm', rules)
    else:
        r.write(rules, new)
        r.setup('add', rules)
    if not same:
        r.setup('commit', '-qm', 'rules')
    text = 'hello $Id$\n'
    wide = new and b'UTF-16LE' in new
    r.write(name, text.encode('utf-16le' if wide else 'ascii'))
    r.setup('add', name)
    r.setup('commit', '-qm', 'file')
    count = '1' if same else '2'
    mail = r.setup('format-patch', '--stdout', '-' + count)
    r.setup('reset', '-q', '--hard', 'HEAD~' + count)
    yield step('am', *(['-3'] if three else []), data=mail)
    yield step('ls-files', '-s')
    yield step('show', ':' + name)
    assert r.setup('show', ':' + name) == text.encode()
    effective = (old if same else new) or b''
    if b'ident' in effective:
        oid = r.setup('rev-parse', ':' + name).strip().decode()
        text = text.replace('$Id$', f'$Id: {oid} $')
    if b'crlf' in effective:
        text = text.replace('\n', '\r\n')
    assert (r.root / name).read_bytes() == text.encode('utf-16le' if b'UTF-16LE' in effective else 'ascii')


def am_rule_transient(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('.gitattributes', b'*.txt filter=transient\n')
    r.write('first', b'first\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'add rules')
    r.setup('rm', '.gitattributes')
    r.write('second', b'second\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'remove rules')
    r.write('a.txt', b'clean\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'content')
    mail = r.setup('format-patch', '--stdout', '-3')
    r.setup('reset', '-q', '--hard', 'HEAD~3')
    r.setup('config', 'filter.transient.smudge', 'echo unexpected')
    yield step('am', data=mail)
    yield step('ls-files', '-s')
    assert (r.root / 'a.txt').read_bytes() == b'clean\n'
    assert not (r.root / '.gitattributes').exists()


def am_rule_conflict(r):
    r.write('f.txt', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('.gitattributes', b'*.txt conflict-marker-size=10\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'rules')
    r.write('f.txt', b'theirs\n')
    r.setup('commit', '-qam', 'incoming')
    mail = r.setup('format-patch', '--stdout', '-2')
    r.setup('reset', '-q', '--hard', 'HEAD~2')
    r.write('f.txt', b'ours\n')
    r.setup('commit', '-qam', 'local')
    yield step('am', '-3', data=mail)
    assert (r.root / 'f.txt').read_bytes() == b'<<<<<<<<<< HEAD\nours\n==========\ntheirs\n>>>>>>>>>> incoming\n'
    yield step('ls-files', '-u')
    yield step('am', '--abort')
    assert not (r.root / '.gitattributes').exists()
    assert (r.root / 'f.txt').read_bytes() == b'ours\n'


def am_rule_layers(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('.gitattributes', b'[attr]expand ident text eol=crlf\n*.txt expand\n')
    r.write('dir/.gitattributes', b'*.txt -ident eol=lf\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'rules')
    for path in ('a.txt', 'dir/one.txt', 'dir/sub/two.txt', 'other/three.txt'):
        r.write(path, b'$Id$\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'content')
    r.setup('rm', 'dir/.gitattributes')
    r.setup('commit', '-qm', 'inherit')
    r.write('dir/four.txt', b'$Id$\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'more')
    mail = r.setup('format-patch', '--stdout', '-4')
    r.setup('reset', '-q', '--hard', 'HEAD~4')
    yield step('am', data=mail)
    yield step('ls-files', '-s')
    expanded = b'$Id: ' + r.setup('rev-parse', ':a.txt').strip() + b' $\r\n'
    for path in ('a.txt', 'other/three.txt', 'dir/four.txt'):
        assert (r.root / path).read_bytes() == expanded
    for path in ('dir/one.txt', 'dir/sub/two.txt'):
        assert (r.root / path).read_bytes() == b'$Id$\n'


def am_sparse_structural(r):
    r.write('in/a', b'base\n')
    r.write('out/b', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('in/a', b'new\n')
    r.setup('commit', '-qam', 'first')
    r.write('out/new', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'second')
    mail = r.setup('format-patch', '-2', '--stdout')
    r.setup('reset', '-q', '--hard', 'HEAD~2')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('am', data=mail)
    assert r.setup('show', 'HEAD^:in/a') == b'new\n'
    assert (r.root / 'out/new').read_bytes() == b'new\n'
    assert not (r.root / 'out/b').exists()
    yield step('ls-files', '-st', '--sparse')


def sparse_patch_base(r):
    for path in ('in/a', 'out/b', 'out/sub/c', 'last/d', 'other/e'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')


def sparse_patch_input(r, mail=False):
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'change')
    if mail:
        data = r.setup('format-patch', '-1', '--stdout')
    else:
        data = r.setup('diff', '-M', '--binary', 'HEAD^', 'HEAD')
    r.setup('reset', '-q', '--hard', 'HEAD^')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    return data


def apply_sparse_delete(r):
    sparse_patch_base(r)
    r.setup('rm', '-q', 'out/b', 'last/d')
    patch = sparse_patch_input(r)
    yield step('apply', '--index', data=patch)
    yield step('ls-files', '-st', '--sparse')
    assert r.setup('ls-files', '-t', '--sparse') == b'H in/a\nS other/\nS out/\n'
    assert not (r.root / 'out').exists() and not (r.root / 'last').exists()
    yield step('diff', '--cached', '--name-status')
    yield step('write-tree')


def apply_sparse_cached(r):
    sparse_patch_base(r)
    r.setup('mv', 'out/b', 'in/moved')
    r.write('out/sub/new', b'new\0bytes\n').chmod(0o755)
    patch = sparse_patch_input(r)
    yield step('apply', '--cached', data=patch)
    assert not (r.root / 'out').exists() and not (r.root / 'in/moved').exists()
    assert r.setup('show', ':out/sub/new') == b'new\0bytes\n'
    assert r.setup('show', ':in/moved') == b'out/b\n'
    yield step('ls-files', '-st', '--sparse')
    yield step('diff', '--cached', '--name-status', '-M')
    yield step('write-tree')


def apply_sparse_check(r):
    sparse_patch_base(r)
    r.setup('mv', 'out/b', 'in/moved')
    patch = sparse_patch_input(r)
    yield step('apply', '--check', '--cached', data=patch)
    assert not (r.root / 'out').exists()
    yield step('apply', '--check', '--index', data=patch)
    # Git checks out the missing preimage but does not stage the rename.
    assert (r.root / 'out/b').read_bytes() == b'out/b\n'
    assert not (r.root / 'in/moved').exists()
    yield step('diff', '--cached', '--name-status')


def apply_sparse_sibling(r):
    sparse_patch_base(r)
    r.write('out/new', b'new\n')
    patch = sparse_patch_input(r)
    r.write('out/b', b'unstaged\n')
    yield step('apply', '--index', data=patch)
    assert (r.root / 'out/b').read_bytes() == b'unstaged\n'
    assert r.setup('show', ':out/b') == b'out/b\n'
    yield step('ls-files', '-st', '--sparse')
    yield step('diff', '--name-only')
    yield step('diff', '--cached', '--name-only')


def diff_sparse_present(r):
    sparse_patch_base(r)
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    r.write('out/b', b'unstaged\n')
    for prefix in ((), ('-c', 'sparse.expectFilesOutsideOfPatterns=true'),
                   ('-c', 'advice.sparseIndexExpanded=false')):
        yield step(*prefix, 'diff', '--cached', '--name-status')
        yield step(*prefix, 'diff', '--name-status')
        yield step(*prefix, 'diff-files', '--name-status')
        yield step(*prefix, 'diff-index', '--cached', '--name-status', 'HEAD')
        yield step(*prefix, 'diff-index', '--name-status', 'HEAD')
    assert (r.root / 'out/b').read_bytes() == b'unstaged\n'


def am_sparse_move(r):
    sparse_patch_base(r)
    r.setup('mv', 'out/b', 'in/moved')
    r.setup('mv', 'in/a', 'out/moved')
    r.setup('rm', '-q', 'last/d')
    mail = sparse_patch_input(r, mail=True)
    yield step('am', data=mail)
    assert (r.root / 'out/moved').read_bytes() == b'in/a\n'
    assert (r.root / 'in/moved').read_bytes() == b'out/b\n'
    assert not (r.root / 'in/a').exists() and not (r.root / 'last').exists()
    assert not (r.root / 'out/sub').exists()
    yield step('ls-files', '-st', '--sparse')
    yield step('show', '--format=', '--name-status', '-M')


def patch_worktrees(r):
    r.write('in/a', b'base\n')
    r.write('out/b', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('in/a', b'new\n')
    r.setup('commit', '-qam', 'change')
    patch = r.setup('diff', 'HEAD^', 'HEAD')
    r.write('out/b', b'outside\n')
    r.setup('commit', '-qam', 'outside')
    mail = r.setup('format-patch', '-2', '--stdout')
    r.setup('worktree', 'add', '-q', '--detach', '../linked', 'HEAD~2')
    r.setup('reset', '-q', '--hard', 'HEAD~2')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    for prefix in [(), ('-C', '../linked')]:
        yield step(*prefix, 'apply', '--index', data=patch)
        yield step(*prefix, 'apply', '--index', '-R', data=patch)
        yield step(*prefix, 'am', data=mail)
        yield step(*prefix, 'ls-files', '-st', '--sparse')
        assert r.setup(*prefix, 'show', 'HEAD:in/a') == b'new\n'
        assert r.setup(*prefix, 'show', 'HEAD:out/b') == b'outside\n'


def am_selection(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('series/list', b'# This series applies on GIT commit HEAD\nparts/first\n')
    r.write('series/parts/first', b'topic\n\nAuthor: A <a@example.org>\nDate: @1234567890 +0000\n\n'
            b'---\ndiff --git a/f b/f\nnew file mode 100644\n--- /dev/null\n+++ b/f\n@@ -0,0 +1 @@\n+one\n')
    yield step('am', '-i', 'series/list', data=b'n\n')
    yield step('am', '-i', 'series/list', data=b'y\n')
    yield step('show', 'HEAD:f')
    r.write('bad', b'From: A <a@example.org>\ndiff --git a/f b/f\nindex 7898192..6178079 100644\n'
            b'--- a/f\n@@ -1 +1 @@\n-a\n+b\n')
    yield step('am', 'bad')
    yield step('am', '--abort')
    yield step('format-patch', '-s', '--cc=One <one@example.org>', '--cc=two@example.org', '-n', 'HEAD^1')
    r.thread_start = int(time.time())
    yield step('format-patch', '-o', 'threaded', '--thread=shallow', '-s', '--in-reply-to=format', 'HEAD^1')


def observe_thread(r, args, stdout):
    if args[0] != 'format-patch' or '--thread=shallow' not in args:
        return stdout
    path = r.root / 'threaded/0001-topic.patch'
    assert not path.is_symlink() and path.is_file() and path.stat().st_nlink == 1
    oid = r.setup('rev-parse', 'HEAD').strip()
    email = r.env['GIT_COMMITTER_EMAIL'].encode()
    # Only the generated Message-ID clock varies between the two invocations.
    with path.open('r+b') as patch:
        headers = patch.read().split(b'\n\n', 1)[0]
        match = re.match(rb'From ' + oid + rb' Mon Sep 17 00:00:00 2001\nMessage-ID: <' + oid +
                         rb'\.([1-9][0-9]{9})\.git\.' + re.escape(email) +
                         rb'>\nIn-Reply-To: <format>\nReferences: <format>\nFrom: ', headers)
        assert match and r.thread_start <= int(match[1]) <= int(time.time()), headers
        assert len(re.findall(rb'^(?:Message-ID|In-Reply-To|References):', headers, re.M | re.I)) == 3
        patch.seek(match.start(1))
        patch.write(b'0' * len(match[1]))
    return stdout


am_selection.observe = observe_thread


def am_cleanup_refresh(r):
    r.write('p', b'base\n')
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'base')
    r.write('p', b'incoming\n')
    r.setup('commit', '-qam', 'incoming')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', 'HEAD^')
    r.write('p', b'local\n')
    r.setup('commit', '-qam', 'local')
    head = r.setup('rev-parse', 'HEAD')
    for action in ('--skip', '--abort'):
        assert r.call(r.git, ['am', '-3'], mail)[0] == 128
        assert r.setup('ls-files', '-u') and r.setup('rev-parse', '--verify', 'AUTO_MERGE')
        hook = r.write('.git/hooks/reference-transaction', b'#!/bin/sh\nset -e\n'
                       b'grep -q " AUTO_MERGE$" || exit 0\necho "$1" >>.git/cleanup\n'
                       b'cp .git/index .git/new-index && mv .git/new-index .git/index\n')
        hook.chmod(0o755)
        yield step('am', action)
        hook.unlink()
        assert r.setup('rev-parse', 'HEAD') == head and not r.setup('ls-files', '-u')
        assert r.setup('show', ':p') == (r.root / 'p').read_bytes() == b'local\n'
        assert not (r.root / '.git/rebase-apply').exists()
        assert r.call(r.git, ['rev-parse', '--verify', 'AUTO_MERGE'])[0] != 0
    assert (r.root / '.git/cleanup').read_bytes() == b'preparing\nprepared\ncommitted\n' * 4


def am_index_refresh(r):
    r.write('p', b'base\n')
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'base')
    for name in ('one', 'two'):
        r.write('p', name.encode() + b'\n')
        r.setup('commit', '-qam', name)
    mail = r.setup('format-patch', '--stdout', '-2')
    r.setup('reset', '--hard', 'HEAD~2')
    # A new index inode alone does not mean someone changed the staged tree.
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\nset -e\necho "$1" >>.git/seen\n'
            b'cut -d" " -f3 >>.git/seen\n'
            b'cp .git/index .git/refreshed && mv .git/refreshed .git/index\n').chmod(0o755)
    yield step('am', data=mail)
    seen = (r.root / '.git/seen').read_bytes().splitlines()
    assert seen.count(b'prepared') == seen.count(b'committed') == 6
    assert seen.count(b'REBASE_HEAD') == 9
    assert r.setup('log', '-2', '--format=%s') == b'two\none\n'
    assert not (r.root / '.git/rebase-apply').exists()


def am_hook_edits(r):
    r.write('p', b'base\n')
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'base')
    for name in ('one', 'two'):
        r.write('p', name.encode() + b'\n')
        r.setup('commit', '-qam', name)
    r.write('mail', r.setup('format-patch', '--stdout', '-2'))
    r.setup('reset', '--hard', 'HEAD~2')
    r.write('.git/hooks/applypatch-msg', b'#!/bin/sh\nset -e\n'
            b'printf "edited: " >"$1.new"\ncat "$1" >>"$1.new"\nmv "$1.new" "$1"\n').chmod(0o755)
    for hook in ('pre-applypatch', 'post-applypatch'):
        r.write('.git/hooks/' + hook, b'#!/bin/sh\necho ' + hook.encode() + b' >>events\n').chmod(0o755)
    yield step('am', '-i', 'mail', data=b'e\na\n')
    assert r.setup('log', '-2', '--format=%s') == b'edited: two\nedited: one\n'
    assert (r.root / 'events').read_bytes() == b'pre-applypatch\npost-applypatch\n' * 2


def am_resume(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    base = r.setup('rev-parse', 'HEAD').strip().decode()
    for name in ('f', 'second', 'third'):
        r.write(name, b'new\n')
        r.setup('add', name)
        r.setup('commit', '-qm', f'{name}\n\ndiscard\n------------------------ >8 ------------------------\nbody')
    mail = r.setup('format-patch', '--stdout', '-3').replace(b'Subject:', b'Message-ID: <id@example.org>\nSubject:')
    args = ('am', '--keep', '--signoff', '--message-id', '--keep-cr', '--scissors', '--quoted-cr=strip', '-C1', '-p1')
    for action in ('--continue', '--skip', '--retry'):
        r.setup('reset', '--hard', '-q', base)
        r.write('f', b'local\n')
        code, _, _ = r.call(r.git, args, mail)
        assert code != 0
        if action == '--continue':
            r.setup('add', 'f')
        else:
            r.setup('restore', 'f')
        yield step('am', action)
        assert r.setup('log', '-2', '--format=%B').count(b'Signed-off-by:') == 2
    r.setup('reset', '--hard', '-q', base)
    r.write('f', b'new\n')
    r.setup('commit', '-qam', 'already applied')
    yield step(*args, data=mail)
    r.setup('am', '--skip')
    yield step('log', '-2', '--format=%B')


def am_stage_modes(r):
    r.write('edit', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('edit', b'incoming\n').chmod(0o755)
    r.write('added', b'incoming\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'incoming')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    r.write('edit', b'local\n')
    r.write('added', b'local\n').chmod(0o755)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'local')
    yield step('am', '-3', data=mail)
    yield step('ls-files', '-u')
    modes = [line.split()[0] for line in r.setup('ls-files', '-u').splitlines()]
    assert modes == [b'100755', b'100644', b'100644', b'100644', b'100755']
    yield step('ls-tree', 'AUTO_MERGE')
    yield step('am', '--abort')
    assert not (r.root / 'edit').stat().st_mode & 0o111
    assert (r.root / 'added').stat().st_mode & 0o111


def am_mode_conflict(r):
    r.write('base', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('p', b'same\n').chmod(0o755)
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'executable')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    r.write('p', b'same\n')
    r.setup('add', 'p')
    r.setup('commit', '-qm', 'regular')
    yield step('am', '-3', data=mail)
    assert (r.root / 'p').read_bytes() == b'same\n'
    assert len(r.setup('ls-files', '-u').splitlines()) == 2
    yield step('ls-files', '-u')
    (r.root / 'p').chmod(0o755)
    r.setup('add', 'p')
    yield step('am', '--continue')
    yield step('ls-tree', 'HEAD')


def am_binary_merge(r):
    r.write('.gitattributes', b'a merge=binary\nb -merge\n')
    r.write('a', b'base\n')
    r.write('text', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('a', 'b', 'text'):
        r.write(name, b'incoming\n')
    r.write('binary', b'new\0bytes\n').chmod(0o755)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'incoming')
    mail = r.setup('format-patch', '--stdout', '--binary', '-1')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    for name in ('a', 'b', 'text'):
        r.write(name, b'local\n')
    r.write('binary', b'old\0bytes\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'local')
    for args in ((), ('-q',)):
        yield step('am', '-3', *args, data=mail)
        yield step('ls-files', '-u')
        assert (r.root / 'a').read_bytes() == (r.root / 'b').read_bytes() == b'local\n'
        assert (r.root / 'binary').read_bytes() == b'old\0bytes\n'
        assert (r.root / 'text').read_bytes().startswith(b'<<<<<<< HEAD\n')
        yield step('am', '--skip')


def am_mode_only(r):
    r.write('p', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    (r.root / 'p').chmod(0o755)
    r.setup('commit', '-qam', 'executable')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.write('p', b'local\n')
    r.setup('commit', '-qam', 'local')
    previous = r.setup('rev-parse', 'HEAD')
    yield step('am', '-3', data=mail)
    assert r.setup('rev-parse', 'HEAD^') == previous
    assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'HEAD^^{tree}')
    yield step('show', '--stat', '-1')


def mixed_mail(r):
    r.write('untouched', b'keep\n')
    r.write('d/file', b'base\n' + b'line\n' * 10 + b'end\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('b', b'incoming\n')
    r.write('d/file', b'incoming\n' + b'line\n' * 10 + b'end\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'incoming')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    return mail


def am_add_conflict(r):
    mail = mixed_mail(r)
    r.setup('config', 'merge.conflictStyle', 'diff3')
    r.write('b', b'local\n')
    r.write('d/file', b'local\n' + b'line\n' * 10 + b'end\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'local')
    yield step('am', '-3', data=mail)
    yield step('ls-files', '-u')
    assert len(r.setup('ls-files', '-u', '--', 'b').splitlines()) == 2
    assert b'||||||| constructed fake ancestor\n' in (r.root / 'b').read_bytes()
    yield step('ls-tree', '-r', 'AUTO_MERGE')
    yield step('am', '--abort')
    assert (r.root / 'b').read_bytes() == b'local\n'


def am_deleted_preimage(r):
    mail = mixed_mail(r)
    r.setup('rm', '-q', 'd/file')
    r.write('b', b'incoming\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'delete')
    yield step('am', '-3', data=mail)
    yield step('ls-files', '-u')
    assert (r.root / 'd/file').read_bytes().startswith(b'incoming\n')
    r.setup('add', 'd/file')
    yield step('am', '--continue')
    yield step('show', '--stat', '-1')


def am_clean_fallback(r):
    mail = mixed_mail(r)
    # The identical addition forces fallback for a clean, non-overlapping edit.
    r.write('b', b'incoming\n')
    r.write('d/file', b'base\n' + b'line\n' * 10 + b'local\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'local')
    yield step('am', '-3', data=mail)
    assert (r.root / 'd/file').read_bytes() == b'incoming\n' + b'line\n' * 10 + b'local\n'
    yield step('rev-parse', 'AUTO_MERGE', 'HEAD^{tree}')
    yield step('am', '-3', data=mail)
    yield step('am', '-q', '-3', data=mail)


def am_merge_cache(r):
    r.write('base', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('b', b'incoming\n')
    r.write('clean/nested/file', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'changes')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    r.write('b', b'local\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'local')
    # Only the root is invalidated. The newly added directory remains cached.
    yield step('am', '-3', data=mail)
    assert (r.root / 'clean/nested/file').read_bytes() == b'new\n'
    yield step('am', '--skip')
    assert not (r.root / 'clean').exists()
    r.write('.gitattributes', b'b merge=union\n')
    yield step('am', '-3', data=mail)
    assert (r.root / 'b').read_bytes() == b'local\nincoming\n'


def am_added_paths(r):
    r.write('base', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('a', 'b', 'dir/c'):
        r.write(name, b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'add')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    # An identical addition in between two new paths has no checkout edit.
    r.write('b', b'new\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'already')
    yield step('am', '-3', data=mail)
    yield step('rev-parse', 'AUTO_MERGE', 'HEAD^{tree}')
    assert r.setup('rev-parse', 'AUTO_MERGE') == r.setup('rev-parse', 'HEAD^{tree}')


def am_torn_next(r):
    r.write('base', b'initial\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    base = r.setup('rev-parse', 'HEAD').strip().decode()
    r.write('one', b'first\n')
    r.setup('add', 'one')
    r.setup('commit', '-qm', 'first')
    tip = r.setup('rev-parse', 'HEAD')
    mail = r.setup('format-patch', '--stdout', '-1')
    journal = r.root / '.git/rebase-apply'
    for action in ('--quit', '--abort', '--skip'):
        r.setup('reset', '--hard', '-q', tip.strip().decode())
        # Recreate the window after am_next removed the message but before
        # the new counter reached disk. The first commit is already visible.
        assert r.call(r.git, ('am',), mail)[0] == 128
        for name in ('author-script', 'final-commit'):
            (journal / name).unlink()
        (journal / 'threeway').write_bytes(b't\n')
        (journal / 'next').write_bytes(b'')
        r.setup('update-ref', 'ORIG_HEAD', base)
        yield step('am', action)
        assert not journal.exists()
        assert r.setup('rev-parse', 'HEAD').strip() == (base.encode() if action == '--abort' else tip.strip())
        assert (r.root / 'one').exists() == (action != '--abort')


def am_torn_last(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'changed\n')
    r.setup('commit', '-qam', 'change')
    mail = r.setup('format-patch', '--stdout', '-1')
    journal = r.root / '.git/rebase-apply'
    for action in ('--abort', '--skip'):
        assert r.call(r.git, ('am',), mail)[0] == 128
        for name in ('author-script', 'final-commit', 'info', 'msg', 'patch'):
            (journal / name).unlink(missing_ok=True)
        (journal / 'last').write_bytes(b'')
        # A copied working file needs a stat refresh even though its bytes match.
        r.write('copy', b'changed\n').replace(r.root / 'f')
        yield step('am', action)
        assert not journal.exists() and (r.root / 'f').read_bytes() == b'changed\n'


def am_retire(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'new\n')
    r.setup('commit', '-qam', 'change')
    mail = r.setup('format-patch', '--stdout', '-1')
    assert r.call(r.git, ('am',), mail)[0] != 0
    # The last letter advanced, but retiring the journal failed.
    journal = r.root / '.git/rebase-apply'
    for name in ('author-script', 'final-commit'):
        (journal / name).unlink(missing_ok=True)
    (journal / 'next').write_bytes(b'2\n')
    r.write('f', b'local edit\n')
    yield step('am', '--quit')
    assert not journal.exists() and (r.root / 'f').read_bytes() == b'local edit\n'


def am_abort(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    base = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000', base, 'child')
    r.setup('commit', '-qm', 'link')
    r.write('f', b'new\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'edit')
    mail = r.setup('format-patch', '--stdout', '-2')
    r.setup('reset', '--hard', '-q', base)
    r.write('f', b'new\n')
    r.setup('commit', '-qam', 'already applied')
    base = r.setup('rev-parse', 'HEAD').strip().decode()
    r.write('child/keep', b'untouched\n')
    yield step('am', data=mail)
    yield step('am', '--abort')
    assert r.setup('rev-parse', 'HEAD').strip().decode() == base
    assert not r.setup('ls-files', 'child') and (r.root/'child/keep').read_bytes() == b'untouched\n'


def ancestor_blob(r):
    # Git t1512: the blob and its containing tree share nine leading digits in SHA-1.
    r.write('a0blgqsjc', b'0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n\nb1rwzyc3\n')
    r.setup('add', 'a0blgqsjc')
    tree = r.setup('write-tree')
    prefix = r.setup('rev-parse', ':a0blgqsjc')[:9]
    if r.algo == 'sha1':
        assert tree.startswith(prefix)
    patch = (b'diff --git a/file b/file\nindex ' + prefix + b'..ffffff 100644\n'
             b'--- a/file\n+++ b/file\n@@ -12 +12,2 @@\n b1rwzyc3\n+more\n')
    yield step('apply', '--build-fake-ancestor=ancestor', data=patch)


def ancestor_edit(r):
    r.write('f', b'one\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'two\n')
    patch = r.setup('diff', '--full-index')
    r.setup('restore', 'f')
    return patch


def ancestor_check(r):
    patch = ancestor_edit(r)
    yield step('apply', '--build-fake-ancestor=check', '--check', '--stat', data=patch)
    (r.root / 'f').unlink()
    yield step('apply', '--index', '--check', '--build-fake-ancestor', 'missing', data=patch)
    assert (r.root / 'f').read_bytes() == b'one\n'
    assert (r.root / 'check').read_bytes() == (r.root / 'missing').read_bytes()


def ancestor_write(r):
    patch = ancestor_edit(r)
    yield step('apply', '--apply', '--index', '--numstat', '--build-fake-ancestor=old', data=patch)
    yield step('apply', '--apply', '-R', '--build-fake-ancestor=new', data=patch)
    assert (r.root / 'old').read_bytes() != (r.root / 'new').read_bytes()
    assert r.setup('show', ':f') == b'two\n' and (r.root / 'f').read_bytes() == b'one\n'


def ancestor_cached(r):
    patch = ancestor_edit(r)
    r.write('f', b'unstaged\n')
    yield step('apply', '--cached', '--apply', '--build-fake-ancestor=before', data=patch)
    assert (r.root / 'f').read_bytes() == b'unstaged\n'
    assert r.setup('show', ':f') == b'two\n'


def ancestor_modes(r):
    ancestor_edit(r)
    r.write('other', b'text\n')
    r.setup('add', 'other')
    for name in ('f', 'other'):
        (r.root / name).chmod(0o755)
    modes = r.setup('diff')
    r.setup('restore', '.')
    yield step('apply', '--check', '--cached', '--build-fake-ancestor=modes', data=modes)
    yield step('apply', '--index', '--apply', '--build-fake-ancestor=again', data=modes)
    assert (r.root / 'modes').read_bytes() == (r.root / 'again').read_bytes()


def ancestor_failed(r):
    patch = ancestor_edit(r)
    r.write('f', b'unrelated\n')
    for flags in (('--check',), ('--apply', '--index')):
        yield step('apply', '--build-fake-ancestor=failed', '--stat', *flags, data=patch)
        assert not (r.root / 'failed').exists()


def ancestor_metadata(r):
    patch = ancestor_edit(r)
    plain = b''.join(line for line in patch.splitlines(True) if not line.startswith(b'index '))
    yield step('apply', '--check', '--build-fake-ancestor=bad', '--stat', data=plain)
    missing = re.sub(rb'index [a-f0-9]+', b'index deadbeef', patch)
    yield step('apply', '--build-fake-ancestor=bad', data=missing)
    yield step('apply', '--build-fake-ancestor=bad', data=b'diff --git a/absent b/absent\nold mode 100644\nnew mode 100755\n')
    assert not (r.root / 'bad').exists()


def ancestor_filtered(r):
    patch = ancestor_edit(r)
    yield step('apply', '--check', '--exclude=f', '--stat', '--build-fake-ancestor=empty', data=patch)
    yield step('apply', '--allow-empty', '--stat', '--build-fake-ancestor=unused', data=b'')
    assert (r.root / 'empty').is_file() and not (r.root / 'unused').exists()


def ancestor_operands(r):
    patch = ancestor_edit(r)
    r.write('first', patch)
    r.write('second', patch.replace(b'a/f', b'a/g').replace(b'b/f', b'b/g'))
    r.write('nothing', b'')
    yield step('apply', '--build-fake-ancestor=selected', '--allow-empty', 'first', 'nothing')
    yield step('apply', '--build-fake-ancestor=filtered', '--stat', '--exclude=g', 'first', 'second')
    assert (r.root / 'selected').stat().st_size > (r.root / 'filtered').stat().st_size


def ancestor_whitespace(r):
    patch = ancestor_edit(r).replace(b'+two\n', b'+two \n')
    yield step('apply', '--check', '--stat', '--whitespace=error', '--build-fake-ancestor=checked', data=patch)
    assert (r.root / 'checked').is_file() and (r.root / 'f').read_bytes() == b'one\n'


def ancestor_verbosity(r):
    patch = ancestor_edit(r)
    yield step('apply', '--quiet', '--stat', '--numstat', '--build-fake-ancestor=quiet', data=patch)
    yield step('apply', '--check', '--apply', '-v', '--build-fake-ancestor=loud', data=patch)
    assert (r.root / 'quiet').read_bytes() == (r.root / 'loud').read_bytes()


def apply_ancestor(r):
    r.write('f', b'one\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    # Keep the unrelated dirty file distinguishable even within one timestamp tick.
    r.write('replacement', b'two\n').replace(r.cwd / 'f')
    patch = r.setup('diff')
    yield step('apply', '--build-fake-ancestor', 'ancestor', data=patch)
    oid = r.setup('rev-parse', 'HEAD').strip()
    link = (b'diff --git a/dir/sub b/dir/sub\nnew file mode 160000\nindex 0000000..' + oid[:7] +
            b'\n--- /dev/null\n+++ b/dir/sub\n@@ -0,0 +1 @@\n+Subproject commit ' + oid + b'\n')
    yield step('apply', '--index', data=link)
    yield step('ls-files', '--stage')
    yield step('apply', '--index', '-R', data=link)
    yield step('apply', '--cached', data=link)
    r.write('dir/sub/keep', b'child data\n')
    mismatch = (b'diff --git a/dir/sub b/dir/sub\nindex aaaaaaa..bbbbbbb 160000\n--- a/dir/sub\n+++ b/dir/sub\n'
                b'@@ -1 +1 @@\n-Subproject commit ' + b'a' * len(oid) + b'\n+Subproject commit ' + b'b' * len(oid) + b'\n')
    yield step('apply', '--3way', data=mismatch)
    yield step('apply', '--index', '-R', data=link)
    assert (r.root/'dir/sub/keep').read_bytes() == b'child data\n'


def am_conflict(r):
    r.write('a', b'one\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('a', b'two\n')
    r.setup('commit', '-qam', 'edit')
    mail = r.setup('format-patch', '--stdout', '-1')
    yield step('am', data=mail)
    yield step('am', '--show-current-patch=diff')
    yield step('am', '--abort')
    yield step('am', data=mail)
    yield step('am', '--skip')
    yield step('am', data=mail)
    r.write('a', b'resolved\n')
    r.setup('add', 'a')
    yield step('am', '--continue')


def path_cherry(r):
    r.write('dir/f', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('dir/f', b'same\n')
    r.write('other', b'left\n')
    r.setup('add', '.')
    left = r.setup('commit-tree', r.setup('write-tree').strip().decode(), '-p', 'HEAD', data=b'left\n').strip().decode()
    r.write('other', b'right\n')
    r.setup('commit', '-qam', 'right')
    for name in ('dir/f', 'dir', 'dir/*', 'other'):
        yield step('rev-list', '--left-right', '--cherry-pick', left + '...HEAD', '--', name)
    yield step('rev-list', '--count', '--cherry-mark', left + '...HEAD', '--', 'dir/f')


def remerge(r):
    r.write('dir/file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')

    def commit(content, *parents):
        r.write('dir/file', content)
        r.setup('add', '.')
        tree = r.setup('write-tree').strip().decode()
        return r.setup('commit-tree', tree, *parents, data=content).strip().decode()

    left = commit(b'left\n', '-p', 'HEAD')
    right = commit(b'right\n', '-p', 'HEAD')
    result = commit(b'resolved\n', '-p', left, '-p', right)
    yield step('diff', result + '^!', '--')
    for suffix in ('^-', '^-2', '^@'):
        yield step('diff', '--stat', result + suffix, '--')
    for target in ('HEAD', left, result):
        for command in (('diff',), ('diff-tree', '-p'), ('log', '-p'), ('show',), ('rev-list',)):
            yield step(*command, target + '^!', '--')
    yield step('diff', '--exit-code', '-R', '--name-status', left + '^!', '--', 'dir')
    yield step('diff', '-Sleft', '--output=pair', left + '^!')
    yield step('diff', '--find-object=HEAD:dir/file', left + '^!')
    yield step('diff', '--name-only', '--max-depth=1', left + '^!')
    yield step('diff', '--name-only', '--max-depth=1', 'HEAD^!')
    yield step('diff-tree', '-r', '-t', '--name-status', left, result)
    yield step('diff-tree', '-t', '-c', '--name-status', result)
    yield step('show', '--patience', '--anchored=left', left)
    for option in ('--skip-to=dir/a', '--rotate-to=dir/a'):
        yield step('log', option, '--raw', left)
    yield step('diff-tree', '-r', '-p', '--remerge-diff', '--no-commit-id', result)
    yield step('log', '--format=%s', '-t', '--find-object=HEAD:dir')
    yield step('diff-tree', '-t', '--name-status', '--find-object=' + left + ':dir', left)
    yield step('diff-tree', '--find-object=' + left + ':dir', left)
    for target in (left, right, result, 'HEAD'):
        blob = r.setup('rev-parse', target + ':dir/file').strip().decode()
        yield step('diff-tree', '--format=%s', '--find-object=' + blob, '-c', '--name-status', result)
    yield step('show', '--oneline', '--remerge-diff', result)
    yield step('log', '-1', '--remerge-diff', '--oneline', result, '--', 'dir/file')
    yield step('show', '--oneline', '--remerge-diff', '--diff-filter=U', result)
    yield step('show', '--remerge-diff', '--find-object=HEAD', result)
    yield step('show', '--remerge-diff', '-Sabsent', '--all')


def width_merge(r):
    r.setup('config', 'core.abbrev', '10')

    def record(text, *parents):
        for path in ('a', 'z'):
            r.write(path, text + b'\n')
        r.setup('add', 'a', 'z')
        tree = r.setup('write-tree').strip().decode()
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup('commit-tree', tree, *args, data=text + b'\n').strip().decode()

    base = record(b'base')
    left = record(b'left', base)
    right = record(b'right', base)
    merge = record(b'merge', left, right)
    r.setup('reset', '--hard', merge)
    return merge, left, right


def painted_merge(r):
    def record(text, *parents):
        r.setup('read-tree', '--empty')
        for path, data in (('a space\ttab', b'heading\n' + b'context\n' * 4 + text + b' \r\nlast\r\n'),
                           ('binary', text + b'\0file'), ('incomplete', text),
                           ('added' if parents else 'gone', b'line\n')):
            r.write(path, data)
            r.setup('add', path)
        tree = r.setup('write-tree').strip().decode()
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup('commit-tree', tree, *args, data=text + b'\n').strip().decode()

    parents = [record(text) for text in (b'left', b'right', b'other')]
    merge = record(b'merge', *parents)
    r.setup('reset', '--hard', merge)
    return merge, *parents


def searched_merge(r):
    def record(files, *parents):
        r.setup('read-tree', '--empty')
        for path, data in files.items():
            r.write(path, data + b'\n')
            r.setup('add', path)
        tree = r.setup('write-tree').strip().decode()
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup('commit-tree', tree, *args, data=b'version\n').strip().decode()

    left = record(dict(a=b'left', b=b'needle', c=b'common', gone=b'remove', z=b'left\0binary'))
    right = record(dict(a=b'right', b=b'different', c=b'needle', gone=b'remove', z=b'right\0binary'))
    merge = record(dict(a=b'needle', b=b'new', c=b'new', added=b'add', z=b'new\0target'), left, right)
    r.setup('reset', '--hard', merge)
    return merge, left, right


def ordered_merge(r):
    merge, left, _ = searched_merge(r)
    r.write('order', b'z\nc\n')
    return requests(merge, left, merge)


def reverse_combined(r):
    searched_merge(r)
    for mode in ('-c', '--cc'):
        for flags in (('--raw', '-z'), ('--stat', '-p'), ('--numstat',), ('--name-status',),
                      ('-p', '--line-prefix=|'), ('--color=always', '-p')):
            yield step('diff-tree', mode, '-R', *flags, 'HEAD')
            yield step('diff-tree', mode, '-R', '-M', *flags, 'HEAD')


def reverse_multi(r):
    searched_merge(r)
    for refresh in ('true', 'false'):
        for flags in (('--raw',), ('--stat', '-p'), ('--name-status', '-z'), ('--summary', '-p')):
            yield step('-c', 'diff.autoRefreshIndex=' + refresh, 'diff', '-R', '--no-renames', *flags, 'HEAD^!')
            yield step('-c', 'diff.autoRefreshIndex=' + refresh, 'diff', '-R', '-M', '--cc', *flags,
                       'HEAD', 'HEAD^', 'HEAD^2')


def reverse_selection(r):
    searched_merge(r)
    for flag in ('--diff-filter=A', '--diff-filter=D', '--diff-filter=M', '-Gnew', '-Sneedle'):
        for flags in (('--raw', '-z'), ('--name-status',), ('--stat', '-p')):
            yield step('diff-tree', '-R', '-c', flag, *flags, 'HEAD')
            yield step('diff', '--cc', '-R', '--combined-all-paths', flag, *flags, 'HEAD^!')


def reverse_copies(r):
    copied_merge(r, mixed=True)
    for detection in (('-M',), ('-C',), ('-C', '-C'), ('-C', '--diff-filter=R'), ('-C', '-Gsix')):
        for flags in (('--raw', '-z'), ('--stat', '-p'), ('--name-status',)):
            yield step('diff-tree', '--cc', '-R', '--combined-all-paths', *detection, *flags, 'HEAD')
            yield step('diff', '-R', '--cc', '--combined-all-paths', *detection, *flags, 'HEAD^!')


def reverse_stream(r):
    data = ordered_merge(r)
    for flags in (('--raw', '-z'), ('--stat', '-p'), ('--name-status',), ('--format=%s', '-p')):
        for selection in ((), ('-M',), ('-Gnew',), ('--diff-filter=D',), ('-M', '--skip-to=c')):
            yield step('diff-tree', '--stdin', '-R', '--cc', *selection, *flags, data=data)


def reverse_separate(r):
    searched_merge(r)
    for flag in ('--diff-filter=A', '--diff-filter=D', '-Gnew', '--rotate-to=added', '--skip-to=c'):
        for flags in (('--raw', '-z'), ('--stat', '-p'), ('--name-status',), ('-p', '--line-prefix=|')):
            yield step('diff-tree', '-m', '-r', '-R', flag, *flags, 'HEAD')


def separate_headings(r):
    width_merge(r)
    for fmt in ('--pretty=medium', '--pretty=oneline', '--oneline', '-v', '--format=%s', '--format=format:%h:%p'):
        for flags in (('--raw',), ('--stat', '-p'), ('--name-status', '-z'), ('--line-prefix=|', '-p')):
            yield step('diff-tree', '-m', fmt, *flags, 'HEAD')


def separate_notes(r):
    merge, _, _ = width_merge(r)
    r.setup('notes', 'add', '-m', 'annotation', merge)
    for fmt in ('--format=%s%n%N', '--pretty=medium', '--pretty=email', '--pretty=mboxrd'):
        for flags in (('--notes', '-s'), ('--no-notes', '--raw', '-z'), ('--notes', '--stat', '-p')):
            yield step('diff-tree', '-m', fmt, '--line-prefix=|', *flags, 'HEAD')


def separate_labels(r):
    width_merge(r)
    for mode in ('-m', '--dd'):
        for fmt in ('--pretty=oneline', '--pretty=fuller', '--format=%h%00%p', '--format=%s'):
            yield step('diff-tree', mode, fmt, '--parents', '--abbrev-commit', '--abbrev=6', '--name-only', 'HEAD')
            yield step('diff-tree', mode, fmt, '-v', '--color=always', '--date=iso', '-s', 'HEAD')


def separate_modes(r):
    width_merge(r)
    for mode in ('separate', 'on', 'm', '1', 'first-parent', 'off', 'none', 'c', 'combined', 'cc', 'dense-combined'):
        yield step('diff-tree', '--diff-merges=' + mode, '--pretty=oneline', '--name-status', 'HEAD')
        yield step('diff-tree', '--diff-merges', mode, '--stat', '-p', 'HEAD')


def separate_overrides(r):
    width_merge(r)
    for modes in (('-m', '--dd'), ('--dd', '-m'), ('--cc', '-m'), ('-m', '--no-diff-merges'),
                  ('--no-diff-merges', '--diff-merges=separate'), ('-m', '--diff-merges=cc')):
        for flags in (('--format=%s', '--raw'), ('--always', '-s'), ('--pretty=oneline', '--name-only', '-z')):
            yield step('diff-tree', *modes, *flags, 'HEAD')


def separate_arguments(r):
    width_merge(r)
    for args in (('--diff-merges',), ('--diff-merges=', 'HEAD'), ('--diff-merges', 'invalid', 'HEAD'),
                 ('--diff-merges', '--stdin'), ('--dd', '--combined-all-paths', 'HEAD'), ('-m',),
                 ('-m', '--format=%s', 'missing'), ('-m', '--pretty=unknown', 'HEAD'),
                 ('-m', '--format=%s', 'HEAD', '--', '--stdin'), ('-m', '--format=%s', 'HEAD', '--', '--dd'),
                 ('--dd', '-S', '-m', 'HEAD'), ('-m', '--line-prefix', '--dd', '--name-only', 'HEAD')):
        yield step('diff-tree', *args, data=b'not a request\n')


def separate_revisions(r):
    width_merge(r)
    for names in (('HEAD^',), ('HEAD~2',), ('HEAD^..HEAD',), ('HEAD^@',), ('HEAD^!',), ('HEAD', 'HEAD^', 'HEAD^2')):
        yield step('diff-tree', '-m', '--format=%s', '--root', '-p', *names)
        yield step('diff-tree', '--dd', '--pretty=oneline', '--stat', *names)
    for names in ((), ('HEAD',), ('HEAD^', 'HEAD')):
        yield step('diff-tree', '--diff-merges=separate', '--merge-base', *names)
        yield step('diff-tree', '-m', '--format=%s', '--merge-base', *names)


def separate_checks(r):
    left = detection_commit(r, dict(a=b'left\n'))
    right = detection_commit(r, dict(a=b'new \n'))
    merge = detection_commit(r, dict(a=b'new \n'), left, right)
    for mode in (('-m',), ('--dd',), ('-m', '--format=%s'), ('-m', '--no-commit-id')):
        for flags in (('--check',), ('--check', '--exit-code'), ('--check', '--line-prefix=|'),
                      ('--exit-code', '--name-status'), ('--exit-code', '-s'), ('--quiet',)):
            yield step('diff-tree', *mode, *flags, merge)


def separate_selection(r):
    searched_merge(r)
    for flags in (('--quiet',), ('--quiet', '--diff-filter=M'), ('-s', '--exit-code'), ('--word-diff=plain',),
                  ('--exit-code', '-w', '-p'), ('--format=%s', '--always', '--name-only')):
        for path in ('a', 'gone', 'missing'):
            yield step('diff-tree', '-m', *flags, 'HEAD', '--', path, data=b'ignored\n')


def separate_octopus(r):
    parents = [detection_commit(r, {'x': value, 'd/a': value}) for value in (b'left\n', b'right\n', b'third\n')]
    merge = detection_commit(r, {'x': b'right\n', 'd/a': b'right\n'}, *parents)
    for mode in (('-m',), ('--dd',), ('-m', '--exit-code'), ('-m', '--quiet')):
        for flags in (('--pretty=medium', '--raw'), ('--format=%s', '-p'), ('--parents', '--name-only')):
            yield step('diff-tree', *mode, *flags, merge, '--', 'd/a')
            yield step('diff-tree', *mode, *flags, merge, '--', 'missing')


def stream_parent_modes(r):
    merge, left, right = width_merge(r)
    data = requests(merge, left, 'literal', ' '.join((merge, right, left)), merge)
    for mode in ('--dd', '--diff-merges=1', '--diff-merges=separate', '--no-diff-merges', '--diff-merges=cc'):
        for flags in (('--pretty=oneline', '--name-only'), ('--format=%s', '--raw', '-z'),
                      ('--always', '-s', '-v'), ('--stat', '-p')):
            yield step('diff-tree', '--stdin', mode, *flags, data=data)


def separate_late_miss(r):
    left = detection_commit(r, dict(a=b'base\n', b=b'left\n'))
    right = detection_commit(r, dict(a=b'other\n', b=b'right\n'))
    merge = detection_commit(r, dict(a=b'final\n', b=b'right\n'), left, right)
    for direction in ((), ('-R',)):
        for flag in ('--rotate-to=b', '--skip-to=b', '--rotate-to=missing'):
            for fmt in ('--raw', '--name-status', '-p'):
                yield step('diff-tree', '-m', '-r', *direction, flag, fmt, merge)


def resolve_merge(r):
    base = detection_commit(r, dict(a=b'base\n', f=b'base\n', z=b'base\n'))
    left = detection_commit(r, dict(a=b'left\n', f=b'left\n', z=b'base\n'), base)
    right = detection_commit(r, dict(a=b'right\n', f=b'right\n', z=b'base\n'), base)
    merge = detection_commit(r, dict(a=b'resolved\n', f=b'final\n', z=b'changed\n', g=b'added\n'), left, right)
    r.setup('reset', '--hard', merge)
    r.write('order', b'z\nf\n')


def boundary_history(r, *, graft=None, linear=False):
    resolve_merge(r)
    tip, left, base = (r.setup('rev-parse', ref).strip().decode() for ref in ('HEAD', 'HEAD^', 'HEAD^^'))
    if linear:
        r.setup('reset', '--hard', left)
        tip, left = left, r.setup('rev-parse', tip + '^2').strip().decode()
    if graft is None:
        r.write('.git/shallow', requests(tip))
    else:
        r.setup('config', 'advice.graftFileDeprecated', 'false')
        parents = [base] if graft == 1 else [left, base]
        r.write('.git/info/grafts', requests(' '.join([tip, *parents])))
    return tip, left, base


def boundary_tree(r, **options):
    tip, left, base = boundary_history(r, **options)
    for flags in ((), ('--root',), ('--root', '--stat'), ('--root', '--exit-code'), ('--name-status',),
                  ('--root', '--no-commit-id', '-p'), ('--cc',), ('-c', '--stat'), ('-m', '-p'), ('--dd',),
                  ('--format=%P', '--root'), ('--parents', '--root'), ('--always', '--format=%P')):
        yield step('diff-tree', *flags, 'HEAD')
        yield step('diff-tree', '--stdin', *flags, data=requests(tip))
    for flags in (('--root', '--name-status'), ('--format=%P', '--root'), ('--cc', '-p'), ('-m', '--stat')):
        yield step('diff-tree', '--stdin', *flags, data=requests(tip, f'{tip} {base}', tip, f'{tip} {left} {base}', tip))


def shallow_tree(r):
    yield from boundary_tree(r, linear=True)


def shallow_merge(r):
    yield from boundary_tree(r)


def graft_single(r):
    yield from boundary_tree(r, graft=1)


def graft_merge(r):
    yield from boundary_tree(r, graft=2)


def boundary_mail(r, **options):
    boundary_history(r, **options)
    for flags in ((), ('--root',), ('--cover-letter', '--root'), ('--no-stat',), ('--attach=boundary',),
                  ('--no-walk',), ('--first-parent',), ('--root', '--binary'), ('--root', '--numbered')):
        yield step('format-patch', '--stdout', '-1', *flags, 'HEAD')
    for mode in ('--dd', '-m', '-c', '--cc'):
        yield step('format-patch', '--stdout', '-1', '--no-max-parents', mode, 'HEAD')


def shallow_mail(r):
    yield from boundary_mail(r, linear=True)


def shallow_merge_mail(r):
    yield from boundary_mail(r)


def graft_single_mail(r):
    yield from boundary_mail(r, graft=1)


def graft_merge_mail(r):
    yield from boundary_mail(r, graft=2)


def shallow_series(r):
    tip, _, _ = boundary_history(r)
    next_id = detection_commit(r, {'a': b'next\n'}, tip)
    r.setup('reset', '--hard', next_id)
    for flags in (('--graph', '-1'), ('--root', '--cover-letter', '-2'), ('--root', '--max-count-oldest=1'),
                  ('--root', '--reverse', '-2'), ('--root', '--grep=copies'), ('--root', '--skip=1', '-1'),
                  ('--root', '-2', '--no-max-parents', '--dd')):
        yield step('format-patch', '--stdout', *flags, 'HEAD')
    yield step('format-patch', '--root', '-2', '-o', 'series', 'HEAD')


def graft_requests(r):
    tip, left, base = boundary_history(r, graft=1)
    r.setup('config', 'advice.graftFileDeprecated', 'true')
    for flags in ((), ('--format=%P',), ('--cc', '--stat')):
        yield step('diff-tree', '--stdin', *flags, data=requests('literal'))
        yield step('diff-tree', '--stdin', *flags, data=requests('literal', tip, left, tip, f'{tip} {left} {base}', tip))
    for flags in (('--cc',), ('--root', '-m', '--textconv'), ('--root', '--remerge-diff', '--textconv')):
        yield step('diff-tree', *flags, 'HEAD')


def graft_patch_ids(r):
    def commit(value, *parents):
        return detection_commit(r, {'f': value + b'\n'}, *parents)

    base = commit(b'a')
    mid = commit(b'b', base)
    upstream = commit(b'c', mid)
    other = commit(b'c', base)
    tip = commit(b'd', upstream)
    r.setup('reset', '--hard', tip)
    r.write('.git/info/grafts', requests(f'{upstream} {base}'))
    for left, right in ((upstream, other), (other, upstream)):
        yield step('log', '--oneline', '--cherry-mark', '--left-right', f'{left}...{right}')
        yield step('rev-list', '--cherry-mark', '--left-right', f'{left}...{right}')
        yield step('cherry', left, right)
        yield step('cherry', '-v', left, right)
        yield step('format-patch', '--stdout', '--ignore-if-in-upstream', f'{left}..{right}')
    for flags in ((), ('--cover-letter',), ('--no-stat',)):
        yield step('format-patch', '--stdout', '-1', f'--base={base}', *flags, 'HEAD')


def replacement_series(r, *, merge=False, chain=False):
    def commit(value, *parents):
        r.write('f', value.encode() + b'\n')
        r.setup('add', 'f')
        tree = r.setup('write-tree').strip().decode()
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup('commit-tree', tree, *args, '-m', value).strip().decode()

    base = commit('base')
    mid = commit('middle', base)
    tip = commit('tip', mid)
    other = commit('other', base)
    equivalent = commit('tip', other)
    r.setup('reset', '--hard', tip)
    if chain:
        link = commit('intermediate', base)
        r.setup('replace', mid, link)
        r.setup('replace', link, other)
    else:
        r.setup('replace', mid, other)
    if merge:
        r.setup('replace', tip, commit('merge', mid, base))
    return base, mid, tip, other, equivalent


def replacement_mail(r):
    replacement_series(r, chain=True)
    for flags in ((), ('--no-stat',), ('--attach=body',), ('--inline=body',), ('--no-walk',),
                  ('--graph',), ('--full-index',), ('--grep=tip',), ('--no-max-parents', '--dd')):
        yield step('format-patch', '--stdout', '-1', *flags, 'HEAD')
    for flags in ((), ('--reverse',), ('--cover-letter',), ('--max-count-oldest=3',)):
        yield step('format-patch', '--stdout', '--root', *flags, 'HEAD')


def replacement_cover(r):
    base, mid, tip, _, equivalent = replacement_series(r)
    r.setup('replace', tip, equivalent)
    for fmt in ('modern', 'log:%H %s', 'log:%h %p %s', 'log:%P %T'):
        for count in ('-1', '-2'):
            yield step('format-patch', '--stdout', '--cover-letter', '--commit-list-format=' + fmt, count, tip)
    for prior in (mid, base):
        for flags in ((), ('--cover-letter',)):
            yield step('format-patch', '--stdout', '-1', '--interdiff=' + prior, *flags, 'HEAD')


def replacement_tip(r):
    base, mid, tip, _, _ = replacement_series(r)
    r.write('new', b'belonging to the replacement\n')
    r.setup('add', 'new')
    tree = r.setup('write-tree').strip().decode()
    new = r.setup('commit-tree', tree, '-p', mid, '-m', 'new subject').strip().decode()
    r.setup('replace', tip, new)
    for flags in ((), ('--interdiff=' + mid,), ('--interdiff=' + base,), ('--commit-list-format=modern',),
                  ('--commit-list-format=log:%H %T %P %s',)):
        yield step('format-patch', '--stdout', '-1', '--cover-letter', *flags, tip)
    yield step('format-patch', '--stdout', '-1', '--grep=new subject', tip)
    yield step('format-patch', '--stdout', '-1', '--grep=tip', tip)
    yield step('format-patch', '--stdout', '-1', '--base=' + base, tip)


def replacement_boundaries(r):
    base, mid, tip, _, _ = replacement_series(r)
    r.setup('replace', '-f', '--graft', mid)
    for flags in (('--graph',), ('--cover-letter',), ('--cover-letter', '--commit-list-format=log:%H %P')):
        yield step('format-patch', '--stdout', '-1', *flags, tip)
    r.setup('replace', '--graft', tip, base)
    for flags in (('--cover-letter', '--commit-list-format=log:%H %P'), ('--interdiff=' + mid,), ('--graph',)):
        yield step('format-patch', '--stdout', '-1', *flags, tip)


def replacement_merges(r):
    replacement_series(r, merge=True)
    for mode in ('-m', '--dd', '-c', '--cc'):
        for flags in ((), ('--no-stat',), ('--cover-letter',), ('--full-index',)):
            yield step('format-patch', '--stdout', '-1', '--no-max-parents', mode, *flags, 'HEAD')


def replacement_second_parent(r):
    base, mid, tip, _, _ = replacement_series(r)
    r.setup('replace', '--graft', tip, base, mid)
    for mode in ('-m', '-c', '--cc', '--dd'):
        for flags in ((), ('--no-stat',), ('--full-index',)):
            yield step('format-patch', '--stdout', '-1', '--no-max-parents', mode, *flags, tip)


def replacement_shallow(r):
    base, mid, tip, _, equivalent = replacement_series(r)
    r.write('.git/shallow', requests(mid))
    for fmt in ('modern', 'log:%H:%P:%s', 'log:%h %p %T'):
        yield step('format-patch', '--stdout', '--root', '--cover-letter', '--commit-list-format=' + fmt, tip)
    for left, right in ((tip, equivalent), (equivalent, tip)):
        yield step('range-diff', f'{base}..{left}', f'{base}..{right}')
    yield step('format-patch', '--stdout', '-1', '--graph', tip)


def replacement_cherry(r):
    _, _, tip, _, equivalent = replacement_series(r)
    for left, right in ((tip, equivalent), (equivalent, tip)):
        for flags in ((), ('-v',), ('--abbrev=9',), ('-v', '--abbrev=5')):
            yield step('cherry', *flags, left, right)
        yield step('format-patch', '--stdout', '--ignore-if-in-upstream', f'{left}..{right}')
        yield step('format-patch', '--stdout', '--cherry-pick', '--right-only', f'{left}...{right}')


def replacement_ranges(r):
    base, _, tip, _, equivalent = replacement_series(r)
    for left, right in ((tip, equivalent), (equivalent, tip)):
        for flags in ((), ('-s',), ('--abbrev=10',), ('--creation-factor=50',)):
            yield step('range-diff', *flags, f'{base}..{left}', f'{base}..{right}')
        yield step('format-patch', '--stdout', '--cover-letter', '--range-diff=' + left, f'{base}..{right}')


def replacement_base(r):
    base, mid, tip, _, _ = replacement_series(r, chain=True)
    for start in (base, mid):
        for flags in ((), ('--cover-letter',), ('--no-stat',), ('--attach=body',)):
            yield step('format-patch', '--stdout', '--base=' + start, '-1', *flags, tip)


def replacement_disabled(r):
    base, _, tip, _, equivalent = replacement_series(r)
    for control in (('--no-replace-objects',), ('-c', 'core.useReplaceRefs=false')):
        yield step(*control, 'format-patch', '--stdout', '-1', tip)
        yield step(*control, 'format-patch', '--stdout', '-2', '--cover-letter', '--commit-list-format=modern', tip)
        yield step(*control, 'cherry', '-v', tip, equivalent)
        yield step(*control, 'range-diff', base, tip, equivalent)


def replacement_pairs(r):
    base, mid, tip, other, _ = replacement_series(r, chain=True)
    r.setup('tag', '-a', 'named', '-m', 'label', mid)
    for left, right in ((mid, tip), ('named', 'HEAD'), (tip, mid), ('HEAD^', 'HEAD'), (mid, other), (base, mid)):
        for flags in (('-p',), ('--stat', '--exit-code'), ('--raw', '-z')):
            yield step('diff', *flags, left, right)
            yield step('diff-tree', *flags, left, right)


def replacement_tree(r):
    base, mid, tip, _, _ = replacement_series(r, chain=True)
    for flags in (('-p',), ('--name-status',), ('--stat', '--exit-code'), ('--format=%H:%P:%s', '-p'),
                  ('--parents', '--root'), ('--cc', '--root'), ('-m', '-p')):
        for rev in (tip, mid):
            yield step('diff-tree', *flags, rev)
        yield step('diff-tree', '--stdin', *flags, data=requests(tip, mid, tip, f'{tip} {base}', tip))
        yield step('diff-tree', '--stdin', *flags, mid, tip, data=requests(mid))
    yield step('diff-tree', '-m', '--textconv', '-p', tip)
    yield step('diff-tree', '-m', '--textconv', '-p', mid)


def replacement_index(r):
    _, _, tip, other, _ = replacement_series(r)
    r.setup('replace', tip, other)
    for flags in (('-p',), ('--name-status',), ('--quiet',), ('--raw', '--exit-code'), ('--name-only', '-z')):
        yield step('diff', '--cached', *flags)
        yield step('diff', '--cached', *flags, 'HEAD')
        yield step('diff-index', '--cached', *flags, 'HEAD')
        yield step('diff-index', *flags, 'HEAD')
        yield step('diff', *flags, 'HEAD')
        yield step('diff', *flags, 'HEAD', '--', 'f')


def replacement_symmetric(r):
    base, mid, tip, _, _ = replacement_series(r, chain=True)
    for related in (True, False):
        if not related:
            r.setup('replace', '--graft', tip)
        for flags in (('-p',), ('--stat', '--exit-code'), ('--raw', '-z')):
            for rev in (f'{mid}...{tip}', f'{tip}...{base}'):
                yield step('diff-tree', *flags, rev)
                yield step('diff-tree', '--stdin', *flags, rev, data=requests('literal'))
            if related:
                yield step('diff', *flags, f'{mid}...{tip}')
                yield step('diff', *flags, '--merge-base', mid, tip)
                yield step('diff-tree', *flags, '--merge-base', mid, tip)


def replacement_compare_merges(r, second):
    base, mid, tip, _, _ = replacement_series(r, merge=not second)
    if second:
        r.setup('replace', '--graft', tip, base, mid)
    for flags in (('-p',), ('--cc',), ('-c', '--stat'), ('-m', '-p'), ('--dd',), ('--remerge-diff', '-p'),
                  ('--format=%H:%P:%s', '-m', '-p'), ('--parents', '--cc'), ('-m', '--raw', '-z')):
        yield step('diff-tree', *flags, 'HEAD')
        yield step('diff-tree', '--stdin', *flags, data=requests(tip, f'{tip} {mid} {base}', tip))
    for flags in (('-p',), ('--raw',), ('--stat',), ('--name-status',)):
        yield step('diff', '--cc', *flags, tip, base, mid)
        yield step('diff', '--cc', *flags, 'HEAD^!')


def replacement_first(r):
    yield from replacement_compare_merges(r, False)


def replacement_second(r):
    yield from replacement_compare_merges(r, True)


def replacement_remerge(r):
    resolve_merge(r)
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    left = r.setup('rev-parse', 'HEAD^').strip().decode()
    r.write('a', b'second left\n')
    r.setup('add', 'a')
    tree = r.setup('write-tree').strip().decode()
    new = r.setup('commit-tree', tree, '-p', 'HEAD^^', '-m', 'new title').strip().decode()
    r.setup('replace', left, new)
    for flags in (('-p',), ('-R', '-p'), ('--raw',), ('--stat', '-p'), ('--format=%H:%P', '-p')):
        yield step('diff-tree', '--remerge-diff', *flags, 'HEAD')
        yield step('diff-tree', '--stdin', '--remerge-diff', *flags, data=requests(tip, left, tip))
    yield step('diff-tree', '--remerge-diff', '--textconv', '-p', 'HEAD')
    yield step('log', '-1', '--remerge-diff', '-p', 'HEAD')
    yield step('show', '--remerge-diff', '-p', 'HEAD')


def replacement_controls(r):
    _, mid, tip, other, _ = replacement_series(r, chain=True)
    r.setup('replace', tip, other)
    for prefix in (('--no-replace-objects',), ('-c', 'core.useReplaceRefs=false')):
        yield step(*prefix, 'diff', '-p', mid, tip)
        yield step(*prefix, 'diff', '--cached', '--quiet')
        yield step(*prefix, 'diff-index', '--cached', '-p', 'HEAD')
        yield step(*prefix, 'diff-tree', '--format=%H:%P:%s', '-p', 'HEAD')
        yield step(*prefix, 'diff-tree', '--stdin', '-p', data=requests(mid, tip))
        yield step(*prefix, 'diff-tree', '--cc', '--stat', 'HEAD')


def transformed_merge(r):
    a, b, c, d, e = [(x.encode() + b'012345678\n') * 55 for x in 'abcde']
    common = {'dir/src': a, 'dir/sub/old': b, 'top': c, 'swap': d, 'copy': e}
    base = detection_commit(r, dict(common, conf=b'base\n'))
    left = detection_commit(r, {**common, 'conf': a, 'dir/left': c}, base)
    right = detection_commit(r, {**common, 'conf': b, 'dir/right': d}, base)
    files = dict(common, conf=b'resolved\n', new=e, swap=c, top=d)
    files.update({'dir/left': c, 'dir/right': d, 'dir/sub/add': a, 'dir/sub/old': e, 'dir/other': a + b'end\n'})
    merge = detection_commit(r, files, left, right)
    r.setup('reset', '--hard', merge)
    return merge, left, right


def remerge_directories(r):
    merge, _, _ = transformed_merge(r)
    for path in ('dir', 'dir/sub', 'dir/sub/add', 'dir/src', 'conf', 'new', 'none'):
        for flags in (('--name-status',), ('-r', '--name-status'), ('-t', '--raw')):
            yield step('diff-tree', '--remerge-diff', *flags, merge, '--', path)


def remerge_sources(r):
    merge, _, _ = transformed_merge(r)
    for mode in (('-C', '-C'), ('--find-copies-harder',), ('-R', '-C', '-C')):
        for flags in (('--name-status',), ('-r', '--name-status'), ('--summary',), ('-p',),
                      ('-r', '--diff-filter=C', '--raw'), ('-r', '--relative=dir', '--name-status')):
            yield step('diff-tree', '--diff-merges=r', *mode, *flags, merge)


def remerge_source_paths(r):
    merge, _, _ = transformed_merge(r)
    for path in ('dir', 'dir/sub', 'dir/src', 'dir/sub/add', 'new', 'conf'):
        for flags in (('-p',), ('--name-status',), ('-r', '--name-status')):
            yield step('diff-tree', '--remerge-diff', '-C', '-C', *flags, merge, '--', path)


def remerge_rewrites(r):
    merge, _, _ = transformed_merge(r)
    for mode in (('-B',), ('-B', '-M'), ('-B', '-C', '-C'), ('-R', '-B', '-M')):
        for flags in (('-p',), ('--summary',), ('--numstat',), ('--stat', '-p'), ('-r', '--diff-filter=B', '--raw'),
                      ('--diff-filter=U', '-p'), ('-p', '-Gresolved'), ('--color=always', '-p')):
            yield step('diff-tree', '--remerge-diff', *mode, *flags, merge)


def stream_remerge_sources(r):
    merge, left, right = transformed_merge(r)
    data = requests(merge, left, 'literal', ' '.join((merge, right, left)), merge)
    for mode in (('-B', '-M'), ('-C', '-C'), ('-B', '-C', '-C'), ('-R', '-B', '-M')):
        for flags in (('-t', '--name-status'), ('-p', '--format=%s'), ('--stat', '-p'), ('--exit-code', '--raw'),
                      ('--quiet',), ('--summary', '--line-prefix=|')):
            yield step('diff-tree', '--stdin', '--diff-merges=r', *mode, *flags, data=data)


def remerge_directory_objects(r):
    merge, left, _ = transformed_merge(r)
    for name in ('HEAD:dir', 'HEAD:dir/sub', 'HEAD:dir/src', 'HEAD:conf'):
        for flags in (('-p',), ('-r', '--raw'), ('--stat',), ('-C', '-C', '--name-status')):
            yield step('diff-tree', '--stdin', '--remerge-diff', '--find-object=' + name, *flags,
                       data=requests(merge, left, merge))


def rewrite_destinations(r):
    a, b = [(x + b'123456789\n') * 50 for x in (b'a', b'b')]
    base = detection_commit(r, dict(a=a, b=b))
    parent = detection_commit(r, dict(a=a, b=b), base)
    merge = detection_commit(r, dict(a=a, b=a), parent, base)
    r.setup('reset', '--hard', merge)
    for cmd, *args in (('diff-tree', '-r', '--remerge-diff', 'HEAD'), ('diff-tree', '-r', 'HEAD^', 'HEAD'),
                       ('diff', 'HEAD^', 'HEAD'), ('diff-index', '--cached', 'HEAD^'), ('diff', '--cached', 'HEAD^')):
        for flags in (('--name-status',), ('--raw', '-z'), ('-p',), ('--summary',)):
            yield step(cmd, '-B', '-C', '-C', *flags, *args)


def rewrite_reverse_labels(r):
    a, b = [(x + b'123456789\n') * 50 for x in (b'a', b'b')]
    base = detection_commit(r, {'a b': a})
    tip = detection_commit(r, {'a b': b}, base)
    r.setup('reset', '--hard', tip)
    for setting in ('true', 'false'):
        for cmd, *args in (('diff-tree', '-p', 'HEAD'), ('diff', 'HEAD^', 'HEAD')):
            for flags in ((), ('--src-prefix=X', '--dst-prefix=Y'), ('--no-prefix',), ('--line-prefix=|',)):
                yield step('-c', 'diff.mnemonicPrefix=' + setting, cmd, '-B', '-R', *flags, *args)


def remerge_history(r):
    resolve_merge(r)
    merge, left, right, base = (r.setup('rev-parse', name).strip().decode()
                                for name in ('HEAD', 'HEAD^', 'HEAD^2', 'HEAD^^'))
    clean = detection_commit(r, dict(a=b'left\n', f=b'left\n', z=b'base\n'), left, base)
    return merge, left, right, clean


def stream_remerge(r):
    merge, left, _, clean = remerge_history(r)
    for mode in (('--remerge-diff',), ('--diff-merges=r',), ('--diff-merges', 'remerge'),
                 ('-m', '--remerge-diff'), ('--remerge-diff', '--dd')):
        for flags in (('-p',), ('--stat', '-p'), ('--raw', '-z'), ('--name-status', '--exit-code')):
            yield step('diff-tree', '--stdin', *mode, *flags, data=requests(merge, 'literal', clean, left, merge))


def stream_remerge_parents(r):
    merge, left, right, clean = remerge_history(r)
    for parents in ((right, left), (left,), (left, right, clean), (left, clean)):
        data = requests(merge, ' '.join((merge, *parents)), merge, ' '.join((merge, left, right)), merge)
        for flags in (('--parents', '-p'), ('--format=%P', '--stat'), ('--pretty=medium', '-p'),
                      ('--always', '--format=%s', '-s'), ('--check', '--exit-code')):
            yield step('diff-tree', '--stdin', '--diff-merges=r', *flags, data=data)


def stream_remerge_headings(r):
    merge, left, right, clean = remerge_history(r)
    octopus = detection_commit(r, dict(a=b'final\n'), left, right, clean)
    r.setup('notes', 'add', '-m', 'resolution', merge)
    for fmt in ('--pretty=email', '--pretty=short', '--format=%s%n%N', '--format=format:%s', '--format='):
        for flags in (('-p',), ('--raw', '-z'), ('--stat', '-p'), ('-s',)):
            yield step('diff-tree', '--stdin', '--remerge-diff', '--notes', '--line-prefix=|', fmt, *flags,
                       data=requests(merge, 'literal', left, octopus, clean, merge))


def stream_remerge_results(r):
    merge, left, right, clean = remerge_history(r)
    bad = detection_commit(r, dict(a=b'bad  \n', f=b'final\n'), left, right)
    for sequence in ((merge, clean), (clean, merge), (merge, merge), (merge, bad, left, clean), (bad, clean, merge)):
        for flags in (('--quiet',), ('--check', '--exit-code'), ('-s', '--exit-code'),
                      ('--exit-code', '--name-status'), ('-w', '--exit-code', '--stat', '-p')):
            yield step('diff-tree', '--stdin', '--diff-merges=remerge', *flags, data=requests(*sequence))


def stream_remerge_selection(r):
    merge, left, _, clean = remerge_history(r)
    for search in (('-Gfinal',), ('-Sabsent',), ('-Sresolved', '--pickaxe-all'), ('--find-object=HEAD:g',),
                   ('--diff-filter=M',), ('--diff-filter=U',)):
        for flags in (('--stat', '-p'), ('--raw', '-p', '-z'), ('--name-status',), ('-p', '--format=%s')):
            yield step('diff-tree', '--stdin', '--remerge-diff', '--exit-code', *search, *flags,
                       data=requests(merge, left, clean, merge))


def stream_remerge_order(r):
    merge, left, _, clean = remerge_history(r)
    for order in ('--rotate-to=f', '--skip-to=g', '-Oorder'):
        for flags in (('--raw', '-p', '-z'), ('--stat', '-p'), ('-R', '--color=always', '-p')):
            for initial in ((), ('HEAD',)):
                yield step('diff-tree', '--stdin', '--remerge-diff', order, *flags, *initial,
                           data=requests(merge, left, clean, merge))


def stream_remerge_initial(r):
    merge, left, _, clean = remerge_history(r)
    pair = ' '.join(r.setup('rev-parse', name).strip().decode() for name in ('HEAD^{tree}', 'HEAD^^{tree}'))
    for initial in (('HEAD',), ('HEAD^',), ('HEAD^', 'HEAD'), ('HEAD^..HEAD',), ('--', 'a'), ('--', 'absent')):
        for flags in (('--pretty=medium', '-p'), ('--raw', '-z'), ('--check', '--exit-code'), ('--quiet',)):
            yield step('diff-tree', '--stdin', '--diff-merges=r', *flags, *initial,
                       data=requests(merge, pair, clean, left, merge))


def stream_quick_selection(r):
    merge, left, _, _ = remerge_history(r)
    for mode in ('--remerge-diff', '-m', '--dd'):
        for flags in (('-Gfinal',), ('-Gfinal', '-w'), ('-Gfinal', '--diff-filter=M'), ('-Sadded',),
                      ('--find-object=HEAD:g',), ('-Sresolved',), ('-Gfinal', '-M')):
            data = requests(merge + ' ' + left, merge) if mode == '--remerge-diff' else requests(merge)
            yield step('diff-tree', '--stdin', mode, '--quiet', *flags, data=data)


def remerge_modes(r):
    resolve_merge(r)
    for mode in (('--diff-merges=r',), ('--diff-merges', 'remerge'), ('-m', '--remerge-diff'),
                 ('--dd', '--diff-merges=remerge'), ('--remerge-diff', '--diff-merges=off')):
        for rev in (('HEAD',), ('HEAD', '--', 'a'), ('HEAD', '--', 'absent'), ('HEAD^',), ('HEAD^', 'HEAD')):
            yield step('diff-tree', *mode, '--format=%s', '-p', *rev)


def remerge_headings(r):
    resolve_merge(r)
    r.setup('notes', 'add', '-m', 'resolution')
    for heading in ('--pretty=medium', '--pretty=short', '--pretty=email', '--format=%s%n%N', '-v'):
        for flags in (('-s',), ('-p',), ('--stat', '-p'), ('--raw', '-z')):
            yield step('diff-tree', '--remerge-diff', heading, '--notes', '--line-prefix=|', *flags, 'HEAD')


def remerge_selection(r):
    resolve_merge(r)
    for flag in ('-Sresolved', '-Gfinal', '-Sabsent', '--find-object=HEAD:g', '--diff-filter=D'):
        for flags in (('-p',), ('--raw', '-z'), ('--stat', '-p'), ('--always', '--name-only')):
            yield step('diff-tree', '--diff-merges=r', '--format=%s', '--exit-code', flag, *flags, 'HEAD')


def remerge_quick(r):
    resolve_merge(r)
    for flags in (('-Gfinal',), ('-Gfinal', '-w'), ('-Gfinal', '--diff-filter=M'), ('-Sadded',),
                  ('--find-object=HEAD:g',), ('--skip-to=g',), ('--rotate-to=f',), ('-Sresolved',)):
        for result in (('--quiet',), ('-s', '--exit-code')):
            yield step('diff-tree', '--remerge-diff', *result, *flags, 'HEAD')


def remerge_checks(r):
    resolve_merge(r)
    merge = detection_commit(r, dict(a=b'bad  \n', f=b'final\n'), 'HEAD^', 'HEAD^2')
    for flags in ((), ('--exit-code',), ('-R',), ('--color=always',), ('--line-prefix=|',)):
        for fmt in ((), ('--format=%s',), ('--no-commit-id',)):
            yield step('diff-tree', '--diff-merges=remerge', '--check', *flags, *fmt, merge)


def remerge_notifications(r):
    resolve_merge(r)
    for fmt in ((), ('--format=%s',), ('--line-prefix=|', '--color=always')):
        for flags in (('-p',), ('--stat', '-p'), ('--raw',), ('--check',), ('--quiet',), ('-s',)):
            yield step('diff-tree', '--remerge-diff', '--diff-filter=U', '--exit-code', *fmt, *flags, 'HEAD')


def remerge_labels(r):
    resolve_merge(r)
    r.setup('config', 'core.abbrev', '10')
    for width in ('--abbrev=4', '--abbrev=12', '--no-abbrev', '--full-index'):
        for flags in (('-p',), ('-p', '-R'), ('--raw',), ('--stat', '-p')):
            yield step('diff-tree', '--remerge-diff', width, *flags, 'HEAD')


def remerge_paint(r):
    resolve_merge(r)
    for style in ('--color=always', '--color-words', '--word-diff=plain', '--word-diff=porcelain'):
        for flags in ((), ('-R',), ('--stat',), ('--raw', '-z')):
            yield step('diff-tree', '--remerge-diff', '-p', '--line-prefix=|', style, *flags, 'HEAD')


def remerge_octopus(r):
    resolve_merge(r)
    merge = detection_commit(r, dict(a=b'final\n'), 'HEAD', 'HEAD^', 'HEAD^2')
    for heading in ('--format=%s', '--pretty=medium', '--no-commit-id', '--line-prefix=|'):
        for flags in (('-s',), ('--check',), ('--raw', '-z'), ('--exit-code', '-p'), ('--quiet',)):
            yield step('diff-tree', '--diff-merges=r', heading, *flags, merge)


def reverse_remerge(r):
    resolve_merge(r)
    for flags in (('--raw',), ('--name-status',), ('--stat', '-p'), ('--summary', '-p'), ('--format=%s', '-p')):
        for selection in ((), ('-M',), ('--diff-filter=D',), ('--diff-filter=U',)):
            yield step('diff-tree', '-r', '--remerge-diff', '-R', *selection, *flags, 'HEAD')


def remerge_order(r):
    resolve_merge(r)
    for order in ('-Oorder', '--rotate-to=f', '--skip-to=g', '--rotate-to=missing'):
        for flags in (('--raw', '-p'), ('--stat', '-p'), ('--numstat', '-p'), ('--name-status',)):
            yield step('diff-tree', '-r', '--remerge-diff', order, *flags, 'HEAD')
            yield step('diff-tree', '-r', '--remerge-diff', '-R', order, *flags, 'HEAD')


def remerge_headers(r):
    resolve_merge(r)
    for flag in ('--diff-filter=U', '--diff-filter=U*', '--diff-filter=D'):
        for flags in (('--raw',), ('--numstat',), ('--summary',), ('--summary', '-p'),
                      ('--format=%s', '--raw'), ('--stat', '-p'), ('--no-commit-id', '--raw', '-p')):
            yield step('diff-tree', '--remerge-diff', '-r', flag, *flags, 'HEAD')


def remerge_clean_order(r):
    base = detection_commit(r, dict(a=b'a\n'))
    left = detection_commit(r, dict(a=b'b\n'), base)
    right = detection_commit(r, dict(a=b'a\n', f=b'f\n'), base)
    merge = detection_commit(r, dict(a=b'other\n', f=b'x\n', z=b'y\n'), left, right)
    r.write('order', b'z\nf\n')
    for paths in ((), ('--', 'a', 'f', 'z')):
        for flag in ('--rotate-to=f', '-Oorder'):
            for fmt in ('--raw', '--stat', '--numstat'):
                yield step('diff-tree', '-r', '--remerge-diff', flag, fmt, '-p', merge, *paths)


def multi_rotation(r):
    ordered_merge(r)
    for flag in ('--rotate-to=c', '--skip-to=z', '--rotate-to=added', '--skip-to=missing'):
        for flags in (('--name-status',), ('-Oorder', '--raw', '-z'), ('--stat', '-p'), ('--numstat',)):
            yield step('diff', flag, *flags, 'HEAD', 'HEAD^', 'HEAD^2')


def multi_selection(r):
    ordered_merge(r)
    for selection in ('-Gnew', '-Gabsent', '--diff-filter=M', '--diff-filter=D'):
        for flag in ('--rotate-to=c', '--skip-to=added', '--rotate-to=gone'):
            yield step('diff', '--cc', selection, flag, '--name-status', 'HEAD^!')
            yield step('diff', '-c', selection, flag, '--numstat', '-p', 'HEAD^!')


def multi_fast_stats(r):
    searched_merge(r)
    r.setup('config', 'diff.autoRefreshIndex', 'false')
    for flag in ('--skip-to=z', '--rotate-to=c', '--rotate-to=missing'):
        for flags in (('--stat',), ('--raw',), ('--numstat', '-p'), ('--shortstat', '-p')):
            yield step('diff', '--no-renames', flag, *flags, 'HEAD', 'HEAD^', 'HEAD^2')
    yield step('diff', '--no-renames', '--stat', '-p', 'HEAD', 'HEAD^', 'HEAD^2')


def multi_operands(r):
    searched_merge(r)
    for flags in (('--quiet',), ('--check',), ('--exit-code', '--raw')):
        for revs in (('HEAD', 'HEAD^', 'HEAD:a'), ('HEAD:a', 'HEAD:b', 'HEAD^2'),
                     ('HEAD:a', 'HEAD:b', 'HEAD:c'), ('HEAD', 'HEAD^', 'unknown'),
                     ('HEAD', 'HEAD^', 'unknown', '--')):
            yield step('diff', *flags, *revs)
        yield step('diff', '--cached', *flags, 'HEAD^!')


def multi_tags(r):
    searched_merge(r)
    for tag, rev in (('result', 'HEAD'), ('left', 'HEAD^'), ('right', 'HEAD^2'), ('leaf', 'HEAD:a')):
        r.setup('tag', '-a', '-m', tag, tag, rev)
    for flags in (('--quiet',), ('--exit-code', '--raw'), ('--stat', '-p'), ('--rotate-to=c', '--name-status')):
        yield step('diff', *flags, 'result', 'left', 'right')
        yield step('diff', *flags, 'HEAD', 'left', 'right')
        yield step('diff', *flags, 'result', 'left', 'leaf')


def multi_late_miss(r):
    left = detection_commit(r, dict(a=b'base\n', b=b'left\n'))
    right = detection_commit(r, dict(a=b'other\n', b=b'right\n'))
    merge = detection_commit(r, dict(a=b'final\n', b=b'right\n'), left, right)
    r.setup('reset', '--hard', merge)
    for flag in ('--rotate-to=b', '--skip-to=b', '--rotate-to=a'):
        for flags in (('--stat',), ('--raw',), ('--numstat', '-p'), ('--stat', '-p', '--line-prefix=|')):
            yield step('diff', '--exit-code', flag, *flags, 'HEAD', 'HEAD^', 'HEAD^2')


def multi_paths(r):
    copied_merge(r, mixed=True)
    for mode in ('-c', '--cc'):
        for flags in (('-M',), ('-C',), ('-C', '--skip-to=to'), ('-C', '--rotate-to=more')):
            yield step('diff', mode, '--combined-all-paths', *flags, '--name-status', 'HEAD^!')
            yield step('diff', mode, '--combined-all-paths', *flags, '--raw', '-z', 'HEAD', 'HEAD^', 'HEAD^2')
            yield step('diff', mode, '--combined-all-paths', *flags, '-p', '--line-prefix=|', 'HEAD^!')


def combined_mode_lines(r):
    copied_merge(r, mixed=True)
    for colour in ('--color=always', '--color=never'):
        for mode in ('--cc', '-c'):
            for flags in (('-M',), ('-C', '--combined-all-paths')):
                yield step('diff-tree', mode, *flags, colour, '--line-prefix=|', '-p', 'HEAD')
                yield step('diff', mode, *flags, colour, '--line-prefix=|', '-p', 'HEAD^!')


def multi_results(r):
    searched_merge(r)
    for result in ('--quiet', '--exit-code', '--check'):
        for flags in ((), ('--stat',), ('--raw', '-z'), ('--numstat', '-p'), ('-p', '--line-prefix=|')):
            yield step('diff', result, *flags, 'HEAD', 'HEAD^', 'HEAD^2')
            yield step('diff', '-c', result, *flags, 'HEAD^!')


def multi_quick(r):
    searched_merge(r)
    for auto in ('true', 'false'):
        for flags in (('--quiet',), ('--quiet', '--diff-filter=M'), ('-s',), ('-s', '--exit-code'), ('--check',)):
            for revs in (('HEAD^!',), ('HEAD', 'HEAD^', 'HEAD^2')):
                yield step('-c', 'diff.autoRefreshIndex=' + auto, 'diff', '-M', '--rotate-to=missing', *flags, *revs)


def combined_tree_results(r):
    searched_merge(r)
    for result in (('--exit-code',), ('--quiet',), ('--check',), ('--check', '--exit-code'), ('-s',)):
        for flags in ((), ('--format=%s',), ('--no-commit-id',), ('--pretty=oneline', '--line-prefix=|')):
            yield step('diff-tree', '--cc', *result, *flags, 'HEAD')


def combined_tree_quick(r):
    searched_merge(r)
    for result in (('--quiet',), ('--quiet', '--diff-filter=M'), ('-s',), ('--check',), ('--exit-code',)):
        for flag in ('--rotate-to=missing', '--skip-to=c'):
            yield step('diff-tree', '-c', '-M', *result, flag, 'HEAD')
            yield step('diff-tree', '--cc', '-M', *result, flag, '--format=%s', 'HEAD')


def combined_stream_quick(r):
    data = ordered_merge(r)
    for flags in (('--quiet',), ('-s',), ('--check',), ('--quiet', '--diff-filter=M')):
        for initial in ((), ('HEAD',)):
            yield step('diff-tree', '--stdin', '--cc', '-M', *flags, '--rotate-to=missing', *initial, data=data)
            yield step('diff-tree', '--stdin', '-c', '-M', *flags, '--skip-to=c', *initial, data=data)


def combined_word_modes(r):
    searched_merge(r)
    for flag in ('--word-diff=plain', '--word-diff=porcelain', '--word-diff-regex=[a-z]+'):
        for flags in (('-p',), ('--raw',), ('--stat', '-p')):
            yield step('diff-tree', '--cc', flag, *flags, 'HEAD')
            yield step('diff', '-c', flag, *flags, 'HEAD^!')


def combined_option_errors(r):
    searched_merge(r)
    for flags in (('-Inew',), ('--ignore-matching-lines', 'new', '--quiet'), ('-Inew', '--check'), ('-Inew', '-s')):
        yield step('diff-tree', '--cc', *flags, 'HEAD')
        yield step('diff-tree', '-c', '--format=%s', *flags, 'HEAD')
        yield step('diff', *flags, 'HEAD', 'HEAD^', 'HEAD^2')
        yield step('diff', '-c', *flags, 'HEAD^!')
    yield step('diff', '--combined-all-paths', 'HEAD', 'HEAD^', 'HEAD^2')
    yield step('diff-tree', '--combined-all-paths', 'HEAD')
    yield step('diff', '-Inew', 'HEAD^', 'HEAD')


def combined_fast_rotation(r):
    ordered_merge(r)
    for mode in ('-c', '--cc'):
        for flag in ('--rotate-to=c', '--skip-to=c', '--rotate-to=absent'):
            yield step('diff-tree', mode, flag, '--name-status', 'HEAD')
            yield step('diff-tree', mode, flag, '--raw', '-z', '-Oorder', 'HEAD')
            yield step('diff-tree', mode, flag, '--find-object=HEAD:c', '-p', 'HEAD')


def combined_fast_stats(r):
    ordered_merge(r)
    for flag in ('--rotate-to=c', '--rotate-to=added', '--skip-to=c', '--skip-to=z'):
        for flags in (('--stat',), ('--numstat', '-p'), ('-Oorder', '--stat'), ('-Oorder', '--numstat', '-p')):
            yield step('diff-tree', '--cc', flag, *flags, 'HEAD')


def combined_parent_rotation(r):
    ordered_merge(r)
    for mode in ('-c', '--cc'):
        for flag in ('--rotate-to=c', '--skip-to=c', '--rotate-to=added', '--skip-to=z'):
            yield step('diff-tree', mode, '-M', flag, '--name-status', 'HEAD')
            yield step('diff-tree', mode, '-M', flag, '--numstat', '-p', 'HEAD')


def combined_parent_order(r):
    ordered_merge(r)
    for flag in ('--rotate-to=c', '--rotate-to=added', '--skip-to=c', '--skip-to=z'):
        for flags in (('--stat',), ('--raw', '-z'), ('--numstat', '-p'), ('--name-only', '--no-commit-id')):
            yield step('diff-tree', '--cc', '-Oorder', '-M', flag, *flags, 'HEAD')


def combined_rotation_filter(r):
    ordered_merge(r)
    for flags in (('--diff-filter=M',), ('--diff-filter=D', '-M'), ('-Gnew',), ('-Gabsent',)):
        for flag in ('--rotate-to=added', '--skip-to=c', '--rotate-to=z'):
            yield step('diff-tree', '--cc', *flags, flag, '--name-status', 'HEAD')
            yield step('diff-tree', '--cc', *flags, flag, '--numstat', '-p', 'HEAD')


def combined_rotation_errors(r):
    ordered_merge(r)
    for heading in ((), ('--format=%s',), ('--format=%s', '--line-prefix=|'), ('--pretty=oneline',),
                    ('--no-commit-id',)):
        for flags in (('-M', '--raw', '-z'), ('--stat', '-p'), ('-M', '--name-status')):
            if '-z' in flags and heading and heading[0] != '--no-commit-id':
                continue
            yield step('diff-tree', '--cc', '--rotate-to=missing', *heading, *flags, 'HEAD')


def combined_late_miss(r):
    left = detection_commit(r, dict(a=b'one\n', b=b'b\n', c=b'c\n', z=b'z\n'))
    right = detection_commit(r, dict(a=b'one\n', b=b'new\n', c=b'other\n', z=b'two\n'))
    merge = detection_commit(r, dict(a=b'final\n', b=b'new\n', c=b'c\n', z=b'last\n'), left, right)
    r.setup('reset', '--hard', merge)
    for target in ('b', 'c', 'z'):
        for flags in (('--name-status',), ('--stat',), ('--numstat', '-p')):
            yield step('diff-tree', '--cc', '-M', '--rotate-to=' + target, *flags, 'HEAD')
            yield step('diff-tree', '-c', '-M', '--skip-to=' + target, '--format=%s', *flags, 'HEAD')
    yield step('diff-tree', '--cc', '--stdin', '-M', '--rotate-to=b', '--stat', 'HEAD', data=requests(merge))


def combined_empty_rotation(r):
    left, middle, right = [detection_commit(r, {name: name.encode() + b'\n'}) for name in 'abc']
    merge = detection_commit(r, {'a': b'a\n'}, left, middle, right)
    r.setup('reset', '--hard', merge)
    # The first comparison is empty. The second changes b, the third does not.
    for target in ('a', 'b', 'c', 'd'):
        for flags in (('--stat',), ('--name-only',), ('--numstat', '-p'), ('--raw',),
                      ('--summary',), ('--stat', '--format=%s')):
            yield step('diff-tree', '--cc', '-M', '--rotate-to=' + target, *flags, 'HEAD')


def combined_rotation_copies(r):
    copied_merge(r, mixed=True)
    r.write('order', b'to\nmore\n')
    for flags in (('--rotate-to=to',), ('--skip-to=to',), ('--rotate-to=more',), ('-Oorder', '--rotate-to=to')):
        for status in ('R', 'C', 'RC'):
            yield step('diff-tree', '--cc', '-C', '--diff-filter=' + status, *flags, '--name-status', 'HEAD')
        yield step('diff-tree', '-c', '-C', *flags, '--combined-all-paths', '--raw', 'HEAD')


def combined_rotation_search(r):
    copied_merge(r, mixed=True)
    for search in ('-Gsix', '-Ssix', '--find-object=HEAD:more'):
        for flag in ('--rotate-to=to', '--skip-to=more', '--rotate-to=more'):
            yield step('diff-tree', '--cc', '-C', search, flag, '--name-status', 'HEAD')
            yield step('diff-tree', '--cc', '-C', search, flag, '--numstat', '-p', 'HEAD')


def stream_combined_order(r):
    data = ordered_merge(r)
    for revs in ((), ('HEAD',), ('HEAD^1', 'HEAD'), ('HEAD^1',)):
        for flags in (('--name-status',), ('-M', '--raw', '-z'), ('-M', '--stat'), ('--numstat', '-p')):
            yield step('diff-tree', '--cc', '--stdin', '-Oorder', *flags, *revs, data=data)


def stream_combined_rotation(r):
    data = ordered_merge(r)
    for flag in ('--rotate-to=c', '--skip-to=d', '--rotate-to=zz', '--skip-to=zz'):
        for flags in (('--name-status',), ('-M', '--raw', '-z'), ('-M', '--numstat', '-p'),
                      ('--diff-filter=M', '--format=%s', '--name-only')):
            yield step('diff-tree', '--cc', '--stdin', flag, *flags, data=data)


def stream_combined_initial(r):
    data = ordered_merge(r)
    for revs in (('HEAD',), ('HEAD^1', 'HEAD'), ('HEAD^1',)):
        for flags in (('-M', '-Oorder', '--skip-to=c'), ('-M', '--rotate-to=zz'), ('--skip-to=c',)):
            yield step('diff-tree', '--cc', '--stdin', '--name-status', *flags, *revs, data=data)
            yield step('diff-tree', '--cc', '--stdin', '--stat', *flags, *revs, data=data)


def combined_pickaxe(r):
    ids = searched_merge(r)
    # b and c match on different sides. Only a matches both parents.
    for flags in (('-Sneedle',), ('-G^new',), ('-S^n', '--pickaxe-regex'), ('-Sleft',), ('-Gabsent',)):
        yield step('diff', '-c', '-p', *flags, *ids)
        yield step('diff-tree', '--cc', '--raw', '-z', *flags, ids[0])


def combined_search_stats(r):
    ids = searched_merge(r)
    r.write('order', b'z\nc\nb\n')
    for flags in (('-Gneedle',), ('-Sleft',), ('-Sleft', '--pickaxe-all'), ('-Snew', '-Oorder'), ('-Sremove',)):
        yield step('diff', '--cc', '--numstat', '-z', '--line-prefix=|', *flags, *ids)
        yield step('diff-tree', '-c', '--stat', '-p', *flags, ids[0])


def combined_search_all(r):
    ids = searched_merge(r)
    for flags in (('-Sneedle',), ('-Sleft',), ('-Gnew', '--diff-filter=A'), ('-Snew', '--diff-filter=A*'),
                  ('-Gabsent', '--diff-filter=M*'), ('-Sremove', '--diff-filter=d')):
        yield step('diff', '--cc', '--name-status', '--pickaxe-all', *flags, *ids)
        yield step('diff-tree', '-c', '--stat', '-p', '--pickaxe-all', *flags, ids[0])


def combined_status(r):
    ids = searched_merge(r)
    for flags in (('--diff-filter=A',), ('--diff-filter=d',), ('--diff-filter=AM',), ('--diff-filter=M*',),
                  ('--diff-filter=A*', '-Snew'), ('--diff-filter=A*', '-Gadd')):
        yield step('diff', '--cc', '--raw', '-p', *flags, *ids)
        yield step('diff-tree', '-c', '--name-only', *flags, ids[0])


def combined_search_binary(r):
    ids = searched_merge(r)
    for flags in (('-Starget',), ('-Gtarget',), ('-Gtarget', '-a'), ('-a',)):
        yield step('diff-tree', '--cc', '--stat', '-p', *flags, ids[0])
        yield step('diff', '-c', '-p', *flags, *ids)
    r.write('.gitattributes', b'a -diff\nz diff\n')
    for flag in ('-Gneedle', '-Sneedle', '-Gtarget'):
        yield step('diff', '--cc', '--name-status', flag, *ids)
        yield step('diff', flag, '--name-only', ids[1], ids[0])


def combined_object_stats(r):
    merge, left, right = searched_merge(r)
    for obj in (left + ':a', right + ':a', merge + ':a', merge + ':b'):
        for flags in (('--numstat',), ('--stat', '-p')):
            yield step('diff-tree', '--cc', *flags, '--find-object=' + obj, merge)


def combined_object_filters(r):
    merge, left, right = searched_merge(r)
    for flags in (('-M',), ('--diff-filter=M',), ('--no-renames', '--diff-filter=M'), ('--no-renames',)):
        for obj in (left + ':a', right + ':a', merge + ':a'):
            yield step('diff-tree', '--cc', '--stat', '-p', *flags, '--find-object=' + obj, merge)
        yield step('diff-tree', '-c', '--raw', '-z', *flags, '--find-object=' + left + ':a',
                   '--find-object=' + right + ':a', merge)


def mail_merge_objects(r):
    merge, left, right = searched_merge(r)
    for flags in ((), ('--no-renames',), ('--diff-filter=M', '--raw'), ('--diff-filter=M*', '--numstat')):
        for obj in (left + ':a', right + ':a', merge + ':a'):
            yield step('format-patch', '--stdout', '-1', '--no-max-parents', '-c', *flags, '--find-object=' + obj, merge)


def detection_commit(r, files, *parents):
    r.setup('read-tree', '--empty')
    for path, data in files.items():
        r.write(path, data)
        r.setup('add', path)
    tree = r.setup('write-tree').strip().decode()
    args = [arg for parent in parents for arg in ('-p', parent)]
    return r.setup('commit-tree', tree, *args, '-m', 'copies').strip().decode()


def rewritten_merge(r, swap=False):
    a, b, c, d, e = [(letter.encode() + b'012345678\n') * 45 for letter in 'abcde']
    left = detection_commit(r, dict(a=a, b=b, f=c, g=a))
    right = detection_commit(r, dict(a=b, b=a, f=d, g=b))
    files = dict(a=b, b=a, f=e, g=c) if swap else dict(a=c, b=d, f=e, g=e, to=a)
    merge = detection_commit(r, files, left, right)
    r.setup('reset', '--hard', merge)
    return merge, left, right


def combined_rewrites(r):
    ids = rewritten_merge(r)
    for mode in ('-M', '-C', '--no-renames'):
        for flags in (('--raw',), ('--name-status', '-z'), ('--summary', '-p'), ('--numstat', '-p')):
            yield step('diff-tree', '-c', '-B', mode, *flags, ids[0])
            yield step('diff', '-c', '-B', mode, *flags, *ids)


def combined_rewrite_filters(r):
    ids = rewritten_merge(r, swap=True)
    for status in ('B', 'M', 'R', 'C', 'B*', 'b'):
        flag = '--diff-filter=' + status
        yield step('diff-tree', '-c', '-B', '--no-renames', '--raw', flag, ids[0])
        yield step('diff', '--cc', '-B', '-M', '--raw', flag, *ids)


def combined_rewrite_sources(r):
    merge = rewritten_merge(r, swap=True)[0]
    for mode in ('-M', '-C'):
        for flags in (('--raw', '-z'), ('--stat', '-p'), ('--stat', '-p', '-Se012'), ('--raw', '-l1')):
            yield step('diff-tree', '-c', '-B', mode, '--combined-all-paths', *flags, merge)


def mail_merge_rewrites(r):
    merge = rewritten_merge(r)[0]
    for mode in ('-M', '-C', '--no-renames'):
        for flags in (('--raw',), ('--diff-filter=B',), ('--summary',), ('-Se012', '--stat')):
            yield step('format-patch', '--stdout', '-1', '--no-max-parents', '-c', '-B', mode, *flags, merge)


def limit_merge(r, left_count, right_count, unchanged=0):
    def files(prefix, count):
        data = {'keep' + str(i): b'keep\n' for i in range(unchanged)}
        for i in range(count):
            data[prefix + str(i)] = (str(i) + ' words here\n').encode() * 15 + prefix.encode() + b'\n'
        return data

    left = detection_commit(r, files('l', left_count))
    # A zero count leaves one exact destination and no deletions on the right.
    right = detection_commit(r, files('r', right_count) if right_count else files('n', 1))
    merge = detection_commit(r, files('n', 2), left, right)
    r.setup('reset', '--hard', merge)
    return merge, left, right


def combined_rename_limit(r):
    ids = limit_merge(r, 5, 3)
    for flags in (('--stat',), ('--summary',), ('--stat', '-p'), ('--stat', '--diff-filter=A'), ('--raw',)):
        yield step('diff-tree', '--cc', '-M', '-l1', *flags, ids[0])
        yield step('diff', '--cc', '-M', '-l1', *flags, *ids)
    yield step('format-patch', '--stdout', '-1', '--no-max-parents', '-c', '-M', '-l1', ids[0])
    yield step('diff-tree', '-r', '-M', '-l1', ids[1], ids[0])


def separate_rename_limit(r):
    merge = limit_merge(r, 5, 3)[0]
    for limit in ('-l1', '-l3', '-l0'):
        for flags in (('--stat',), ('--raw', '-Swords'), ('--summary', '-p'), ('--raw', '--diff-filter=A')):
            yield step('diff-tree', '-m', '-M', limit, *flags, merge)


def separate_exact_limit(r):
    merge = limit_merge(r, 5, 0)[0]
    for mode in ('-M', '-C', '-M100%'):
        yield step('diff-tree', '-m', mode, '-l1', '--raw', merge)
        yield step('diff-tree', '-m', mode, '-l2', '--stat', '-p', merge)


def separate_copy_limit(r):
    merge = limit_merge(r, 1, 2, unchanged=4)[0]
    for limit in ('-l1', '-l2', '-l3', '-l4'):
        yield step('diff-tree', '-m', '-C', '-C', limit, '--raw', merge)
        yield step('diff-tree', '-m', '-C', limit, '--stat', merge)
        yield step('diff-tree', '-c', '-C', '-C', limit, '--stat', merge)


def separate_copy_degraded(r):
    merge = limit_merge(r, 1, 0, unchanged=4)[0]
    # Only the first matrix degrades at three. The second clears the number.
    for limit in ('-l2', '-l3', '-l4'):
        yield step('diff-tree', '-m', '-C', '-C', limit, '--raw', merge)
        yield step('diff-tree', '-r', '-m', '-C', '-C', limit, '--name-status', merge)


def top_level_copies(r):
    files = {'source': b'visible\n', 'dir/nested': b'hidden\n'}
    base = detection_commit(r, files)
    files.update(copy=files['source'], other=files['dir/nested'])
    files['clone/nested'] = files['dir/nested']
    tip = detection_commit(r, files, base)
    r.setup('reset', '--hard', tip)
    for flags in (('--raw',), ('--name-status', '-z'), ('--diff-filter=C',), ('-R', '--raw')):
        yield step('diff-tree', '-C', '-C', *flags, base, tip)
        yield step('diff-tree', '-r', '--find-copies-harder', *flags, tip)
    yield step('diff-tree', '-C', '-C', '--raw', tip, '--', 'copy')
    yield step('diff-tree', '-C', '-C', '--raw', tip, '--', 'copy', 'source')


def copied_merge(r, unchanged=False, mixed=False, nested=False):
    text = b'one\ntwo\nthree\nfour\nfive\n'
    left = detection_commit(r, {'left': text, 'a': b'first\n'})
    right = detection_commit(r, {'right': text, 'a': b'second\n'})
    source = text if unchanged else b'changed\n'
    files = {'left': source, 'a': b'new\n', 'to': text, 'more': text + b'six\n'}
    if not mixed:
        files['right'] = source
    if nested:
        for name in ('to', 'more'):
            files['dir/' + name] = files.pop(name)
    merge = detection_commit(r, files, left, right)
    r.setup('reset', '--hard', merge)
    return merge, left, right


def combined_relative_copies(r):
    ids = copied_merge(r, unchanged=True, nested=True)
    for flags in (('--raw', '-z'), ('--name-status',), ('--stat', '-p'), ('--diff-filter=C', '--raw')):
        yield step('diff-tree', '-c', '-C', '-C', '--relative=dir', '--combined-all-paths', *flags, ids[0])
        yield step('diff', '-c', '-C', '-C', '--relative=dir', *flags, *ids)


def combined_type_status(r):
    _, left, right = width_merge(r)
    (r.root / 'a').unlink()
    (r.root / 'a').symlink_to('z')
    r.setup('add', 'a')
    tree = r.setup('write-tree').strip().decode()
    merge = r.setup('commit-tree', tree, '-p', left, '-p', right, '-m', 'link').strip().decode()
    for flags in (('--no-renames',), ('-M',), ('--diff-filter=T',), ('-C',)):
        yield step('diff-tree', '-c', '--name-status', *flags, merge)
        yield step('diff-tree', '--cc', '--raw', '--combined-all-paths', *flags, merge)
        yield step('diff', '-c', '--name-status', *flags, merge, left, right)
    yield step('-c', 'diff.autoRefreshIndex=false', 'diff', '-c', '--no-renames', '--name-status', merge, left, right)


def combined_copies(r):
    ids = copied_merge(r)
    for flags in (('--raw',), ('--stat', '-p'), ('--numstat', '-p'), ('--summary', '-p'), ('--raw', '--diff-filter=C'),
                  ('--raw', '-Sone'), ('--name-status', '-z')):
        yield step('diff', '-c', '-C', *flags, *ids)
        yield step('diff-tree', '-c', '-C', *flags, ids[0])


def combined_copy_sources(r):
    ids = copied_merge(r, unchanged=True)
    for flags in (('-C',), ('-C', '-C'), ('--find-copies-harder',)):
        yield step('diff-tree', '-c', '--combined-all-paths', '--raw', '-z', *flags, ids[0])
        yield step('diff-tree', '-c', '--stat', '-p', '--combined-all-paths', *flags, ids[0])
        yield step('diff', '--cc', '--numstat', '-p', *flags, *ids)
        yield step('diff', '--cc', '--name-status', '--diff-filter=C', *flags, *ids)


def combined_copy_renames(r):
    merge = copied_merge(r, mixed=True)[0]
    for flags in (('--raw',), ('--name-status', '-z'), ('--summary', '-p'), ('--stat', '-p'), ('--raw', '--diff-filter=C')):
        yield step('diff-tree', '-c', '-C', '--combined-all-paths', *flags, merge)
        yield step('diff-tree', '--cc', '-C', *flags, merge)


def mail_merge_copies(r):
    merge = copied_merge(r, unchanged=True)[0]
    for flags in (('-C',), ('-C', '-C'), ('--find-copies-harder', '--combined-all-paths'),
                  ('-C', '-C', '--raw', '--diff-filter=C'), ('-C', '-C', '-Gsix', '--inline=part')):
        for mode in ('-c', '--diff-merges=cc'):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, *flags, merge)


def separate_pickaxe(r):
    merge = searched_merge(r)[0]
    for flags in (('-Sneedle',), ('-Gnew',), ('-Sleft',), ('-Sabsent',), ('-Gneedle', '--pickaxe-all')):
        yield step('diff-tree', '-m', '--stat', '-p', *flags, merge)
        yield step('diff-tree', '-m', '--name-status', '-z', *flags, merge)


def mail_merge_pickaxe(r):
    merge = searched_merge(r)[0]
    for mode in ('-c', '--diff-merges=cc', '-m'):
        for flags in (('-Sneedle',), ('-Sleft',), ('-Gnew', '--no-stat'), ('-Gabsent',),
                      ('-Gtarget', '-a'), ('-Snew', '--pickaxe-all', '--diff-filter=A')):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, *flags, merge)


def combined_colour(r):
    ids = painted_merge(r)
    for flags in ((), ('--line-prefix=>>',), ('--no-prefix',), ('-U1',), ('--stat', '-p'), ('--raw', '-z', '-p')):
        yield step('diff', '--cc', '--color=always', *flags, *ids)
        yield step('diff-tree', '-c', '-p', '--color=always', *flags, ids[0])


def combined_palette(r):
    ids = painted_merge(r)
    for slot, value in (('meta', 'blue'), ('old', 'yellow'), ('new', 'magenta'),
                        ('context', 'cyan'), ('frag', 'red'), ('func', 'green')):
        r.setup('config', 'color.diff.' + slot, value)
    for colour in ('--color=always', '--no-color'):
        yield step('diff', '-c', colour, '--line-prefix=|', *ids)
        yield step('diff-tree', '--cc', colour, '--stat', '-p', ids[0])
        yield step('show', '--format=', '--cc', colour, ids[0])


def combined_renamed(r):
    ids = painted_merge(r)
    # An exact rename has a raw record, but no combined text hunk or mode change.
    for flags in (('-p',), ('--raw', '-p'), ('--name-status', '-z'), ('--stat', '-p')):
        yield step('diff-tree', '--cc', '-M', '--combined-all-paths', '--color=always', *flags, ids[0])
        yield step('diff', '--cc', '-M', '--line-prefix=|', *flags, *ids)


def conflict_colour(r):
    _, left, right, _ = painted_merge(r)
    r.setup('read-tree', '--empty')
    r.setup('update-index', '-z', '--index-info', data=b''.join(
        b'100644 ' + r.setup('rev-parse', rev + ':' + path).strip() + b' ' + stage + b'\t' + path.encode() + b'\0'
        for path in ('a space\ttab', 'binary', 'incomplete') for rev, stage in ((left, b'2'), (right, b'3'))))
    for mode in ('--cc', '-c'):
        yield step('diff', mode, '--color=always', '--line-prefix=|')
        yield step('diff', mode, '--color=always', '--raw', '-z', '--line-prefix=|')
        yield step('diff-files', mode, '-p', '--color=always')


def tree_prefix(r):
    merge, left, _, _ = painted_merge(r)
    for flags in (('-p',), ('--stat', '-p'), ('--name-only', '-z'), ('--numstat', '-z', '-p'), ('--raw', '-p', '-z')):
        yield step('diff-tree', '--line-prefix', 'row: ', *flags, left, merge)
        yield step('diff-tree', '--line-prefix=|', '--root', *flags, left)
    yield step('diff-tree', '--line-prefix', '--output=label', '--root', '-p', left)


def tree_parent_prefix(r):
    merge, *_ = painted_merge(r)
    for mode in ('--cc', '-c', '-m'):
        for flags in (('-p',), ('--stat', '-p'), ('--raw', '-p', '-z'), ('--name-status', '-z')):
            yield step('diff-tree', mode, '--color=always', '--line-prefix=|', *flags, merge)
        yield step('diff-tree', mode, '--line-prefix=|', '-p', '--no-commit-id', merge)


def decorated_history(r):
    merge, left, right = width_merge(r)
    r.setup('branch', 'topic', left)
    r.setup('tag', '-am', 'annotated', 'one', left)
    r.setup('tag', 'two', merge)
    r.setup('update-ref', 'refs/other/foo', left)
    r.setup('update-ref', 'refs/remotes/origin/main', left)
    r.setup('config', 'log.excludeDecoration', 'refs/heads/topic')
    r.setup('config', 'log.decorate', 'full')
    r.setup('config', 'pretty.label', 'format:%h%d%n%D')
    r.setup('notes', 'add', '-m', 'note', left)
    return merge, left, right


def tree_decorations(r):
    decorated_history(r)
    for fmt in ('%d', '%D', '%h%d:%s', '%+d%+D', '%d%x00%N', 'label'):
        for rev in ('HEAD^', 'one', 'HEAD^2', 'HEAD^^'):
            yield step('diff-tree', '--root', '--format=' + fmt, '--name-status', '-z', rev)


def stream_decorations(r):
    merge, left, right = decorated_history(r)
    data = requests(left, 'literal', merge, right, left)
    for fmt in ('%d', '%D', '%%d:%D', '%<(55)%D', 'label', '%d:%(describe)'):
        for flags in (('-s',), ('--stat', '-p'), ('--raw', '-z'), ('--no-commit-id', '--name-only')):
            yield step('diff-tree', '--stdin', '-m', '--line-prefix=|', '--format=' + fmt, *flags, data=data)


def tree_decoration_fields(r):
    merge, left, right = decorated_history(r)
    for options in ('', ':prefix=[,suffix=],tag=', ':prefix=,suffix=,tag=,pointer=->', ':separator=;',
                    ':prefix=%x3c,suffix=%x3e,separator=%x2c'):
        fmt = '--format=%s%(decorate' + options + ')'
        for flags in (('-s',), ('--stat', '-p')):
            yield step('diff-tree', fmt, *flags, left)
            yield step('diff-tree', '--stdin', '--cc', fmt, *flags, data=requests(merge, left, right))


def tree_decoration_colour(r):
    merge, left, right = decorated_history(r)
    for fmt in ('%C(auto)%d', '%C(auto)%D%Creset%d', '%d%C(auto)%d', '%C(auto)%(decorate)'):
        for mode in ('--cc', '-m', '--dd', '--remerge-diff'):
            yield step('diff-tree', '--stdin', mode, '--color=always', '--format=' + fmt, '--raw', '-z',
                       data=requests(merge, left, right))


def tree_decoration_selection(r):
    merge, left, right = decorated_history(r)
    for flags in (('--diff-filter=D',), ('-Sleft',), ('--always', '--no-commit-id'), ('--quiet',), ('--check',)):
        for mode in ('-m', '--cc', '--dd', '--diff-merges=r'):
            yield step('diff-tree', '--stdin', mode, '--format=%d%N', *flags,
                       data=requests(' '.join((merge, right, left)), merge, left))


def tree_decoration_arguments(r):
    _, left, _ = width_merge(r)
    for flag in ('--decorate', '--decorate=short', '--decorate=full', '--no-decorate', '--clear-decorations',
                 '--decorate-refs=refs/heads', '--decorate-refs-exclude=refs/tags', '--format'):
        yield step('diff-tree', flag, '-p', left)
        yield step('diff-tree', '--stdin', flag, '-p', data=requests(left))


def tree_heading_verifier(r):
    from scenarios.revision import sign_tip
    _, left, _ = width_merge(r)
    r.setup('reset', '--hard', left)
    signed = sign_tip(r, b'PGP SIGNATURE')
    r.setup('reset', '--hard', signed)
    r.setup('config', 'log.showSignature', 'true')
    r.write('calls', b'')
    for flags in (('--format=%d',), ('--format=%G?', '--no-commit-id'), ('--format=%G?', '--diff-filter=D'),
                  ('--format=%d%G?',), ('--format=%G?%G?',), ('--format=%d', '--textconv')):
        yield step('diff-tree', '-s', *flags, signed)
        yield step('hash-object', 'calls')
    yield step('diff-tree', '--stdin', '--format=%d', '-s', data=requests(signed, left, signed))
    yield step('hash-object', 'calls')


def signed_history(r, armor=b'PGP SIGNATURE'):
    from scenarios.revision import sign_tip
    merge, left, right = width_merge(r)
    signed = sign_tip(r, armor)
    r.setup('reset', '--hard', left)
    side = sign_tip(r, armor)
    r.setup('reset', '--hard', signed)
    r.setup('tag', '-m', 'tag', 'named', signed)
    r.setup('config', 'log.showSignature', 'true')
    r.write('calls', b'')
    return signed, side, merge, left, right


def signed_fields(r):
    signed, side, _, left, _ = signed_history(r)
    r.setup('config', 'pretty.signer', 'format:%h%d %GS%GG')
    for fmt in ('%G?', '%GG%GS%GF%GP%GT%GK', '%%G?', '%+G?', '% G?', '%Gx', '%G', '%G?%x00%GG', '%<(12)%GS'):
        yield step('diff-tree', '--stdin', '-s', '--format=' + fmt, data=requests(side, 'literal', left, side))
        yield step('hash-object', 'calls')
    yield step('diff-tree', '--stdin', '-m', '--pretty=signer', '-z', data=requests(signed, side))
    yield step('hash-object', 'calls')


def signed_direct(r):
    signed, side, _, left, _ = signed_history(r)
    r.setup('config', 'log.decorate', 'full')
    r.setup('config', 'log.excludeDecoration', 'refs/tags/named')
    for rev in ('named', signed, side, left, 'named^!', left + '..named'):
        for mode in ('-m', '--dd'):
            yield step('diff-tree', mode, '--format=%h%d:%G?%G? %GS', '--name-status', '-z', rev)
            yield step('hash-object', 'calls')


def signed_selection(r):
    signed, side, _, left, _ = signed_history(r)
    for flags in (('-Sleft',), ('-Smerge',), ('--diff-filter=D',), ('--no-commit-id',), ('--quiet',),
                  ('--no-commit-id', '--always'), ('--always', '--diff-filter=D'), ('--exit-code', '-p'),
                  ('--check',), ('--stat', '-p'), ('-Gabsent',)):
        yield step('diff-tree', '--stdin', '-m', '--format=%G?%d %GS', *flags, data=requests(signed, left, side))
        yield step('hash-object', 'calls')


def signed_parents(r):
    signed, side, merge, left, right = signed_history(r)
    for mode in ('-m', '--dd', '--cc', '--remerge-diff'):
        for parents in ((left,), (right, left), (left, right, merge)):
            data = requests(side, ' '.join((signed, *parents)), signed)
            yield step('diff-tree', '--stdin', mode, '--pretty=format:%G?%d%P', '-s', data=data)
            yield step('hash-object', 'calls')


def signed_merges(r):
    signed, side, _, _, _ = signed_history(r)
    for mode in ('--cc', '--remerge-diff'):
        for flags in (('-p',), ('--diff-filter=U', '-p'), ('--diff-filter=D',), ('--quiet',),
                      ('--no-commit-id',), ('--no-commit-id', '--always')):
            yield step('diff-tree', '--stdin', mode, '--format=%G?%GS', *flags, data=requests(signed, side, signed))
            yield step('hash-object', 'calls')


def signed_initial(r):
    signed, side, _, left, _ = signed_history(r, b'SIGNED MESSAGE')
    for revs in (('named',), (left, side), (side,), ('named^!',)):
        for fmt in ('--format=%G?%n%GS%GG', '--pretty=format:%G?%d%P'):
            yield step('diff-tree', '-m', '--stdin', '--line-prefix=|', '-p', fmt, *revs,
                       data=requests('literal', signed, side))
            yield step('hash-object', 'calls')


def tree_heading_styles(r):
    _, left, _ = decorated_history(r)
    for fmt in ('short', 'full', 'fuller', 'raw', 'reference', 'email', 'mboxrd'):
        for flags in (('--stat', '-p'), ('--name-status', '-z'), ('--check',), ('-s', '--notes')):
            yield step('diff-tree', '--pretty=' + fmt, '--line-prefix=|', *flags, left)


def tree_heading_ranges(r):
    decorated_history(r)
    for revs in (('HEAD^', 'HEAD'), ('HEAD^..HEAD',), ('HEAD^!',), ('one',), ('HEAD^', '--', 'absent'),
                 ('HEAD:a',), ('missing',)):
        for flags in (('--format=%d', '-p'), ('--oneline', '--name-status', '-z'), ('--parents', '-s'),
                      ('--format=%s', '--exit-code', '--raw')):
            yield step('diff-tree', *flags, *revs)


def tree_heading_options(r):
    _, left, _ = decorated_history(r)
    for flags in (('--date=short',), ('--encoding', 'UTF-8'), ('--parents',), ('--abbrev-commit', '--abbrev=5'),
                  ('--expand-tabs=4',), ('--notes',), ('--no-notes',)):
        for fmt in ((), ('--format=%h:%d:%ad:%N',), ('--pretty=medium',)):
            yield step('diff-tree', *flags, *fmt, '--name-status', left)


def tree_pretty_prefix(r):
    merge, left, _ = width_merge(r)
    for fmt in ('--format=%s', '--format=', '--pretty=oneline', '--pretty=medium'):
        for flags in (('-p',), ('--stat', '-p'), ('--raw',), ('-s',)):
            yield step('diff-tree', '--line-prefix=|', fmt, *flags, left)
            yield step('diff-tree', '--line-prefix=|', fmt, '--cc', *flags, merge)


def tree_pretty_status(r):
    merge, left, _ = width_merge(r)
    for rev in (merge, left):
        for flags in (('--quiet',), ('--exit-code',), ('-z',), ('--no-commit-id',)):
            yield step('diff-tree', '--cc', '--format=%s', '-s', '--line-prefix=|', *flags, rev)
        yield step('diff-tree', '--cc', '--pretty=medium', '--abbrev=5', '-s', rev)
        yield step('diff-tree', '--cc', '--format=%s', '-s', '--exit-code', rev, '--', 'absent')


def tree_pretty_selection(r):
    merge, left, _ = width_merge(r)
    for rev in (merge, left):
        for flags in (('--format=%s', '-s'), ('--format=%s', '--stat', '-p'), ('--pretty=oneline', '-p')):
            yield step('diff-tree', '--cc', *flags, rev)
            yield step('diff-tree', '--cc', '--line-prefix=|', *flags, rev, '--', 'absent')
    yield step('diff-tree', '-s', '--format=%s', '--line-prefix=|', left + '^')
    yield step('diff-tree', '-s', '--format=%s', '--line-prefix=|', '--root', left + '^')


def combined_widths(r):
    ids = width_merge(r)
    for flag in ('--abbrev=5', '--no-abbrev', '--full-index'):
        yield step('diff', '--cc', '--raw', '-p', flag, *ids)
        yield step('diff-tree', '-c', '--raw', '-p', flag, ids[0])
    yield step('show', '--format=', '--cc', '--abbrev=11', '--raw', '-p', ids[0])


def combined_sections(r):
    ids = width_merge(r)
    for flags in (('--stat', '-p'), ('--stat', '--raw'), ('--numstat', '--raw', '-p'), ('--summary', '-p')):
        yield step('diff-tree', '--cc', '-z', *flags, ids[0])
        yield step('log', '-1', '--cc', '--format=', '-z', *flags, ids[0])
    yield step('diff', '-c', '-z', '--raw', '--stat', '-p', *ids)


def conflict_widths(r):
    _, left, right = width_merge(r)
    a, b = (r.setup('rev-parse', rev + ':a').strip() for rev in (left, right))
    r.setup('update-index', '--index-info', data=(b'0 ' + b'0' * len(a) + b'\ta\n100644 ' + a +
                                                b' 2\ta\n100644 ' + b + b' 3\ta\n'))
    yield step('diff', '--cc', '-p', '--abbrev=5')
    yield step('diff', '--cc', '--raw', '-p', '--abbrev=5')
    yield step('diff-files', '-c', '-p', '--no-abbrev')
    yield step('diff-files', '--cc', '--raw', '-p', '--abbrev=5', '-z')
    yield step('diff-files', '-c')
    yield step('diff-files', '--cc', '-2', '--abbrev=5')


def combined_paths(r):
    def record(name, content, *parents):
        r.setup('read-tree', '--empty')
        r.write(name, content)
        r.setup('add', name)
        tree = r.setup('write-tree').strip().decode()
        return r.setup('commit-tree', tree, *parents, data=b'message\n').strip().decode()
    text = b'common line\n' * 12
    a = record('one\ttab', text + b'left\n')
    b = record('two', text + b'right\n')
    merge = record('result', text + b'combined\n', '-p', a, '-p', b)
    for args in [('-c', '--raw'), ('-c', '--raw', '-z'), ('--cc',)]:
        yield step('diff-tree', *args, '-M', '--combined-all-paths', merge)
    yield step('diff', a + '...' + b)
    other = record('result', text + b'other\n', '-p', b, '-p', a)
    yield step('diff', merge + '...' + other)
    yield step('diff', '--cc', '--raw', merge, a, b, other)
    r.env['GIT_COMMITTER_DATE'] = '1900000000 +0000'
    third = record('result', text + b'third\n')
    octopus = record('result', text + b'merged\n', '-p', merge, '-p', other, '-p', third)
    yield step('show', '-s', '--format=%H', octopus + '^@')
    yield step('show', '--cc', octopus)
    yield step('diff-tree', '-c', '-p', octopus)


def clipped_log(r):
    r.write('file', b'outside\nold line\ntail\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'root')
    r.write('file', b'not shown\nnew line\ntail\n')
    r.setup('commit', '-qam', 'edit')
    r.write('file', b'not shown\nnew   line\ntail\n')
    r.setup('commit', '-qam', 'spacing')
    yield step('show', '--all', '--oneline', '--no-patch')
    yield step('log', '--output=history', '-L2,2:file')
    yield step('log', '--graph', '--oneline', '-L2,2:file')
    yield step('log', '-1', '-R', '--format=', '-L2,2:file')
    yield step('log', '--skip=2', '--diff-filter=A', '--format=%s', '-L2,2:file')
    yield step('log', '--format=%s', '-L2,2:file', '--find-object=' + r.setup('rev-parse', 'HEAD:file').strip().decode())
    for flag in ('--word-diff', '--no-prefix', '--full-index', '-w', '--raw', '--name-status',
                 '--diff-filter=M', '--diff-filter=A', '-Snew', '-Gold', '--color=always', '--stat', '--stat=20'):
        yield step('log', '--format=', '-L2,2:file', flag)
    # Edits inside and between two ranges, a rename with a change, and --reverse.
    body = [b'line %d\n' % n for n in range(1, 21)]
    r.write('ranged', b''.join(body))
    r.setup('add', 'ranged')
    r.setup('commit', '-qm', 'ranged')
    body[2:4] = [b'three\n']
    body[8] += b'\n'
    body[14] = b'fifteen\n'
    r.write('ranged', b''.join(body))
    r.setup('commit', '-qam', 'edits')
    r.setup('mv', 'ranged', 'moved')
    body[15] = b'sixteen\n'
    r.write('moved', b''.join(body))
    r.setup('commit', '-qam', 'renamed')
    ranges = ('-L2,5:moved', '-L14,17:moved')
    yield step('log', *ranges)
    for flags in (('--reverse', '--parents'), ('--graph',), ('--summary',), ('--raw',), ('-U0',),
                  ('--word-diff=color', '--word-diff'), ('--ignore-blank-lines',), ('--no-renames',)):
        yield step('log', '--format=%h %p', *ranges, *flags)
    yield step('log', '--format=%h', *ranges, '--stat', '-s')
    yield step('log', '--format=%h', *ranges, '--color-words', '--word-diff=porcelain')
    r.setup('commit-graph', 'write', '--reachable', '--changed-paths')
    for config in ((), ('-c', 'core.commitGraph=false')):
        yield step(*config, 'log', *ranges)
        yield step(*config, 'log', '--follow', '--name-status', '-2', '--', 'moved')


def mail_details(r):
    r.write('f', b'base\n')
    r.setup('add', '.')
    name = 'Foö ' + 'Bar Foo ' * 13 + 'Bar'
    commit = r.setup('commit-tree', r.setup('write-tree').strip().decode(),
                     data=b'subject\n\nFrom \nFrom  \nFrom text\n').strip().decode()
    yield step('format-patch', '--stdout', '--root', '--pretty=mboxrd', commit)
    r.setup('commit', '-qm', 'long name', '--author', name + ' <test@example.org>')
    yield step('-c', 'format.encodeEmailHeaders=false', 'format-patch', '--stdout', '--root')
    yield step('-c', 'format.noprefix=invalid', 'format-patch', '--stdout', '-1')
    r.write('f', b'prerequisite\n')
    r.setup('commit', '-qam', 'prerequisite')
    r.write('f', b'patch\n')
    r.setup('commit', '-qam', 'patch')
    yield step('format-patch', '--stdout', '--base=HEAD~2', '-1')
    yield step('format-patch', '--stdout', '--rfc=-(WIP)', '-1')
    yield step('format-patch', '--stdout', '--interdiff=HEAD~2', '-1')
    yield step('format-patch', '--stdout', '--cover-letter', '--interdiff=HEAD~2', '-v2', '-1')
    yield step('-c', 'format.outputDirectory=patches', 'format-patch', '-1')


def mail_outputs(r):
    for n in range(3):
        r.write('f', f'{n}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', f'change {n}', '--author', 'Aë <author@example.org>')
    for flag in ('--name-only', '--name-status', '--check', '--numstat', '--from'):
        yield step('format-patch', '--stdout', '-1', flag)
    yield step('format-patch', '--cover-letter', '--output=series', '-2')
    r.write('empty', b'')
    yield step('format-patch', '--output=empty', '--stdout', '-1')
    yield step('format-patch', '--cover-letter', '--attach=boundary', '--base=HEAD~', '-o', 'out', '-1')
    yield step('-c', 'format.attach=boundary', 'format-patch', '-o', 'files', '-1')
    yield step('-c', 'format.attach=', 'format-patch', '-o', 'plain', '-1')
    yield step('format-patch', '--stdout', '--creation-factor=100', '--range-diff=HEAD~2..HEAD~1', '-1')


def output_series(r):
    for n in range(3):
        r.write('f', f'{n}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', f'change {n}')
    r.write('signature', b'from file\n')


def mail_output_replace(r):
    output_series(r)
    r.write('stream', b'old stream\n').chmod(0o755)
    yield step('format-patch', '--signature-file=signature', '--output', 'stream', '-2')
    yield step('format-patch', '--output=stream', '--attach=boundary', '--cover-letter', '-2')
    yield step('format-patch', '--output=stream', 'HEAD..HEAD')


def mail_output_numbered(r):
    output_series(r)
    r.write('sent/2', b'old second\n').chmod(0o755)
    yield step('format-patch', '--numbered-files', '-o', 'sent', '--signature-file=signature', '-2')
    yield step('format-patch', '--numbered-files', '--cover-letter', '--output-directory=sent', '--quiet', '-2')


def mail_cover_serial(r):
    output_series(r)
    yield step('format-patch', '--stdout', '--cover-letter', '--start-number=9', '-2')
    yield step('format-patch', '-o', 'named', '--start-number', '10000', '--cover-letter', '-2',
               '--attach=boundary', '-v3', '--suffix=.mail')
    yield step('format-patch', '-o', 'numbers', '--cover-letter', '--numbered-files', '--start-number=9', '-N', '-2')
    yield step('format-patch', '--output=series', '--commit-list-format=modern', '--start-number=9', '-2')


def mail_zero_serial(r):
    output_series(r)
    yield step('format-patch', '--stdout', '--start-number=0', '-n', '-1')
    yield step('format-patch', '--stdout', '--cover-letter', '--start-number=0', '--inline=boundary', '-2')
    yield step('format-patch', '--start-number=0', '--cover-letter', '-o', 'named', '-2')
    yield step('format-patch', '--numbered-files', '--start-number=7', '--no-start-number', '-o', 'numbers', '-2')


def mail_integer_options(r):
    output_series(r)
    for value in ('-3', '+9', '010', '0x10', '1k'):
        yield step('format-patch', '--stdout', '--start-number', value, '-2')
    yield step('format-patch', '-o', 'short', '--filename-max-length=-3', '-2')
    yield step('format-patch', '-o', 'long', '--filename-max-length', '1k', '-2')
    yield step('-c', 'format.filenameMaxLength=0x10', 'format-patch', '-o', 'configured', '-2')


def mail_integer_errors(r):
    output_series(r)
    for flag in ('--start-number', '--filename-max-length'):
        for value in ('', '09', '2g', '-2147483649'):
            yield step('format-patch', '-o', 'absent', '-1', f'{flag}={value}')
        yield step('format-patch', '-o', 'absent', '-1', flag)


def mail_serial_resets(r):
    output_series(r)
    yield step('format-patch', '-o', 'names', '--numbered-files', '--no-numbered-files', '-v2', '--no-reroll-count', '-2')
    yield step('-c', 'format.suffix=.mail', 'format-patch', '-o', 'short', '--suffix=.txt', '--no-suffix',
               '--filename-max-length=25', '--no-filename-max-length', '-2')
    yield step('format-patch', '--stdout', '--subject-prefix=[', '-2')
    yield step('format-patch', '--stdout', '--numbered', '--keep-subject', '-1')


def mail_auto_number(r):
    output_series(r)
    for count in ('-1', '-2'):
        yield step('-c', 'format.numbered=Auto', '-c', 'format.coverLetter=AUTO', 'format-patch', '--stdout', count)
        yield step('-c', 'format.numbered=true', '-c', 'format.numbered=auto', 'format-patch', '--stdout', count)
        yield step('-c', 'format.numbered=false', '-c', 'format.numbered=auto', 'format-patch', '--stdout', count)
    yield step('-c', 'format.numbered=true', 'format-patch', '--stdout', '-k', '-2')


def cover_branches(r):
    for i in range(5):
        r.write('f', f'{i}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', f'edit  {i}')
    current = r.setup('branch', '--show-current').strip().decode()
    r.setup('branch', 'topic', 'HEAD^')
    r.setup('branch', 'parallel')
    for name in (current, 'topic', 'parallel'):
        r.setup('config', f'branch.{name}.description', f'{name} series\n\nDetails for {name}')


def mail_cover_branches(r):
    cover_branches(r)
    for tip in ('HEAD', '@', 'topic', 'refs/heads/topic', 'heads/topic', 'parallel', 'topic~0'):
        yield step('format-patch', '--stdout', '--cover-letter', '-2', '--skip=1', tip)
    yield step('format-patch', '--stdout', '--cover-letter', '--grep=edit  2', '-1', 'topic')
    yield step('format-patch', '--stdout', '--cover-letter', '--reverse', '-2', 'topic')


def mail_cover_ranges(r):
    cover_branches(r)
    for args in (('topic', '^HEAD~3'), ('^HEAD~3', 'topic'), ('HEAD~3..topic',), ('HEAD~3..',),
                 ('HEAD~3..HEAD',), ('topic', 'parallel'), ('HEAD', 'parallel'), ('topic', 'HEAD')):
        yield step('format-patch', '--stdout', '--cover-letter', '-2', '--skip=1', *args)
    yield step('format-patch', '--stdout', '--cover-letter', '--skip=1', 'HEAD~3')
    yield step('format-patch', '--stdout', '--cover-letter', '--root', '--skip=1', 'topic')


def mail_cover_paragraphs(r):
    output_series(r)
    for description in (b'title', b'one  \n two \t\n \t\n\n  body  \nnext\t\n', b'title\n\nbody\n\n\n',
                        b'\nfirst\n\nrest\n', b'  \t\n', b'title\n\n\n\nbody', b'one\n \nbody'):
        r.write('desc', description)
        for mode in ('message', 'subject', 'auto'):
            yield step('format-patch', '--stdout', '--cover-letter', '--description-file=desc',
                       '--cover-from-description=' + mode, '-2')


def mail_cover_files(r):
    cover_branches(r)
    r.write('-', b'file called dash\n\nBody\n')
    r.write('crlf', b'one\r\ntwo\r\n\r\nbody\r\n\r\n')
    for name in ('-', 'crlf'):
        for mode in ('subject', 'message', 'auto', 'none'):
            yield step('format-patch', '--stdout', '--cover-letter', '--description-file', name,
                       '--cover-from-description=' + mode, '-2')
    yield step('format-patch', '--cover-letter', '--description-file=crlf', '--cover-from-description=subject',
               '-o', 'series', '-2')


def mail_cover_auto(r):
    output_series(r)
    for n in (100, 101):
        r.write('desc', (('word ' * 19 + 'x' * (n - 95)) + '\n\nBody\n').encode())
        yield step('format-patch', '--stdout', '--cover-letter', '--description-file=desc',
                   '--cover-from-description=auto', '-2')
        yield step('-c', 'format.coverFromDescription=auto', 'format-patch', '--stdout', '--cover-letter',
                   '--description-file=desc', '-2')


def mail_list_tabs(r):
    output_series(r)
    for title in ('word\tword', 'abc ' * 16 + 'a\tb', 'a \t  b', '[PATCH foo]    x\ty', '界' * 34 + ' b'):
        r.write('f', title.encode())
        r.setup('commit', '-qam', title)
    for fmt in ('shortlog', 'modern', 'log:%w(72)%s'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '-5')
    yield step('format-patch', '--stdout', '--reverse', '--cover-letter', '-5')


def mail_list_decorations(r):
    cover_branches(r)
    r.setup('tag', 'v1', 'HEAD~2')
    r.setup('tag', '-am', 'release', 'release', 'HEAD')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    for fmt in ('%d %s', '%D', '%(decorate)', '%(decorate:prefix=[,suffix=],separator=;)', '%h%d %s',
                'log:%(count) %D %s', '%+d %s', '%%d %d', '%<(15)%D', '%S %N %d'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '-3')
    yield step('-c', 'log.decorate=full', '-c', 'log.excludeDecoration=refs/tags/*',
               'format-patch', '--stdout', '--commit-list-format=%D', '-3')


def mail_cover_detached(r):
    cover_branches(r)
    r.setup('checkout', '--detach', '-q', 'HEAD')
    for fmt in ('shortlog', 'modern', 'log:%D %s', '%d'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '-3')
    yield step('format-patch', '--stdout', '--cover-letter', '-2', 'topic', '--skip=1')


def mail_list_counts(r):
    for i in range(11):
        r.write('f', f'{i}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', f'edit {i}')
    for fmt in ('modern', '%(count) of %(total) %s', 'log:%<(6)%(count)%>(5)%(total) %s',
                '%%(count) %%%(total) %(count)', '%+(count) %s% (total)'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '--start-number=9', '-10')
    yield step('format-patch', '--reverse', '-o', 'series', '--commit-list-format=modern', '-10')


def mail_list_fields(r):
    output_series(r)
    r.setup('notes', 'add', '-m', 'detail')
    for fmt in ('%h %p %t', '%H %P %T', '%N %S %s', '%%N %%S %(count) %(total)',
                'log:%h%n%aI %an', '%h %(count)/%(total) %s'):
        yield step('-c', 'core.abbrev=5', 'format-patch', '--stdout', '--notes', '--commit-list-format=' + fmt, '-2')


def mapped_series(r):
    for i, title in enumerate(('base', '[PATCH v2] first', '[PATCH] second', 'last')):
        r.write('f', f'{i}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', title, f'--author=Writer {i} <w{i}@example.org>')
    r.write('.mailmap', b'Group <group@example.org> <w1@example.org>\n'
                        b'Group <group@example.org> <w2@example.org>\n'
                        b'Editor <editor@example.org> <test@example.org>\n')


def mail_list_map(r):
    mapped_series(r)
    for fmt in ('%an %aN', '%ae %aE %aL', '%cn %cN %ce %cE %cL', '%(count) %aN %s', '%%aN %an'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '-3')


def mail_list_groups(r):
    mapped_series(r)
    yield step('format-patch', '--stdout', '--cover-letter', '-3')
    yield step('format-patch', '--stdout', '--commit-list-format=shortlog', '--reverse', '-3')
    yield step('format-patch', '--stdout', '--cover-letter', '--from', '-3')
    yield step('format-patch', '--stdout', '--cover-letter', '--author=Writer 2', '-1')


def mail_list_subjects(r):
    output_series(r)
    for title in ('[PATCH] keep  spaces', '[PATCH v3 1/2] ' + 'é' * 36 + ' second word',
                  '[RFC] retain prefix', '[PATCH unfinished'):
        r.write('f', title.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', title)
    yield step('format-patch', '--stdout', '--cover-letter', '-4')
    yield step('format-patch', '--stdout', '--cover-letter', '-2')


def mail_cover_transfer(r):
    output_series(r)
    r.write('f', b'new\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'plain\n\nRésumé')
    for fmt in ('modern', 'shortlog', 'log:literal', '%s %an'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '-2')
    yield step('format-patch', '--stdout', '--cover-letter', '--grep=change', '-2')


def mail_cover_sender(r):
    output_series(r)
    for name in ('Dr. Test', 'Writer, Test', 'René'):
        r.env['GIT_COMMITTER_NAME'] = name
        for flags in ((), ('--from',), ('--no-encode-email-headers',)):
            yield step('format-patch', '--stdout', '--cover-letter', '-2', *flags)


def mail_sender_phrases(r):
    output_series(r)
    for name in ('Ré', 'Writer, Test', 'Dr. Test', 'Name (role)', '"Test"', 'Long ' + 'é' * 40):
        yield step('format-patch', '--stdout', '--cover-letter', '-2', f'--from={name} <other@example.org>')
    yield step('-c', 'format.from=Ré <other@example.org>', 'format-patch', '--stdout', '--cover-letter', '-2')
    yield step('format-patch', '--stdout', '--no-encode-email-headers', '--from=Ré <other@example.org>', '-2')


def mail_sender_errors(r):
    output_series(r)
    for sender in ('Other', 'Other <unfinished', 'missing marker>', ''):
        yield step('format-patch', '--stdout', '--from=' + sender, '-1')
        yield step('format-patch', '--stdout', '--from=' + sender, '--inline=part', '--cover-letter', '-2')
    yield step('-c', 'format.from=bad', 'format-patch', '--stdout', '-1')
    yield step('format-patch', '--stdout', '--from', '--from=bad', '-1')


def mail_sender_overrides(r):
    output_series(r)
    r.env['GIT_COMMITTER_NAME'] = 'Current'
    for final in ('--from', '--no-from', '--from=Last <last@example.org>'):
        yield step('format-patch', '--stdout', '--from=bad', final, '--cover-letter', '-2')
        yield step('-c', 'format.from=bad', 'format-patch', '--stdout', final, '-2')
    for final in ('true', 'false', 'Last <last@example.org>'):
        yield step('-c', 'format.from=bad', '-c', 'format.from=' + final, 'format-patch', '--stdout', '-2')


def mail_sender_identity(r):
    output_series(r)
    for sender in ('Test<test@example.org>', 'Test   <test@example.org>', 'Test\t<test@example.org>',
                   'Test <test@example.org>  ', 'Test <test@example.org> 1234567890 -0730',
                   'Test <TEST@example.org>', '  Test <test@example.org>'):
        yield step('format-patch', '--stdout', '--from=' + sender, '-1')
        yield step('format-patch', '--stdout', '--inline=part', '--force-in-body-from', '--from=' + sender, '-1')


def mail_sender_dates(r):
    output_series(r)
    for suffix in (' 1234567890 +0530', '  1234567890   +0530', ' 1234567890\t-0430', ' 1234567890 -0000',
                   ' 1234567890 +0', ' 1234567890', ' (role)', ' 1234567890 +0200 (role)'):
        sender = 'Other <other@example.org>' + suffix
        yield step('format-patch', '--stdout', '--cover-letter', '--from=' + sender, '-2')
        yield step('-c', 'format.from=' + sender, 'format-patch', '--stdout', '--cover-letter', '--reverse', '-2')


def mail_sender_fields(r):
    output_series(r)
    for sender in ('<other@example.org>', 'Other <>', '<>', 'Writer, Test <other@example.org> 1234567890 +0100'):
        yield step('format-patch', '--stdout', '--cover-letter', '--from=' + sender, '-2')
        yield step('format-patch', '--stdout', '--attach=part', '--from=' + sender, '--no-stat', '-2')


def mail_sender_no_date(r):
    output_series(r)
    r.env['GIT_COMMITTER_DATE'] = 'bad'
    r.env['GIT_COMMITTER_NAME'] = 'Current'
    for flags in ((), ('-s',), ('--inline=part',), ('--force-in-body-from',)):
        yield step('format-patch', '--stdout', '--cover-letter', '--from', '-2', *flags)
        yield step('-c', 'format.from=true', 'format-patch', '--stdout', '--cover-letter', '-1', *flags)
    yield step('format-patch', '--stdout', '-s', '-1')


def mail_sender_files(r):
    output_series(r)
    # An explicit sender supplies the cover identity, not the current committer.
    r.env['GIT_COMMITTER_DATE'] = 'bad'
    for i, sender in enumerate(('Other <other@example.org>', 'Test<test@example.org>',
                                'Writer, Test <other@example.org> 1234567890 -0730')):
        yield step('format-patch', '--from=' + sender, '--cover-letter', '-2', '--output=series')
        yield step('format-patch', '--from=' + sender, '--cover-letter', '-2', '-o', f'series-{i}')


def mail_cover_list_reset(r):
    output_series(r)
    yield step('format-patch', '--stdout', '--commit-list-format', 'modern', '--no-commit-list-format', '-2')
    yield step('-c', 'format.commitListFormat=modern', 'format-patch', '--stdout', '--cover-letter',
               '--commit-list-format=shortlog', '--no-commit-list-format', '-2')
    yield step('-c', 'format.coverLetter=false', 'format-patch', '--stdout', '--commit-list-format=modern', '-1')
    yield step('format-patch', '--stdout', '--no-cover-letter', '--commit-list-format=modern', '-2')


def mail_output_options(r):
    output_series(r)
    yield step('format-patch', '--stdout', '--no-stdout', '-oout', '--quiet', '--no-quiet',
               '--zero-commit', '--no-zero-commit', '--cover-letter', '-2')
    yield step('format-patch', '-o', 'one', '--output-directory=two', '-1')
    yield step('format-patch', '--output-directory', 'one', '-oone', '-1')
    yield step('format-patch', '--stdout', '-o', 'one', '-1')
    yield step('format-patch', '-1', '-o')
    yield step('format-patch', '-1', '--output-directory')


def mail_output_binding(r):
    output_series(r)
    r.write('--no-signature', b'keep this file\n')
    yield step('format-patch', '-1', '--output', '--no-signature')
    yield step('format-patch', '-1', '--output', '--stdout')
    yield step('format-patch', '-1', '--output', '--', 'f')
    yield step('format-patch', '-1', '--output', '--no-signature', 'series')
    yield step('format-patch', '-1', '--output', '--cover-letter', '--subject-prefix', 'A=B', 'cover')
    yield step('format-patch', '-1', '--output', '-p', '-n', '--to=a@example.org', 'plain')
    yield step('format-patch', '-1', '--output=--literal', '--no-signature')


def mail_required_values(r):
    output_series(r)
    for flag in ('--base', '--to', '--cc', '--add-header', '--in-reply-to', '--signature', '--signature-file',
                 '--suffix', '--range-diff', '--range-diff-notes', '--interdiff', '--commit-list-format',
                 '--cover-from-description', '--description-file', '--reroll-count', '--subject-prefix',
                 '--creation-factor', '--output', '-v', '-O', '--encoding', '--grep', '--max-count'):
        yield step('format-patch', '--stdout', '-1', flag)


def mail_revision_values(r):
    output_series(r)
    yield step('format-patch', '--stdout', '--grep', '--no-signature', 'change 1', '--root')
    yield step('format-patch', '--stdout', '--max-count', '--zero-commit', '1')
    yield step('format-patch', '--stdout', '--encoding', '--subject-prefix', 'Test', 'UTF-8', '-1')
    yield step('format-patch', '--stdout', '-O', '--no-signature', 'signature', '-1')
    yield step('format-patch', '--stdout', '--base', 'HEAD~2', '--base', 'HEAD~', '-1')
    yield step('format-patch', '--stdout', '--signature', '--', '--subject-prefix=A=B', '-1', '--', 'f')
    yield step('format-patch', '--stdout', '--signature', '--cover-letter', '--to=a=b', '-1')


def mail_file_operands(r):
    output_series(r)
    r.write('desc', b'Mail subject\n\nDetails\n')
    yield step('format-patch', '--stdout', '--signature-file=:(optional)missing', '-1')
    yield step('format-patch', '--stdout', '--signature-file', ':(optional)signature', '-1')
    yield step('format-patch', '--stdout', '--signature-file', 'signature', '--signature-file=:(optional)missing', '-1')
    yield step('format-patch', '--stdout', '--description-file=:(optional)desc', '--cover-letter', '-1')
    yield step('format-patch', '--stdout', '--description-file', 'desc', '--description-file=:(optional)missing',
               '--cover-letter', '-1')


def mail_undo_options(r):
    output_series(r)
    r.setup('config', 'branch.main.description', 'Heading\n\nBody')
    yield step('format-patch', '--stdout', '--no-progress', '--in-reply-to=parent', '--no-in-reply-to', '-1')
    yield step('format-patch', '--stdout', '--interdiff', 'HEAD~', '--no-interdiff', '-1')
    yield step('format-patch', '--stdout', '--range-diff=HEAD~2..HEAD~', '--no-range-diff', '-2')
    yield step('format-patch', '--stdout', '--cover-from-description=bad', '--no-cover-from-description',
               '--cover-letter', '-1')
    yield step('format-patch', '--stdout', '--cover-from-description=bad', '--cover-from-description', 'subject',
               '--cover-letter', '-1')
    yield step('format-patch', '--stdout', '--cover-from-description=bad', '-1')
    yield step('format-patch', '-o', 'missing', '--interdiff=not-a-revision', '--no-interdiff', '-1')


def mail_creation_factor(r):
    output_series(r)
    for value in ('-5', '075', '0x64', '09', '2g'):
        yield step('format-patch', '--stdout', '--creation-factor', value, '--range-diff', 'HEAD~2..HEAD~', '-1')
    yield step('format-patch', '--stdout', '--creation-factor=-1', '-1')
    yield step('format-patch', '--stdout', '--no-creation-factor', '-1')


def mail_stat_switches(r):
    output_series(r)
    for options in (('--patch',), ('-p',), ('--stat', '--no-stat'), ('--stat', '-p'), ('--no-stat', '--stat'),
                    ('--inline=part', '--no-inline'), ('--no-subject-prefix',)):
        yield step('format-patch', '--stdout', '-1', *options)


def mail_clusters(r):
    output_series(r)
    for args in (('-sn',), ('-spn',), ('-nN',), ('-Nn',), ('-sNk',), ('-nsk',), ('-nsqv2',), ('-snv', '2'),
                 ('-snv=two',), ('-sp', '--stat'), ('-ns', '--no-signoff'), ('-snv',), ('-sno',)):
        yield step('format-patch', '--stdout', '-2', *args)
    yield step('format-patch', '--stdout', '-1', '--signature', '-sn')
    yield step('format-patch', '--stdout', '-1', '--', '-sn')


def mail_cluster_output(r):
    output_series(r)
    r.write('-sn', b'keep\n')
    yield step('format-patch', '-2', '--output', '-sn')
    yield step('format-patch', '-2', '--output', '-sn', 'letters')
    yield step('format-patch', '-2', '--output', '-nqv3', 'version')
    yield step('format-patch', '-2', '-sqoout', '--cover-letter')
    yield step('format-patch', '-2', '-qno', 'numbered', '--no-quiet', '--numbered-files')
    yield step('format-patch', '-1', '-Nsoother', '-oextra')
    yield step('format-patch', '-1', '-noout')


def mail_cluster_tail(r):
    output_series(r)
    for args in (('-ns1',), ('-spU0',), ('-pM',), ('-sC',), ('-nsOsignature',), ('-nsO', 'signature'),
                 ('-O', '-sn', 'signature'), ('--grep', '-sn', 'change'), ('--max-count', '-ns', '1')):
        yield step('format-patch', '--stdout', '-2', *args)


def mail_end_options(r):
    output_series(r)
    for args in (('HEAD',), ('HEAD~2..HEAD',), ('HEAD', '--', 'f'), ('HEAD', '--', '-sn'), ('-sn',),
                 ('--no-signature',), ('HEAD', '--no-signature')):
        yield step('format-patch', '-2', '--stdout', '--end-of-options', *args)
    yield step('format-patch', '--stdout', '-1', '--signature', '--end-of-options', '-sn')


def mail_flag_values(r):
    output_series(r)
    for arg in ('--stdout=1', '--no-stdout=', '--numbered=yes', '--no-numbered=x', '--no-stat=x', '--quiet=x',
                '--cover-letter=auto', '--no-signoff=x', '--no-base=x', '--no-signature=x', '--no-thread=deep',
                '--no-rfc=x', '--no-attach=x', '--no-cc=x', '--no-inline=x', '--no-keep-subject'):
        yield step('format-patch', '-1', '--stdout', arg)


def mail_option_typos(r):
    output_series(r)
    for arg in ('-no-stat', '-no-signature', '-signoff', '-numbered', '-quiet', '-keep-subject', '-subject', '-cover'):
        yield step('format-patch', '-1', arg)
    yield step('format-patch', '-1', '--output', '-no-stat')


def mail_completion(r):
    yield step('format-patch', '--git-completion-helper')
    yield step('format-patch', '--git-completion-helper-all')


def mail_progress(r):
    output_series(r)
    r.env.update(GIT_PROGRESS_DELAY='0', COLUMNS='80')
    for args in (('-1',), ('-2', '--quiet'), ('-2', '--cover-letter', '--start-number=9'), ('-2', '--no-progress'),
                 ('HEAD..HEAD',)):
        yield step('format-patch', '--stdout', '--progress', *args)
    r.env['COLUMNS'] = '26'
    yield step('format-patch', '-2', '--progress', '-sqoout')
    yield step('format-patch', '--output', '--progress', 'series', '-1', '--cover-letter')


def diff_series(r):
    for n in range(3):
        value = str(n).encode()
        r.write('p', b'foo()\n    ' + value + b'\na\nb\nc\nd\n    ' + value + b'\nz\n')
        r.write('q', b'a' + b' ' * n + b'b\n')
        r.write('t', b'x' + b' ' * n + b'\n')
        r.write('b', b'bin\0' + value + b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', f'edit {n}')


def mail_context(r):
    diff_series(r)
    for args in (('-U',), ('--unified',), ('--unified=0',), ('-U0', '--inter-hunk-context', '5'),
                 ('--inter-hunk-context=4', '-U0'), ('-W', '-U0'), ('--function-context', '--no-function-context', '-U0')):
        yield step('format-patch', '--stdout', '-1', *args)


def mail_algorithms(r):
    diff_series(r)
    for args in (('--minimal',), ('--patience',), ('--histogram',), ('--diff-algorithm', 'patience'),
                 ('--diff-algorithm=myers', '--no-indent-heuristic'), ('--anchored', 'a', '--anchored=d'),
                 ('--anchored=a', '--histogram', '--indent-heuristic')):
        yield step('format-patch', '--stdout', '-1', *args)


def mail_whitespace(r):
    diff_series(r)
    for args in (('-w',), ('-b',), ('--ignore-all-space',), ('--ignore-space-change',), ('--ignore-space-at-eol',),
                 ('--ignore-cr-at-eol',), ('--ignore-blank-lines',), ('-I', '^a'), ('-I^a', '-I^x'),
                 ('--ignore-matching-lines=^a',), ('--ignore-matching-lines', '^x')):
        yield step('format-patch', '--stdout', '-1', *args)


def mail_cover_diff(r):
    diff_series(r)
    r.write('order', b't\np\n')
    for args in (('-w',), ('-a',), ('-I', '^a'), ('--stat-count=1',), ('--no-stat', '--stat-width=40'),
                 ('--numstat',), ('-O', 'order'), ('--text', '--no-binary')):
        yield step('format-patch', '--stdout', '--cover-letter', '-2', *args)


def mail_interdiff_options(r):
    diff_series(r)
    for args in (('-U0',), ('--no-stat', '-U0'), ('--numstat', '-U0'), ('--no-prefix',), ('--full-index',),
                 ('-a',), ('-I', '^a'), ('--cover-letter', '--unified=0'), ('--cover-letter', '-w')):
        yield step('format-patch', '--stdout', '--interdiff=HEAD~2', '-1', *args)


def mail_stat_values(r):
    output_series(r)
    r.write('added', b'one\ntwo\n')
    r.setup('add', 'added')
    r.setup('commit', '-qm', 'add file')
    for args in (('--stat-width', '36'), ('--stat-count', '1'), ('--stat-name-width', '5'),
                 ('--stat-graph-width', '10'), ('--stat=40',), ('--no-stat', '--stat-width=40'),
                 ('--stat', '--numstat'), ('--numstat', '--stat-count=1')):
        yield step('format-patch', '--stdout', '-1', *args)


def mail_stat_default(r):
    output_series(r)
    r.write('f', b'line\n' * 120)
    r.setup('commit', '-qam', 'long graph')
    r.env['COLUMNS'] = '80'
    for args in (('--stat-width', '0'), ('--stat=0',), ('--stat-width=40', '--stat-width=0'), ('--stat-width=-1',)):
        yield step('format-patch', '--stdout', '-1', '--cover-letter', *args)
    yield step('diff', '--stat-width=-1', 'HEAD^', 'HEAD')
    yield step('diff', '--stat=0', 'HEAD^', 'HEAD')


def mail_diff_errors(r):
    output_series(r)
    for flag in ('--diff-algorithm', '--anchored', '--ignore-matching-lines', '-I', '--inter-hunk-context',
                 '--stat-width', '--stat-name-width', '--stat-graph-width', '--stat-count', '--stat-width=bad',
                 '--diff-algorithm=bad', '--inter-hunk-context=-1', '--unified=x', '--ignore-matching-lines=['):
        yield step('format-patch', '-o', 'missing', '-1', flag)


def mail_diff_operands(r):
    output_series(r)
    r.write('peer', b'original\n')
    for option in ('--anchored', '-I', '--ignore-matching-lines'):
        yield step('format-patch', '--stdout', '-1', option, '--output=peer')
    yield step('format-patch', '-1', '--anchored', 'change', '--output', 'letters')
    yield step('format-patch', '--stdout', '-1', '--diff-algorithm', '--no-signature', 'minimal')
    yield step('format-patch', '--stdout', '-1', '--stat-count', '--', 'f')


def pickaxe_series(r):
    for i, line in enumerate((b'base', b'Needle', b'Needle there', b'gone')):
        r.write('a', line + b'\n')
        r.write('b', f'other {i}\n'.encode())
        r.write('data', b'\0binary ' + line + b'\n')
        if i == 2:
            r.write('fresh', b'new file\n')
        r.setup('add', '-A')
        r.setup('commit', '-qm', f'edit {i}')


def mail_pickaxe(r):
    pickaxe_series(r)
    for flags in (('-SNeedle',), ('-G', 'Needle'), ('-Sabsent',), ('-Gabsent', '--pickaxe-all'),
                  ('-SNeedle', '-Sother'), ('-Gother', '-GNeedle'), ('-SNeedle', '--reverse'),
                  ('-SNeedle', '--no-stat'), ('-SNeedle', '--pickaxe-all')):
        yield step('format-patch', '--stdout', '--cover-letter', '-3', *flags)
    yield step('format-patch', '-o', 'letters', '--cover-letter', '-3', '-S', 'Needle')


def mail_pickaxe_modes(r):
    pickaxe_series(r)
    for flags in (('-GNeedle', '--pickaxe-all'), ('-GNeedle', '-a'), ('-Gbinary',), ('-Sbinary',),
                  ('-Gother', '--diff-filter=A'), ('-Gother', '--pickaxe-all', '--diff-filter=A'),
                  ('-Gother', '--pickaxe-all', '--diff-filter=A*'), ('-SNeedle', '--diff-filter=M*')):
        yield step('format-patch', '--stdout', '-1', 'HEAD^', '--interdiff=HEAD', *flags)


def mail_pickaxe_fold(r):
    pickaxe_series(r)
    for flags in (('-Snee', '-i'), ('--regexp-ignore-case', '-Gnee'), ('-Snee', '-i', '--grep=EDIT'),
                  ('-Gnee', '-i', '--grep=EDIT 2'), ('-S^needle', '-i', '--pickaxe-regex'),
                  ('-G^Needle', '--skip=1'), ('-SN.*e', '--pickaxe-regex')):
        yield step('format-patch', '--stdout', '--cover-letter', '-3', *flags)


def mail_pickaxe_operands(r):
    pickaxe_series(r)
    r.write('peer', b'keep\n')
    for flag in ('-S', '-G', '--find-object'):
        yield step('format-patch', '--stdout', '-1', flag, '--output=peer')
        yield step('format-patch', '--stdout', '-1', flag)
    for flag in ('-S', '-G'):
        yield step('format-patch', '--stdout', '-1', flag, '')
        yield step('diff-tree', '-r', '--name-status', 'HEAD', flag, '--stdin')
    yield step('format-patch', '--stdout', '-1', '--find-object=missing')


def mail_pickaxe_conflicts(r):
    pickaxe_series(r)
    for flags in (('-Gother', '--pickaxe-regex'), ('-Snew', '-Gold'), ('-Gold', '-Snew'),
                  ('--find-object=HEAD:a', '-Gother'), ('-Snew', '--find-object=HEAD:a'),
                  ('--pickaxe-all', '--find-object=HEAD:a')):
        yield step('format-patch', '--stdout', '-1', *flags)
        yield step('diff', 'HEAD^', 'HEAD', *flags)
    for flag in ('--no-pickaxe-all', '--no-pickaxe-regex'):
        yield step('format-patch', '--stdout', '-1', flag)


def mail_objects(r):
    pickaxe_series(r)
    for flags in (('--find-object=HEAD:a',), ('--find-object', 'HEAD:b'), ('--find-object=HEAD',),
                  ('--find-object=HEAD:a', '--find-object=HEAD:a'), ('--find-object=HEAD~1:fresh',),
                  ('--find-object=HEAD:a', '--find-object=HEAD:b')):
        yield step('format-patch', '--stdout', '--cover-letter', '-3', *flags)
    yield step('format-patch', '--stdout', '-1', 'HEAD^', '--interdiff=HEAD', '--find-object=HEAD~2:a')


def diff_objects(r):
    pickaxe_series(r)
    for flags in (('--find-object=HEAD:a', '--find-object=HEAD^:b'), ('--find-object', 'HEAD:b', '--find-object', 'HEAD:a'),
                  ('--find-object=HEAD:a', '--find-object=HEAD:b', '--diff-filter=M*'),
                  ('--find-object=HEAD',), ('--find-object=missing',), ('--find-object=HEAD:none',)):
        yield step('diff', 'HEAD^', 'HEAD', *flags)
        yield step('diff-tree', '-r', '--name-status', 'HEAD', *flags)


def directory_series(r):
    r.write('a', b'base\n')
    r.write('dir/n/file', b'old\n')
    r.write('dir/b', b'unchanged\n')
    r.write('gone/f', b'gone\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'base')
    r.setup('rm', '-qr', 'gone')
    r.write('a', b'changed\n')
    r.write('dir/n/file', b'new\n')
    r.write('fresh/file', b'fresh\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'update')


def directory_objects(r):
    directory_series(r)
    for obj in ('HEAD:dir', 'HEAD:dir/n', 'HEAD:fresh', 'HEAD^:gone'):
        flag = '--find-object=' + obj
        yield step('diff', '--stat', '-p', flag, 'HEAD^', 'HEAD')
        yield step('diff-tree', '--summary', '-p', flag, 'HEAD')
        yield step('diff-tree', '--check', flag, 'HEAD')
        yield step('diff', '-R', '--raw', '-p', flag, 'HEAD^', 'HEAD')


def directory_records(r):
    directory_series(r)
    for flags in (('--numstat', '-z'), ('--shortstat',), ('--raw', '-z'), ('--raw', '--stat'),
                  ('--stat', '-z'), ('--summary',), ('--dirstat=lines',)):
        yield step('diff-tree', '-p', '--line-prefix=|', '--find-object=HEAD:dir', *flags, 'HEAD')
        yield step('diff', '-p', '--find-object=HEAD:fresh', *flags, 'HEAD^', 'HEAD')


def directory_status(r):
    directory_series(r)
    for flags in (('-p',), ('--raw',), ('--name-status',), ('--stat',), ('-p', '--no-ext-diff'),
                  ('-p', '--ext-diff'), ('-p', '-w'), ('-p', '-Inew')):
        yield step('diff', '--exit-code', '--find-object=HEAD:dir', *flags, 'HEAD^', 'HEAD')
        yield step('diff-tree', '--exit-code', '--find-object=HEAD:dir', *flags, 'HEAD')


def directory_patches(r):
    directory_series(r)
    for flags in (('-p',), ('--raw', '-p'), ('--stat', '-p'), ('--summary', '-p'), ('--check',),
                  ('--stat', '-p', '--diff-filter=A'), ('--name-status', '-w'), ('--numstat', '-p', '-z')):
        yield step('diff-tree', '-t', *flags, 'HEAD')
        yield step('diff-tree', '-t', '-M', *flags, 'HEAD^', 'HEAD')


def directory_weights(r):
    directory_series(r)
    for flag in ('--dirstat=files', '--dirstat=files,cumulative', '--dirstat=lines', '--dirstat=changes'):
        yield step('diff-tree', '-t', '-p', flag, 'HEAD')
        yield step('diff', '--find-object=HEAD:dir/n', '-p', flag, 'HEAD^', 'HEAD')
        yield step('diff', '--find-object=HEAD:dir', '--find-object=HEAD:dir/n/file', '-p', flag, 'HEAD^', 'HEAD')


def directory_moves(r):
    directory_series(r)
    r.setup('mv', 'dir', 'moved')
    r.setup('rm', '-qr', 'fresh')
    r.write('fresh', b'now-file\n')
    r.write('moved/a', b'new\n')
    r.write('copy/file', b'fresh\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'move')
    for flags in (('--name-status',), ('--summary', '-p'), ('--numstat', '-z'), ('--raw', '--stat', '-p')):
        yield step('diff-tree', '-t', '-M', *flags, 'HEAD')
        yield step('diff', '--find-object=HEAD:moved/n', *flags, 'HEAD^', 'HEAD')
        yield step('diff-tree', '-t', '-C', '--diff-filter=R', *flags, 'HEAD')


def directory_stream(r):
    directory_series(r)
    tip = r.setup('rev-parse', 'HEAD')
    trees = r.setup('rev-parse', 'HEAD^{tree}', 'HEAD^:').splitlines()
    data = tip + b'between\n' + b' '.join(trees) + b'\n' + tip
    for flags in (('--raw',), ('--name-status', '-z'), ('-p',), ('--raw', '-p'), ('--name-only', '--no-commit-id')):
        yield step('diff-tree', '--stdin', '-t', *flags, data=data)


def directory_pickaxe(r):
    directory_series(r)
    # A recursive search is implicit even without -r, including in raw mode.
    for search in ('-Snew', '-Gold', '-Sabsent'):
        yield step('diff-tree', search, 'HEAD')
        yield step('diff-tree', search, '--name-status', 'HEAD^', 'HEAD')
        yield step('diff-tree', search, '-s', '--exit-code', 'HEAD')
        yield step('diff-tree', '-t', search, 'HEAD')


def directory_selection(r):
    directory_series(r)
    for flags in (('--find-object=HEAD:dir',), ('--find-object=HEAD:dir', '-I.'),
                  ('--find-object=HEAD:a', '-I.'), ('--find-object=HEAD:dir', '-w'),
                  ('--find-object=HEAD:dir', '--find-object=HEAD:dir/n/file')):
        yield step('log', '-1', '--format=%s', '-p', '--stat', *flags)
        yield step('diff-tree', '--stat', '-p', *flags, 'HEAD')


def mail_directory_objects(r):
    directory_series(r)
    for obj in ('HEAD:dir', 'HEAD:fresh', 'HEAD^:gone'):
        for flags in ((), ('--no-stat',), ('--stat',), ('--raw',), ('--shortstat',), ('--summary',)):
            yield step('format-patch', '--stdout', '-1', '--find-object=' + obj, *flags)


def mail_directory_parts(r):
    directory_series(r)
    # A stat separator opens the patch part even when no file hunk follows.
    for obj in ('HEAD:dir', 'HEAD:fresh', 'HEAD:dir/n/file'):
        for flags in (('--attach=part',), ('--inline=part', '--no-stat'), ('--attach=part', '--summary'),
                      ('--inline=part', '--numstat'), ('--attach=part', '--raw'), ('--inline=part', '--stat', '-I.')):
            yield step('format-patch', '--stdout', '-1', '--find-object=' + obj, *flags)


def mail_sections(r):
    directory_series(r)
    for flags in (('--summary', '--stat'), ('--summary', '--numstat'), ('--raw', '--stat'),
                  ('--shortstat', '--summary'), ('--compact-summary',), ('--no-stat', '--summary')):
        yield step('format-patch', '--stdout', '-1', *flags)
        yield step('format-patch', '--stdout', '-1', '--find-object=HEAD:fresh/file', *flags)


def diff_pickaxe_lines(r):
    for text in (b'old', b'new'):
        r.write('a', b'before\n' + text + b'\nafter\n')
        r.setup('add', 'a')
        r.setup('commit', '-qm', text.decode())
    for flags in (('-S^new$', '--pickaxe-regex'), ('-S^old', '--pickaxe-regex'), ('-Snew$', '--pickaxe-regex'),
                  ('-Sbefore\nnew',), ('-Gnew', '-Iold', '-Inew'), ('-G[',), ('-S[', '--pickaxe-regex')):
        yield step('diff', 'HEAD^', 'HEAD', *flags)
        yield step('format-patch', '--stdout', '-1', *flags)
    for flag in ('-Gnew', '-Gabsent'):
        yield step('diff-tree', '-r', '-p', 'HEAD', flag, '-Iold', '-Inew')
        yield step('diff', '--stat', '-p', 'HEAD^', 'HEAD', flag, '-Iold', '-Inew')


def detection_series(r):
    r.write('source', b'stay\n' * 12)
    r.write('old', b'one\ntwo\nthree\nfour\nedit 0\n')
    r.write('blank', b'')
    r.write('rework', b'first\n' * 110)
    r.write('gone', b'bye\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'base')
    r.setup('rm', '-q', 'old', 'blank', 'gone')
    r.write('new', b'one\ntwo\nthree\nfour\nedit 1\n')
    r.write('copy', b'stay\n' * 12)
    r.write('empty', b'')
    r.write('rework', b'other\n' * 110)
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'rename and rewrite')
    r.write('new', b'one\ntwo\nthree\nfour\nedit 2\n')
    r.setup('commit', '-qam', 'tip')


def mail_detection(r):
    detection_series(r)
    for flags in (('-M80%',), ('--find-renames=100%',), ('-C80%',), ('--find-copies',),
                  ('--no-renames', '-M50%'), ('--no-rename-empty',), ('--no-rename-empty', '--rename-empty')):
        yield step('format-patch', '--stdout', '--cover-letter', '-2', *flags)
    yield step('format-patch', '-o', 'series', '--find-copies-harder', '--cover-letter', '-2')


def mail_copy_modes(r):
    detection_series(r)
    for flags in (('-C', '-C', '-M'), ('-C', '-M', '-C'), ('-C', '--no-renames', '-C'),
                  ('--find-copies-harder', '--no-renames'), ('--find-copies-harder', '--no-find-copies-harder'),
                  ('-M100%', '--find-renames'), ('-M100%', '--find-copies')):
        yield step('format-patch', '--stdout', '-1', 'HEAD^', '--interdiff=HEAD', *flags)
        yield step('diff', *flags, 'HEAD^^', 'HEAD^')


def mail_scores(r):
    detection_series(r)
    for flag in ('-M.5', '-M0.80', '-M75.25%', '-M.9', '-M0', '-M05', '-M999999999999999999999999999',
                 '--find-copies=80.5%', '--find-renames=', '-B.5/.8', '--break-rewrites=20%/60%'):
        yield step('format-patch', '--stdout', '-1', 'HEAD^', flag)
    yield step('diff', '-M75.25%', 'HEAD^^', 'HEAD^')


def mail_rewrites(r):
    detection_series(r)
    for flags in (('-D',), ('--irreversible-delete',), ('-B', '-M'), ('-B', '-D'), ('-B/60%', '-D')):
        yield step('format-patch', '--stdout', '--cover-letter', '-2', *flags)
    yield step('diff', '-B', '-D', 'HEAD^^', 'HEAD^')
    yield step('format-patch', '--stdout', '-1', 'HEAD^', '--interdiff=HEAD', '-B', '-D')


def mail_rename_limit(r):
    detection_series(r)
    for flags in (('-l1',), ('-l', '0'), ('-l', '1k'), ('-l0x10',), ('-l1', '-l', '-1')):
        yield step('format-patch', '--stdout', '-2', '--cover-letter', *flags)
    yield step('diff', '-l1', 'HEAD^^', 'HEAD^')
    yield step('diff-tree', '-p', '-M', '-l1', 'HEAD^')


def mail_diff_labels(r):
    detection_series(r)
    for flags in (('--src-prefix', 'left/', '--dst-prefix=right/'), ('--no-prefix', '--src-prefix=X'),
                  ('--src-prefix=X', '--default-prefix'), ('--dst-prefix=',),
                  ('--output-indicator-new=X', '--output-indicator-old', 'Y', '--output-indicator-context=.')):
        yield step('format-patch', '--stdout', '-1', 'HEAD^', '--interdiff=HEAD', *flags)
    yield step('format-patch', '--stdout', '--src-prefix', '--no-signature', 'left/', '-1')


def mail_diff_widths(r):
    detection_series(r)
    for flags in (('--abbrev',), ('--abbrev=5',), ('--abbrev=-1',), ('--abbrev=xyz',), ('--no-abbrev',),
                  ('--full-index', '--abbrev=5'), ('--full-index', '--no-full-index')):
        yield step('format-patch', '--stdout', '-1', *flags)
    yield step('diff', '--full-index', '--no-full-index', 'HEAD^', 'HEAD')


def mail_diff_paths(r):
    detection_series(r)
    for flags in (('--rotate-to=new',), ('--skip-to', 'gone'), ('--skip-to=zzz',),
                  ('--diff-filter', 'R'), ('--diff-filter=A',), ('--diff-filter=R', '--no-renames')):
        yield step('format-patch', '--stdout', '-2', '--cover-letter', *flags)
    yield step('format-patch', '--stdout', '-1', '--skip-to=zzz')


def mail_detection_errors(r):
    output_series(r)
    for flag in ('-Mbad', '-Cbad', '-B2/3/4', '--find-copies=50%junk', '--find-renames=1.2.3',
                 '--break-rewrites=bad', '-l', '-l09', '-l2147483648', '--src-prefix', '--dst-prefix',
                 '--diff-filter=Z', '--rotate-to', '--skip-to', '--output-indicator-new=xx'):
        yield step('format-patch', '--stdout', '-1', flag)
    r.write('peer', b'keep\n')
    for flag in ('--src-prefix', '--dst-prefix', '-l', '--output-indicator-old'):
        yield step('format-patch', '--stdout', '-1', flag, '--output=peer')


def walk_series(r):
    for i in range(6):
        r.env['GIT_COMMITTER_DATE'] = r.env['GIT_AUTHOR_DATE'] = f'{1100000000 + 100 * i} +0000'
        r.write('p' if i % 2 else 'q', f'{i}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', ('odd' if i % 2 else 'even') + str(i))


def mail_counts(r):
    walk_series(r)
    for args in (('--max-count=+2',), ('--max-count=-1', 'HEAD~3'), ('--max-count=0', '--root'),
                 ('--skip=-1', '-2'), ('--skip', '2', '-2'), ('--skip=2', 'HEAD~4'), ('--skip', '2', '--root'),
                 ('--skip', '--no-signature', '1', '-2'), ('--skip', '1', '-2', '--end-of-options', 'HEAD')):
        yield step('format-patch', '--stdout', *args)


def mail_oldest(r):
    walk_series(r)
    for args in (('--max-count-oldest=0',), ('--max-count-oldest=2',), ('--max-count-oldest=12',),
                 ('--max-count-oldest=3', 'HEAD~1'), ('--max-count-oldest=1', 'HEAD~4..HEAD'),
                 ('--max-count-oldest=2', '--max-count-oldest=3'), ('--max-count-oldest=3', '-2'),
                 ('--skip=0', '--max-count-oldest=2'), ('--max-count-oldest=2', '--topo-order')):
        yield step('format-patch', '--stdout', *args)


def mail_oldest_matches(r):
    walk_series(r)
    for args in (('--grep=odd',), ('--grep=odd', '--reverse'), ('--grep=odd', '--cover-letter'),
                 ('--grep=absent',), ('--', 'p'), ('--', 'q'), ('--since=@1100000200',),
                 ('--before=@1100000400',), ('--grep=odd', '--', 'p')):
        yield step('format-patch', '--stdout', '--max-count-oldest=2', *args)


def mail_oldest_encoding(r):
    output_series(r)
    raw = r.setup('cat-file', 'commit', 'HEAD').replace(b'\n\nchange 2', b'\nencoding ISO-8859-1\n\ncaf\xe9')
    tip = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip().decode()
    for args in (('--grep=café',), ('--grep=café', '--cover-letter'), ('--grep=change', '--', 'f')):
        yield step('format-patch', '--stdout', '--max-count-oldest=1', tip, *args)


def mail_oldest_output(r):
    walk_series(r)
    yield step('format-patch', '-o', 'early', '--max-count-oldest=3', '--cover-letter')
    yield step('format-patch', '--output=letters', '--max-count-oldest=2', '--reverse', '--cover-letter')
    yield step('format-patch', '--stdout', '--max-count-oldest=2', '--cover-letter', 'HEAD~4..HEAD')
    yield step('format-patch', '--stdout', '--max-count-oldest=3', '--attach=part', '--reverse')


def mail_oldest_errors(r):
    output_series(r)
    for args in (('--max-count-oldest',), ('--max-count-oldest=bad',), ('--max-count-oldest=2147483648',),
                 ('--skip', '1', '--max-count-oldest=2'), ('--max-count-oldest=2', '--skip=0'),
                 ('--max-count-oldest=2', '--skip=1'), ('--max-count=2', '--max-count-oldest=3'),
                 ('--max-count-oldest=2', '--max-count=3'), ('-2', '--max-count-oldest=3')):
        yield step('format-patch', '-o', 'missing', *args)


def mail_tip_order(r):
    walk_series(r)
    tips = ('HEAD~4', 'HEAD', 'HEAD~3', 'HEAD~4')
    for mode in ('--no-walk', '--no-walk=sorted', '--no-walk=unsorted'):
        for args in ((), ('--reverse',), ('--cover-letter',), ('--skip=1',), ('--grep=odd',), ('--topo-order',)):
            yield step('format-patch', '--stdout', mode, *args, *tips)
    yield step('format-patch', '--no-walk=unsorted', '--numbered-files', '-o', 'tips', *tips)


def mail_tip_ranges(r):
    walk_series(r)
    for args in (('--no-walk', 'HEAD~3'), ('--no-walk', 'HEAD'), ('--no-walk', '--root'),
                 ('--no-walk', 'HEAD~4..HEAD'), ('HEAD~4..HEAD', '--no-walk'), ('--no-walk', '^HEAD~3', 'HEAD'),
                 ('--no-walk', 'HEAD~4', 'HEAD~2', 'HEAD', '--', 'p'), ('--no-walk', '--root', 'HEAD', '--', 'q')):
        yield step('format-patch', '--stdout', *args)


def mail_tip_switches(r):
    walk_series(r)
    for args in (('--no-walk', '-2'), ('-2', '--no-walk'), ('--no-walk', '--max-count=2'),
                 ('--no-walk', '--max-count-oldest=2'), ('--no-walk', '--do-walk', '--root'),
                 ('--no-walk=bad',), ('--no-walk', '--graph', '--root')):
        yield step('format-patch', '--stdout', *args, 'HEAD')
    yield step('format-patch', '--stdout', '--max-count-oldest=2', '--no-walk=unsorted', 'HEAD~3', 'HEAD', 'HEAD~1')


def search_series(r):
    for i in range(6):
        author = 'Rose' if i % 2 else 'Lily'
        committer = 'Elm' if i % 3 else 'Ash'
        r.env.update(GIT_COMMITTER_NAME=committer, GIT_COMMITTER_EMAIL=committer.lower() + '@example.org')
        r.write('f', f'{i}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', f'fix.{i}\n\n' + ('Red' if i % 2 else 'Blue'),
                f'--author={author} <{author.lower()}@example.org>')
    r.setup('notes', 'add', '-m', 'Silver', 'HEAD~1')
    r.setup('notes', '--ref=alt', 'add', '-m', 'Gold', 'HEAD~2')


def mail_identities(r):
    search_series(r)
    for args in (('--author=Rose',), ('--author', 'Lily'), ('--committer', 'Elm'), ('--committer=Ash',),
                 ('--author=^Rose',), ('--author=org>$',), ('--author=0000',), ('--author=Rose', '--committer=Elm'),
                 ('--author=Rose', '--author=Lily'), ('--author=Rose', '--author=missing', '--all-match'),
                 ('--author=Rose', '--grep=Red', '--committer=Ash')):
        yield step('format-patch', '--stdout', '--root', *args)


def mail_search_modes(r):
    search_series(r)
    for args in (('-i', '--grep=red'), ('--author', 'ROSE', '--regexp-ignore-case'), ('--author=ROSE',),
                 ('-E', '--grep=fix.[23]'), ('--extended-regexp', '--grep=Red|Blue'),
                 ('--grep=Red|Blue', '-E', '--basic-regexp'), ('--grep=fix.[23]', '-F'),
                 ('--fixed-strings', '--grep=fix.2'), ('-P', '--grep=fix.2'), ('--grep=^fix', '-F', '-E')):
        yield step('format-patch', '--stdout', '--root', *args)


def mail_search_logic(r):
    search_series(r)
    for args in (('--grep=Red', '--grep=fix.3', '--all-match'), ('--grep=Red', '--invert-grep'),
                 ('--grep=Red', '--grep=fix.3', '--all-match', '--invert-grep'),
                 ('--author=Rose', '--grep=Blue', '--invert-grep'), ('--author=Lily', '--invert-grep'),
                 ('--committer', 'Ash', '--grep=Red', '--grep=Blue', '--all-match'), ('--invert-grep',)):
        yield step('format-patch', '--stdout', '--root', *args)


def mail_search_limits(r):
    search_series(r)
    for args in (('--grep=red', '-i', '--reverse', '-2'), ('--author=Rose', '--skip=1', '-1'),
                 ('--author=Rose', '--max-count-oldest=2'), ('--committer=Elm', '--reverse', '--max-count-oldest=2'),
                 ('--author=Rose', '--cover-letter'), ('--author=Rose', '--no-walk', 'HEAD', 'HEAD~1')):
        yield step('format-patch', '--stdout', '--root', *args)
    yield step('format-patch', '-o', 'selected', '--root', '--author=Rose', '--committer=Elm')


def mail_search_operands(r):
    output_series(r)
    r.write('peer', b'keep\n')
    for args in (('--author',), ('--committer',), ('--grep-reflog',), ('--grep-reflog=value',),
                 ('--author', '--output=peer'), ('--committer', '--output=peer'), ('--author', '--no-signature', 'Test'),
                 ('--grep=change', '--no-all-match')):
        yield step('format-patch', '--stdout', '--root', *args)


def mail_search_notes(r):
    search_series(r)
    for args in (('--grep=Silver', '--notes'), ('--grep=Silver', '--notes', '--no-notes'),
                 ('--notes', '--grep=^Silver'), ('--notes', '--grep=Notes:'), ('--notes', '--grep=^....Silver'),
                 ('--notes', '--grep=Silver', '--invert-grep'), ('--notes', '--grep=Silver', '--author=Lily'),
                 ('--notes', '--grep=Silver', '--grep=Blue', '--all-match'),
                 ('--notes', '--grep=Silver', '--max-count-oldest=1'), ('--grep=Gold', '--notes=alt')):
        yield step('format-patch', '--stdout', '--root', *args)


def mail_note_sources(r):
    search_series(r)
    for args in (('--show-notes',), ('--standard-notes',), ('--show-notes-by-default',),
                 ('--notes', '--no-standard-notes'), ('--notes', '--notes=alt', '--no-standard-notes'),
                 ('--notes=alt', '--standard-notes'), ('--notes=alt', '--show-notes'),
                 ('--show-notes=alt', '--no-notes'), ('--no-notes', '--show-notes=alt'),
                 ('--grep=Silver', '--show-notes=alt'), ('--grep=Gold', '--show-notes=alt')):
        yield step('format-patch', '--stdout', '--root', *args)


def note_series(r):
    for i, message in enumerate(('plain', 'café topic\n\nRésumé', 'plain again')):
        r.write('f', f'{i}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', message, '--author=René <a@example.org>')
        r.setup('notes', 'add', '-m', 'crème\n\nété')
    r.setup('notes', '--ref=alt', 'add', '-m', 'mémo')


def mail_ascii_output(r):
    output_series(r)
    for label in ('ASCII', 'us-ascii', 'Us-Ascii'):
        yield step('format-patch', '--stdout', '--encoding=' + label, '-2', '--cover-letter', '-s')
        yield step('format-patch', '--stdout', '--encoding', label, '-1', '--inline=part')
    yield step('-c', 'i18n.logOutputEncoding=ASCII', 'format-patch', '-o', 'ascii', '-2')


def mail_western_output(r):
    output_series(r)
    r.write('f', b'new\n')
    r.setup('commit', '-qam', '“topic” — €\n\nRésumé', '--author=René <a@example.org>')
    r.setup('notes', 'add', '-m', '€ detail')
    for label in ('windows-1252', 'CP1252'):
        for flags in ((), ('--notes', '-s'), ('--no-encode-email-headers', '--from'), ('--notes', '--no-stat')):
            yield step('format-patch', '--stdout', '--encoding=' + label, '-2', *flags)
    yield step('-c', 'i18n.logOutputEncoding=windows-1252', 'format-patch', '--notes', '-2', '-o', 'western')
    yield step('format-patch', '--encoding=cp1252', '-2', '--numbered-files', '-o', 'numbers')


def mail_central_output(r):
    output_series(r)
    r.write('f', b'new\n')
    r.setup('commit', '-qam', 'Łódź topic\n\nŚroda', '--author=Łukasz <a@example.org>')
    r.setup('notes', 'add', '-m', 'Łódź')
    for label in ('ISO-8859-2', 'iso8859-2'):
        for flags in (('--notes',), ('--from', '-s'), ('--grep=topic',), ('--notes', '--grep=Łódź', '-F')):
            yield step('format-patch', '--stdout', '--encoding=' + label, '-2', *flags)
    yield step('format-patch', '--encoding=ISO-8859-2', '--notes', '--output=series', '-2')


def mail_encoded_source(r):
    output_series(r)
    head = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[0]
    for label, title, other in (('KOI8-R', 'Тема', 'windows-1251'), ('windows-1251', 'Тема', 'KOI8-R'),
                                ('windows-1252', '“€”—', 'CP1252'), ('ISO-8859-2', 'Łódź', 'iso8859-2')):
        raw = head + b'\nencoding ' + label.encode() + b'\n\n' + (title * 18 + ' topic\n').encode(label)
        oid = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip().decode()
        r.setup('notes', 'add', '-m', title, oid)
        for dest in (label, other, 'UTF-8'):
            yield step('format-patch', '--stdout', '--encoding=' + dest, '--notes', '--grep=topic', '-1', oid)
            yield step('format-patch', '--stdout', '--encoding=' + dest, '--attach=part', '-1', oid)


def mail_encoding_selection(r):
    output_series(r)
    r.write('f', b'wide\n')
    r.setup('commit', '-qam', 'change 雪', '--author=Wide <wide@example.org>')
    for label in ('ASCII', 'ISO-8859-1', 'windows-1252'):
        for flags in (('--grep=change 1',), ('--grep=雪', '--invert-grep'), ('--author=Test',),
                      ('--grep=change', '--skip=1', '--reverse'), ('--grep=missing',)):
            yield step('format-patch', '--stdout', '--root', '--encoding=' + label, *flags)
    yield step('format-patch', '--encoding=ASCII', '--root', '--grep=change', '--skip=1', '-o', 'selected')


def mail_encoding_oldest(r):
    output_series(r)
    r.setup('commit', '--allow-empty', '-qm', 'change 雪')
    r.setup('notes', 'add', '-m', 'match')
    r.setup('notes', 'add', '-m', 'match', 'HEAD^')
    for label in ('US-ASCII', 'windows-1251', 'ISO-8859-2'):
        for flags in (('--grep=change',), ('--notes', '--grep=match'), ('--author=Test', '--reverse')):
            yield step('format-patch', '--stdout', '--always', '--encoding=' + label, '--root',
                       '--max-count-oldest=1', *flags)


def mail_encoding_parts(r):
    output_series(r)
    r.write('f', '雪\n'.encode())
    r.setup('commit', '-qam', 'café')
    for label in ('latin1', 'ISO_8859-1', 'CP1252'):
        for flags in (('--inline=part',), ('--attach=part', '--no-stat'), ('--inline=part', '-s', '--from')):
            yield step('format-patch', '--stdout', '--encoding=' + label, '-2', *flags)
    yield step('format-patch', '--encoding=windows-1252', '--attach=part', '-2', '-o', 'parts')


def mail_encoding_headers(r):
    note_series(r)
    for label in ('UTF-8', 'latin1', 'windows-1252'):
        for flags in (('--to=one@example.org',), ('--cc=two@example.org', '--add-header=X: value'),
                      ('--notes', '--no-stat', '--to=one@example.org', '--cc=two@example.org')):
            yield step('format-patch', '--stdout', '--encoding=' + label, '-2', *flags)
    yield step('format-patch', '--stdout', '--cover-letter', '--to=one@example.org', '-2')
    yield step('format-patch', '--stdout', '--inline=part', '--to=one@example.org', '-2')


def mail_note_encoding(r):
    note_series(r)
    for label in ('ISO-8859-1', 'iso8859-1', 'latin1', 'UTF-8'):
        yield step('format-patch', '--stdout', '--encoding=' + label, '--notes', '--notes=alt', '-2')
    yield step('-c', 'i18n.logOutputEncoding=ISO-8859-1', 'format-patch', '--stdout', '--notes', '-1')
    yield step('-c', 'i18n.commitEncoding=ISO8859-1', 'format-patch', '--stdout', '--notes', '-1')


def mail_note_filter(r):
    note_series(r)
    for args in (('--grep=crème',), ('--grep=crème', '--invert-grep'), ('--grep=cr', '--max-count-oldest=1'),
                 ('--grep=crème', '--max-count-oldest=1'), ('--grep=cr', '--grep=topic', '--all-match'),
                 ('--notes=alt', '--grep=mémo'), ('--notes=alt', '--grep=mo', '--skip=1')):
        yield step('format-patch', '--stdout', '--encoding=ISO-8859-1', '--root', '--notes', *args)


def mail_note_fallback(r):
    note_series(r)
    r.setup('notes', '--ref=wide', 'add', '-m', '\u96ea')
    for args in (('--notes', '--notes=wide'), ('--notes=wide', '--notes=alt'),
                 ('--notes=alt', '--notes=wide', '--grep=\u96ea'), ('--notes=wide', '--notes=alt', '--grep=mémo')):
        yield step('format-patch', '--stdout', '--encoding=ISO-8859-1', '-1', *args)


def mail_encoding_files(r):
    note_series(r)
    yield step('format-patch', '--encoding=ISO-8859-1', '--notes', '-2', '-o', 'series')
    yield step('format-patch', '--encoding=latin1', '-s', '--numbered-files', '-2', '-o', 'numbered')
    yield step('format-patch', '--encoding=iso8859-1', '--notes', '-s', '--stdout', '-2')
    yield step('format-patch', '--encoding=latin1', '--notes', '--output=letters', '-2')


def mail_encoding_labels(r):
    note_series(r)
    for label in ('utf8', 'UTF8', 'utf-8', 'Utf-8'):
        yield step('format-patch', '--stdout', '--encoding=' + label, '--cover-letter', '-2')
    r.setup('commit', '--allow-empty', '-qm', 'é' * 60)
    yield step('format-patch', '--stdout', '--encoding=utf8', '--always', '-1')


def mail_note_separator(r):
    note_series(r)
    for args in ((), ('--no-stat',), ('-p', '--from'), ('--no-stat', '--no-signature'),
                 ('--inline=part', '-p'), ('--attach=part', '--no-stat', '--from')):
        yield step('format-patch', '--stdout', '--notes', '-2', *args)
    r.setup('notes', 'remove', 'HEAD')
    yield step('format-patch', '--stdout', '--notes', '-p', '-2')


def mail_note_empty(r):
    note_series(r)
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    r.setup('notes', 'add', '-m', 'detail')
    for args in ((), ('--no-stat',), ('--no-signature',), ('--inline=part',), ('--attach=part', '-p'),
                 ('--no-notes', '--inline=part'), ('--no-notes', '--inline=part', '--no-stat')):
        yield step('format-patch', '--stdout', '--always', '--notes', '-1', *args)


def raw_letter(r, message):
    # Keep whitespace and missing final newlines that commit normally removes.
    head = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[0]
    return r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=head + b'\n\n' + message).strip().decode()


def mail_subject_lines(r):
    output_series(r)
    for message in (b'\n\n  title\n\nBody', b'\tTitle\n\n\tindented', b'one  \ntwo\n \nbody',
                    b'one\r\ntwo\r\n\r\nbody\r\n', b'one\n\t\nbody'):
        oid = raw_letter(r, message)
        yield step('format-patch', '--stdout', '-1', oid)
        yield step('format-patch', '--stdout', '-1', '--cover-letter', '-s', oid)
    yield step('format-patch', '-1', '-o', 'letters', raw_letter(r, b'one\ntwo\n \nbody'))


def mail_body_blanks(r):
    output_series(r)
    for message in (b'title\n\n\n\n  body', b'title\n\n  \n\tbody', b'title\n\nbody   \n  \n\n',
                    b'title\n\nbody\n \nmore\n  ', b'title\n\nFrom body\n>From next\n\n'):
        oid = raw_letter(r, message)
        yield step('format-patch', '--stdout', '--pretty=mboxrd', '-1', oid)
        yield step('format-patch', '--stdout', '--no-stat', '-s', '-1', oid)


def mail_empty_titles(r):
    output_series(r)
    for message in (b'', b'\t \n\n'):
        oid = raw_letter(r, message)
        for flags in ((), ('-s',), ('--cover-letter', '-s'), ('--add-header=X: mail',),
                      ('--from=Other <other@example.org>', '-s'), ('--attach=part', '-s')):
            yield step('format-patch', '--stdout', '-1', oid, *flags)


def mail_signed_parts(r):
    output_series(r)
    for message in (b'title\n\n', b'title\n\n \n', b'title\n\n\nbody\n\n', b'title\n \nbody'):
        oid = raw_letter(r, message)
        for flags in (('--inline=part',), ('--attach=part', '--no-stat'),
                      ('--from=Other <other@example.org>', '--inline=part')):
            yield step('format-patch', '--stdout', '-1', '-s', oid, *flags)


def mail_signed_trailers(r):
    output_series(r)
    for body in (b'Key: value\n continuation', b'Key: value\n\tmore', b'Key: value\n# note',
                 b'Key: value\n\nConflicts:\n\tx', b'Key: value\n\n# end', b'Key: value\nother',
                 b'(cherry picked from commit abc)', b'foo://example.org'):
        oid = raw_letter(r, b'title\n\n' + body)
        yield step('format-patch', '--stdout', '-s', '-1', oid)


def mail_signoff_dedup(r):
    output_series(r)
    line = b'Signed-off-by: Test <test@example.org>'
    for tail in (b'  \n', b'\r\n', b'\n\n', b'\n\n# note', b'\n more', b'\nAcked-by: Other <o@example.org>',
                 b'\n\nNot final', b'\na\nb\nc\nd'):
        yield step('format-patch', '--stdout', '-s', '-1', raw_letter(r, b'title\n\n' + line + tail))
    for title in (line, b'one\n' + line):
        yield step('format-patch', '--stdout', '-s', '-1', raw_letter(r, title))


def mail_signoff_config(r):
    output_series(r)
    for body in (b'Key=value', b'Key: value\n; note', b'Signed-off-by: Test <test@example.org>'):
        oid = raw_letter(r, b'title\n\n' + body)
        yield step('-c', 'trailer.separators==', '-c', 'trailer.test.key=Key', '-c', 'core.commentChar=;',
                   'format-patch', '--stdout', '-s', '-1', oid)
        yield step('-c', 'format.signoff=true', '-c', 'trailer.test.cmd=echo unexpected',
                   'format-patch', '--stdout', '-1', oid)


def mail_signed_notes(r):
    output_series(r)
    for body in (b'\n', b'\n\nBody\n\n', b'Key: value\n more\n\n'):
        oid = raw_letter(r, b'title\n\n' + body)
        r.setup('notes', 'add', '-m', 'detail', oid)
        for flags in ((), ('--inline=part',), ('--no-stat',)):
            yield step('format-patch', '--stdout', '--notes', '-s', '-1', oid, *flags)


def mail_part_signoff(r):
    note_series(r)
    for args in ((), ('-p',), ('--from',), ('--notes',), ('--notes', '--no-stat'), ('--notes', '--from')):
        yield step('format-patch', '--stdout', '--inline=part', '-s', '-2', *args)


def mail_limit_errors(r):
    output_series(r)
    for flag in ('--skip', '--skip=bad', '--skip=2147483648', '--max-count=2147483648', '-2147483648',
                 '--max-count=bad', '--min-parents', '--max-parents', '--since', '--until', '--max-age'):
        yield step('format-patch', '-o', 'missing', flag)


def mail_skip_matches(r):
    walk_series(r)
    for args in (('--grep=odd', '--skip=1', '--max-count=2'), ('--skip=1', '--grep=odd', '-1', '--', 'p'),
                 ('--skip=1', '--root', '--', 'p'), ('--skip=1', '-1', '--base=HEAD~3'),
                 ('--skip=1', '-1', '--interdiff=HEAD~3'), ('--skip=3', '--grep=odd', '--root')):
        yield step('format-patch', '--stdout', *args)


def mail_cover_boundaries(r):
    walk_series(r)
    for args in (('--grep=odd', '--root'), ('--grep=even', '--root'), ('--skip=1', '--grep=odd', '-2'),
                 ('--skip=1', '--root', '--', 'p'), ('--grep=odd[35]', '-2'), ('--skip=1', '-2')):
        yield step('format-patch', '--stdout', '--cover-letter', *args)


def mail_reverse(r):
    walk_series(r)
    for args in (('-2', '--reverse'), ('-3', '--attach=x'), ('--grep=odd', '-2'), ('--grep=even', '--skip=1', '-2'),
                 ('--skip=2', '--cover-letter', '-2'), ('-3', '--cover-letter', '--interdiff=HEAD~3'),
                 ('-3', '--cover-letter', '--commit-list-format=modern'), ('-3', '--', 'p')):
        yield step('format-patch', '--stdout', '--reverse', *args)
    yield step('format-patch', '--reverse', '-3', '--cover-letter', '-o', 'letters')
    yield step('format-patch', '--reverse', '-3', '--skip=1', '--numbered-files', '-o', 'numbered')


def mail_dates(r):
    walk_series(r)
    for flag in ('--since', '--since-as-filter', '--after', '--before', '--until', '--max-age', '--min-age'):
        yield step('format-patch', '--stdout', '--root', flag, '1100000300')
        yield step('format-patch', '--stdout', '--root', flag + '=1100000300')
    yield step('format-patch', '--stdout', '--root', '--since=@1100000300', '--cover-letter')
    yield step('format-patch', '--stdout', '--root', '--before=@1100000300', '--skip=1', '-2')


def mail_skew(r):
    for i, offset in enumerate((0, 4, 1, 6)):
        r.env['GIT_COMMITTER_DATE'] = r.env['GIT_AUTHOR_DATE'] = f'{1100000000 + 100 * offset} +0000'
        r.write('f', f'{i}\n'.encode())
        r.setup('add', 'f')
        r.setup('commit', '-qm', f'edit {i}')
    # Only the filtering form walks past the older commit to find edit 1.
    for flag in ('--since', '--since-as-filter', '--after'):
        yield step('format-patch', '--stdout', '--root', flag, '1100000300')


def mail_parent_limits(r):
    output_series(r)
    for args in (('--max-parents=0',), ('--min-parents=1',), ('--merges',), ('--no-merges',),
                 ('--min-parents=2', '--no-min-parents'), ('--max-parents=0', '--no-max-parents'),
                 ('--max-parents=-1',), ('--min-parents=-1',)):
        yield step('format-patch', '--stdout', '--root', *args)


def mail_merge_selection(r):
    width_merge(r)
    for flags in (('-m',), ('-m', '--first-parent'), ('--dd',), ('-c',), ('--diff-merges=cc',),
                  ('--merges', '-m'), ('--no-max-parents', '-m', '--no-merges')):
        yield step('format-patch', '--stdout', '-1', *flags)
    yield step('format-patch', '--stdout', '-m', '--root', '--first-parent', '--cover-letter')


def mail_merge_modes(r):
    width_merge(r)
    for flags in ((), ('--first-parent',), ('--dd',), ('--diff-merges=first-parent',), ('--diff-merges', '1'),
                  ('--dd', '--no-diff-merges'), ('--diff-merges=none',), ('--diff-merges=off',),
                  ('--remerge-diff', '--dd'), ('--dd', '--diff-merges=separate')):
        yield step('format-patch', '--stdout', '--max-parents=2', '-1', *flags)


def mail_merge_separate(r):
    width_merge(r)
    r.setup('notes', 'add', '-m', 'detail')
    for flags in (('-m',), ('--diff-merges', 'separate'), ('--diff-merges=on',), ('--diff-merges=m', '--no-stat'),
                  ('-m', '--notes', '-s'), ('-m', '--first-parent'), ('-m', '--zero-commit', '--no-signature'),
                  ('-m', '--from=Other <other@example.org>', '--numbered', '--cc=one@example.org')):
        yield step('format-patch', '--stdout', '--no-max-parents', '-1', *flags)


def anchor_history(r):
    # The moved unique line in a selects an anchor; b separates patience from Myers.
    left = detection_commit(r, dict(a=b'one\ntwo\nthree\nanchor\nlast\n', b=b'a\na\na\nb\na\n', q=b'bad\n', z=b'old\n'))
    right = detection_commit(r, dict(a=b'right\n', b=b'other\n', q=b'other\n', z=b'right\n'))
    merge = detection_commit(r, dict(a=b'anchor\none\ntwo\nthree\nlast\n', b=b'b\na\na\na\na\n',
                                     q=b'bad \n', z=b'fine \n'), left, right)
    r.setup('reset', '--hard', merge)
    return merge, left


def anchor_options(r):
    merge, left = anchor_history(r)
    for flags in (('--anchored=anchor',), ('--anchored', 'anchor', '--diff-algorithm=patience'),
                  ('--anchored=anchor', '--patience'), ('--anchored=anchor', '--histogram'),
                  ('--anchored=anchor', '--histogram', '--anchored=b'),
                  ('--anchored=anchor', '--minimal', '--diff-algorithm=patience')):
        for fmt in ('--numstat', '-p', '--check'):
            yield step('diff-tree', *flags, fmt, left, merge)


def combined_anchors(r):
    merge, _ = anchor_history(r)
    for mode in ('-c', '--cc'):
        for flags in (('--anchored=anchor',), ('--anchored=anchor', '--anchored=b'),
                      ('--histogram', '--anchored', 'anchor')):
            for fmt in (('-p',), ('--stat', '-p'), ('--numstat',), ('-M', '--stat', '-p')):
                yield step('diff-tree', mode, *flags, *fmt, merge)


def stream_anchors(r):
    merge, left = anchor_history(r)
    for mode in ('--cc', '-c', '-m', '--dd'):
        for flags in (('-p',), ('--numstat',), ('--stat', '-p'), ('--raw', '-z'), ('-M', '--stat', '-p')):
            yield step('diff-tree', '--stdin', mode, '--anchored=anchor', *flags, data=requests(merge, left, merge))


def stage_anchors(r):
    stage_changes(r)
    for cmd in ('diff', 'diff-files'):
        for flags in (('--cc',), ('-c',), ('-p',), ('--stat',), ('--cc', '--raw'), ('--cc', '--stat', '-p'),
                      ('-p', '--ours')):
            yield step(cmd, '--anchored=ours', *flags)


def mail_merge_anchors(r):
    anchor_history(r)
    for mode in ('-c', '--diff-merges=cc'):
        for flags in ((), ('--no-stat',), ('--numstat',), ('--raw',), ('--inline=part',), ('--attach=part',),
                      ('-Gbad',), ('--diff-filter=M',), ('--reverse', '-2')):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, '--anchored=anchor', *flags)


def mail_merge_rotation(r):
    anchor_history(r)
    for mode in ('-c', '--diff-merges=cc'):
        for flags in (('--rotate-to=b',), ('--skip-to', 'q'), ('--rotate-to=missing',), ('--skip-to=zz',)):
            for fmt in (('--no-stat',), ('--numstat',), ('--raw',), ('--no-renames',)):
                yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, *flags, *fmt)


def mail_merge_ordered_search(r):
    anchor_history(r)
    for selection in ('-Sabsent', '-Gbad', '-C', '--diff-filter=M'):
        for flags in (('--rotate-to=b',), ('--skip-to=q',), ('--anchored=anchor', '--skip-to=b')):
            for fmt in (('--attach=part',), ('--reverse', '-2')):
                yield step('format-patch', '--stdout', '--no-max-parents', '-1', '--diff-merges=cc',
                           selection, *flags, *fmt)


def check_history(r):
    parent = detection_commit(r, {'dir/a': b'one\n', 'dir/b': b'bin\0\n', 'dir/c': b'old\n', 'dir/d': b'old\n',
                                  'dir/e': b'old\n', 'dir/f': b'bad\n', 'dir/g': b'one\n', 'dir/h': b'old\n',
                                  'dir/i': b'old\n'})
    tip = detection_commit(r, {'dir/a': b'one \n', 'dir/b': b'text \n', 'dir/c': b'bad \n\0\n',
                               'dir/d': b'bad \n\0\n', 'dir/e': b'new \n', 'dir/f': b'bad \nnew \n',
                               'dir/g': b'one\n\n', 'dir/h': b'<<< conflict\n', 'dir/i': b'new \n'}, parent)
    r.setup('reset', '--hard', tip)
    r.write('.gitattributes', b'dir/c diff\ndir/e -diff\ndir/h conflict-marker-size=3\ndir/i diff=bin\n')
    r.setup('config', 'diff.bin.binary', 'true')
    return parent, tip


def check_postimages(r):
    parent, tip = check_history(r)
    for path in ('dir/b', 'dir/c', 'dir/d', 'dir/e', 'dir/i'):
        for flags in ((), ('-a',), ('--exit-code',), ('-R',), ('--anchored=bad',)):
            yield step('diff-tree', '--check', *flags, parent, tip, '--', path)


def check_exact_lines(r):
    parent, tip = check_history(r)
    for path in ('dir/a', 'dir/f', 'dir'):
        for flag in ('-w', '--ignore-space-at-eol', '-Ibad', '--anchored=bad', '--ignore-blank-lines', '--patience'):
            yield step('diff-tree', '--check', '--exit-code', flag, parent, tip, '--', path)


def check_relative_paths(r):
    parent, tip = check_history(r)
    for cmd, *args in (('diff-tree', parent, tip), ('diff', parent, tip), ('diff-index', '--cached', parent),
                       ('diff-files',)):
        if cmd == 'diff-files':
            r.setup('read-tree', parent)
        for flags in ((), ('-w',), ('--line-prefix=|',), ('--color=always',), ('--anchored=one',)):
            yield step(cmd, '--check', '--exit-code', '--relative=dir', *flags, *args)


def check_stream_attributes(r):
    parent, tip = check_history(r)
    for flags in (('--relative=dir',), ('--anchored=bad',), ('--exit-code',), ('-a',), ('--line-prefix=|',)):
        for path in ('dir', 'dir/h', 'dir/b'):
            yield step('diff-tree', '--stdin', '--check', *flags, '--', path, data=requests(tip, parent, tip))


def mail_merge_combined(r):
    width_merge(r)
    r.setup('notes', 'add', '-m', 'detail')
    for mode in ('-c', '--diff-merges=cc', '--diff-merges=combined', '--diff-merges=dense-combined'):
        for flags in ((), ('--no-stat',), ('--notes', '-s'), ('--combined-all-paths',)):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, *flags)


def mail_merge_parts(r):
    width_merge(r)
    r.setup('notes', 'add', '-m', 'detail')
    for mode in ('-c', '--diff-merges=cc'):
        for flags in ((), ('--no-stat',), ('--summary',), ('--numstat',), ('--raw',), ('--notes', '-s'),
                      ('--from=Other <other@example.org>',), ('-Sabsent',), ('--combined-all-paths',)):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, '--attach=part', *flags)


def mail_merge_inline(r):
    _, left, right = width_merge(r)
    for tree in (left, 'HEAD'):
        oid = r.setup('commit-tree', tree + '^{tree}', '-p', left, '-p', right, '-p', left + '^',
                      '-m', 'octopus\n\nDetails').strip().decode()
        for flags in ((), ('--no-stat',), ('--shortstat',), ('--cover-letter',), ('--reverse', '-2')):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', '-c', '--inline=part', *flags, oid)


def mail_merge_files(r):
    width_merge(r)
    for n, mode in enumerate(('-m', '--dd', '--diff-merges=separate', '--no-diff-merges')):
        yield step('format-patch', '--no-max-parents', '-1', mode, '-o', 'series-' + str(n))
        yield step('format-patch', '--no-max-parents', '-2', mode, '--reverse', '--output=stream-' + str(n))
    yield step('format-patch', '--no-max-parents', '-1', '--dd', '--attach=part', '-o', 'attached')


def mail_merge_empty(r):
    _, left, right = width_merge(r)
    for other in (left, right):
        oid = r.setup('commit-tree', other + '^{tree}', '-p', left, '-p', right, '-m', 'join').strip().decode()
        for mode in ('-m', '--dd', '-c', '--diff-merges=cc'):
            yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, '--no-stat', oid)
    same = r.setup('commit-tree', left + '^{tree}', '-p', left, '-m', 'same').strip().decode()
    oid = r.setup('commit-tree', left + '^{tree}', '-p', left, '-p', same, '-m', 'both').strip().decode()
    for mode in ('-m', '-c', '--dd'):
        yield step('format-patch', '--stdout', '--no-max-parents', '-1', mode, oid)


def mail_merge_cover(r):
    _, left, right = width_merge(r)
    oid = r.setup('commit-tree', 'HEAD^{tree}', '-p', left, '-p', right, '-p', left + '^',
                  '-m', 'octopus').strip().decode()
    for mode in ('-m', '--dd', '--no-diff-merges', '-c'):
        yield step('format-patch', '--stdout', '--no-max-parents', '--cover-letter', '-1', mode, oid)
        yield step('format-patch', '--stdout', '--no-max-parents', '--cover-letter', '--root', '--merges', mode)


def mail_merge_config(r):
    width_merge(r)
    for value in ('first-parent', 'separate', 'c', 'cc', 'off', 'bad'):
        yield step('-c', 'log.diffMerges=' + value, 'format-patch', '--stdout', '--no-max-parents', '-1', '-m')
    r.setup('config', 'log.diffMerges', 'bad')
    yield step('format-patch', '--stdout', '-1')


def mail_merge_errors(r):
    width_merge(r)
    for flags in (('--diff-merges',), ('--diff-merges=bad',), ('--diff-merges', '--output=unexpected'),
                  ('--remerge-diff',), ('--diff-merges=r',), ('--combined-all-paths',)):
        yield step('format-patch', '--stdout', '-1', *flags)


def combined_labels(r):
    width_merge(r)
    for flag in ('--no-prefix', '--src-prefix=old/', '--dst-prefix=new/', '--diff-filter=A', '--diff-filter=M'):
        yield step('format-patch', '--stdout', '--no-max-parents', '-1', '-c', flag)
        yield step('diff-tree', '-c', '-p', flag, 'HEAD')


def mail_merge_walk(r):
    walk_series(r)
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    side = r.setup('commit-tree', tree, '-p', 'HEAD~3', '-m', 'side change').strip().decode()
    merge = r.setup('commit-tree', tree, '-p', 'HEAD', '-p', side, '-m', 'join').strip().decode()
    for flag in ('--date-order', '--author-date-order', '--topo-order', '--first-parent', '--no-merges', '--merges'):
        yield step('format-patch', '--stdout', flag, 'HEAD~3..' + merge)
    yield step('format-patch', '--stdout', '--exclude-first-parent-only', merge + '..' + side)


def mail_output_nested(r):
    output_series(r)
    yield step('format-patch', '-o', 'new/empty', 'HEAD..HEAD')
    yield step('format-patch', '-o', 'new/sub/patches/', '--cover-letter', '-v', '2', '--suffix=.mail', '-2')
    yield step('format-patch', '-o', 'new/sub/patches/', '--cover-letter', '-v', '2', '--suffix=.mail',
               '--signature-file=signature', '--inline=boundary', '-2')


def mail_output_config(r):
    output_series(r)
    r.setup('config', 'format.outputDirectory', 'nested/files')
    r.setup('config', 'format.signatureFile', 'signature')
    yield step('format-patch', '--start-number=4', '-2')
    yield step('format-patch', '--output=single', '-1')
    yield step('format-patch', '--stdout', '--no-signature', '-1')


def inline_colour(r):
    import struct
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/f', b'ripe\n')
    r.setup('-C', 'sub', 'add', 'f')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.write('fruit', b'old\n')
    r.write('.gitmodules', b'[submodule "sub"]\n path = sub\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'parent')
    edited = r.write('sub/f', b'foul\n')
    # As in look.racy-submodule, force the same racy edit even across a ctime tick.
    r.setup('-C', 'sub', 'config', 'core.trustctime', 'false')
    index = r.root/'sub/.git/index'
    sec, ns = struct.unpack_from('>II', index.read_bytes(), 20)
    stamp = sec * 10**9 + ns
    for path in (edited, index):
        os.utime(path, ns=(stamp, stamp))
    r.write('fruit', b'ripe\n')
    yield step('diff', '--submodule=diff', '--color-moved', '--color')
    yield step('diff', '--submodule=diff', '--src-prefix=old/', '--dst-prefix=new/')


def link_mail(r, action='edit', *, placeholder=False):
    r.write('target', b'keep this content\n')
    path = r.root / 'pointer'
    if action != 'add':
        path.symlink_to('target')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    if action == 'rename':
        path.rename(r.root / 'moved')
    elif action == 'copy':
        (r.root / 'second').symlink_to('target')
    else:
        path.unlink(missing_ok=True)
        path.symlink_to('missing')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'change pointer')
    if action == 'series':
        r.setup('mv', 'pointer', 'renamed')
        r.setup('commit', '-qm', 'rename pointer')
        r.setup('rm', '-q', 'renamed')
        r.setup('commit', '-qm', 'delete pointer')
    count = 3 if action == 'series' else 1
    mail = r.setup('format-patch', '--stdout', f'-{count}', '--find-copies-harder' if action == 'copy' else '-M')
    if action == 'copy':
        assert b'copy from pointer' in mail
    if placeholder:
        r.setup('config', 'core.symlinks', 'false')
        path.unlink(missing_ok=True)
    r.setup('reset', '-q', '--hard', f'HEAD~{count}')
    return mail


def am_link_series(r):
    yield step('am', data=link_mail(r, 'series'))


def am_link_copy(r):
    yield step('am', data=link_mail(r, 'copy'))


def am_link_occupied(r):
    mail = link_mail(r, 'rename')
    (r.root / 'moved').symlink_to('dangling')
    yield step('am', data=mail)
    yield step('am', '--abort')


def am_link_dirty(r):
    mail = link_mail(r)
    path = r.root / 'pointer'
    path.unlink()
    path.symlink_to('local-target')
    yield step('am', data=mail)
    path.unlink()
    path.symlink_to('target')
    yield step('am', '--retry')


def am_link_placeholder(r):
    yield step('am', data=link_mail(r, placeholder=True))
    yield step('ls-files', '-s', 'pointer')


def am_link_racy(r):
    r.setup('config', 'core.trustctime', 'false')
    r.setup('config', 'core.checkstat', 'minimal')
    mail = link_mail(r, placeholder=True)
    path = r.root / 'pointer'
    stamp = path.stat().st_mtime_ns
    path.write_bytes(b'edited')
    os.utime(path, ns=(stamp, stamp))
    os.utime(r.root / '.git/index', (1700000000,) * 2)
    yield step('am', data=mail)
    assert path.read_bytes() == b'edited' and r.setup('show', ':pointer') == b'target'
    assert b'size: 0\t' in r.setup('ls-files', '--debug', 'pointer')
    yield step('am', '--quit')


def apply_link_add(r):
    mail = link_mail(r, 'add', placeholder=True)
    yield step('apply', data=mail)
    (r.root / 'pointer').unlink()
    yield step('apply', '--index', data=mail)


def apply_link_missing(r):
    mail = link_mail(r, placeholder=True)
    (r.root / 'pointer').unlink()
    yield step('apply', '--index', '--check', data=mail)
    (r.root / 'pointer').unlink()
    yield step('apply', '--index', data=mail)


def apply_link_type(r):
    mail = link_mail(r)
    (r.root / 'pointer').unlink()
    r.write('pointer', b'target')
    r.setup('config', 'core.filemode', 'true')
    yield step('apply', data=mail)
    # Ignoring executable bits must not hide a changed file type in the index.
    r.setup('config', 'core.filemode', 'false')
    yield step('apply', '--index', data=mail)


def apply_link_move(r):
    mail = link_mail(r, 'rename')
    yield step('apply', data=mail)
    yield step('apply', '--cached', data=mail)


def apply_link_copy(r):
    yield step('apply', '--index', data=link_mail(r, 'copy'))


def apply_operands(r):
    r.write('empty', b'')
    yield step('am', 'empty')
    r.write('one', b'--- /dev/null\n+++ b/f\n@@ -0,0 +1 @@\n+one\n')
    r.write('two', b'--- a/f\n+++ b/f\n@@ -1 +1 @@\n-one\n+two\n')
    yield step('apply', '-v', 'one', 'two')
    yield step('apply', '--reject', '--3way', 'one')
    yield step('apply', '--check', '--cached', '--unsafe-paths', 'one')
    r.write('end', b'1\n')
    delta = b'--- a/end\n+++ b/end\n@@ -1 +1 @@\n-1\n+2\n'
    yield step('apply', '--ignore-space-change', '--inaccurate-eof', data=delta)
    yield step('apply', '--check', '--ignore-whitespace', '--no-ignore-whitespace', data=delta)
    stamp = b'\t2020-01-01 00:00:00 +0000\n'
    yield step('apply', '-v', data=b'--- /dev/null\n+++ b/a\tb' + stamp + b'@@ -0,0 +1 @@\n+new\n')
    header = b'diff --git a/name b/name\nnew file mode 100644\nindex 0000000..7898192\nGIT binary patch\n'
    (r.root/'link').symlink_to('absent')
    yield step('apply', data=b'diff --git a/link b/moved\nsimilarity index 100%\nrename from link\nrename to moved\n'
               b'diff --git a/moved/f b/moved/f\ndeleted file mode 100644\nindex 1111111..0000000 100644\n')
    yield step('apply', data=header + b'bogus\n')
    yield step('apply', data=header + b'literal 1\n')
    yield step('apply', data=b'diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-two\n+three\n'
               b'diff --git a/f b/g\nsimilarity index 100%\ncopy from f\ncopy to g\n')


def diff_sources(r):
    r.write('a', b'base\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('b', b'base\n')
    r.setup('add', 'b')
    yield step('diff-index', '-C', '--find-copies-harder', 'HEAD')
    r.setup('commit', '-qm', 'copy')
    tip = r.setup('rev-parse', 'HEAD')
    for flag in ('--quiet', '--exit-code'):
        yield step('diff-tree', flag, '--stdin', data=tip)
    (r.root/'a').unlink()
    yield step('diff-files', '-R', '-C', '--find-copies-harder')
    r.write('b', b'long\n' * 80)
    yield step('diff', '--stat', '--stat-count=1')
    r.setup('commit', '-qam', 'rewrite')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--bare', '--no-local', '--filter=blob:none', '.', '../filtered')
    r.setup('-C', '../filtered', 'remote', 'set-url', 'origin', '../repo')
    yield step('-C', '../filtered', 'diff', '--break-rewrites', '--raw', '-M', 'HEAD^', 'HEAD')


def copy_images(r, before, after):
    for name, content in before.items():
        r.write(name, content)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sources')
    for name in before.keys() - after.keys():
        (r.root / name).unlink()
    for name, content in after.items():
        r.write(name, content)
    r.setup('add', '-A')


def diff_copy_exact(r):
    # The deleted path is free; the modified path already has a destination.
    copy_images(r, {'a': b'old\n', 'b': b'old\n'}, {'a': b'new\n', 'x': b'old\n', 'y': b'old\n'})
    yield step('diff', '--cached', '-C100%', '--name-status')
    yield step('diff', '--cached', '-C', '--summary', '--diff-filter=R')


def diff_copy_basename(r):
    copy_images(r, {'old/p': b'same\n', 'old/q': b'same\n'}, {'new/p': b'same\n', 'other/p': b'same\n'})
    yield step('diff', '--cached', '-C', '--raw')
    yield step('diff', '--cached', '-M', '--raw')


def diff_copy_rank(r):
    # A stronger copy must not consume a destination in the rename pass.
    common = b'content\n' * 20
    copy_images(r, {'a': common, 'b': common[:128]}, {'a': b'changed\n', 'x': common[:-8], 'y': common[:-8]})
    yield step('diff', '--cached', '-C', '--name-status')
    r.setup('commit', '-qm', 'targets')
    yield step('diff-tree', '-r', '-C', '--name-status', 'HEAD^', 'HEAD')
    yield step('diff', '-C', '--stat', '--summary', 'HEAD^', 'HEAD')


def diff_copy_shortcut(r):
    common = b'line\n' * 20
    copy_images(r, {'old/n': common[:80], 'b': common}, {'new/n': common[:-5]})
    # The unique basename shortcut is specific to rename-only detection.
    for flag in ('-C', '-M'):
        yield step('diff', '--cached', flag, '--name-status')
        yield step('diff', '--cached', flag, '-l1', '--name-status')


def diff_copy_degrade(r):
    common = b'line\n' * 20
    copy_images(r, {'a': common, 'b': common, 'c': b'unrelated\n'},
                {'a': common, 'b': b'changed\n', 'c': b'unrelated\n', 'x': common, 'y': common[:-5]})
    # The exact source stays selected, but only b is eligible for inexact reuse.
    for limit in ('-l1', '-l2', '-l0'):
        yield step('diff', '--cached', '-C', '-C', limit, '--name-status')
    yield step('diff', '--cached', '--find-copies-harder', '-l1', '--diff-filter=C', '--summary')


def diff_copy_skip(r):
    common = b'line\n' * 20
    copy_images(r, {'a': common, 'b': common[:-5], 'c': b'keep\n'},
                {'a': b'changed\n', 'b': b'changed\n', 'c': b'keep\n', 'x': common, 'y': common[:-10]})
    yield step('diff', '--cached', '-C', '-C', '-l1', '--name-status')
    yield step('diff', '--cached', '-C', '-l1', '--name-status')
    yield step('diff', '--cached', '-C100%', '-l1', '--name-status')


def diff_copy_reuse(r):
    common = b'line\n' * 20
    copy_images(r, {'a': common, 'b': common[:-5]}, {'x': common, 'y': common, 'z': common[:-20]})
    yield step('diff', '--cached', '-C', '--name-status')
    yield step('diff', '--cached', '-C', '-l1', '--raw')


def diff_copy_reverse(r):
    common = b'line\n' * 20
    copy_images(r, {'gone': common, 'keep': common, 'dir/other': common},
                {'keep': common, 'dir/other': common})
    r.write('keep', b'local change\n')
    yield step('diff', '--cached', '-R', '-C', '-C', '--name-status')
    yield step('diff-index', '--cached', '-R', '-C', '-C', '--name-status', 'HEAD', '--', 'gone', 'keep')
    yield step('diff', '-R', '--find-copies-harder', '--name-status', 'HEAD', '--', 'gone', 'keep')
    yield step('diff-index', '-R', '-C', '-C', '--name-status', 'HEAD')


def diff_copy_worktree(r):
    common = b'line\n' * 20
    original = common + b'original\n'
    copy_images(r, {'gone': common, 'keep': original}, {'keep': original})
    # Plumbing may report a stat-only modification, but a scored source needs an ID.
    path = r.write('keep', common[:-5])
    os.utime(path, (1700000000,) * 2)
    yield step('diff-index', '-R', '-C', '-C', 'HEAD', '--', 'gone', 'keep')
    yield step('diff-index', '-R', '-C', 'HEAD', '--', 'keep')
    path.write_bytes(common)
    os.utime(path, (1700000000,) * 2)
    yield step('diff-index', '-R', '-C', 'HEAD')
    r.write('fresh', b'staged\n')
    r.setup('add', 'fresh')
    r.write('fresh', common[:-5])
    yield step('diff-index', '-M', 'HEAD', '--', 'gone', 'fresh')
    yield step('diff-index', '-R', '-M', 'HEAD', '--', 'gone', 'fresh')


def diff_rename_empty(r):
    copy_images(r, {'old': b'', 'keep': b''}, {'new': b'', 'keep': b''})
    yield step('diff', '--cached', '-M', '--no-rename-empty', '--name-status')
    yield step('diff', '--cached', '-C', '-C', '--no-rename-empty', '--raw')
    yield step('diff', '--cached', '-C', '--no-rename-empty', '--rename-empty', '--summary')
    r.setup('commit', '-qm', 'move empty file')
    yield step('diff-tree', '-r', '-M', '--no-rename-empty', '--name-status', 'HEAD^', 'HEAD')
    r.write('left/old', b'')
    r.write('right/new', b'')
    yield step('diff', '--no-index', '-M', '--no-rename-empty', '--name-status', 'left', 'right')


def option_changes(r):
    r.write('a', b'one\nsame\nthree\n')
    r.write('long-name', b'before\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('a', b'first\nsame\nlast\n')
    r.write('long-name', b'after\n')


def diff_option_values(r):
    option_changes(r)
    yield step('diff', '--diff-algorithm', 'patience', '--anchored', 'same', '--diff-filter', 'M')
    yield step('diff', '--src-prefix', 'before/', '--dst-prefix', 'after/', '--line-prefix', 'row: ')
    yield step('diff', '--word-diff-regex', '[a-z]+', '--', 'a')
    yield step('diff', '--name-only', '--rotate-to', 'long-name')
    yield step('diff', '--name-only', '--skip-to', 'long-name')
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    yield step('diff', '--find-object', oid, '--name-only')


def diff_option_literals(r):
    option_changes(r)
    r.write('kept', b'unrelated output\n')
    for key in ('--line-prefix', '--src-prefix', '-S', '-G', '-I'):
        yield step('diff', key, '--output=kept', '--', 'a')
        assert (r.root / 'kept').read_bytes() == b'unrelated output\n'
    yield step('diff', '--output', 'actual', '--line-prefix', '>', '--', 'a')
    yield step('diff', '--', '--output=kept', '--line-prefix')


def diff_option_context(r):
    option_changes(r)
    for n in ('0', '1', '+1', '0x10', '1k'):
        yield step('diff', '-U0', '--inter-hunk-context', n, '--', 'a')
    for n in ('', '-0', '-1', 'bad', '4294967296'):
        yield step('diff', '--inter-hunk-context=' + n)
    for flag in ('--unified=', '--unified=+1', '-U-1', '--unified=x'):
        yield step('diff', flag)


def diff_option_stats(r):
    option_changes(r)
    yield step('diff', '--stat-width', '35', '--stat-name-width', '6', '--stat-graph-width', '3')
    for n in ('-1', '0', '1'):
        yield step('diff', '--stat-count', n, '--numstat')
        yield step('diff', '--stat=,,' + n)
    for flag in ('--stat=bad', '--stat=1,2,3,4', '--stat-width=bad', '--stat-name-width=x', '--stat-count=3a'):
        yield step('diff', flag)


def diff_option_markers(r):
    option_changes(r)
    r.write('a', b'first\0text\nsame\nlast\n')
    yield step('diff', '--text', '--output-indicator-new=>', '--output-indicator-old', '<', '--', 'a')
    yield step('diff', '--text', '--output-indicator-context=|', '--output-indicator-old=!', '--', 'a')
    for role in ('new', 'old', 'context'):
        yield step('diff', f'--output-indicator-{role}=xx')


def diff_option_missing(r):
    for flag in ('--diff-algorithm', '--stat-count', '--word-diff-regex', '--find-object', '--line-prefix',
                 '--inter-hunk-context', '--output', '--rotate-to', '--output-indicator-old', '-G', '-I', '-l'):
        yield step('diff', flag)
    yield step('diff', '--src-prefix', '--', 'a')


def diff_option_invalid(r):
    option_changes(r)
    for flag in ('--diff-algorithm=bad', '--diff-filter=MXq', '--color=bad', '--word-diff=bad', '-I[',
                 '--color-moved=bad', '--color-moved-ws=ignore-all-space,bad', '--ignore-submodules=bad',
                 '--color-moved-ws=ignore-all-space,allow-indentation-change', '--submodule=bad'):
        yield step('diff', flag)
    yield step('diff', '--cached', '-Q')
    yield step('diff', 'HEAD', '--unknown-diff-option')
    yield step('diff', '--unknown-diff-option=value')


def diff_raw_widths(r):
    option_changes(r)
    r.setup('config', 'core.abbrev', '11')
    for width in ('4294967304', '-4294967288'):
        yield step('diff', '--raw', '-p', '--abbrev=' + width)
    for flags in (('--no-abbrev',), ('--no-abbrev', '--abbrev=6'), ('--abbrev=6', '--no-abbrev'),
                  ('--no-abbrev', '--abbrev'), ('--no-abbrev', '--full-index')):
        yield step('diff', '--raw', '-p', *flags)
        yield step('diff-files', '--raw', '-p', *flags)
    r.setup('add', '.')
    yield step('diff-index', '--cached', '--raw', '-p', '--no-abbrev', 'HEAD')
    r.setup('commit', '-qm', 'changed')
    yield step('diff-tree', '--raw', '-p', '--no-abbrev', 'HEAD')


def diff_config_widths(r):
    option_changes(r)
    for width in ('False', 'OFF', 'no', '50', 'Auto', '0x0b'):
        yield step('-c', 'core.abbrev=' + width, 'diff', '--raw', '-p', '--no-abbrev')
    yield step('-c', 'core.abbrev=false', 'diff', '--raw', '-p', '--abbrev=5')


def stream_history(r):
    files = {'old': b'old\n' * 75, 'dir/src': b'keep\n', 'line\nbreak': b'x\n'}
    base = detection_commit(r, files)
    files['new'] = files.pop('old')
    files['copy'] = files['dir/src']
    files['line\nbreak'] = b'needle\n'
    moved = detection_commit(r, files, base)
    files.update(new=b'new\n' * 75, fresh=b'y\n')
    edited = detection_commit(r, files, moved)
    empty = detection_commit(r, files, edited)
    r.setup('reset', '--hard', empty)
    return base, moved, edited, empty


def requests(*lines):
    return ('\n'.join(lines) + '\n').encode()


def stream_edits(r):
    def record(text, *parents):
        return detection_commit(r, {'a.c': b'int f() {\n  ' + text + b'\n  y();\n}\n'}, *parents)

    base = record(b'x();')
    space = record(b'x();  ', base)
    clean = record(b'z();', base)
    dirty = record(b'z(); ', base)
    empty = record(b'x();', base)
    merge = record(b'u(); ', space, clean)
    return base, space, clean, dirty, empty, merge


def stream_checks(r):
    _, space, clean, dirty, empty, _ = stream_edits(r)
    for data in (requests(dirty, empty), requests(clean, 'literal', space), requests(space, clean)):
        for flags in ((), ('--exit-code',), ('--quiet',), ('-z', '--color=always'), ('--raw', '-p')):
            yield step('diff-tree', '--stdin', '--check', '--line-prefix=|', '--format=%s', *flags, data=data)


def stream_check_selection(r):
    _, space, clean, dirty, _, _ = stream_edits(r)
    for flags in (('-w',), ('-I.',), ('--ignore-matching-lines', 'z'), ('-Gz', '--pickaxe-all'),
                  ('-Gabsent', '--pickaxe-all'), ('-Sx', '--pickaxe-all')):
        for data in (requests(dirty, space, clean), requests(space, dirty, space)):
            yield step('diff-tree', '--stdin', '--check', '--exit-code', '--pretty=medium', *flags, data=data)


def stream_content_exit(r):
    _, space, clean, _, empty, _ = stream_edits(r)
    for flags in (('-p',), ('-s',), ('--quiet',), ('--raw',), ('--name-status',), ('--stat',),
                  ('--numstat',), ('--shortstat', '-p'), ('--stat', '-p'), ('--dirstat=lines',)):
        for data in (requests(clean, empty), requests(clean, space)):
            yield step('diff-tree', '--stdin', '--exit-code', '-w', '--format=%s', *flags, data=data)


def stream_space_filters(r):
    base, space, clean, _, _, _ = stream_edits(r)
    blank = detection_commit(r, {'a.c': b'int f() {\n  x();\n\n  y();\n}\n'}, base)
    for flag in ('-b', '--ignore-space-at-eol', '--ignore-cr-at-eol', '--ignore-all-space', '--ignore-blank-lines'):
        for output in ('--name-only', '-p', '--stat'):
            yield step('diff-tree', '--stdin', '--exit-code', flag, output, data=requests(clean, space, blank))


def stream_hunks(r):
    _, space, clean, _, _, merge = stream_edits(r)
    for flags in (('-U0',), ('--unified=1',), ('--inter-hunk-context', '2'), ('--function-context', '-U0'),
                  ('-W', '--no-function-context'), ('--minimal',), ('--patience',), ('--histogram',),
                  ('--diff-algorithm', 'myers'), ('--anchored', 'int'), ('--no-indent-heuristic',),
                  ('--output-indicator-new=X', '--output-indicator-old', 'O', '--output-indicator-context=.')):
        yield step('diff-tree', '--stdin', '-m', '-p', '--line-prefix=|', *flags, data=requests(space, merge, clean))


def stream_merge_filters(r):
    _, space, clean, _, _, merge = stream_edits(r)
    for mode in ('-c', '--cc'):
        for flags in (('--check', '--raw'), ('--check', '--stat', '-p'), ('-w', '-p'), ('-U0',),
                      ('--ignore-matching-lines=x', '-p'), ('-I.', '-s')):
            yield step('diff-tree', '--stdin', mode, '--format=%s', *flags, data=requests(clean, merge, space))


def stream_paint(r):
    _, space, clean, _, _, merge = stream_edits(r)
    for style in ('medium', 'oneline', 'raw', 'fuller', 'email', '%C(auto)%h', '%Cred%s%Creset'):
        for flags in (('--parents', '--abbrev-commit'), ('--stat', '-p', '--ws-error-highlight=all')):
            yield step('diff-tree', '--stdin', '-m', '--color=always', '--abbrev=6', '--format=' + style,
                       '--line-prefix=|', *flags, data=requests(merge, space, clean))


def stream_words(r):
    base, _, clean, dirty, _, merge = stream_edits(r)
    for flags in (('--word-diff',), ('--word-diff=porcelain',), ('--word-diff=porcelain', '--color=always'),
                  ('--word-diff-regex', '.'), ('--color-words',), ('--color-moved=plain', '--color=always')):
        yield step('diff-tree', '--stdin', '-m', '-p', '--line-prefix=|', *flags, data=requests(dirty, merge, clean))
        yield step('diff-tree', '-p', '--line-prefix=|', *flags, base, dirty)
        yield step('diff', '--line-prefix=|', *flags, base, dirty)


def stream_render_errors(r):
    _, left, _ = width_merge(r)
    for flag in ('--no-binary', '--no-check', '--no-parents', '--no-encoding', '--no-unified',
                 '--no-ignore-blank-lines', '--no-patience', '--no-histogram', '--no-minimal',
                 '--diff-algorithm=bad', '-I[', '--word-diff=bad'):
        yield step('diff-tree', '--stdin', flag, data=requests(left))


def stream_binary(r):
    # Compare stored blocks byte for byte; _patch_am also applies both compressed directions.
    r.setup('config', 'core.compression', '0')
    base, _, clean, _, _, _ = stream_edits(r)
    binary = detection_commit(r, {'a.c': b'new\0data\n'}, base)
    for flags in (('--binary',), ('--binary', '--no-binary'), ('-p', '-a'), ('--text', '--stat', '-p'),
                  ('--binary', '--full-index'), ('--binary', '--name-only'), ('--binary', '--color=always')):
        yield step('diff-tree', '--stdin', '--line-prefix=|', *flags, data=requests(binary, clean, binary))


def stream_stats(r):
    _, moved, edited, empty = stream_history(r)
    data = requests(moved, 'literal', edited, empty, moved)
    for flags in (('--stat',), ('--summary',), ('--shortstat',), ('--compact-summary',), ('--dirstat=files',),
                  ('--stat=33,10,1',), ('--raw', '--stat', '-p'), ('--numstat', '-z')):
        yield step('diff-tree', '--stdin', *flags, data=data)
        yield step('diff-tree', '--stdin', '--line-prefix=Q', *flags, data=data)
    yield step('diff-tree', '--line-prefix=Q', '--stat', moved)


def stream_tree_pairs(r):
    ids = stream_history(r)
    a, b, c = [r.setup('rev-parse', tip + '^{tree}').strip().decode() for tip in ids[:3]]
    data = requests(a + ' ' + b, 'literal', b + ' ' + c, c + ' ' + c, ids[1])
    for flags in (('--raw', '-z'), ('--name-status', '-z'), ('--numstat', '-z'), ('--summary', '-p'),
                  ('--stat', '--format=%s'), ('--raw', '--diff-filter=A'), ('-R', '--name-only')):
        yield step('diff-tree', '-r', '--stdin', '--line-prefix', 'Q', '-M', *flags, data=data)


def stream_detection(r):
    base, moved, edited, empty = stream_history(r)
    data = requests(moved, edited, empty, edited + ' ' + base)
    for flags in (('-M',), ('-C', '-C'), ('--find-copies-harder',), ('-B', '-M'), ('--no-renames',)):
        yield step('diff-tree', '--stdin', '--name-status', *flags, data=data)
        yield step('diff-tree', '--stdin', '--stat', '-p', *flags, data=data)
        yield step('diff-tree', '--stdin', '-r', '--raw', '-z', *flags, data=data)


def stream_limits(r):
    merge, left, right = limit_merge(r, 5, 3)
    for first, last in ((left, right), (right, left)):
        data = requests(merge + ' ' + first, 'literal', merge + ' ' + last)
        for flags in (('-M', '-l1', '--raw'), ('--find-renames', '-l', '3', '--stat'), ('-C', '-C', '-l2', '--summary')):
            yield step('diff-tree', '--stdin', '-r', *flags, data=data)


def stream_search(r):
    base, moved, edited, empty = stream_history(r)
    data = requests(moved, 'literal', edited, empty, base, moved)
    for flags in (('-S', 'needle'), ('-Gneedle', '--pickaxe-all'), ('-Sneedle', '--diff-filter=A*'),
                  ('--find-object', moved + ':copy'), ('--diff-filter', 'M*'), ('-Sabsent',), ('--diff-filter=R',)):
        yield step('diff-tree', '--stdin', '-r', '-M', '--raw', '--format=%s', *flags, data=data)
        yield step('diff-tree', '--stdin', '-M', '--stat', '--always', *flags, data=data)


def stream_subjects(r):
    base, moved, edited, empty = stream_history(r)
    data = requests(moved, 'literal', empty, base, edited)
    for flags in (('-s',), ('-p',), ('--stat', '-p'), ('--summary', '-p'), ('--name-status', '-z'),
                  ('--numstat', '-z', '-p'), ('--no-commit-id', '--name-only'), ('--diff-filter=D', '--stat')):
        yield step('diff-tree', '--stdin', '--format=%s', *flags, data=data)
        yield step('diff-tree', '--stdin', '--format=tformat:%s', '--always', '--line-prefix=Q', *flags, data=data)


def stream_exit(r):
    _, moved, edited, empty = stream_history(r)
    for data in (requests(moved, empty), requests(empty, 'literal', edited), requests(moved, edited, 'literal')):
        for flags in (('-s',), ('--stat',), ('--quiet', '--diff-filter=A'), ('-s', '--format=%s'), ('-Sneedle',)):
            yield step('diff-tree', '--stdin', '--exit-code', *flags, data=data)


def stream_separate(r):
    merge, left, right = width_merge(r)
    data = requests(merge, 'literal', left, right, merge)
    for flags in (('--raw',), ('--name-status', '-z'), ('--stat', '-p'), ('--numstat',), ('-s',),
                  ('--no-commit-id', '--name-only'), ('--line-prefix=Q', '--summary', '-p')):
        yield step('diff-tree', '--stdin', '-m', *flags, data=data)
        yield step('diff-tree', '--stdin', '-m', '--format=%s', *flags, data=data)


def stream_combined(r):
    merge, left, right = width_merge(r)
    trees = r.setup('rev-parse', left + '^{tree}', right + '^{tree}').decode().splitlines()
    data = requests(merge, 'literal', ' '.join(trees), left, merge)
    for mode in ('-c', '--cc'):
        for flags in ((), ('--raw', '-z'), ('--stat', '-p'), ('--numstat', '-p'), ('--name-status', '-z'),
                      ('--line-prefix=Q', '--raw', '-p'), ('-s',), ('--no-commit-id', '--name-only')):
            yield step('diff-tree', '--stdin', mode, *flags, data=data)
            yield step('diff-tree', '--stdin', mode, '--format=%s', *flags, data=data)


def stream_merge_search(r):
    merge, left, right = searched_merge(r)
    data = requests(merge, left + ' ' + merge + ' ' + right, 'literal', merge)
    for mode in ('-m', '-c', '--cc'):
        for flags in (('-Sneedle', '--stat'), ('-Gnew', '--pickaxe-all', '--stat', '-p'),
                      ('--raw', '--diff-filter=A'), ('--name-status', '-Sabsent'), ('--always', '-Sabsent', '-s')):
            yield step('diff-tree', '--stdin', mode, '--format=%s', *flags, data=data)


def stream_merge_copies(r):
    merge, left, right = copied_merge(r, unchanged=True)
    data = requests(merge, 'literal', merge + ' ' + right + ' ' + left)
    for mode in ('-c', '--cc'):
        for flags in (('--raw', '-z'), ('--stat', '-p'), ('--name-status', '--diff-filter=C'),
                      ('--line-prefix=Q', '--numstat', '-z')):
            yield step('diff-tree', '--stdin', mode, '-C', '-C', '--combined-all-paths', *flags, data=data)
    yield step('diff-tree', '--stdin', '-m', '--combined-all-paths', '--raw', data=data)


def stream_merge_advice(r):
    merge, left, right = limit_merge(r, 5, 3)
    for mode in ('-m', '-c'):
        for limit in ('-l1', '-l3'):
            yield step('diff-tree', '--stdin', mode, '-M', limit, '--stat', data=requests(merge))
            # The last parent in each request determines its limit, then the
            # stream retains the largest request value in either order.
            swapped = merge + ' ' + right + ' ' + left
            natural = merge + ' ' + left + ' ' + right
            for data in (requests(merge, swapped), requests(swapped, 'literal', natural)):
                yield step('diff-tree', '--stdin', mode, '-M', limit, '--raw', data=data)


def stream_merge_empty_side(r):
    left = detection_commit(r, {'a': b'left\n'})
    right = detection_commit(r, {'a': b'right\n'})
    merge = detection_commit(r, {'a': b'right\n'}, left, right)
    r.setup('reset', '--hard', merge)
    for order in ((left, right), (right, left)):
        data = requests(' '.join((merge, *order)))
        for mode in ('-m', '-c', '--cc'):
            for flags in (('--name-status', '--exit-code'), ('--always', '--format=%s', '--stat', '-p'),
                          ('--always', '--no-commit-id', '--name-only'), ('--always', '--raw', '--', 'absent')):
                yield step('diff-tree', '--stdin', mode, *flags, data=data)


def stream_octopus(r):
    def record(value, *parents):
        return detection_commit(r, {'a': value, 'dir/f': value}, *parents)

    a, b, c = (record(value) for value in (b'one\n', b'two\n', b'three\n'))
    merge = record(b'result\n', a, b, c)
    r.setup('reset', '--hard', merge)
    data = requests(merge, 'literal', ' '.join((a, c, b, merge)))
    for mode in ('-m', '-c', '--cc'):
        for flags in (('--raw',), ('--stat', '-p'), ('-r', '--name-only', '-z'), ('-s', '--format=%s')):
            yield step('diff-tree', '--stdin', mode, *flags, data=data)


def stream_parent_replacements(r):
    merge, left, right = width_merge(r)
    one = merge + ' ' + left
    two = left + ' ' + right + ' ' + merge
    data = requests(one, 'literal', right, merge, two, left, merge + ' ' + right, merge, left)
    for mode in ((), ('-m',), ('-c',), ('--cc',)):
        for flags in (('--name-status', '--format=%s'), ('-p', '--stat'), ('--always', '--raw', '-z')):
            yield step('diff-tree', '--stdin', *mode, *flags, data=data)
    # A later invocation must see the commit's original parents.
    yield step('diff-tree', '--stdin', '-c', '--name-status', data=requests(merge, left))


def stream_letters(r, messages):
    _, left, right = width_merge(r)
    header = r.setup('cat-file', 'commit', left).split(b'\n\n', 1)[0]
    ids = []
    for name, msg in messages:
        raw = header.replace(b'author Test ', b'author ' + name + b' ') + b'\n\n' + msg
        ids.append(r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip().decode())
    return requests(*ids, 'literal', right, ids[0])


def stream_mail_bodies(r):
    data = stream_letters(r, [(b'Test', b'one\n\nFrom here\n>From here\n>>>From last'),
                              (b'Test', b'two\n\nFromx line\nFrom\n From here\n\n\n'),
                              (b'Test', b'\n\nfirst  \n second\n \n\nbody  \n\n')])
    for style in ('email', 'mboxrd'):
        for flags in (('-s',), ('--name-only',), ('--stat', '-p'), ('--raw', '-z'), ('--quiet',)):
            yield step('diff-tree', '--stdin', '--pretty=' + style, '--line-prefix=|', *flags, data=data)


def stream_mail_headers(r):
    data = stream_letters(r, [(b'A. Example', b'title ' * 22 + b'\n\ntext'),
                              ('André'.encode(), 'café\nsecond line\n\nbody\n'.encode()),
                              (b'A, B', b'=? marker\n\nbody\n')])
    for style in ('email', 'mboxrd'):
        for flags in ((), ('--encode-email-headers',), ('--no-encode-email-headers',),
                      ('--encode-email-headers', '--no-encode-email-headers'), ('--date=short', '--parents')):
            yield step('diff-tree', '--stdin', '--format=' + style, '-s', *flags, data=data)


def stream_mail_encoding(r):
    data = stream_letters(r, [(b'Test', 'café\n\nbody\n'.encode()), (b'Test', 'subject\n\ncafé\n'.encode()),
                              ('André'.encode(), b'plain message\n')])
    for encoding in ('UTF-8', 'ISO-8859-1', 'windows-1252'):
        for flags in ((), ('--encode-email-headers',), ('--no-encode-email-headers', '--line-prefix=>')):
            yield step('diff-tree', '--stdin', '--encoding', encoding, '--pretty=email', '-s', *flags, data=data)


def stream_mail_empty(r):
    data = stream_letters(r, [(b'Test', b''), (b'Test', b'\n\n'), (b'Test', b'no trailing newline'),
                              (b'Test', b'title\n\nlast line without newline')])
    for flags in (('-s',), ('-s', '-z'), ('--stat',), ('--stat', '-p'), ('--name-status', '-z')):
        yield step('diff-tree', '--stdin', '--pretty=email', '--line-prefix=|', *flags, data=data)


def stream_mail_notes(r):
    merge, left, right = width_merge(r)
    r.setup('notes', 'add', '-m', 'side note', left)
    r.setup('notes', '--ref=extra', 'add', '-m', 'other note', merge)
    for notes in (('--notes',), ('--notes=extra',), ('--notes', '--notes=extra'), ('--notes', '--no-notes')):
        for flags in (('-s',), ('--stat', '-p'), ('--name-status', '-z')):
            yield step('diff-tree', '--stdin', '--pretty=mboxrd', '-m', *notes, *flags,
                       data=requests(left, merge, right, left))


def stream_mail_merges(r):
    merge, left, right = width_merge(r)
    data = requests(merge, left, 'literal', merge + ' ' + right, merge)
    for mode in ('-m', '-c', '--cc'):
        for flags in (('--parents', '--abbrev-commit', '--abbrev=6', '-s'), ('--raw', '-z'), ('--stat', '-p'),
                      ('--no-commit-id', '--always', '--stat'), ('--diff-filter=A', '--name-only')):
            yield step('diff-tree', '--stdin', mode, '--pretty=email', '--line-prefix=|', *flags, data=data)


def stream_mail_alias(r):
    r.setup('config', 'pretty.letter', 'mboxrd')
    data = stream_letters(r, [(b'Test', b'topic\n\nFrom text\n'), (b'Test', b'two\n\nx\tend\n')])
    for flags in (('--pretty=letter',), ('--pretty=email', '--format=%s'), ('--format=%s', '--pretty=letter'),
                  ('--format=letter', '--expand-tabs=4'), ('--pretty=email', '--no-expand-tabs')):
        yield step('diff-tree', '--stdin', '--name-status', *flags, data=data)


def stream_parent_ids(r):
    merge, left, right = width_merge(r)
    base = r.setup('rev-parse', 'HEAD~2').strip().decode()
    data = requests(base, left, merge, right, merge + ' ' + right, merge)
    for flags in ((), ('--abbrev=5',), ('--abbrev', '--abbrev-commit'), ('--abbrev=6', '--abbrev-commit', '-z')):
        for mode in ('-m', '-c', '--cc'):
            yield step('diff-tree', '--stdin', '--root', '--parents', '--name-status', mode, *flags, data=data)


def stream_parent_labels(r):
    merge, left, right = width_merge(r)
    data = requests(left, merge, left + ' ' + merge + ' ' + right, left, right)
    for fmt in ('oneline', 'medium', 'raw', '%m%h %p %s'):
        for flags in (('-m', '--stat'), ('--cc', '--raw'), ('-m', '--abbrev-commit', '--abbrev=6', '-s')):
            yield step('diff-tree', '--stdin', 'HEAD^..HEAD', '--parents', '--format=' + fmt, '--line-prefix=|',
                       *flags, data=data)


def stream_describe(r):
    merge, left, right = width_merge(r)
    r.setup('tag', '-a', 'v1', '-m', 'release', left)
    r.setup('tag', 'tip', merge)
    data = requests(left, 'literal', merge, right, merge + ' ' + right, merge)
    for fmt in ('%(describe)', '%h %(describe:tags)', '%s%+(describe:match=v*)', '%(describe:exclude=v*)',
                '%(describe:abbrev=5) %s', '%(describe:abbrev=0)', '%(describe) %(describe)', '%%(describe)'):
        yield step('diff-tree', '--stdin', '--format=' + fmt, '-m', '-s', data=data)
        yield step('diff-tree', '--stdin', '--format=' + fmt, '-c', '--name-only', '-z', data=data)


def stream_dates(r):
    merge, left, right = width_merge(r)
    data = requests(left, merge, right)
    for mode in ('short', 'raw', 'unix', 'iso', 'iso8601-strict', 'rfc2822', 'format:%Y.%m.%d', 'auto:short'):
        yield step('diff-tree', '--stdin', '-m', '-s', '--pretty=fuller', '--date=' + mode, data=data)
        yield step('diff-tree', '--stdin', '--date', mode, '--format=%ad%n%cd', '--name-only', data=data)
    yield step('diff-tree', '--stdin', '--date=short', '--date=unix', '--format=reference', '-s', data=data)


def stream_tabs(r):
    _, left, right = width_merge(r)
    header = r.setup('cat-file', 'commit', left).split(b'\n\n', 1)[0]
    raw = header + b'\n\nsubject\tline\n\nx\ttext\tend\n'
    oid = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip().decode()
    for flags in (('--expand-tabs',), ('--expand-tabs=2',), ('--expand-tabs=+4',), ('--no-expand-tabs',),
                  ('--expand-tabs=4', '--expand-tabs=0')):
        for fmt in ('medium', 'raw', '%B'):
            yield step('diff-tree', '--stdin', '--format=' + fmt, '-s', *flags, data=requests(oid, right, oid))


def stream_output_encoding(r):
    _, left, right = width_merge(r)
    header = r.setup('cat-file', 'commit', left).split(b'\n\n', 1)[0]
    raw = header + b'\nencoding ISO-8859-1\n\ncaf\xe9\n\nbody\n'
    oid = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip().decode()
    for encoding in ('none', 'UTF-8', 'ISO-8859-1', 'unsupported'):
        for fmt in ('raw', 'medium', 'reference', '%e %s%n%B'):
            yield step('diff-tree', '--stdin', '--encoding=' + encoding, '--format=' + fmt, '-s',
                       data=requests(oid, right, oid))
        yield step('diff-tree', '--stdin', '--encoding=UTF-8', '--encoding', encoding, '--format=%s',
                   '--stat', data=requests(oid, left))


def stream_display_errors(r):
    merge, left, _ = width_merge(r)
    data = requests('literal', left, merge)
    for flags in (('--date=bad',), ('--date=',), ('--date=format',), ('--date', 'bad', '--date=short'),
                  ('--expand-tabs=x',), ('--expand-tabs=-1',), ('--expand-tabs=2147483648',), ('--expand-tabs=',),
                  ('--date',), ('--encoding',), ('--date', '--stat')):
        yield step('diff-tree', '--stdin', '--format=%s', *flags, data=data)


def stream_pretty_styles(r):
    merge, left, right = width_merge(r)
    data = requests(left, 'literal', merge, right)
    for style in ('medium', 'short', 'full', 'fuller', 'raw', 'oneline', 'reference'):
        for flags in (('-s',), ('-m', '--name-only', '-z'), ('--cc', '--stat', '-p')):
            yield step('diff-tree', '--stdin', '--line-prefix=|', '--pretty=' + style, *flags, data=data)


def stream_pretty_separators(r):
    base, moved, edited, empty = stream_history(r)
    data = requests(empty, moved, 'literal', empty, edited, base, moved)
    for fmt in ('format:%s', 'format:%s%n', 'tformat:%s%n', '%B', '%b', '', 'format:'):
        for flags in (('-s',), ('--name-status', '-z'), ('--stat', '-p')):
            yield step('diff-tree', '--stdin', '--line-prefix=|', '--format=' + fmt, *flags, data=data)


def stream_pretty_widths(r):
    merge, left, right = width_merge(r)
    data = requests(left, merge, right)
    for flags in ((), ('--abbrev',), ('--abbrev=6',), ('--no-abbrev',)):
        for style in (('--oneline',), ('--pretty=oneline',), ('--abbrev-commit',), ('--format=%h %t %p',)):
            yield step('diff-tree', '--stdin', '-m', '--raw', *flags, *style, data=data)


def stream_pretty_parents(r):
    merge, left, right = width_merge(r)
    data = requests(left, merge + ' ' + right, merge, left + ' ' + merge + ' ' + right, left)
    for fmt in ('%m%h %p %s', '%H%n%T%n%P', 'oneline', 'medium'):
        for mode in ('-m', '-c', '--cc'):
            yield step('diff-tree', '--stdin', 'HEAD^..HEAD', '--abbrev=6', '--abbrev-commit', mode,
                       '--format=' + fmt, '--name-only', data=data)


def stream_pretty_notes(r):
    merge, left, right = width_merge(r)
    r.setup('notes', 'add', '-m', 'first', left)
    r.setup('notes', '--ref=more', 'add', '-m', 'second', merge)
    data = requests(left, right, merge, left)
    for flags in ((), ('--notes',), ('--no-notes',), ('--notes=more',), ('--notes', '--notes=more')):
        for fmt in ('%s%n%N', 'oneline', 'medium', 'raw'):
            yield step('diff-tree', '--stdin', '-m', '--format=' + fmt, '--line-prefix=|', '-s', *flags, data=data)


def stream_pretty_aliases(r):
    merge, left, right = width_merge(r)
    r.setup('config', 'pretty.label', 'format:%h %m%an%n%B')
    r.setup('config', 'pretty.link', 'label')
    r.write('.mailmap', b'Author <author@example.org> Test <test@example.org>\n')
    data = requests(left, merge, right)
    for fmt in ('label', 'link', '%an %ae %aN %aE', '%cn %ce %cN %cE', '%at %ct %aI', '%s%x00%P%x00%T'):
        yield step('diff-tree', '--stdin', '-m', '--format=' + fmt, '--name-only', '-z', data=data)
    for flags in (('--format=bad',), ('--format=bad', '--format=%s'), ('--pretty', '--format=%s'),
                  ('--format=%s', '--pretty'), ('--oneline', '--no-abbrev-commit', '--abbrev=5')):
        yield step('diff-tree', '--stdin', '-s', *flags, data=data)


def stream_pretty_encoding(r):
    _, left, right = width_merge(r)
    header = r.setup('cat-file', 'commit', left).split(b'\n\n', 1)[0]
    raw = header + b'\nencoding ISO-8859-1\n\ncaf\xe9\nsecond line\n\nbody\n'
    oid = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip().decode()
    for fmt in ('%s', '%e%n%B', '%f %s%n%b', 'short', 'medium', 'raw'):
        yield step('diff-tree', '--stdin', '--format=' + fmt, '--line-prefix=|', '-s', data=requests(oid, right, oid))


def stream_pretty_selection(r):
    merge, left, right = width_merge(r)
    data = requests(merge, left, right, merge)
    for fmt in ('format:%s', 'medium', 'oneline', ''):
        for flags in (('-m', '--always', '--no-commit-id'), ('--cc', '--diff-filter=A'),
                      ('-m', '-Sleft'), ('-m', '--always', '--diff-filter=D')):
            yield step('diff-tree', '--stdin', '--format=' + fmt, '--stat', '--line-prefix=|', *flags, data=data)


def stream_initial_commit(r):
    merge, left, right = width_merge(r)
    r.setup('tag', '-a', 'side', '-m', 'side', left)
    data = requests('literal', merge + ' ' + right, left, merge)
    for rev in ('HEAD', 'HEAD^', 'HEAD~2', 'side'):
        for flags in (('-m', '--raw', '--root'), ('-c', '--stat', '-p'), ('--cc', '--format=%s', '--name-status', '-z'),
                      ('--always', '--format=%s', '-s')):
            yield step('diff-tree', rev, '--stdin', *flags, data=data)


def stream_initial_pairs(r):
    base, moved, edited, empty = stream_history(r)
    trees = r.setup('rev-parse', 'HEAD~3^{tree}', 'HEAD^{tree}').decode().splitlines()
    data = requests('literal', ' '.join(trees), moved, edited, empty)
    for revs in ((base, edited), ('HEAD~3', 'HEAD'), tuple(trees), ('HEAD~3^{tree}', 'HEAD'), ('HEAD', '^HEAD~3')):
        for flags in (('-r', '-C', '-C', '--name-status', '-z'), ('--stat', '-p', '--line-prefix=X'),
                      ('--format=%s', '-Sneedle', '--raw')):
            yield step('diff-tree', '--stdin', *flags, *revs, data=data)


def stream_initial_ranges(r):
    merge, left, right = width_merge(r)
    data = requests('literal', left, right, merge)
    for rev in ('HEAD^..HEAD', 'HEAD^..', '..HEAD^', 'HEAD^@', 'HEAD^-2', 'HEAD^^!', 'HEAD^!',
                'HEAD...HEAD^', 'HEAD^2^{tree}..HEAD^{tree}'):
        yield step('diff-tree', '--stdin', '-m', '--raw', rev, data=data)
        yield step('diff-tree', '--stdin', '--format=%s', '--stat', rev, data=data)


def stream_initial_advice(r):
    merge, left, right = limit_merge(r, 5, 3)
    for data in (b'', b'literal\n', requests(right), requests(merge + ' ' + right), requests(merge + ' ' + left)):
        for limit in ('-l1', '-l3'):
            yield step('diff-tree', '--stdin', '-M', limit, '--stat', 'HEAD^', 'HEAD', data=data)


def stream_initial_exit(r):
    _, moved, edited, empty = stream_history(r)
    for data in (b'', b'literal\n', requests(empty), requests(moved), requests(edited, empty)):
        for flags in (('--quiet',), ('--exit-code', '--name-only'), ('--exit-code', '--stat', '--format=%s')):
            yield step('diff-tree', '--stdin', *flags, 'HEAD^', data=data)


def stream_initial_errors(r):
    merge, left, _ = width_merge(r)
    for args in (('missing',), ('missing', '--'), ('HEAD..missing',), ('HEAD^{tree}',), ('HEAD:a',),
                 ('HEAD:a', 'HEAD'), ('HEAD', 'HEAD:a'), ('--merge-base', 'HEAD', 'HEAD^')):
        yield step('diff-tree', '--stdin', '--name-status', *args, data=requests('literal', left, merge))


def stream_chunks(r):
    _, left, right = width_merge(r)
    for prefix in (b'literal\0tail\n', left.encode() + b'\0tail\n', b'x' * 998 + b'\n', b'x' * 999,
                   b'lit\0' + b'y' * 995, left.encode().ljust(999, b'x')):
        yield step('diff-tree', '--stdin', '--name-only', data=prefix + requests(right) + left.encode())


def stream_object_types(r):
    _, left, right = width_merge(r)
    r.setup('tag', '-a', 'side', '-m', 'side', right)
    tree, blob, tag = r.setup('rev-parse', 'HEAD^{tree}', 'HEAD:a', 'side').decode().splitlines()
    missing = 'a' * len(left)
    for parent in (tree, blob, tag, missing):
        yield step('diff-tree', '--stdin', '--name-only', data=requests('literal', left + ' ' + parent, right))
    for other in (left, blob, tag, missing):
        yield step('diff-tree', '--stdin', '--raw', data=requests(tree + ' ' + other, 'literal', right))


def stream_attributes(r):
    attr_sources(r)
    r.setup('commit', '-qm', 'copy')
    r.write('a.txt', b'first\n')
    r.write('b.txt', b'second\n')
    r.setup('commit', '-qam', 'edit')
    base, copied, edited = r.setup('rev-list', '--reverse', 'HEAD').decode().splitlines()
    data = requests(copied, 'literal', edited, base, copied)
    for path in (':(attr:selected)', ':(attr:-selected)', ':(attr:selected)copy.txt', ':(attr:builtin_objectmode=100644)'):
        yield step('diff-tree', '--stdin', '-r', '--root', '--name-only', '--', path, data=data)
        yield step('diff-tree', '--stdin', '-r', '-C', '-C', '--name-status', '--', path, data=data)
        yield step('diff-tree', '--stdin', '--stat', '--format=%s', '--', path, data=data)


def pair_batches(r):
    r.setup('config', 'core.abbrev', '9')
    base = detection_commit(r, {'old': b'keep\n', 'gone': b'delete\n', 'b\nx': b'base\n', 'f': b'one two\ntail\n'})
    first = detection_commit(r, {'new': b'keep\n', 'added': b'add\n', 'b\nx': b'base  \n', 'f': b'one xxx \ntail\n'}, base)
    last = detection_commit(r, {'new': b'keep\n', 'added': b'add\n', 'b\nx': b'base  \n', 'f': b'one end\ntail\n'}, first)
    r.setup('reset', '--hard', last)
    return (r.setup('diff-tree', '-r', '-z', '-M', base, first), r.setup('diff-tree', '-r', '-z', first, last))


def pair_candidates(r):
    old = detection_commit(r, {'d/old': b'x\n', 'f': b'y\n', 'g': b'g\n'})
    new = detection_commit(r, {'d/a': b'x\n', 'd/b': b'y\n', 'f': b'z\n', 'h': b'x\n'}, old)
    r.setup('reset', '--hard', new)
    r.write('order', b'h\nf\n')
    return (r.setup('diff-tree', '-r', '-z', '--no-renames', old, new),
            r.setup('diff-tree', '-r', '-z', '--no-renames', new, old))


def pair_detection(r):
    a, b = pair_candidates(r)
    for flags in (('-M',), ('--find-copies',), ('-C', '-C'), ('-C', '--find-copies-harder'),
                  ('--find-renames=90%',), ('-M100%',), ('-C', '--no-renames'), ('-R', '-M'), ('-R', '-C')):
        yield step('diff-pairs', '-z', '--raw', '-p', *flags, data=b + b'\0' + a)


def pair_relative(r):
    a, b = pair_candidates(r)
    for mode in ('--name-status', '--numstat', '-p'):
        for prefix in ('d', 'd/', 'missing'):
            yield step('diff-pairs', '-z', mode, '-C', '--relative=' + prefix, '--exit-code', data=a + b'\0' + b)


def pair_order(r):
    a, b = pair_batches(r)
    r.write('order', b'new\ngone\n')
    for flags in (('-Oorder',), ('-O', 'order'), ('--rotate-to=f',), ('--rotate-to', 'c'), ('--skip-to', 'f'),
                  ('--skip-to=zz',), ('-Oorder', '--skip-to=f'), ('--rotate-to=f', '--line-prefix=|')):
        yield step('diff-pairs', '-z', '--patch-with-raw', *flags, data=a + b'\0' + b)


def pair_order_filters(r):
    a, b = pair_candidates(r)
    for flags in (('--skip-to=h', '--diff-filter=M*'), ('--skip-to=g', '--diff-filter=A*'),
                  ('--rotate-to=f', '--diff-filter=AD'), ('--skip-to=f', '-Sg', '--pickaxe-all'),
                  ('--skip-to=f', '-Sx', '--pickaxe-all'), ('--rotate-to=f', '-Gy'),
                  ('--skip-to=g', '--find-object', 'HEAD:h'), ('-Oorder', '--skip-to=f', '-Gx')):
        yield step('diff-pairs', '-z', '--exit-code', '--name-status', *flags, data=b + b'\0' + a)


def pair_copy_order(r):
    a, _ = pair_candidates(r)
    for flags in (('-Oorder',), ('--rotate-to=f',), ('--skip-to=f',), ('--rotate-to=h', '--diff-filter=R'),
                  ('-Oorder', '--diff-filter=C'), ('--skip-to=f', '--diff-filter=R'), ('-Oorder', '--summary')):
        yield step('diff-pairs', '-z', '-C', '--raw', '-p', *flags, data=a)


def shared_copy_destinations(r):
    text = b'keep line\n' * 60
    old = detection_commit(r, {'old': text})
    new = detection_commit(r, {'a': text + b'first\n', 'z': text + b'last\n'}, old)
    r.setup('reset', '--hard', new)
    r.write('order', b'z\n')
    return old, new


def pair_copy_search(r):
    old, new = shared_copy_destinations(r)
    raw = r.setup('diff-tree', '-r', '-z', '--no-renames', old, new)
    for flags in (('-Glast',), ('-Sfirst',), ('--find-object=HEAD:z',), ('-Glast', '--diff-filter=R'),
                  ('-Glast', '--diff-filter=C'), ('-Glast', '--pickaxe-all', '-Oorder'),
                  ('-Glast', '--pickaxe-all', '--diff-filter=C*'), ('-Slast', '--skip-to=a')):
        yield step('diff-pairs', '-z', '-C', '--name-status', '--exit-code', *flags, data=raw)


def diff_copy_selection(r):
    old, new = shared_copy_destinations(r)
    for command in (('diff-tree', '-r'), ('diff',), ('diff-index', '--cached')):
        revs = (old,) if command[0] == 'diff-index' else (old, new)
        for flags in (('-Glast',), ('-Slast',), ('-Oorder',), ('-Oorder', '--diff-filter=R'),
                      ('-Glast', '--pickaxe-all', '-Oorder', '--diff-filter=C')):
            yield step(*command, '-C', '--name-status', *flags, *revs)
    for command in (('diff-tree', '-r'), ('diff',)):
        yield step(*command, '-C', '--find-object=HEAD:z', '--name-status', old, new)


def pair_rewrites(r):
    one, two, three = (line * 160 for line in (b'one\n', b'two\n', b'three\n'))
    old = detection_commit(r, {'first': one, 'm': three, 'old': two})
    new = detection_commit(r, {'first': two, 'm': one, 'new': three}, old)
    raw = r.setup('diff-tree', '-r', '-z', '--no-renames', old, new)
    for flags in (('-M',), ('-C',), ('-B', '-M'), ('-B', '-C'), ('-R', '-B', '-M'),
                  ('--break-rewrites', '--find-renames', '--diff-filter=R')):
        yield step('diff-pairs', '-z', '--raw', '--summary', *flags, data=raw)


def pair_similarity(r):
    text = b''.join(b'line %03d\n' % i for i in range(40))
    old = detection_commit(r, {'old': text, 'empty': b''})
    new = detection_commit(r, {'new': text.replace(b'line 01', b'edit 01'), 'blank': b''}, old)
    raw = r.setup('diff-tree', '-r', '-z', '--no-renames', old, new)
    for flags in (('-M',), ('-M100%',), ('--find-renames=60%',), ('--find-renames=90%',),
                  ('-C', '--no-rename-empty'), ('-R', '-M', '--rename-empty')):
        yield step('diff-pairs', '-z', '--patch-with-raw', *flags, data=raw)


def pair_limits(r):
    old = detection_commit(r, {s: (s + '\n').encode() * 20 for s in 'abc'})
    new = detection_commit(r, {s: (s + '\n').encode() * 20 for s in 'def'}, old)
    large = r.setup('diff-tree', '-r', '-z', old, new)
    small = r.setup('diff-tree', '-r', '-z', old, new, '--', 'a', 'd')
    for mode in ('-M', '-C'):
        for data in (large, large + b'\0' + large, large + b'\0' + small, small + b'\0' + large, large + b'\0\0'):
            yield step('diff-pairs', '-z', mode, '-l', '1', '--name-status', data=data)


def pair_chunks(r):
    a, _ = pair_candidates(r)
    # The source and its destination straddle the internal streaming threshold.
    header, _, rest = a.partition(b'\0')
    path, _, rest = rest.partition(b'\0')
    first = header + b'\0' + path + b'\0'
    data = first + b''.join(header + b'\0pad/' + str(i).encode() + b'\0' for i in range(64)) + rest
    for flags in (('-M',), ('-C',), ('--skip-to=pad/9',), ('-Oorder',), ('-C', '--rotate-to=h')):
        yield step('diff-pairs', '-z', '--name-status', *flags, data=data + b'\0' + a)


def pair_stats(r):
    a, b = pair_batches(r)
    for flag in ('--stat', '--stat=25', '--numstat', '--shortstat', '--summary', '--compact-summary',
                 '--patch-with-stat', '--patch-with-raw', '--dirstat=lines'):
        yield step('diff-pairs', '-z', flag, data=a + b'\0' + b + b'\0' + a)


def pair_records(r):
    a, b = pair_batches(r)
    for flag in ('--raw', '--name-only', '--name-status', '--numstat', '--stat', '--patch-with-raw',
                 '--patch-with-stat', '--word-diff=porcelain', '--check', '-s'):
        yield step('diff-pairs', '-z', '--line-prefix', '|', flag, data=b'\0' + a + b'\0\0' + b)


def pair_hunks(r):
    a, b = pair_batches(r)
    for flags in (('-U0',), ('--diff-algorithm', 'histogram'), ('--minimal',), ('--patience',), ('-W',),
                  ('--inter-hunk-context', '1'), ('--anchored=one',), ('--no-indent-heuristic',),
                  ('--src-prefix', '--no-binary', '--dst-prefix', 'to/'), ('--output-indicator-new=X',),
                  ('--color=always',), ('--color-words',), ('--word-diff-regex', '.'), ('--binary',)):
        yield step('diff-pairs', '-z', *flags, data=a + b'\0' + b)


def pair_selection(r):
    a, b = pair_batches(r)
    for flags in (('--diff-filter', 'M', '--raw'), ('--diff-filter=A*', '--name-only'), ('--diff-filter=R', '--summary'),
                  ('-S', 'xxx', '--name-status'), ('-Sxxx', '--pickaxe-all', '--name-status'),
                  ('-Gbase', '--pickaxe-all', '--stat'), ('-Gend', '--raw'), ('--find-object', 'HEAD:f', '--name-only')):
        yield step('diff-pairs', '-z', '--exit-code', *flags, data=b + b'\0' + a + b'\0' + b)


def pair_results(r):
    a, b = pair_batches(r)
    yield step('diff-pairs', '-z', '--check', '-Gbase', '--pickaxe-all', data=a + b'\0' + b)
    for data in (a, a + b'\0', a + b'\0' + b, b + b'\0' + a + b'\0\0'):
        for flags in (('--quiet',), ('--exit-code',), ('--check', '--exit-code'), ('-w', '--exit-code'),
                      ('--exit-code', '-I.'), ('--exit-code', '--diff-filter=R', '--name-status')):
            yield step('diff-pairs', '-z', *flags, data=data)


def pair_reverse(r):
    a, b = pair_batches(r)
    for flag in ('--raw', '--name-status', '-p', '--stat', '--numstat'):
        yield step('diff-pairs', '-z', '-R', flag, data=a + b'\0' + b)


def pair_arguments(r):
    a, _ = pair_batches(r)
    for flags in (('--no-binary',), ('-r',), ('--bad-option',), ('--color=bad',), ('-I[',), ('--line-prefix',),
                  ('--', 'f'), ('f',), ('HEAD',), ('missing',), ('--',)):
        yield step('diff-pairs', '-z', *flags, data=a)
    yield step('diff-pairs', '--line-prefix', '-z', data=a)


def plumbing_usage(r):
    width_merge(r)
    for cmd in ('diff', 'diff-index', 'diff-files', 'diff-tree'):
        for flags in (('--no-binary',), ('--binary', '--no-binary', 'HEAD'), ('--bad-option', 'HEAD'),
                      ('--color=bad',), ('-I[',), ('--', '--no-binary')):
            yield step(cmd, *flags)
    yield step('diff', '--no-index', '--no-binary', 'a', 'z')
    yield step('format-patch', '--stdout', '--no-binary', '-1', 'HEAD^')


def plumbing_revisions(r):
    width_merge(r)
    for args in ((), ('--cached',), ('HEAD', 'HEAD'), ('HEAD..HEAD',), ('a',), ('--staged', 'HEAD'),
                 ('HEAD', 'a'), ('HEAD', '--', 'missing'), ('--cached', 'HEAD'), ('HEAD^!',), ('missing',),
                 ('missing', '--'), ('--line-prefix', '--no-binary', '-p', 'HEAD')):
        yield step('diff-index', *args)
    r.write('a', b'changed\n')
    for args in (('--word-diff', '-p'), ('--line-prefix', '--no-binary', '-p'),
                 ('HEAD',), ('HEAD', '--'), ('HEAD', 'a'), ('HEAD..HEAD',), ('HEAD^',), ('missing',),
                 ('missing', '--'), ('--', 'missing'), ('a',), ('a*',)):
        yield step('diff-files', *args)


def plumbing_edits(r):
    files = {name: (name + ' initial\n').encode() for name in ('a', 'b', 'd/c', 'd/e', 'z')}
    base = detection_commit(r, files)
    r.setup('reset', '--hard', base)
    r.write('a', b'staged\n')
    r.write('b', b'new\n')
    r.write('d/f', b'other\n')
    r.setup('add', '.')
    r.setup('rm', '-q', 'z')
    # These new contents coincide with other blobs, not with their own index slots.
    r.write('a', b'other\n')
    r.write('d/c', b'staged\n')
    (r.root / 'd/e').unlink()
    r.write('order', b'd\nb\n')


def stage_changes(r):
    base = detection_commit(r, {'a': b'before\n', 'f': b'base\n', 'z': b'end\n'})
    r.setup('reset', '--hard', base)
    zero = '0' * len(base)
    ids = [r.setup('hash-object', '-w', '--stdin', data=t).strip().decode()
           for t in (b'base\n', b'ours\n', b'theirs\n')]
    rows = ''.join(f'100644 {oid} {i}\tf\n' for i, oid in enumerate(ids, 1))
    r.setup('update-index', '--index-info', data=(f'0 {zero}\tf\n' + rows).encode())
    r.write('a', b'changed a\n')
    r.write('z', b'changed z\n')
    r.write('f', b'resolved\n')
    return *ids, zero


def stage_names(r):
    stage_changes(r)
    for command in ('diff-files', 'diff'):
        for flags in (['--base'], ['--theirs'], ['--ours', '-1'], ['-3', '--base'], ['--ours', '--theirs'],
                      ['--ours', '--cc'], ['-0'], ['-q', '-3']):
            yield step(command, '-p', *flags, '--', 'f')


def stage_counts(r):
    stage_changes(r)
    for command in ('diff-files', 'diff'):
        for flags in (['-n', '1'], ['-n3'], ['-02'], ['--max-count=0'], ['--max-count', '3'],
                      ['-n', '-1'], ['--max-count=-2'], ['-4'], ['-n', '2', '--base']):
            yield step(command, '--raw', '-R', *flags, '--', 'f')


def stage_arguments(r):
    stage_changes(r)
    for command in ('diff-files', 'diff'):
        for flags in (['-n'], ['-n', '--', 'f'], ['--max-count'], ['-n', 'bad'], ['--base', 'HEAD'],
                      ['--ours', '--cached'], ['-S', '--theirs'], ['--', '--ours']):
            yield step(command, *flags)
    yield step('diff', '-q', 'HEAD')
    yield step('diff', '--theirs', 'missing-revision')


def stage_objects(r):
    base, ours, theirs, zero = stage_changes(r)
    for stage, oid in (('-1', base), ('-2', ours), ('-3', theirs), ('-0', zero), ('-3', zero), ('-2', base)):
        yield step('diff-files', '--raw', stage, '--find-object=' + oid)
        yield step('diff', '-R', '--name-status', '--exit-code', stage, '--find-object=' + oid)
    for revision in ('HEAD:a', 'HEAD', ours):
        yield step('diff-files', '-p', '--find-object=' + revision)
        yield step('diff-index', '--raw', '--find-object=' + revision, 'HEAD')


def stage_search(r):
    stage_changes(r)
    for flag in ('-Gresolved', '-Sbase', '-Gours', '-Gabsent'):
        yield step('diff-files', '-1', '-p', flag)
        yield step('diff-files', '-R', '--raw', flag)
        yield step('diff', '-0', '--numstat', flag)
        yield step('diff-index', '--cached', '--name-status', '--exit-code', flag, 'HEAD')
    yield step('diff', '--ours', '-Sresolved', '--pickaxe-all', '--raw')


def stage_reverse(r):
    stage_changes(r)
    for fmt in ('--numstat', '--raw', '--patch-with-raw', '--name-status'):
        yield step('diff-files', '-1', '-R', fmt)
        yield step('diff', '--ours', '-R', fmt)
        yield step('diff-index', '-R', '--cached', fmt, 'HEAD')
    yield step('diff-files', '-2', '-C', '-R', '--raw')
    yield step('diff-files', '-2', '-C', '--raw')


def stage_rotation(r):
    stage_changes(r)
    for flag in ('--rotate-to=f', '--skip-to=f', '--rotate-to=a', '--skip-to=z'):
        yield step('diff-files', '-p', flag)
        yield step('diff-files', '-2', '--name-status', flag)
        yield step('diff-index', '--numstat', flag, 'HEAD')
        yield step('diff', '-p', '--stat', flag)


def stage_combined(r):
    stage_changes(r)
    for command in ('diff-files', 'diff'):
        for flag in ('--diff-filter=M', '--diff-filter=U*', '-Gabsent', '--find-object=HEAD'):
            yield step(command, '-p', '--exit-code', flag, '--', 'f')
            yield step(command, '--cc', '--raw', '-z', flag)
        yield step(command, '--patch-with-raw', '--line-prefix=|')
        yield step(command, '--cc', '--name-status', '--skip-to=z')


def stage_prefixes(r):
    stage_changes(r)
    for flags in (['-p'], ['-p', '--color=always'], ['--patch-with-raw'], ['-p', '--stat'],
                  ['--word-diff=porcelain', '-p'], ['-p', '-z']):
        yield step('diff-files', '--ours', '--line-prefix=|', *flags)
        yield step('diff', '--cached', '--line-prefix=|', *flags)


def stage_missing(r):
    base, ours, theirs, zero = stage_changes(r)
    (r.root / 'f').unlink()
    for flag in ['--find-object=' + oid for oid in (base, ours, theirs, zero)] + ['--rotate-to=f', '-Sbase']:
        yield step('diff-files', '--base', '--raw', flag)
        yield step('diff-files', '-p', flag)
        yield step('diff-index', '--name-status', '--exit-code', flag, 'HEAD')


def stage_destinations(r):
    _, ours, _, zero = stage_changes(r)
    for stage in ('-0', '-2'):
        yield step('diff-files', stage, '-C', '--raw')
        yield step('diff-files', stage, '-C', '-R', '--raw')
        for oid in (ours, zero, 'HEAD:a'):
            yield step('diff-files', stage, '-C', '-R', '--raw', '--find-object=' + oid)


def stage_one_sided(r):
    base, _, theirs, zero = stage_changes(r)
    r.setup('update-index', '--index-info', data=(
        f'0 {zero}\tf\n100644 {base} 1\tf\n100644 {theirs} 3\tf\n').encode())
    for command in ('diff-files', 'diff'):
        for stage in ('--base', '--ours', '--theirs', '-0'):
            yield step(command, '--cc', stage, '--name-status', '--', 'f')
            yield step(command, '--cc', stage, '-p', '--', 'f')


def stage_batches(r):
    base, _, _, _ = stage_changes(r)
    # More than one page of deletions before the first combined conflict.
    rows = ''.join(f'100644 {base}\tb{i:02}\n' for i in range(65))
    r.setup('update-index', '--index-info', data=rows.encode())
    for command in ('diff-files', 'diff'):
        for flags in (['-p'], ['--cc', '--name-only'], ['--cc', '--raw', '-z'], ['-p', '--line-prefix=|']):
            yield step(command, *flags)


def stage_unchanged(r):
    stage_changes(r)
    r.write('f', b'ours\n')
    for command in ('diff-files', 'diff'):
        for flags in (['--patch-with-raw'], ['-C', '--raw'], ['-Gours', '--raw'], ['-R', '--numstat']):
            yield step(command, '-2', *flags, '--', 'f')


def plumbing_objects(r):
    plumbing_edits(r)
    for cmd in (('diff-files',), ('diff-index', 'HEAD'), ('diff-index', '--cached', 'HEAD')):
        for obj in ('HEAD:a', ':a', ':d/f', 'HEAD:d/e', ':b', 'HEAD:z'):
            yield step(cmd[0], '--find-object', obj, '--exit-code', '--name-status', *cmd[1:])


def worktree_object_ids(r):
    plumbing_edits(r)
    for cmd in (('diff',), ('diff', 'HEAD'), ('diff-files',), ('diff-index', 'HEAD')):
        for flags in (('--find-object=:d/f', '-p'), ('--find-object=:a', '--raw', '-w'),
                      ('--find-object=:a', '--find-object=HEAD:a', '--numstat'),
                      ('--find-object=:d/f', '-R', '--raw', '-z')):
            yield step(cmd[0], *flags, *cmd[1:])


def stale_object_ids(r):
    plumbing_edits(r)
    os.utime(r.root / 'b', (1700000000,) * 2)
    null = '0' * len(r.setup('rev-parse', 'HEAD').strip())
    for obj in (':b', 'HEAD:b', null):
        for flags in (('-p',), ('--numstat',), ('--raw', '-w'), ('-R', '--name-only')):
            yield step('diff-index', '--find-object=' + obj, *flags, 'HEAD', '--', 'b')


def intent_object_ids(r):
    base = detection_commit(r, {'a': b'A\n', 'b': b'B\n'})
    r.setup('reset', '--hard', base)
    r.write('new', b'B\n')
    r.setup('add', '-N', 'new')
    for cmd in (('diff',), ('diff-files',), ('diff-index', 'HEAD')):
        for flags in (('--raw',), ('-M', '--raw', '-R'), ('--find-object=HEAD:b', '-p'),
                      ('--find-object=' + '0' * len(base), '--name-status'), ('-C', '-C', '--raw')):
            yield step(cmd[0], *flags, *cmd[1:])


def detected_object_ids(r):
    base = detection_commit(r, {'a': b'A\n', 'b': b'B\n'})
    r.setup('reset', '--hard', base)
    r.write('new', b'B\n')
    r.setup('add', '-N', 'new')
    (r.root / 'b').unlink()
    for cmd in (('diff',), ('diff-files',), ('diff-index', 'HEAD')):
        for flags in (('-M', '--raw'), ('-M', '-R', '-p'), ('--no-renames', '--raw'), ('-C', '--name-status')):
            yield step(cmd[0], '--find-object=HEAD:b', *flags, *cmd[1:])


def plumbing_object_errors(r):
    plumbing_edits(r)
    for cmd in (('diff-files',), ('diff-index', 'HEAD'), ('diff-index', '--cached', 'HEAD')):
        for flags in (('--find-object=missing',), ('--find-object', 'HEAD:a', '-Sx'),
                      ('--find-object=HEAD:a', '--pickaxe-all'), ('--find-object=HEAD:a', '-Gnew')):
            yield step(cmd[0], *flags, *cmd[1:])


def plumbing_rotation(r):
    plumbing_edits(r)
    for cmd in (('diff-files',), ('diff-index', 'HEAD'), ('diff-index', '--cached', 'HEAD')):
        for flags in (('--rotate-to=a',), ('--skip-to', 'd/c'), ('-Oorder', '--rotate-to=d/c'),
                      ('--skip-to=d/e', '--relative=d'), ('--rotate-to=absent',), ('--skip-to=zz',)):
            yield step(cmd[0], '--name-status', '-z', '--exit-code', *flags, *cmd[1:])


def rotation_selection(r):
    plumbing_edits(r)
    for cmd in (('diff', 'HEAD'), ('diff-files',), ('diff-index', 'HEAD')):
        for flags in (('--skip-to=b', '--diff-filter=D'), ('--rotate-to=b', '-Gabsent'),
                      ('--rotate-to=d/c', '-Gother'), ('--skip-to=a', '--find-object=HEAD:z'),
                      ('--skip-to=missing', '--find-object=HEAD')):
            yield step(cmd[0], '-p', *flags, *cmd[1:])


def ordered_history(r):
    a = detection_commit(r, {'a': b'A\n', 'b': b'B\n', 'd/f': b'F\n'})
    b = detection_commit(r, {'a': b'new\n', 'b': b'B\n', 'd/f': b'v\n', 'z': b'Z\n'}, a)
    c = detection_commit(r, {'a': b'new\n', 'b': b'r\n', 'd/f': b'F\n'}, b)
    r.setup('reset', '--hard', c)
    r.write('order', b'z\nd\n')
    trees = r.setup('rev-parse', 'HEAD~2^{tree}', 'HEAD^{tree}').decode().splitlines()
    return requests('literal', b, c, ' '.join(trees), b)


def tree_rotation(r):
    ordered_history(r)
    for revs in (('HEAD~',), ('HEAD~2', 'HEAD~')):
        for flags in (('--rotate-to', 'd/f'), ('--skip-to=d/f',), ('--rotate-to=b',),
                      ('--skip-to=a', '--diff-filter=A'), ('--skip-to=absent', '-Gmissing')):
            yield step('diff-tree', '-r', '--name-only', *flags, *revs)


def stream_rotation(r):
    data = ordered_history(r)
    for revs in ((), ('HEAD~',), ('HEAD~2', 'HEAD~')):
        for flags in (('--rotate-to=b',), ('--skip-to=c',), ('--skip-to=zz',), ('--rotate-to=d/f',),
                      ('--skip-to=d/f', '--diff-filter=A')):
            yield step('diff-tree', '-r', '--stdin', '--name-status', '-z', '--exit-code', *flags, *revs, data=data)


def stream_order_file(r):
    data = ordered_history(r)
    for revs in ((), ('HEAD~',), ('HEAD~2', 'HEAD~'), ('HEAD~2', 'HEAD~2')):
        for flags in (('-Oorder', '--raw'), ('-O', 'order', '--rotate-to=d/f', '--format=%s', '--name-only'),
                      ('-Oorder', '--skip-to=d/f', '--stat', '-p')):
            yield step('diff-tree', '-r', '--stdin', *flags, *revs, data=data)


def stream_relative_paths(r):
    data = ordered_history(r)
    for flags in (('--relative=d',), ('--relative=d/', '--rotate-to=d/f'), ('--relative=d', '--no-relative'),
                  ('--relative=missing',), ('--relative=d', '--skip-to=f')):
        for mode in ('--name-status', '-p'):
            yield step('diff-tree', '-r', '--stdin', mode, '--line-prefix=|', *flags, data=data)


def filtered_raw_ids(r):
    width_merge(r)
    r.write('a', b'edit\n')
    for cmd in (('diff-files',), ('diff-index', 'HEAD'), ('diff',), ('diff', '--no-index', 'a', 'z')):
        for flags in ((), ('-w',), ('-I', '--no-binary'), ('--ignore-space-at-eol', '-R', '-z'),
                      ('--exit-code',), ('--ignore-blank-lines',), ('-I.',)):
            yield step(cmd[0], '--raw', *flags, *cmd[1:])
    yield step('diff', 'z*')


def preview_prefixes(r):
    r.write('file', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.write('file', b'staged\n')
    r.setup('add', 'file')
    r.write('file', b'work\n')
    yield step('commit', '-avv', '--dry-run')
    yield step('status', '-vv')


def diff_stream_widths(r):
    option_changes(r)
    r.setup('config', 'core.abbrev', '9')
    r.setup('commit', '-qam', 'changed')
    head = r.setup('rev-parse', 'HEAD')
    raw = r.setup('diff-tree', '-z', '--no-commit-id', 'HEAD')
    for flag in ('--abbrev', '--abbrev=5', '--no-abbrev'):
        yield step('diff-tree', '--stdin', '--raw', flag, data=head + b'next\n' + head)
        yield step('diff-pairs', '-z', '--raw', '-p', flag, data=raw + b'\0' + raw)
        yield step('diff-tree', '--stdin', '-z', '--raw', '-p', flag, data=head + b'next\n' + head)
    trees = r.setup('rev-parse', 'HEAD^:', 'HEAD:').splitlines()
    yield step('diff-tree', '--stdin', '-p', '--full-index', data=b' '.join(trees) + b'\n')


def filesystem_widths(r):
    filesystem_pair(r)
    r.setup('config', 'core.abbrev', '9')
    for flag in ('--no-abbrev', '--abbrev=0', '--abbrev=5', '--full-index'):
        yield step('diff', '--no-index', '--raw', '-p', flag, 'left/a', 'right/a')


def diff_option_abbrev(r):
    option_changes(r)
    for value in ('', 'bad', '6tail', '-1', '999999999999999999999999999'):
        yield step('diff', '--raw', '--abbrev=' + value)


def diff_option_files(r):
    option_changes(r)
    yield step('diff', '--no-index', '-U0', '--inter-hunk-context', '2', 'a', 'long-name')
    yield step('diff', '--no-index', '--stat-width', '30', 'a', 'long-name')
    yield step('diff', '--no-index', '--inter-hunk-context=-1', 'a', 'long-name')


def apply_option_conflicts(r):
    for flags in (('--3way', '--reject'), ('--reject', '-3'), ('--ours',), ('--theirs',), ('--union',)):
        yield step('apply', *flags, 'missing')


def diff_pair_options(r):
    one, two = b'alpha\n' * 90, b'bravo\n' * 90
    r.write('a', one)
    r.write('b', two)
    for i in range(5):
        r.write(f'unchanged{i}', str(i).encode())
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('a', two)
    r.write('b', one)
    r.setup('add', '.')
    yield step('diff-index', '-B', '-M', '--cached', '--name-status', 'HEAD')
    yield step('diff', '--cached', '--name-only', '--rotate-to=b')
    yield step('diff', '--cached', '--name-only', '--skip-to=b')
    yield step('diff', '--cached', '--output', 'result', '--name-only')
    yield step('diff', '--cached', '--diff-filter=u')
    r.write('copy', one + b'extra\n')
    r.setup('add', 'copy')
    yield step('diff', '-l', '2', '-C', '-C', '--cached', '--name-status')
    yield step('diff', '--exit-code', '--unknown-diff-option')
    yield step('diff', '--no-such-option')
    yield step('diff', '-Q')
    r.setup('rm', '-qf', 'b')
    yield step('diff', '-D', '--cached', '--', 'b')
    r.write('pre', b'a\nb\nc\n')
    r.write('post', b'c\na\nb\n')
    yield step('diff', '--no-index', '--anchored=c', 'pre', 'post')


def sparse_diff_index(r):
    r.write('inside/a', b'keep\n')
    r.write('outside/a', b'a\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('outside/a', b'new content\n')
    r.setup('commit', '-qam', 'change outside')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    yield step('diff-index', '-R', 'HEAD~1', '--no-color', '--ignore-submodules=dirty', '-p', '--')


def patch_range(r):
    r.write('a', b'base\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('a', b'equivalent\n')
    r.setup('commit', '-qam', 'right equivalent')
    left = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD^', data=b'left equivalent\n').strip().decode()
    r.write('b', b'right\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'right only')
    yield step('format-patch', '-k', '--stdout', '--full-index', '--cherry-pick', '--right-only',
               '--default-prefix', '--no-renames', '--no-cover-letter', '--pretty=mboxrd',
               '--topo-order', '--no-base', left + '...HEAD')
    yield step('diff', '--merge-base', left, 'HEAD')
    yield step('diff-index', '--cached', '--merge-base', left)
    yield step('format-patch', '--stdout', 'HEAD~2..HEAD', '--', 'a')
    r.write('sig', b'custom signature\n')
    yield step('format-patch', '--stdout', '-1', '--signature-file=sig')
    r.write('b', b'one\ntwo\nthree\nfour\nfive\n')
    r.setup('commit', '-qam', 'context')
    r.write('b', b'one\ntwo\nchanged\nfour\nfive\n')
    r.setup('commit', '-qam', 'middle')
    yield step('format-patch', '--stdout', '-U1', '-1')
    yield step('format-patch', '--stdout', '--in-reply-to=<prev@example.com>', '-1')
    yield step('format-patch', '--stdout', '--commit-list-format=[%(count)/%(total)] %s (%an)', '-2')
    r.write('a', b'legacy\n')
    r.setup('add', 'a')
    r.setup('-c', 'i18n.commitEncoding=ISO8859-1', 'commit', '-qF', '-', data=b'caf\xe9\n\nbody\xe9\n')
    yield step('format-patch', '--encoding=UTF-8', '--stdout', '-1')
    yield step('format-patch', '--encoding=ISO8859-1', '--stdout', '-1')
    yield step('format-patch', '--encoding=ISO8859-1', '--stdout', '--cover-letter', '-2', 'HEAD^')


def converted_history(r):
    r.write('.gitattributes', b'*.one diff=one\n*.two diff=two\n*.bin -diff\n')
    for driver in ('one', 'two'):
        r.setup('config', f'diff.{driver}.textconv', f'echo {driver} >&2; echo {driver}; cat')
    for path in ('a.one', 'b.two', 'c.one', 'e.one', 'f.bin', 'g.one', 'h.one'):
        r.write(path, (path.encode() + b'\n') * 5)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for old, new in (('c.one', 'c.two'), ('e.one', 'e.bin'), ('f.bin', 'f.two'),
                     ('g.one', 'g.two'), ('h.one', 'h.txt')):
        r.setup('mv', old, new)
    for path in ('a.one', 'b.two', 'g.two'):
        r.write(path, (r.cwd / path).read_bytes() + b'hit \n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'changes')


def converted_moves(r):
    converted_history(r)
    for path in ('c.*', 'g.*', 'h.*'):
        for flags in (('-p',), ('-R', '-p'), ('--stat', '-p'), ('--numstat',), ('--no-textconv', '-p')):
            yield step('diff', '-M', *flags, 'HEAD^', 'HEAD', '--', path)


def converted_search(r):
    converted_history(r)
    for search in ('-Gone', '-Stwo', '-Ghit', '-Sabsent'):
        for form in ('--name-status', '--raw', '--numstat', '--check', '-p'):
            yield step('diff', '-M', search, form, 'HEAD^', 'HEAD', '--', 'c.*', 'g.*')


def converted_binary(r):
    converted_history(r)
    for path in ('e.*', 'f.*'):
        for flags in (('-Gone',), ('-Gtwo', '-a'), ('-Sone',), ('-Stwo',), ('--stat',), ('--no-textconv',)):
            yield step('diff', '-M', '-p', *flags, 'HEAD^', 'HEAD', '--', path)
            yield step('diff', '-M', '--numstat', *flags, 'HEAD^', 'HEAD', '--', path)


def converted_copies(r):
    converted_history(r)
    r.write('copy.two', (r.cwd / 'a.one').read_bytes())
    r.setup('add', 'copy.two')
    for flags in (('-p',), ('--name-status',), ('--numstat',), ('--stat', '-p')):
        for search in ((), ('-Gtwo',), ('-Sone',), ('-Gabsent',)):
            yield step('diff', '--cached', '-C', '-C', *flags, *search)


def converted_stats(r):
    converted_history(r)
    r.setup('config', 'diff.one.textconv', 'echo same; :')
    for form in ('--stat', '--shortstat', '--numstat', '--raw'):
        for flags in ((), ('--exit-code',), ('-w',)):
            yield step('diff', '-p', form, *flags, 'HEAD^', 'HEAD', '--', 'a.*')


def converted_records(r):
    converted_history(r)
    for flags in (('--exit-code',), ('-w',), ('-Ihit',), ('--no-textconv', '-w'), ('--no-ext-diff', '--exit-code')):
        for form in (('--raw', '-p'), ('--patch-with-raw', '-z'), ('--raw', '--stat', '-p')):
            yield step('diff', *form, *flags, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')


def converted_record_order(r):
    converted_history(r)
    r.write('order', b'b.*\n')
    for flags in (('-Oorder',), ('--skip-to=b.two',), ('--rotate-to=b.two',), ('--diff-filter=D',)):
        for search in ((), ('-Ghit',), ('-Shit', '--pickaxe-all'), ('-Gabsent',)):
            yield step('diff', '--raw', '-p', '-w', *flags, *search, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')


def converted_record_moves(r):
    converted_history(r)
    for path in ('c.*', 'e.*', 'f.*', 'g.*', 'h.*'):
        for flags in (('--exit-code',), ('-w', '-R'), ('-Gtwo', '-w'), ('-Stwo', '--exit-code')):
            yield step('diff', '-M', '--raw', '-p', *flags, 'HEAD^', 'HEAD', '--', path)


def converted_check(r):
    converted_history(r)
    for flags in ((), ('--exit-code',), ('-w',), ('-Ihit',), ('-Iabsent',), ('--no-textconv', '-w')):
        for search in ((), ('-Shit',), ('-Ghit', '--pickaxe-all')):
            yield step('diff', '--check', *flags, *search, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')


def converted_check_views(r):
    converted_history(r)
    for program in ('echo same; :', 'echo header; tr a-z A-Z <', 'echo header; cat'):
        r.setup('config', 'diff.one.textconv', 'echo probe >&2; ' + program)
        for flags in (('--exit-code',), ('-Ihit',), ('-IHIT',), ('-Ghit', '-w'), ('-GHIT', '-w'),
                      ('--stat', '-IHIT', '--exit-code'), ('--numstat', '-Ihit', '--exit-code')):
            yield step('diff', '--check', *flags, 'HEAD^', 'HEAD', '--', 'a.*')


def converted_filtered_stats(r):
    converted_history(r)
    r.setup('config', 'diff.one.textconv', 'echo probe >&2; tr a-z A-Z <')
    for form in (('--stat',), ('--numstat',), ('--shortstat',)):
        for output in (('--raw',), ('-p',), ('--raw', '-p')):
            for pattern in ('-Ihit', '-IHIT', '-Iabsent'):
                yield step('diff', '--exit-code', *form, *output, pattern, 'HEAD^', 'HEAD', '--', 'a.*')


def converted_record_index(r):
    converted_history(r)
    for command in (('diff', '--cached'), ('diff-index', '--cached', '--textconv'), ('diff-tree', '--textconv')):
        for flags in (('-w',), ('-Ihit',), ('-Ghit', '-w'), ('--no-textconv', '-w')):
            for form in (('--raw', '-p'), ('--check',)):
                yield step(*command, *form, *flags, 'HEAD^', *(['HEAD'] if command[0] == 'diff-tree' else []),
                           '--', 'a.*', 'b.*')


def converted_additions(r):
    converted_history(r)
    r.setup('config', 'diff.one.binary', 'true')
    r.write('add.one', b'hit\n')
    r.setup('add', 'add.one')
    for direction in ((), ('-R',)):
        for flags in (('-p',), ('--quiet',), ('--numstat',), ('-Ghit',), ('-Shit',),
                      ('--stat', '-p'), ('--no-textconv', '-Ghit')):
            yield step('diff', '--cached', *direction, *flags)


def converted_order(r):
    converted_history(r)
    r.write('order', b'b.*\n')
    for flags in (('-Oorder',), ('--rotate-to=b.two',), ('--skip-to=b.two',), ('--diff-filter=D',)):
        for search in (('-Ghit',), ('-Shit', '--pickaxe-all')):
            yield step('diff', '-p', *flags, *search, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')
            yield step('diff', '--name-only', *flags, *search, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')


def converted_probes(r):
    converted_history(r)
    for flags in (('--quiet',), ('--no-ext-diff', '--quiet'), ('-s', '--exit-code'),
                  ('--raw', '--exit-code'), ('--name-status', '-w'), ('-s',)):
        for search in ((), ('-Ghit',), ('-Shit', '--pickaxe-all')):
            yield step('diff', '-M', *flags, *search, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')
            yield step('diff', '-M', *flags, *search, 'HEAD^', 'HEAD', '--', 'g.*')


def converted_plumbing(r):
    converted_history(r)
    for command in (('diff-tree',), ('diff-index', '--cached'), ('diff', '--cached')):
        for flags in (('-p',), ('--check',), ('--name-status',), ('--stat', '-p')):
            for conversion in ('--textconv', '--no-textconv'):
                yield step(*command, conversion, '-M', '-Ghit', *flags, 'HEAD^',
                           *(['HEAD'] if command[0] == 'diff-tree' else []), '--', 'g.*')


def external_history(r, *, named=False, result=0, trusted=False):
    converted_history(r)
    r.write('inspect', b'''#!/bin/sh
printf '%s/%s:%s:%s:%s\\n' "$GIT_DIFF_PATH_COUNTER" "$GIT_DIFF_PATH_TOTAL" "$1" "$#" "$8" >&2
printf '%s\\n' "$1:$3:$4:$6:$7:$8:$9"
cat "$2" "$5"
exit ''' + str(result).encode() + b'\n')
    (r.cwd / 'inspect').chmod(0o755)
    r.setup('config', 'diff.one.command' if named else 'diff.external', './inspect')
    r.setup('config', 'diff.one.trustExitCode' if named else 'diff.trustExitCode', str(trusted).lower())


def external_moves(r):
    external_history(r)
    for flags in ((), ('-R',), ('--color=always',), ('--abbrev=4',), ('--full-index',), ('--line-prefix=|',)):
        for path in ('c.*', 'g.*', 'h.*'):
            yield step('diff', '-M', *flags, 'HEAD^', 'HEAD', '--', path)


def external_copies(r):
    external_history(r)
    for target in ('exact name', 'edited\tcopy'):
        r.write(target, (r.cwd / 'a.one').read_bytes() + (b'end\n' if target.startswith('edited') else b''))
    r.setup('add', 'exact name', 'edited\tcopy')
    for flags in ((), ('--raw', '-p'), ('--stat', '-p'), ('--summary', '-p'), ('--line-prefix=|',), ('--abbrev=5',)):
        for command in (('diff', '--cached'), ('diff-index', '--cached', '--ext-diff', '-p')):
            yield step(*command, '-C', '-C', *flags, 'HEAD')


def external_sections(r):
    external_history(r)
    for form in ('--stat', '--raw', '--numstat', '--shortstat', '--summary'):
        for flags in ((), ('-z',), ('--exit-code',), ('--line-prefix=|',)):
            yield step('diff', '-M', form, '-p', *flags, 'HEAD^', 'HEAD', '--', 'a.*', 'g.*')


def external_named(r):
    external_history(r, named=True)
    for flags in ((), ('--line-prefix=|',), ('--raw', '-p'), ('--stat', '-p'), ('--no-textconv', '--raw', '-p')):
        for paths in (('a.*', 'b.*'), ('c.*', 'g.*'), ('a.*', 'g.*', 'h.*')):
            yield step('diff', '-M', *flags, 'HEAD^', 'HEAD', '--', *paths)


def external_probes(r):
    external_history(r, trusted=True)
    for flags in (('--quiet',), ('-s', '--exit-code'), ('--raw', '--exit-code'), ('--name-only', '-w'),
                  ('--check', '--exit-code'), ('--no-textconv', '--name-status', '--exit-code')):
        for paths in (('a.*', 'b.*'), ('g.*',)):
            yield step('diff', '-M', *flags, 'HEAD^', 'HEAD', '--', *paths)


def external_results(r):
    external_history(r, result=1, trusted=True)
    for flags in (('--quiet',), ('-s', '--exit-code'), ('--raw', '--exit-code'), ('--name-status', '-w'),
                  ('--check', '--exit-code'), ('--no-textconv', '--quiet')):
        for paths in (('a.*', 'b.*'), ('g.*',)):
            yield step('diff', '-M', *flags, 'HEAD^', 'HEAD', '--', *paths)


def external_passes(r):
    external_history(r, named=True, trusted=True)
    for flags in (('--raw',), ('--raw', '--stat'), ('--stat',), ('--summary',)):
        for probe in (('--exit-code',), ('-w',), ('--no-textconv', '--exit-code')):
            yield step('diff', '-M', '-p', *flags, *probe, 'HEAD^', 'HEAD', '--', 'a.*', 'b.*')


def external_binary(r):
    external_history(r)
    data = b'bin\0ary\n' * 10
    r.write('dir/old name', data)
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'binary')
    r.setup('mv', 'dir/old name', 'dir/new\tname')
    r.write('dir/new\tname', data + b'added\n')
    r.setup('add', 'dir')
    for flags in (('-p',), ('--binary',), ('--abbrev=4',), ('--full-index',), ('--line-prefix=|',)):
        for direction in ((), ('-R',), ('--relative=dir',)):
            yield step('diff', '--cached', '-M', *flags, *direction)


def external_worktree(r):
    external_history(r, trusted=True)
    r.write('a.one', b'edited now\n')
    for named in (False, True):
        if named:
            r.setup('config', 'diff.one.command', './inspect')
            r.setup('config', 'diff.one.trustExitCode', 'true')
        for flags in (('-p',), ('--raw', '-p'), ('--stat', '-p'), ('--quiet',), ('--name-status', '-w'),
                      ('--raw', '--exit-code')):
            yield step('diff-files', '--ext-diff', *flags, '--', 'a.one')
            yield step('diff-index', '--ext-diff', *flags, 'HEAD', '--', 'a.one')


def external_staged(r):
    external_history(r, trusted=True)
    r.write('a.one', b'staged\n')
    r.setup('add', 'a.one')
    for flags in (('--quiet',), ('--raw', '--exit-code'), ('--name-status', '--exit-code'), ('-p', '--raw'),
                  ('-p', '--numstat'), ('--no-ext-diff', '--quiet')):
        yield step('diff', '--cached', *flags)
        yield step('diff-index', '--ext-diff', '--cached', *flags, 'HEAD')


def diff_drivers(r):
    r.write('.gitattributes', b'*.bin -diff\n')
    r.write('dir/file', b'old\n')
    (r.cwd / 'link.bin').symlink_to('dir/file')
    r.setup('add', '.')
    yield step('diff', '--cached', '--', 'link.bin')
    r.write('dir/file', b'changed\n')
    yield step('-C', 'dir', '-c', 'diff.external=echo "$GIT_PREFIX"; :', 'diff')
    yield step('-c', 'core.bigFileThreshold=4', 'diff', '--', 'dir/file')
    yield step('diff', '--inter-hunk-context=-1')


def combined_gitlink(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    ids = []
    for version in ('base', 'ours', 'theirs'):
        if version == 'theirs':
            r.setup('-C', 'sub', 'switch', '--detach', ids[0])
        r.write('sub/f', version.encode() + b'\n')
        r.setup('-C', 'sub', 'add', 'f')
        r.setup('-C', 'sub', 'commit', '-qm', version)
        ids.append(r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip())
    r.setup('update-index', '--index-info', data=b''.join(
        b'160000 ' + oid + b' ' + str(stage).encode() + b'\tsub\n' for stage, oid in enumerate(ids, 1)))
    yield step('diff', '--cc', '--raw')
    yield step('diff', '-c', '--raw', '-z')
    yield step('diff', '--cc', '--name-status')
    yield step('diff', '--raw')
    yield step('add', 'sub')


def diff_conflicts(r):
    r.write('source', b'base\n')
    r.setup('add', 'source')
    r.setup('commit', '-qm', 'base')
    base = r.setup('rev-parse', 'HEAD:source').strip()
    other = r.setup('hash-object', '-w', '--stdin', data=b'other\n').strip()
    r.setup('update-index', '--index-info', data=(
        b'0 ' + b'0' * len(base) + b'\tsource\n100644 ' + base + b' 2\tsource\n100644 ' + other +
        b' 3\tsource\n100644 ' + base + b'\tcopy\n'))
    for stage in ('-0', '-1', '-2', '-3'):
        yield step('diff-files', stage)
    yield step('diff-files', '--find-copies-harder', '--', 'source')
    yield step('diff-files', '--diff-filter=M', '--quiet')
    yield step('diff-index', '--cached', '--diff-filter=U', 'HEAD')
    yield step('diff-index', '--cached', '-C', '--name-status', 'HEAD')
    yield step('diff', '--name-only', '--diff-filter=U', '--', 'source', 'copy')
    r.setup('update-index', '--index-info', data=(
        b'100644 ' + base + b' 2\t.gitmodules\n100644 ' + other + b' 3\t.gitmodules\n160000 ' +
        r.setup('rev-parse', 'HEAD').strip() + b'\tchild\n'))
    r.write('.gitmodules', b'<<<<<<< HEAD\nbase\n=======\nother\n>>>>>>> topic\n')
    yield step('diff', '--cached', '--name-only', '--', 'child')
    (r.cwd / '.git/modules').mkdir(exist_ok=True)
    r.setup('clone', '-q', '--no-local', '--separate-git-dir=.git/modules/child', '.', 'child')
    yield step('diff', '--submodule', '--', '.gitmodules', 'child')


def format_link(r):
    r.write('file', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.setup('update-index', '--add', '--cacheinfo', '160000', r.setup('rev-parse', 'HEAD').strip().decode(), 'child')
    r.setup('commit', '-qm', 'add link\n\nFrom here')
    yield step('format-patch', '--stdout', '--ignore-submodules=dirty', '-1')
    yield step('format-patch', '--stdout', '--pretty=mboxrd', '-1')
    yield step('format-patch', '-oout', '-1')


def format_patch(r):
    for n in range(3):
        r.write('letter', b'common\n' + str(n).encode() + b'\n')
        r.setup('add', 'letter')
        r.setup('commit', '-qm', f'change {n}\n\ndescription {n}')
    yield step('format-patch', '--stdout', '--root')
    yield step('format-patch', '--stdout', '--no-stat', '--no-signature', '-1')
    yield step('format-patch', '-o', 'out', 'HEAD~2..HEAD')
    r.write('binary', b'abc\0def')
    r.setup('add', 'binary')
    r.setup('commit', '-qm', 'add binary')
    # git mv may reuse the old cached ctime when both operations land
    # within one second. Stage both sides from their actual worktree state.
    (r.cwd/'binary').rename(r.cwd/'moved')
    r.setup('add', '-A', '--', 'binary', 'moved')
    r.setup('commit', '-qm', 'move binary')
    yield step('format-patch', '-1', '--stdout', '--no-signature')
    yield step('diff', '--stat', '--numstat', 'HEAD^', 'HEAD')
    # Replace, rather than overwrite, so even coarse timestamps cannot
    # leave the old index entry looking clean after a same-size edit.
    r.write('replacement', b'abc\0xyz').replace(r.cwd/'moved')
    r.setup('add', 'moved')
    r.setup('commit', '-qm', 'edit without resizing')
    yield step('diff', '--stat', '--numstat', 'HEAD^', 'HEAD')
    (r.cwd/'moved').chmod(0o755)
    r.setup('rm', 'letter')
    r.setup('commit', '-qam', 'chmod binary and delete text')
    yield step('format-patch', '-1', '--stdout', '--no-signature')
    yield step('diff', '--stat', '--numstat', '-a', 'HEAD^', 'HEAD')


def mailinfo(r):
    data = (b'From user@example.com Mon Sep 17 00:00:00 2001\n'
            b'From: User Name <user@example.com>\nDate: Tue, 3 May 2022 10:20:30 +0000\n'
            b'Subject: Re: [list] [PATCH v2] subject\n continued\nMessage-ID: <id@host>\n\n'
            b'body\n\n---\n file | 1 +\ndiff --git a/file b/file\n')
    for opts in [[], ['-k'], ['-b', '-m']]:
        yield step('mailinfo', *opts, 'msg', 'patch', data=data)
    yield step('mailinfo', '--scissors', 'msg', 'patch', data=data.replace(
        b'body', b'comment\n----- >8 -----\nFrom: Other <o@host>\nSubject: different\n\ntext'))
    encoded = (b'From: =?UTF-8?Q?A_B?= <a@b>\nSubject: =?UTF-8?B?W1BBVENIXSB0aXRsZQ==?=\n'
               b'Content-Transfer-Encoding: quoted-printable\n\nfirst=20line\n---\n+one=3Dtwo\n')
    yield step('mailinfo', 'msg', 'patch', data=encoded)
    yield step('mailinfo', '--quoted-cr=strip', 'msg', 'patch', data=encoded.replace(b'line\n', b'line=0D\n'))
    yield step('mailinfo', 'msg', 'patch', data=(b'Content-Type: multipart/mixed; boundary="MiX"\n\n--MiX\n'
                                               b'Content-Type: text/plain\n\nbody\n---\n+patch\n--MiX--\n'))


def mailinfo_outputs(r):
    data = b'Subject: [PATCH] example\n\nbody\n---\n+patch\n'
    r.write('left/message', b'prior message').chmod(0o755)
    r.write('right/patch', b'prior patch')
    yield step('mailinfo', 'left/message', 'right/patch', data=data)
    yield step('mailinfo', 'left/message', 'right/patch', data=b'Subject: next\n\ntext only\n')


def mailinfo_empty(r):
    r.write('msg', b'old message')
    r.write('patch', b'old patch')
    yield step('mailinfo', 'msg', 'patch', data=b'')
    yield step('mailinfo', 'msg', 'patch', data=b' \t\r\n')


def mailinfo_discard(r):
    data = b'From: A <a@example.org>\nSubject: [PATCH] discard\n\nbody\n---\n+patch\n'
    yield step('mailinfo', '/dev/null', '/dev/null', data=data)
    yield step('mailinfo', '/dev/null', 'patch', data=data)
    yield step('mailinfo', 'message', '/dev/null', data=data)


def mailsplit_collision(r):
    letter = b'From abc Mon Sep 17 00:00:00 2001\nSubject: one\n\nbody\n'
    r.write('out/0002', b'prior letter')
    yield step('mailsplit', '-oout', data=letter * 2)
    yield step('mailsplit', '-oout/', '--', '-', data=letter)
    yield step('mailsplit', '-f2', '-oout', data=letter)


def mailsplit_missing(r):
    r.write('box', b'From abc Mon Sep 17 00:00:00 2001\nSubject: one\n\nbody\n')
    r.write('out/keep', b'prior')
    yield step('mailsplit', '-oout', 'box', 'absent')
    yield step('mailsplit', '-omissing', data=b'')
    yield step('mailsplit', '-omissing', 'box')
    r.write('empty', b'')
    yield step('mailsplit', 'empty', 'out')


def mailsplit_offsets(r):
    data = b'From abc Mon Sep 17 00:00:00 2001\nSubject: test\n\nbody\n'
    for i, offset in enumerate(('+8', ' 12', '42more', '', 'xyz', '-1', '-2')):
        r.write(f'd{i}/keep', b'keep')
        yield step('mailsplit', '-f' + offset, f'-od{i}', data=data)


def mailsplit_members(r):
    r.write('out/keep', b'keep')
    r.write('box/new/12', b'Subject: last\r\n\r\n>>From body\r\n')
    r.write('box/new/3', b'\nSubject: middle\n')
    r.write('box/new/.skip', b'hidden')
    r.write('box/cur/99', b'First\n')
    yield step('mailsplit', '--mboxrd', '-oout', 'box')
    r.write('broken/cur', b'not a directory')
    yield step('mailsplit', '-oout', './broken')
    yield step('mailsplit', '-oout', 'broken/cur/file')
    yield step('mailsplit', '-f3', '-oout', data=b'\fFrom abc Mon Sep 17 00:00:00 2001\n')


def mailsplit_numbering(r):
    r.write('out/keep', b'prior')
    data = b'From abc Mon Sep 17 00:00:00 2001\nSubject: one\n\nbody\n'
    for flags in ((), ('-d2', 'out'), ('-d10', 'out'), ('-oout', '-'), ('--bad',), ('a', 'b', 'out')):
        yield step('mailsplit', *flags, data=data)
    yield step('mailsplit', '-d+3', '-oout', data=data)
    yield step('mailsplit', '-d5more', '-f9', '-oout', data=data)


def mailsplit(r):
    r.write('messages/keep', b'')
    line = b'From ' + b'0'*40 + b' Mon Sep 17 00:00:00 2001\r\n'
    data = line + b'Subject: one\r\n\r\n>From one\r\n' + line + b'Subject: two\n\n>>From two\n'
    yield step('mailsplit', '-omessages', '--mboxrd', data=data)
    yield step('mailsplit', '-d5', '-f14', '--keep-cr', 'messages', data=data)
    yield step('mailsplit', '-b', '-f2', 'messages', data=b'Subject: bare\n\n' + data)
    r.write('maildir/new/10', b'New ten\n')
    r.write('maildir/new/2', b'New two\n')
    r.write('maildir/cur/9', b'Current\n')
    yield step('mailsplit', '-f3', '-omessages', 'maildir')


def apply_three(r):
    base = b'one\ntwo\nthree\nfour\nfive\nsix\nseven\n'
    r.write('f', base)
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.write('f', base.replace(b'two', b'incoming'))
    patch = r.setup('diff')
    r.write('f', base.replace(b'seven', b'local'))
    r.setup('add', 'f')
    yield step('apply', '--3way', data=patch)
    r.write('f', base.replace(b'two', b'local'))
    r.setup('add', 'f')
    yield step('apply', '-3', data=patch)
    r.setup('reset', '--hard', '-q')
    r.write('.gitattributes', b'f merge=union\n')
    r.write('f', base.replace(b'two', b'local'))
    r.setup('add', 'f')
    yield step('apply', '--3way', '--union', data=patch)


def apply_binary(r):
    old = bytes(range(256))*64
    r.write('asset', old)
    r.setup('add', 'asset')
    r.setup('commit', '-qm', 'binary base')
    for value in [b'small\0replacement', old[:791]+b'different'+old[801:]]:
        r.write('asset', value)
        patch = r.setup('diff', '--binary')
        r.setup('reset', '--hard', '-q')
        yield step('apply', '--stat', '--numstat', data=patch)
        yield step('apply', '--check', data=patch)
        yield step('apply', data=patch)
        yield step('apply', '-R', data=patch)


def apply_paths(r):
    r.write('source', b'old\n')
    yield step('apply', data=b'diff --git a/source b/dest\n--- a/source\n+++ b/dest\n@@ -1 +1 @@\n-old\n+new\n')
    r.write('tracked', b'old\n')
    r.setup('add', 'tracked')
    r.write('.git/tracked', b'old\n')
    patch = b'--- a/tracked\n+++ b/tracked\n@@ -1 +1 @@\n-old\n+new\n'
    yield step('-C', '.git', 'apply', data=patch)
    yield step('-C', '.git/objects', 'apply', '--cached', data=patch)
    yield step('apply', '--directory=prefix', data=(
        b'diff --git a/sub/x b/sub/x\nnew file mode 100644\n--- /dev/null\n+++ b/sub/x\n'
        b'@@ -0,0 +1,2 @@\n+line\n+end\n\\ No newline at end of file\n'))
    yield step('apply', '--directory=prefix', data=(
        b'diff --git a/sub/x b/sub/y\nsimilarity index 100%\nrename from sub/x\nrename to sub/y\n'))
    yield step('apply', '--directory=prefix', data=(
        b'diff --git a/sub/y b/sub/y\nold mode 100644\nnew mode 100755\n'))


def range_diff(r):
    def add(name, data, subject):
        r.write(name, data)
        r.setup('add', name)
        r.setup('commit', '-qm', subject)

    base = b''.join(b'line%d\n' % n for n in range(15))
    add('f', base, 'base')
    r.setup('tag', 'base')
    add('a', b'first\n', 'first')
    add('f', base.replace(b'line7', b'changed'), 'change line')
    add('b', b'b\n', 'dropped')
    add('c', b'c\n', 'common')
    r.setup('tag', 'v1')
    r.setup('checkout', '-qb', 'v2', 'base')
    add('a', b'first\n', 'renamed title')
    add('new', b'new\n', 'inserted')
    add('f', base.replace(b'line7', b'other'), 'second title')
    add('c', b'c\n', 'common')
    yield step('range-diff', 'base', 'v1', 'v2')
    yield step('range-diff', '-s', 'v1...v2')
    yield step('range-diff', '--creation-factor=10', 'base..v1', 'base..v2')
    yield step('range-diff', '-U0', '--right-only', '--abbrev=10', 'base', 'v1', 'v2')


def cherry(r):
    r.write('f', b'base\n')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'topic')
    r.write('f', b'base\nnew line\n')
    r.setup('commit', '-qam', 'picked')
    r.write('bin', b'data\0binary')
    r.setup('add', 'bin')
    r.setup('commit', '-qm', 'binary')
    r.setup('branch', 'up')
    r.setup('checkout', '-q', 'topic')
    r.write('f', b'base\nnew  line\n')
    r.setup('commit', '-qam', 'same except whitespace')
    r.write('bin', b'data\0binary')
    r.setup('add', 'bin')
    r.setup('commit', '-qm', 'equivalent binary')
    r.write('f', b'base\nchanged\n')
    r.setup('commit', '-qam', 'not picked')
    yield step('cherry', 'up')
    yield step('cherry', '-v', '--abbrev=9', 'up', 'topic')
    yield step('cherry', '-v', 'up', 'topic', 'topic~2')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--bare', '--no-local', '--filter=blob:none', '.', '../filtered')
    r.setup('-C', '../filtered', 'remote', 'set-url', 'origin', '../repo')
    yield step('-C', '../filtered', 'cherry', 'up', 'topic')
    yield step('cherry', 'HEAD', 'HEAD')


def identities(r):
    r.write('.mailmap', b'Real Name <canonical@example.org> <a@example.org>\n')
    yield step('check-mailmap', 'Alias <a@example.org>', 'a@example.org', 'unknown')
    yield step('check-mailmap', '--stdin', data=b'Other <a@example.org>\n<other@example.org>\n')
    for author, title in [('Alias <a@example.org>', 'first'), ('Other <c@example.org>', 'second'),
                          ('Another <a@example.org>', '[PATCH v2] third')]:
        r.setup('commit', '--allow-empty', '--author', author, '-qm', title)
    for opts in [(), ('-sne',), ('-sc',), ('--group=author', '--group=committer', '-sn'),
                 ('--format=%h %s', '-e')]:
        yield step('shortlog', *opts, 'HEAD')
    yield step('shortlog', '-nse', data=r.setup('log'))


def filesystem_pair(r):
    for path, data in [('left/a', b'before'), ('right/a', b'after'), ('left/d/n', b'x'), ('right/d/n', b'y'),
                       ('left/f', b'same'), ('right/g', b'same'), ('left/z', b'gone'), ('right/h', b'added')]:
        r.write(path, data + b'\n')


def filesystem_output(r):
    filesystem_pair(r)
    (r.root / 'out').mkdir()
    yield step('diff', '--no-index', '--output=out/result', 'left/a', 'right/a')
    (r.root / 'out/result').chmod(0o750)
    yield step('diff', '--no-index', 'left', 'right', '--output', 'out/result', '-M', '--stat', '-p')
    assert (r.root / 'out/result').stat().st_mode & 0o777 == 0o750
    yield step('diff', '--no-index', 'left', '--output=out/names', 'right', '--raw', '-z')
    yield step('diff', '--no-index', '--output=out/limited', '--name-only', 'left', 'right', '--', 'd')


def filesystem_output_empty(r):
    filesystem_pair(r)
    for flags in (['left/a', 'left/a'], ['--quiet', 'left', 'right'], ['--diff-filter=T*', 'left', 'right'],
                  ['--diff-filter=D', 'left/a', 'right/a'], ['-', '-']):
        r.write('result', b'prior contents\n')
        yield step('diff', '--no-index', '--output=result', *flags)
        assert (r.root / 'result').read_bytes() == b''


def filesystem_output_stream(r):
    filesystem_pair(r)
    yield step('diff', '--no-index', '--output=stdin.patch', '-', 'right/a', data=b'from stdin\n')
    yield step('diff', '--no-index', '--output=add.patch', '/dev/null', 'right/a')
    yield step('diff', '--output=implicit.patch', '/dev/null', 'right/a')
    yield step('diff', '--no-index', '--output', 'with space', 'left/a', 'right/a', '--color=always')
    yield step('diff', '--no-index', '--output=--literal', 'left/a', 'right/a')


def filesystem_output_prefix(r):
    filesystem_pair(r)
    for flags in (['--stat', '--patch'], ['--name-status'], ['--word-diff=plain']):
        yield step('diff', '--no-index', '--output=result', '--line-prefix', 'row: ', *flags, 'left', 'right')
    yield step('diff', '--no-index', 'left/a', 'right/a', '--line-prefix', '--output=kept', '--output=result')


def filesystem_output_check(r):
    filesystem_pair(r)
    r.write('right/a', b'after \n')
    yield step('diff', '--no-index', '--check', '--output=problems', 'left/a', 'right/a')
    yield step('diff', '--no-index', '--check', '--output=problems', 'left/d', 'right/d')


def filesystem_output_binary(r):
    r.write('a', b'old\0file\n')
    r.write('b', b'new\0file\n')
    for flags in ([], ['--binary'], ['--stat', '--patch'], ['--text', '--line-prefix=prefix']):
        yield step('diff', '--no-index', '--output=report', *flags, 'a', 'b')


def label_changes(r):
    for text in (b'old', b'new'):
        for path in ('a space\ttab', 'b space\nline', 'c space', 'd\ttab', 'e spaceé'):
            r.write(path, text + b'\n--- content\t\n+++ content\t\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', text.decode())


def quoted_labels(r):
    label_changes(r)
    for flags in ((), ('-R',), ('--no-prefix',), ('--src-prefix=old space/', '--dst-prefix=new/'),
                  ('--line-prefix=> ',), ('--word-diff=plain',)):
        yield step('diff', *flags, 'HEAD^', 'HEAD')
    yield step('-c', 'core.quotePath=false', 'diff', 'HEAD^', 'HEAD')
    yield step('diff-tree', '-p', 'HEAD')
    yield step('format-patch', '--stdout', '-1')
    patch = r.setup('diff', 'HEAD^', 'HEAD')
    yield step('apply', '--check', '-R', data=patch)


def coloured_labels(r):
    label_changes(r)
    for flags in ((), ('--word-diff=color',), ('--color-moved',), ('--line-prefix=|',)):
        yield step('diff', '--color=always', *flags, 'HEAD^', 'HEAD')
    yield step('-c', 'color.diff.meta=red', 'diff', '--color=always', 'HEAD^', 'HEAD')


def filesystem_labels(r):
    r.write('a space\ttab', b'before\n')
    r.write('plain', b'after\n')
    for other in ('plain', '/dev/null'):
        for flags in ((), ('--color=always',), ('--no-prefix',)):
            yield step('diff', '--no-index', *flags, 'a space\ttab', other)
            yield step('diff', '--no-index', *flags, other, 'a space\ttab')


def record_prefixes(r):
    label_changes(r)
    for flags in (('--raw',), ('--name-only',), ('--name-status',), ('--numstat',), ('--raw', '--numstat'),
                  ('--raw', '-p'), ('--numstat', '--stat', '-p'), ('--stat', '-p')):
        yield step('diff', '--line-prefix=P: ', '-z', *flags, 'HEAD^', 'HEAD')
        yield step('diff', '--line-prefix=P: ', '-z', *flags, '--cached', 'HEAD^', '--output=report')
    r.setup('mv', 'b space\nline', 'renamed\npath')
    yield step('diff', '--cached', '--line-prefix=>', '--raw', '--numstat', '-z', '-M')
    yield step('diff', '--cached', '--line-prefix=>', '--name-status', '-z', '-M')


def filesystem_prefixes(r):
    for side in ('left', 'right'):
        for path in ('a space\nline', 'b\ttab'):
            r.write(side + '/' + path, side.encode() + b' \n')
    for flags in (('--raw',), ('--name-status',), ('--numstat',), ('--raw', '--numstat'),
                  ('--raw', '-p'), ('--stat', '--numstat', '-p'), ('--check',)):
        yield step('diff', '--no-index', '--line-prefix=|', '-z', *flags, 'left', 'right')
        yield step('diff', '--no-index', '--line-prefix=|', '-z', *flags, '--output=report', 'left', 'right')


def check_prefixes(r):
    label_changes(r)
    r.write('b space\nline', b'bad \n\n')
    for flags in ((), ('-z',), ('--color=always',), ('--output=report',)):
        yield step('diff', '--line-prefix=|', '--check', *flags)


def combined_prefixes(r):
    ids = width_merge(r)
    for flags in (('--no-prefix',), ('--src-prefix=one space/', '--dst-prefix=two/'),
                  ('--src-prefix=X\t/',), ('--dst-prefix=',), ('--default-prefix',)):
        yield step('diff', '--cc', *flags, *ids)
        yield step('diff', '-c', *flags, 'HEAD^!')
    yield step('-c', 'diff.srcPrefix=custom/', 'diff', '--cc', *ids)


def combined_records(r):
    ids = width_merge(r)
    for flags in (('--raw',), ('--name-only',), ('--name-status',), ('--raw', '-p'),
                  ('--numstat', '--stat', '-p'), ('--stat', '-p')):
        yield step('diff', '--line-prefix=> ', '--cc', '-z', *flags, *ids)
        yield step('diff', '--line-prefix=> ', '-c', *flags, *ids)
    r.setup('read-tree', '--empty')
    r.setup('update-index', '-z', '--index-info', data=b''.join(
        b'100644 ' + r.setup('rev-parse', rev + ':a').strip() + b' ' + stage + b'\t' + path + b'\0'
        for path in (b'a\nline', b'z') for rev, stage in zip(ids[1:], (b'2', b'3'))))
    r.write('a\nline', b'merge \n')
    for flag in ('--raw', '--name-only', '--name-status', '-p', '--numstat', '--check'):
        yield step('diff', '--cc', '--line-prefix=|', '-z', flag)
    r.write('ordinary', b'before\n')
    r.setup('add', 'ordinary')
    r.write('ordinary', b'after \n')
    for flag in ('--stat', '--numstat', '--check'):
        yield step('diff', '-c', '--line-prefix=|', flag)


def diff_output_replace(r):
    option_changes(r)
    r.write('result', b'old report\n')
    for flags in (['--exit-code'], ['--line-prefix=|', '--patch-with-stat'], ['--raw', '-z'], ['--quiet']):
        yield step('diff', '--output', 'result', *flags)
    r.setup('add', 'a')
    yield step('diff', '--cached', '--output=result', '--name-status')
    yield step('diff', '--output=result', '--diff-filter=D*', 'HEAD')


def filesystem_order(r):
    filesystem_pair(r)
    r.write('order', b'/dev/null\nright/h\nright/d\nleft/d\n*/g\n')
    for extra in ([], ['-R'], ['--no-renames'], ['--skip-to=right/a'], ['--rotate-to=right/d/n']):
        yield step('diff', '--no-index', '-O', 'order', '--name-status', *extra, 'left', 'right')
    yield step('-c', 'diff.orderFile=order', 'diff', '--no-index', '--name-only', 'left', 'right')


def filesystem_trailing(r):
    filesystem_pair(r)
    for extra in (['-R'], ['--stat-count', '1'], ['--name-only', 'd'], ['--no-renames', '--name-status']):
        yield step('diff', '--no-index', 'left', 'right', *extra)
    yield step('diff', '--no-index', 'left', '--stat', 'right')
    r.write('kept', b'peer\n')
    yield step('diff', '--no-index', 'left', 'right', '--line-prefix', '--output=kept')
    assert (r.root / 'kept').read_bytes() == b'peer\n'


def filesystem_literals(r):
    filesystem_pair(r)
    r.write('left/-R', b'old\n')
    r.write('right/-R', b'new\n')
    yield step('diff', '--no-index', '--', 'left', 'right', '-R')
    yield step('diff', '--no-index', 'left', 'right', '--', '-R')
    yield step('diff', '--no-index', 'left', 'right', '--', '--line-prefix')
    yield step('diff', '--no-index', 'left', 'right', '--name-only', '--', 'd')


def filesystem_pathspec(r):
    filesystem_pair(r)
    for path in ('../a', 'd/../../a', 'd/../a', ':(glob)../a', ':/a', ':!/a', ':(top,glob)*',
                 ':(attr:group)a', ':(top,attr:group)a', r':(attr:group=x\,top)a', ':(literal):/a'):
        yield step('diff', '--no-index', '--name-only', 'left', 'right', '--', path)
    yield step('--literal-pathspecs', 'diff', '--no-index', 'left', 'right', '--', ':/a')


def filesystem_depth(r):
    filesystem_pair(r)
    for depth in ('0', '1', '-1', '2k', 'bad'):
        yield step('diff', '--no-index', '--max-depth', depth, '--name-status', 'left', 'right')
    yield step('diff', '--no-index', 'left', 'right', '--max-depth=0', 'd')


def filesystem_abbrev(r):
    filesystem_pair(r)
    for value in ('0', '2', '-1', '9', '', '4abc'):
        yield step('diff', '--no-index', '--raw', '--abbrev=' + value, 'left', 'right')


def filesystem_usage(r):
    filesystem_pair(r)
    for flag in ('--cached', '--root', '--merge-base', '--no-rename', '--unknown=value', '-Q'):
        yield step('diff', '--no-index', flag, 'left', 'right')
    yield step('diff', '--no-index', 'left')
    yield step('diff', '--no-index', 'left/a', 'right/a', 'extra')


def filesystem_formats(r):
    filesystem_pair(r)
    for flags in (['--name-status', '--name-only'], ['--check', '--name-only'], ['--name-status', '--raw'],
                  ['--name-only', '--name-only'], ['--name-status', '--check', '-s'], ['-s', '--raw', '--name-only']):
        yield step('diff', '--no-index', 'left', 'right', *flags)
        yield step('diff', *flags)


def filesystem_compact(r):
    filesystem_pair(r)
    (r.root / 'left/link').symlink_to('dest')
    (r.root / 'right/new-link').symlink_to('other')
    for extra in ([], ['-R'], ['--no-renames']):
        yield step('diff', '--no-index', '--compact-summary', *extra, 'left', 'right')


def filesystem_dirstat(r):
    filesystem_pair(r)
    r.write('right/empty', b'')
    for measure in ('files', 'changes', 'lines', 'files,cumulative'):
        for extra in ([], ['--no-renames']):
            yield step('diff', '--no-index', '--dirstat=' + measure + ',0', *extra, 'left', 'right')


def filesystem(r):
    r.write('left/f', b'before\n')
    r.write('right/f', b'after\n')
    r.write('left/old', b'unchanged\n')
    r.write('right/new', b'unchanged\n')
    r.write('left/other', b'removed\n')
    for flags in (['--exit-code'], ['--raw'], ['--summary'], ['--name-only'], ['--diff-filter=R']):
        yield step('diff', '--no-index', *flags, 'left', 'right')
    yield step('diff', '--no-index', '--quiet', 'missing', 'right/f')
    yield step('diff', '--no-index', 'left/other', 'right')
    yield step('diff', '--no-index', '/dev/null', 'right')
    yield step('diff', '--no-index', '--exit-code', '-', '-', data=b'one\n')
    yield step('diff', '--no-index', '--no-exit-code', '-', 'right/f', data=b'before\n')


def builtin_attributes(r):
    r.write('.gitattributes', b'f text eol=crlf ident\ng working-tree-encoding=UTF-16LE\n')

    def write(first, last):
        text = f'{first} café\n$Id$\n2\n3\n4\n5\n6\n{last}\n'
        r.write('f', text.replace('\n', '\r\n').encode())
        r.write('g', text.encode('utf-16le'))
        r.setup('add', '.')
        r.setup('commit', '-qm', first + last)

    write('base', 'end')
    write('next', 'end')
    patch = r.setup('diff', 'HEAD^', 'HEAD')
    letter = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('apply', '--index', data=patch)
    yield step('ls-files', '-s')
    r.setup('reset', '--hard')
    write('base', 'other')
    yield step('apply', '--3way', data=patch)
    yield step('ls-files', '-s')
    r.setup('reset', '--hard')
    yield step('am', '-3', data=letter)
    yield step('ls-files', '-s')
    assert b'$Id: ' in (r.root / 'f').read_bytes()
    assert (r.root / 'g').read_bytes().decode('utf-16le').endswith('other\n')


def everyday(r):
    r.write('a', b'first\r\n')
    r.write('old', b'content\n' * 10)
    r.write('bin', b'\0base')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    # Force Git to refresh the renamed entry even within one ctime tick.
    os.utime(r.root / 'old', (1700000000,) * 2)
    r.setup('mv', 'old', 'new')
    r.write('a', b'first\r\nsecond\r\n')
    r.write('bin', b'\0changed')
    r.setup('add', '.')
    yield step('commit', '-m', 'changes')
    yield step('diff', '--binary', 'HEAD^!')
    yield step('log', '-p', '--name-status', '-1')
    yield step('show', '--color-words', 'HEAD^!')
    yield step('format-patch', '--stdout', '--stat', '-C', '-1')
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('am', '-3', data=mail)
    yield step('am', '--abort')
    yield step('am', '-b', '--keep-cr', data=mail)
    (r.root / 'a').chmod(0o755)
    patch = r.setup('diff')
    r.setup('reset', '--hard')
    yield step('apply', '--3way', data=patch)
    os.utime(r.root / 'new', (1700000000,) * 2)
    r.setup('mv', 'new', 'café')
    yield step('-c', 'core.quotePath=false', 'commit', '-m', 'rename')


def apply_inputs(r):
    for path in ('a', 'b', 'c'):
        r.write(path, b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for path in ('a', 'b', 'c'):
        r.write(path, b'new ' + path.encode() + b'\n')
        r.write(path + '.patch', r.setup('diff', '--', path))
    r.setup('reset', '--hard')
    yield step('apply', '--build-fake-ancestor=anc', '--stat', 'a.patch', 'b.patch')
    yield step('apply', '--index', 'a.patch', '-', data=(r.root / 'b.patch').read_bytes())
    r.setup('reset', '--hard')
    r.write('b', b'local\n')
    r.setup('commit', '-qam', 'diverge')
    for flags in (('-3', '-v'), ('--reject', '--index'), ('--reject', '--cached'), ('--index',)):
        yield step('apply', *flags, 'a.patch', 'b.patch', 'c.patch')
        if flags == ('--reject', '--index'):
            # The rejected file was rewritten with unchanged bytes and old index stats.
            os.utime(r.root / 'b', (1700000000,) * 2)
        r.setup('reset', '--hard')
        (r.root / 'b.rej').unlink(missing_ok=True)
    r.write('.gitattributes', b'b conflict-marker-size=11\n')
    yield step('apply', '-3', 'b.patch')
    r.setup('reset', '--hard')
    r.write('.gitattributes', b'b merge=union\n')
    yield step('apply', '-3', 'b.patch')
    r.setup('reset', '--hard')
    r.write('new.patch', b'--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+hello\n')
    yield step('apply', '--reject', '--intent-to-add', 'new.patch', 'b.patch')


def am_upkeep(r):
    r.write('f', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for value in ('one', 'two'):
        r.write('f', value.encode() + b'\n')
        r.setup('commit', '-qam', value)
    series = r.setup('format-patch', '--stdout', '-2')
    r.setup('reset', '--hard', 'HEAD~2')
    # Populate the loose-object fanout sampled by automatic gc.
    for body in ((b'32', b'119') if r.algo == 'sha1' else (b'166', b'189')):
        assert r.setup('hash-object', '-w', '--stdin', data=body).startswith(b'17')
    r.write('.git/hooks/pre-auto-gc', b'#!/bin/sh\ntest ! -d .git/rebase-apply && echo done >>notifications\nexit 1\n').chmod(0o755)
    args = ('-c', 'maintenance.auto=true', '-c', 'maintenance.strategy=gc', '-c', 'maintenance.autoDetach=false',
            '-c', 'gc.auto=1', 'am', '-q')
    yield step(*args, data=series)
    assert (r.root / 'notifications').read_bytes() == b'done\n'
    yield step(*args, data=series)
    assert (r.root / 'notifications').read_bytes() == b'done\n'
    r.write('f', b'resolved\n')
    r.setup('add', 'f')
    yield step(*args, '--continue')
    yield step(*args, '--skip')
    assert (r.root / 'notifications').read_bytes() == b'done\ndone\n'


def am_copy_rules(r):
    r.write('source', b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('copy', b'content\n')
    r.setup('add', 'copy')
    r.setup('commit', '-qm', 'copy')
    r.write('dir/.gitattributes', b'*.txt text\n')
    r.write('outside', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'independent rules')
    mail = r.setup('format-patch', '--stdout', '--find-copies-harder', '-C', '-2')
    assert b'copy from source' in mail
    r.setup('reset', '--hard', 'HEAD~2')
    yield step('am', data=mail)


def mail_latin1(r):
    r.write('f', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for i, source in enumerate(('ISO8859-1', 'UTF-8')):
        r.write('f', b'caf\xe9 ' + str(i).encode() + b'\n')
        r.setup('commit', '-qam', 'café\n\nété', '--author=Fréd <test@example.org>')
        mail = r.setup('-c', 'i18n.logOutputEncoding=' + source, 'format-patch', '--stdout', '-1')
        r.write('mail' + str(i), mail)
    r.setup('reset', '--hard', 'HEAD~2')
    r.setup('config', 'i18n.commitEncoding', 'ISO8859-1')
    for flags in ((), ('-n',), ('-u',)):
        yield step('mailinfo', *flags, 'msg', 'patch', data=mail)
    yield step('am', 'mail0', 'mail1')
    for rev in ('HEAD^', 'HEAD'):
        yield step('cat-file', 'commit', rev)
    r.setup('reset', '--hard', 'HEAD~2')
    r.write('f', b'local\n')
    assert r.call(r.git, ('am', 'mail0', 'mail1'))[0] != 0
    r.setup('restore', 'f')
    yield step('am', '--retry')


def am_no_utf8(r):
    r.write('f', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for i in ('one', 'two'):
        r.write('f', i.encode() + b' caf\xe9\n')
        r.setup('commit', '-qam', i + ' café\n\nété', '--author=Fréd <test@example.org>')
        mail = r.setup('-c', 'i18n.logOutputEncoding=ISO8859-1', 'format-patch', '--stdout', '-1')
        r.write(i, mail)
    r.setup('reset', '--hard', 'HEAD~2')
    yield step('am', '--no-utf8', 'one', 'two')
    yield step('cat-file', 'commit', 'HEAD')


def patch_encoding(r):
    for name in ('base', 'tip'):
        r.write('f', name.encode() + b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', name)
    raw = r.setup('cat-file', 'commit', 'HEAD').replace(b'\n\ntip', b'\nencoding ISO-8859-1\n\ncaf\xe9')
    raw = raw.replace(b'author Test', b'author Fr\xe9d')
    oid = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=raw).strip()
    r.setup('update-ref', 'refs/heads/latin', oid)
    for config in ((), ('-c', 'i18n.logOutputEncoding=ISO-8859-1')):
        yield step(*config, 'cherry', '-v', 'HEAD^', 'latin')
        yield step(*config, 'range-diff', 'HEAD^..HEAD', 'HEAD^..latin')
        yield step(*config, 'request-pull', 'HEAD^', '.', 'latin')


def reroll_mail(r):
    for n in range(4):
        for name in ('a', 'b'):
            r.write(name, f'{name} {n}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', f'commit {n}', '-m', 'body')
    previous = '--range-diff=HEAD~2..HEAD^'
    both = ('--interdiff=HEAD~2', previous, '-v2')
    for flags in (('-1',), ('--cover-letter', '-1'), ('HEAD~2..HEAD',), ('-1', '--', 'a'),
                  ('--attach=x', '--base=HEAD^', '-1'), ('--inline=x', '--no-stat', '-1')):
        yield step('format-patch', '--stdout', *both, *flags)
    for prior in ('HEAD~2', 'HEAD~1^!', 'HEAD~1^-'):
        yield step('format-patch', '--stdout', '--range-diff=' + prior, '-1')
    yield step('format-patch', '--stdout', '--root', '--range-diff=HEAD~2')
    yield step('format-patch', '--stdout', '--root', previous)
    yield step('format-patch', '--stdout', '--no-cover-letter', *both, '-2')


def sender_mail(r):
    for n in range(3):
        r.write('a', f'line {n}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', f'commit {n}', *(['-m', 'body'] if n == 1 else []))
    other = '--from=Other <other@example.org>'
    force = '--force-in-body-from'
    for flags in ((other,), ('--from', force), (force,), ('--no-from', force)):
        yield step('format-patch', '--stdout', '--attach=x', *flags, '-1')
        yield step('format-patch', '--stdout', '--inline=x', *flags, '--no-stat', '-1', 'HEAD^')
    yield step('format-patch', '--stdout', '--attach=x', other, '--no-stat', '-1')
    yield step('format-patch', '--stdout', '--attach=x', other, '--cover-letter', '-2')
    yield step('format-patch', '--stdout', force, '-1')


def signature_mail(r):
    for n in range(3):
        r.write('a', f'line {n}\n'.encode())
        r.setup('add', 'a')
        r.setup('commit', '-qm', f'commit {n}')
    r.write('sig', b'first\n-- \nlast\n')
    r.setup('config', 'format.signature', 'default')
    r.setup('config', 'format.signatureFile', 'unused')
    for flags in ((), ('--signature-file=sig',), ('--signature-file=sig', '--cover-letter'),
                  ('--no-signature', '--signature-file=missing'), ('--signature=first\n-- \nlast',)):
        yield step('format-patch', '--stdout', '--interdiff=HEAD~2', '--base=HEAD^', '-1', *flags)


def selected_mail(r):
    r.write('a.rs', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for path in ('a.rs', 'b.txt', 'lib/c.rs'):
        r.write(path, b'new\n')
        r.setup('add', path)
        r.setup('commit', '-qm', path)
    for flags in ((), ('--cover-letter',), ('--base=HEAD~3',), ('--interdiff=HEAD~2',)):
        yield step('format-patch', '--stdout', *flags, 'HEAD~3..HEAD', '--', '*.rs')
    yield step('format-patch', '--stdout', '--cover-letter', 'HEAD~3..HEAD', '--', ':(glob)*.rs')
    yield step('format-patch', '--stdout', '--attach=x', '--interdiff=HEAD~2', 'HEAD~3..HEAD')
    yield step('format-patch', '--stdout', '--inline=x', '--range-diff=HEAD~3..HEAD~2', 'HEAD~3..HEAD')
    mail = r.setup('format-patch', '--stdout', '--attach=x', '-1')
    yield step('mailinfo', 'message', 'patch', data=mail)
    r.setup('reset', '--hard', 'HEAD^')
    yield step('am', data=mail)


def rename_size(r):
    r.write('old', b'line\n' * 10)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('rm', '-q', 'old')
    r.write('large', b'other\n' * 100)
    r.write('new', b'line\n' * 20)
    r.setup('add', '.')
    for threshold in ('-M50%', '-M51%'):
        yield step('diff', '--cached', threshold, '--name-status')


def pickaxe_filter(r):
    r.write('modified', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('modified', b'needle\n')
    r.write('added', b'other  \n')
    r.write('also', b'needle\n')
    r.setup('add', '.')
    for flags in (('-Sneedle', '--diff-filter=M*'), ('-Gother', '--diff-filter=M*'),
                  ('-Gother', '--pickaxe-all', '--diff-filter=M*'),
                  ('-Smissing', '--pickaxe-all', '--diff-filter=M*'),
                  ('-Sneedle', '--pickaxe-all', '--diff-filter=D*'),
                  ('-Sneedle', '--pickaxe-all', '--diff-filter=Aa')):
        yield step('diff', '--cached', '--exit-code', '--name-status', *flags)
    yield step('diff', '--cached', '--check', '-Gother', '--diff-filter=M*')
    yield step('diff', '--cached', '--stat', '-Sneedle', '--diff-filter=M*')
    r.write('left/a', b'old\n')
    r.write('right/a', b'needle\n')
    r.write('right/b', b'other\n')
    yield step('diff', '--no-index', '-Sneedle', '--summary', '--diff-filter=M*', 'left', 'right')
    for extra in ((), ('--pickaxe-all',)):
        yield step('diff', '--no-index', '-Gother', '--diff-filter=M*', *extra, 'left', 'right')


def attr_changes(r):
    r.write('.gitattributes', b'*.txt group=old\n')
    r.write('dir/.gitattributes', b'*.txt group=nested\n')
    for path in ('a.txt', 'b.txt', 'dir/c.txt', 'dir/d.bin', 'z.txt'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('rm', '-q', 'a.txt', 'z.txt')
    r.write('.gitattributes', b'*.txt group=index\n')
    for path in ('b.txt', 'dir/c.txt', 'dir/d.bin'):
        r.write(path, b'staged\n')
    r.setup('add', '.')
    r.write('.gitattributes', b'*.txt group=work\n*.bin -group\n')
    r.write('b.txt', b'work\n')
    r.write('dir/d.bin', b'work\n')


def diff_attr_staged(r):
    attr_changes(r)
    yield step('diff', '--cached', '--name-status', '--', ':(attr:group=work)')
    yield step('diff-index', '--cached', 'HEAD', '--', ':(attr:group=nested)')
    yield step('diff', '--staged', '--stat', '--', ':(exclude,attr:group=work)')


def diff_attr_missing(r):
    attr_changes(r)
    (r.root / '.gitattributes').unlink()
    (r.root / 'dir/.gitattributes').unlink()
    yield step('diff', '--cached', '--', ':(attr:group=index)')
    yield step('diff-index', '--cached', '--name-only', 'HEAD', '--', ':(attr:group=nested)')


def diff_attr_delta(r):
    attr_changes(r)
    # Deleted paths on both sides of the remaining index slots.
    yield step('diff', 'HEAD', '--', ':(attr:group=work)')
    yield step('diff-index', '-R', '--name-status', 'HEAD', '--', ':(attr:group=work)')
    yield step('diff-index', '--name-only', 'HEAD', '--', ':(attr:-group)')


def diff_attr_files(r):
    attr_changes(r)
    yield step('diff-files', '--name-status', '--', ':(attr:-group)')
    yield step('diff-files', '-p', '--', ':(attr:group=work)', ':(attr:!group)')
    yield step('diff-files', '--name-only', '--', ':(exclude,attr:-group)')


def diff_attr_unmerged(r):
    attr_changes(r)
    ours = r.setup('rev-parse', 'HEAD:b.txt').strip()
    theirs = r.setup('rev-parse', ':b.txt').strip()
    r.setup('update-index', '--index-info', data=b''.join(
        b'0 ' + b'0' * len(ours) + b'\t' + name + b'\n100644 ' + ours + b' 2\t' + name +
        b'\n100644 ' + theirs + b' 3\t' + name + b'\n' for name in (b'b.txt', b'dir/d.bin')))
    yield step('diff-files', '-2', '--name-status', '--', ':(attr:group=work)')
    yield step('diff-files', '-3', '--', ':(attr:-group)')
    yield step('diff-index', '--cached', '--diff-filter=U', 'HEAD', '--', ':(attr:-group)')


def diff_attr_history(r):
    attr_changes(r)
    r.setup('commit', '-qm', 'next')
    yield step('diff-tree', '-r', '--name-only', 'HEAD', '--', ':(attr:group=work)')
    yield step('diff-tree', '-r', 'HEAD^', 'HEAD', '--', ':(attr:group=nested)dir')
    yield step('diff', '--name-status', 'HEAD^..HEAD', '--', ':(attr:-group)')
    yield step('diff', '--name-only', 'HEAD^!', '--', ':(attr:group=work)')


def attr_sources(r):
    r.write('.gitattributes', b'*.txt selected\na.txt -selected\n')
    for path in ('a.txt', 'b.txt'):
        r.write(path, b'source\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sources')
    r.write('copy.txt', b'source\n')
    r.setup('add', 'copy.txt')


def diff_attr_copies(r):
    attr_sources(r)
    for flags in (('--cached',), ('HEAD',)):
        yield step('diff', '-C', '-C', '--name-status', *flags, '--', ':(attr:selected)')
        yield step('diff', '-C', '-C', '--name-status', *flags, '--', ':(attr:selected)copy.txt')
    r.setup('commit', '-qm', 'copy')
    yield step('diff-tree', '-r', '-C', '-C', '--name-status', 'HEAD^', 'HEAD', '--', ':(attr:selected)')
    yield step('diff', '-R', '-C', '-C', '--name-status', 'HEAD', 'HEAD^', '--', ':(attr:selected)')


def diff_attr_reverse(r):
    attr_sources(r)
    (r.root / 'copy.txt').unlink()
    yield step('diff-files', '-R', '-C', '-C', '--name-status', '--', ':(attr:selected)')
    yield step('diff', '-R', '--find-copies-harder', '--name-status', '--', ':(attr:selected)copy.txt')


def attr_absent_parent(r):
    attr_changes(r)
    r.setup('commit', '-qm', 'next')
    r.write('dir/c.txt', b'again\n')
    r.setup('add', 'dir/c.txt')
    for name in ('.gitattributes', 'c.txt', 'd.bin'):
        (r.root / 'dir' / name).unlink()
    (r.root / 'dir').rmdir()


def diff_attr_absent_index(r):
    attr_absent_parent(r)
    yield step('diff', '--cached', '--name-status', '--', ':(attr:group=nested)')
    yield step('diff-index', '--cached', 'HEAD', '--name-only', '--', ':(exclude,attr:group=nested)')


def diff_attr_absent_work(r):
    attr_absent_parent(r)
    yield step('diff-files', '--name-status', '--', ':(attr:group=nested)')
    yield step('diff', 'HEAD', '--name-only', '--', ':(attr:group=nested)')
    yield step('diff-index', 'HEAD', '--name-status', '--', ':(exclude,attr:group=nested)')


def diff_attr_absent_tree(r):
    attr_absent_parent(r)
    for args in (('diff-tree', '-r'), ('diff',)):
        yield step(*args, '--name-only', 'HEAD^', 'HEAD', '--', ':(attr:group=nested)')
        yield step(*args, '--name-status', 'HEAD^', 'HEAD', '--', ':(attr:group=work)')


def diff_attr_absent_copies(r):
    r.write('dir/.gitattributes', b'*.txt selected\n')
    r.write('dir/source.txt', b'original\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.write('dir/new.txt', b'original\n')
    r.setup('add', '.')
    for name in ('.gitattributes', 'source.txt', 'new.txt'):
        (r.root / 'dir' / name).unlink()
    (r.root / 'dir').rmdir()
    yield step('diff', '--cached', '-C', '-C', '--name-status', '--', ':(attr:selected)')
    r.setup('commit', '-qm', 'copy')
    yield step('diff-tree', '-r', '-C', '-C', '--name-status', 'HEAD^', 'HEAD', '--', ':(attr:selected)')


def attr_modes(r):
    r.write('.gitattributes', b'*.txt selected\n')
    for path in ('a.txt', 'b.txt', 'dir/c.txt', 'same'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for path in ('a.txt', 'b.txt', 'dir/c.txt'):
        r.write(path, b'staged\n')
    r.setup('add', '.')
    r.write('a.txt', b'work\n')
    (r.root / 'b.txt').chmod(0o755)
    (r.root / 'dir/c.txt').unlink()
    (r.root / 'dir/c.txt').symlink_to('target')


def diff_mode_work(r):
    attr_modes(r)
    yield step('diff', '--name-status', '--', ':(attr:builtin_objectmode=100755)')
    yield step('diff-files', '--name-status', '--', ':(attr:builtin_objectmode=120000)')
    yield step('diff', 'HEAD', '--name-only', '--', ':(attr:selected builtin_objectmode=100644)')
    yield step('diff-index', 'HEAD', '--name-only', '--', ':(exclude,attr:builtin_objectmode=100755)')


def diff_mode_index(r):
    attr_modes(r)
    yield step('diff', '--cached', '--', ':(attr:builtin_objectmode=100755)')
    yield step('diff-index', '--cached', '--name-only', 'HEAD', '--', ':(attr:builtin_objectmode=120000)')
    yield step('diff', '--cached', '--name-status', '--', ':(attr:!builtin_objectmode)')


def diff_mode_tree(r):
    attr_modes(r)
    r.setup('commit', '-qm', 'next')
    yield step('diff', 'HEAD^', 'HEAD', '--name-status', '--', ':(attr:builtin_objectmode=120000)')
    yield step('diff-tree', '-r', 'HEAD', '--name-only', '--', ':(attr:builtin_objectmode=100755)')
    yield step('diff', 'HEAD^..HEAD', '--name-only', '--', ':(exclude,attr:builtin_objectmode=100644)')


def diff_mode_absent(r):
    attr_modes(r)
    (r.root / 'same').unlink()
    for args in (('diff', '--cached'), ('diff-index', '--cached', 'HEAD'), ('diff-files',), ('diff', 'HEAD')):
        yield step(*args, '--name-only', '--', ':(attr:builtin_objectmode=100644)a.txt')
        yield step(*args, '--name-only', '--', 'a.txt', ':(exclude,attr:builtin_objectmode=100755)')


def diff_mode_exclusion(r):
    attr_modes(r)
    r.setup('commit', '-qm', 'next')
    (r.root / 'same').unlink()
    for args in (('diff-files',), ('diff', '--cached', 'HEAD^'), ('diff-tree', '-r', 'HEAD^', 'HEAD')):
        for positive in ('selected', '!selected'):
            yield step(*args, '--name-only', '--', f':(attr:{positive})', ':(exclude,attr:builtin_objectmode=100644)')


def diff_mode_batch(r):
    # A later missing path must fail before the first page of names escapes.
    for i in range(65):
        r.write(f'file-{i:02}', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for i in range(64):
        r.write(f'file-{i:02}', b'new\n')
    (r.root / 'file-64').unlink()
    yield step('diff-files', '--name-only', '--', ':(attr:builtin_objectmode=100644)')


def diff_mode_pruning(r):
    attr_modes(r)
    r.setup('commit', '-qm', 'next')
    (r.root / 'same').unlink()
    for args in (('diff',), ('diff-tree', '-r')):
        yield step(*args, 'HEAD^', 'HEAD', '--name-only', '--', ':(attr:builtin_objectmode=100644)a.txt')
        yield step(*args, 'HEAD^', 'HEAD', '--name-only', '--', ':(attr:builtin_objectmode=100644)')
        yield step(*args, 'HEAD', 'HEAD', '--name-only', '--', ':(attr:builtin_objectmode=100644)')


def diff_mode_subtree(r):
    r.write('dir/leaf', b'unchanged\n')
    r.write('top', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('top', b'new\n')
    r.setup('commit', '-qam', 'next')
    (r.root / 'dir/leaf').unlink()
    mode = ':(attr:builtin_objectmode=100644)'
    yield step('diff-tree', '-r', 'HEAD^', 'HEAD', '--name-only', '--', mode)
    yield step('diff', '--cached', 'HEAD^', '--name-only', '--', mode)
    yield step('diff', 'HEAD^', '--name-only', '--', mode)


def diff_mode_deleted(r):
    attr_changes(r)
    yield step('diff', 'HEAD', '--name-only', '--', ':(attr:builtin_objectmode=100644)')
    yield step('diff-index', '--cached', 'HEAD', '--name-only', '--', ':(attr:builtin_objectmode=100644)')
    yield step('diff', 'HEAD', '--name-only', '--', 'b.txt', ':(exclude,attr:builtin_objectmode=100755)')


def diff_mode_copies(r):
    attr_sources(r)
    (r.root / 'a.txt').chmod(0o755)
    yield step('diff', '--cached', '-C', '-C', '--name-status', '--', ':(attr:builtin_objectmode=100644)')
    r.setup('commit', '-qm', 'copy')
    yield step('diff-tree', '-r', '-C', '-C', '--name-status', 'HEAD^', 'HEAD', '--', ':(attr:builtin_objectmode=100644)')


def diff_selection(r):
    r.write('.gitattributes', b'*.txt diff=code\n')
    r.write('a.txt', b'SECTION\n' + b'old\n' * 160)
    r.write('b', b'old\n' * 3)
    r.write('binary', b'old\0\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('a.txt', b'SECTION\n' + b'edited\n' * 160)
    r.write('b', b'new\n' * 3)
    r.write('binary', b'new\0\n')
    yield step('diff', '--', ':(attr:diff=code)')
    r.write('extra', b'added  \n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'next')
    yield step('diff', 'HEAD^', 'HEAD', '--', ':(attr:diff=code)')
    yield step('-c', 'diff.code.xfuncname=^SECTION', '-c', 'diff.code.textconv=cat', 'diff', 'HEAD^', 'HEAD')
    yield step('-c', 'core.bigFileThreshold=4', 'diff', '--binary', 'HEAD^', 'HEAD', '--', 'b')
    for flags in (('-B', '--word-diff'), ('-B', '-W'), ('-B', '--diff-filter=B'), ('-B', '--diff-filter=M'),
                  ('-B', '--check'), ('-B', '-Iold|edited'),
                  ('--pickaxe-all', '-Gedited', '--diff-filter=A'), ('--pickaxe-all', '-Gabsent', '--check'),
                  ('--pickaxe-all', '-Gedited', '--check'), ('--text', '--stat', '--numstat', '-p')):
        yield step('diff', *flags, 'HEAD^', 'HEAD')
    yield step('diff', '--stat=160', '--stat-graph-width=110', 'HEAD^', 'HEAD')
    for name in ('a', 'b', 'c'):
        r.write('old/' + name, b'old\n')
        r.write('new/' + name, b'new\n')
    for flag in ('--skip-to=new/b', '--rotate-to=new/b'):
        yield step('diff', '--no-index', flag, 'old', 'new')


def indexed_rejects(r):
    r.write('f', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'new\n')
    r.write('extra', b'added\n')
    r.setup('add', '.')
    patch = r.setup('diff', '--cached')
    r.setup('reset', '--hard')
    yield step('apply', '--index', '--reject', data=patch)
    r.setup('reset', '--hard')
    r.write('f', b'other\n')
    r.setup('add', 'f')
    yield step('apply', '--index', '--reject', data=patch)
    yield step('ls-files', '-s')


def verbose_apply(r):
    r.write('f', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'new\n')
    patch = r.setup('diff')
    r.setup('reset', '--hard')
    dirty = patch.replace(b'+new\n', b'+new  \n')
    yield step('apply', '-v', '--index', '--whitespace=error', data=dirty)
    yield step('apply', '-v', '--whitespace=fix', data=dirty)
    r.setup('reset', '--hard')
    yield step('apply', '-v', '-3', data=patch)


def mail_transport(r):
    r.write('f', b'first\nold\nlast\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('f', b'first\nnew\nlast\n')
    r.setup('commit', '-qam', 'change')
    mail = r.setup('format-patch', '--stdout', '--no-signature', '-1')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('am', '--keep-cr', data=mail.replace(b'\n', b'\r\n'))
    yield step('am', '--abort')
    head, body = mail.split(b'\n\n', 1)
    yield step('am', '--keep', data=head + b'\nContent-Type: text/plain; format=flowed\n\nparagraph \ncontinued\n\n' + body)
    yield step('am', '--abort')
    r.write('f', b'first\nlocal\nlast\n')
    r.setup('commit', '-qam', 'local')
    yield step('am', '-q', '-3', data=mail)
    yield step('am', '--abort')


def series_comparison(r):
    r.write('bin', b'\0old')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('bin', b'\0next')
    r.write('context', b'\nold\n\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'one')
    r.write('context', b'\nnew\n\n')
    r.write('bin', b'\0last')
    r.write('new', b'new word\n')
    r.write('extra', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'two')
    yield step('format-patch', '--stdout', '--interdiff=HEAD^', 'HEAD~2..HEAD')
    yield step('format-patch', '--stdout', '--range-diff=HEAD~2..HEAD^', 'HEAD~2..HEAD')
    yield step('diff', '--summary', '-Sword', 'HEAD^', 'HEAD')
    yield step('diff', '--color=always', '--word-diff=porcelain', '--word-diff-regex=[a-z]+', 'HEAD^', 'HEAD')


def stat_headers(r):
    path = 'long' * 23 + '/tail'
    r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write(path, b'line\n' * 150)
    r.setup('commit', '-qam', 'change')
    r.setup('tag', '-a', 'release', '-m', 'notes')
    yield step('log', '-1', '--stat=96', '--format=%s')
    yield step('show', '--color=always', '--stat=32', 'release')
    yield step('show', '--format=oneline', 'release')
    yield step('show', '--color=always', 'release^{tree}')
    identity = b' <a@example.org> 1111111111 +0000\n'
    raw = (b'tree ' + r.setup('rev-parse', 'HEAD^{tree}') + b'parent ' + r.setup('rev-parse', 'HEAD^')
           + b'author A\xfe' + identity + b'committer A' + identity + b'\n' + b'x' * 45
           + 'é'.encode() + b'\xe0\x80\xff' * 15 + b'\n\nbody\xff\n')
    oid = r.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=raw).strip().decode()
    yield step('format-patch', '--stdout', '-1', oid)
    r.write('series', b'previous output\n')
    yield step('format-patch', '--output=series', '-1', oid)


def sequence_summary(r):
    for name in ('a', 'b', 'c'):
        r.write(name, (name + '\n').encode() * 20)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('a', 'b', 'c'):
        r.setup('mv', name, name + 'é')
        r.write(name + 'é', (name + '\n').encode() * 19 + b'x\n')
    r.setup('commit', '-qam', 'rename')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('reset', '--hard', 'HEAD^')
    yield step('-c', 'core.quotePath=false', '-c', 'diff.renameLimit=1', 'cherry-pick', tip)
    yield step('-c', 'core.quotePath=false', '-c', 'diff.renameLimit=0', 'revert', '--no-edit', 'HEAD')


def merge_regions(r):
    import tempfile
    from pathlib import Path

    r.write('old', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'upstream')
    r.setup('mv', 'old', 'new')
    r.setup('commit', '-qm', 'move')
    r.setup('checkout', '-qb', 'topic', 'main')
    for text in ('first', 'second'):
        r.write('old', text.encode() + b'\n')
        r.setup('commit', '-qam', text)
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp).resolve() / 'perf'
        r.env['GIT_TRACE2_PERF'] = str(trace)
        try:
            yield step('replay', '--onto', 'upstream', 'main..topic')
        finally:
            del r.env['GIT_TRACE2_PERF']
        lines = trace.read_bytes().splitlines()
        for label, count in ((b'collect_merge_info', 2), (b'diffcore_rename', 1), (b'process_entries', 2)):
            for event in (b'region_enter', b'region_leave'):
                assert sum(event in line and line.endswith(label) for line in lines) == count, (event, label)


def rewrite_paths(r):
    r.write('left/f', b'a\n' * 300)
    r.write('right/f', b'b\n' * 300)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('left/f', b'b\n' * 300)
    r.setup('commit', '-qam', 'rewrite')
    for after in ('HEAD:left/f', 'HEAD:right/f', 'right/f'):
        for flags in (('--raw',), ('--no-renames', '--name-status'), ('--diff-filter=B',),
                      ('--diff-filter=M', '--name-status'), ('--summary',)):
            yield step('diff', '-B', *flags, 'HEAD^:left/f', after)
    r.write('left/f', b'a\n' * 300)
    for paths in (('left/f', 'right/f'), ('left', 'right')):
        for flags in (('--raw',), ('--diff-filter=B',), ('--diff-filter=M',), ('--diff-filter=M*', '--name-status')):
            yield step('diff', '--no-index', '-B', *flags, *paths)
    r.write('left/old', b'moved\n')
    r.write('right/new', b'moved\n')
    for status in ('M*', 'B*', 'R'):
        yield step('diff', '--no-index', '-B', '-M', '--summary', '--diff-filter=' + status, 'left', 'right')


def ordered_summary(r):
    for name in ('a', 'b', 'c', 'd', 'z'):
        r.write('dir/' + name, (name + '\n').encode() * 300)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('dir/a', b'x\n' * 300).chmod(0o755)
    r.write('dir/e', b'added\n')
    r.write('dir/copy', b'c\n' * 300).chmod(0o755)
    r.write('dir/c', b'c\n' * 299)
    r.setup('mv', 'dir/b', 'dir/renamed')
    (r.root / 'dir/renamed').chmod(0o755)
    r.setup('rm', '-q', 'dir/d')
    r.write('dir/z', b'y\n' * 300)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'changes')
    for flags in (('-C',), ('--no-renames',), ('-C', '--diff-filter=B'), ('-C', '-Sx'),
                  ('-C', '--diff-filter=R'), ('-C', '--diff-filter=C'), ('-C', '--stat'), ('-C', '-R')):
        yield step('diff', '--summary', '-B', *flags, 'HEAD^', 'HEAD')


def rewrite_scores(r):
    r.write('a', b'a\n' * 300)
    r.write('b', b'b\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('a', b'a\n' * 150 + b'x\n' * 150)
    r.write('b', b'changed\n')
    r.setup('commit', '-qam', 'rewrite')
    yield step('diff', '-B20%/40%', 'HEAD^', 'HEAD')
    yield step('diff', '--break-rewrites=80%/70%', 'HEAD^', 'HEAD')
    patch = r.setup('diff', 'HEAD^', 'HEAD')
    yield step('apply', '--reject', '--include=b', data=patch)


def staged_rename(r):
    r.write('in/old', b'content\n' * 10)
    r.write('out/hidden', b'hidden\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('mv', 'in/old', 'in/new')
    r.setup('commit', '-qm', 'move')
    side = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('reset', '-q', '--hard', 'HEAD^')
    r.write('in/local', b'local\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'local')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    r.setup('merge', '--no-commit', side)
    yield step('merge', '--continue')
    yield step('ls-files', '-st', '--sparse')
    assert not (r.root / 'out/hidden').exists()


def missing_blobs(r):
    for name in ('a', 'b', 'other'):
        r.write(name, name.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--bare', '--no-local', '--filter=blob:none', '.', '../filtered')
    r.setup('-C', '../filtered', 'remote', 'set-url', 'origin', '../repo')
    yield step('-C', '../filtered', 'show', 'HEAD', '--', 'a', 'b')
    yield step('-C', '../filtered', 'log', '-p', '-1', '--', 'other')


def commit_trailers(r):
    r.write('sub/file', b'base\n')
    r.setup('add', '.')
    yield step('-C', 'sub', '-c', 'trailer.note.cmd=test -f sub/file && echo found',
               'commit', '-qm', 'subject', '--trailer', 'note=one two')
    yield step('-c', 'trailer.fix.command=echo default', '-c', 'trailer.key.ifexists=replace',
               '-c', 'trailer.key.cmd=echo updated', 'commit', '-q', '--allow-empty',
               '-m', 'subject\n\nKey: old', '--trailer', 'Key=new')
    yield step('log', '--format=%B')


def trailer_repeat(r):
    r.write('msg', b'Subject\n\nKey: old\n')
    r.write('next', b'Other\n')
    yield step('interpret-trailers', '--in-place', '--if-exists=add', '--trailer=Key=new', 'msg', 'next', './msg')
    yield step('interpret-trailers', '--parse', 'msg', 'next')
    yield step('interpret-trailers', '--in-place', '--parse', 'next', 'next')


def trailer_drafts(r):
    for draft in ('COMMIT_EDITMSG', 'MERGE_MSG', 'TAG_EDITMSG', 'NOTES_EDITMSG'):
        path = '.git/' + draft
        r.write(path, b'Subject\n')
        yield step('interpret-trailers', '--in-place', '--trailer=Key=value', path)
        yield step('interpret-trailers', '--parse', path)


def trailer_files(r):
    r.write('-', b'Subject\n\nAck: yes\n')
    yield step('interpret-trailers', '--parse', '-')
    yield step('interpret-trailers', '--in-place', '--trailer=Key=new', '-')
    yield step('interpret-trailers', '--only-trailers', '--', '-')
    yield step('interpret-trailers', '--in-place')
    yield step('interpret-trailers', 'missing file')
    yield step('interpret-trailers', '--in-place', './missing')
    yield step('interpret-trailers', '--in-place', '.')


def trailer_reset(r):
    data = b'Title\n\nKey: first\n second\nEmpty:\n---\npatch\n'
    for args in [('--parse', '--no-only-input', '--trailer=Ack=yes'), ('--parse', '--no-unfold'),
                 ('--only-trailers', '--no-only-trailers'), ('--trim-empty', '--no-trim-empty'),
                 ('--no-divider', '--divider', '--trailer=Ack=yes')]:
        yield step('interpret-trailers', *args, data=data)
    for option in ('--trailer', '--where', '--if-exists', '--if-missing'):
        yield step('interpret-trailers', option, data=data)


def trailer_edit(r):
    r.write('msg', b'Subject\n\nKey: old\n')
    yield step('-c', 'trailer.key.cmd=echo value', 'interpret-trailers', '--in-place', '--trailer', 'key=a b', 'msg')
    yield step('interpret-trailers', '--parse', 'msg')
    yield step('-c', 'trailer.note.command=echo default', 'interpret-trailers', 'msg')
    yield step('-c', 'trailer.key.cmd=echo "$1" is', 'interpret-trailers', '--trailer', 'key=two', 'msg')


def trailers(r):
    msg = (b'Subject\n\nBody\n\nReviewed-by: Person\n  continued\nKey: one\n'
           b'Empty:\nKey: two\n\n---\ndiff --git a/a b/a\n')
    for opts in [('--parse',), ('--only-trailers',), ('--unfold', '--trim-empty'),
                 ('--trailer', 'Key=two'), ('--if-exists=replace', '--trailer', 'Key=three'),
                 ('--where', 'before', '--trailer', 'Key=first'),
                 ('--where=start', '--trailer', 'Acked-by: A', '--where=end', '--trailer', 'Update=ok')]:
        yield step('interpret-trailers', *opts, data=msg)
    yield step('-c', 'trailer.key.where=before', '-c', 'trailer.key.ifexists=replace',
               'interpret-trailers', '--trailer', 'Key=new', data=b'Subject\n\nKey: old\n\nConflicts:\n\tf\n')
    yield step('-c', 'trailer.fix.ifexists=doNothing', 'interpret-trailers', '--trailer', 'fix=two',
               data=b'Subject\n\nFixes: one\n')
    yield step('interpret-trailers', '--trailer', 'Reviewed-by=R', data=b'Subject')
    yield step('interpret-trailers', '--parse', data=b'Subject\n\nnot: trailer\nplain\n')
    yield step('-c', 'trailer.r.key=Reviewed-by: ', 'interpret-trailers', '--trailer', 'r=R', data=b'Subject\n')
    yield step('-c', 'trailer.separators==', 'interpret-trailers', '--trailer', 'Key=new',
               data=b'Subject\n\nSigned-off-by: Test <test@example.org>\n')


def patch_ids(r):
    r.write('a', b'one\ntwo\nthree\n')
    r.write('b', b'binary\0file')
    r.write('z', b'no newline')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'root')
    r.write('a', b'one\ntwo words \t\nthree\n')
    r.write('b', b'binary\0files')
    r.write('z', b'now with newline\n')
    r.setup('commit', '-qam', 'second')
    log = r.setup('log', '--binary', '--full-index', '-p', '--root')
    for option in ['--stable', '--unstable', '--verbatim']:
        yield step('patch-id', option, data=log)
    yield step('patch-id', data=r.setup('format-patch', '--stdout', '--root'))
    yield step('-c', 'patchid.stable=true', 'patch-id', data=r.setup('diff', 'HEAD~', 'HEAD'))


def names(r):
    r.write('f', b'one')
    r.setup('add', 'f')
    r.setup('commit', '-qm', 'root')
    r.setup('tag', '-a', 'v1', '-m', 'one')
    r.write('f', b'two')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', 'light')
    r.write('f', b'three')
    r.setup('commit', '-qam', 'third')
    yield step('name-rev', 'HEAD', 'HEAD~1', 'HEAD~2', 'v1')
    yield step('name-rev', '--tags', '--name-only', 'HEAD', 'HEAD~1', 'HEAD~2')
    yield step('name-rev', '--refs=refs/heads/*', 'HEAD~1', 'HEAD~2')
    yield step('name-rev', '--tags', '--exclude=light', '--no-undefined', '--always', 'HEAD')
    for date, target in ((2000000000, None), (1999999900, 'HEAD~1'), (1999800000, 'HEAD~2')):
        r.env['GIT_AUTHOR_DATE'] = r.env['GIT_COMMITTER_DATE'] = f'{date} +0000'
        r.setup('commit', '--allow-empty', '-qm', f'clock {date}')
        if target:
            yield step('name-rev', '--refs=refs/heads/main', target)


def attributes(r):
    r.write('.gitattributes', b'*.txt text label=first\n*.bin -diff\n')
    r.write('sub/.gitattributes', b'*.txt label=nested -text\n')
    r.write('sub/a.txt', b'text\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attributes')
    r.write('.gitattributes', b'*.txt label=second\n')
    yield step('check-attr', 'text', 'label', '--', 'a.txt', 'sub/a.txt', 'missing/a.txt')
    yield step('check-attr', '--cached', 'diff', 'text', 'label', '--', 'a.txt', 'b.bin')
    yield step('check-attr', '--source=HEAD', 'label', 'a.txt', 'sub/a.txt')
    yield step('check-attr', '-z', '--stdin', 'label', 'text', data=b'a.txt\0sub/a.txt\0odd\tname.txt\0')
    yield step('check-attr', 'builtin_objectmode', 'sub/a.txt')


def ignores(r):
    r.write('.gitignore', b'*.log\n!keep.log\nbuild/\n')
    r.write('src/.gitignore', b'*.o\n!main.o\n')
    r.write('tracked.log', b'known')
    r.setup('add', '-f', 'tracked.log')
    names = ['a.log', 'keep.log', 'tracked.log', 'build/bin', 'src/lib.o', 'src/main.o', 'none']
    yield step('check-ignore', *names)
    yield step('check-ignore', '-vn', *names)
    yield step('check-ignore', '--no-index', '-v', 'tracked.log')
    yield step('check-ignore', '-q', 'keep.log')
    yield step('check-ignore', '--stdin', '-zvn', data=b'\0'.join(n.encode() for n in names) + b'\0')
    yield step('check-ignore', '--stdin', data=b'"tab\\tname.log"\n')


def whitespace(r):
    raw = b'\n# comment\n  heading  \r\n\n\t\n// note\n\tindent\nlast\x0c'
    yield step('stripspace', data=raw)
    yield step('stripspace', '-s', data=raw)
    yield step('stripspace', '-c', data=raw)
    yield step('-c', 'core.commentString=//', 'stripspace', '--strip-comments', data=raw)
    yield step('-c', 'core.commentChar=;', 'stripspace', '--comment-lines', data=raw)


cases = {'patches.hash': hashing, 'patches.trees': trees, 'patches.unpack': unpack,
         'patches.stripspace': whitespace, 'patches.ignore': ignores, 'patches.attrs': attributes,
         'patches.describe': descriptions, 'patches.names': names, 'patches.patch-id': patch_ids,
         'patches.trailers': trailers, 'patches.identities': identities, 'patches.cherry': cherry,
         'patches.range-diff': range_diff, 'patches.format-link': format_link,
         'patches.converted-moves': converted_moves,
         'patches.converted-search': converted_search,
         'patches.converted-binary': converted_binary,
         'patches.converted-additions': converted_additions,
         'patches.converted-copies': converted_copies,
         'patches.converted-stats': converted_stats,
         'patches.converted-records': converted_records,
         'patches.converted-record-order': converted_record_order,
         'patches.converted-record-moves': converted_record_moves,
         'patches.converted-check': converted_check,
         'patches.converted-check-views': converted_check_views,
         'patches.converted-filtered-stats': converted_filtered_stats,
         'patches.converted-record-index': converted_record_index,
         'patches.converted-order': converted_order,
         'patches.converted-probes': converted_probes,
         'patches.converted-plumbing': converted_plumbing,
         'patches.external-moves': external_moves,
         'patches.external-copies': external_copies,
         'patches.external-sections': external_sections,
         'patches.external-named': external_named,
         'patches.external-probes': external_probes,
         'patches.external-results': external_results,
         'patches.external-passes': external_passes,
         'patches.external-staged': external_staged,
         'patches.external-worktree': external_worktree,
         'patches.external-binary': external_binary,
         'patches.diff-drivers': diff_drivers, 'patches.diff-conflicts': diff_conflicts,
         'patches.combined-gitlink': combined_gitlink,
         'patches.sparse-diff-index': sparse_diff_index, 'patches.patch-range': patch_range,
         'patches.diff-copy-exact': diff_copy_exact,
         'patches.diff-copy-basename': diff_copy_basename,
         'patches.diff-copy-rank': diff_copy_rank,
         'patches.diff-copy-shortcut': diff_copy_shortcut,
         'patches.diff-copy-degrade': diff_copy_degrade,
         'patches.diff-copy-skip': diff_copy_skip,
         'patches.diff-copy-reuse': diff_copy_reuse,
         'patches.diff-copy-reverse': diff_copy_reverse,
         'patches.diff-copy-worktree': diff_copy_worktree,
         'patches.diff-rename-empty': diff_rename_empty,
         'patches.diff-option-values': diff_option_values,
         'patches.diff-option-literals': diff_option_literals,
         'patches.diff-option-context': diff_option_context,
         'patches.diff-option-stats': diff_option_stats,
         'patches.diff-option-markers': diff_option_markers,
         'patches.diff-option-missing': diff_option_missing,
         'patches.diff-option-invalid': diff_option_invalid,
         'patches.diff-option-abbrev': diff_option_abbrev,
         'patches.diff-option-files': diff_option_files,
         'patches.apply-option-conflicts': apply_option_conflicts,
         'patches.diff-pair-options': diff_pair_options,
         'patches.path-cherry': path_cherry,
         'patches.remerge': remerge,
         'patches.clipped-log': clipped_log,
         'patches.mail-details': mail_details,
         'patches.mail-outputs': mail_outputs,
         'patches.mail-output-replace': mail_output_replace,
         'patches.mail-output-numbered': mail_output_numbered,
         'patches.mail-cover-serial': mail_cover_serial,
         'patches.mail-zero-serial': mail_zero_serial,
         'patches.mail-integer-options': mail_integer_options,
         'patches.mail-integer-errors': mail_integer_errors,
         'patches.mail-serial-resets': mail_serial_resets,
         'patches.mail-auto-number': mail_auto_number,
         'patches.mail-cover-list-reset': mail_cover_list_reset,
         'patches.mail-cover-branches': mail_cover_branches,
         'patches.mail-cover-ranges': mail_cover_ranges,
         'patches.mail-cover-paragraphs': mail_cover_paragraphs,
         'patches.mail-cover-files': mail_cover_files,
         'patches.mail-cover-auto': mail_cover_auto,
         'patches.mail-list-tabs': mail_list_tabs,
         'patches.mail-list-decorations': mail_list_decorations,
         'patches.mail-cover-detached': mail_cover_detached,
         'patches.mail-list-counts': mail_list_counts,
         'patches.mail-list-fields': mail_list_fields,
         'patches.mail-list-map': mail_list_map,
         'patches.mail-list-groups': mail_list_groups,
         'patches.mail-list-subjects': mail_list_subjects,
         'patches.mail-cover-transfer': mail_cover_transfer,
         'patches.mail-cover-sender': mail_cover_sender,
         'patches.mail-sender-phrases': mail_sender_phrases,
         'patches.mail-sender-errors': mail_sender_errors,
         'patches.mail-sender-overrides': mail_sender_overrides,
         'patches.mail-sender-identity': mail_sender_identity,
         'patches.mail-sender-dates': mail_sender_dates,
         'patches.mail-sender-fields': mail_sender_fields,
         'patches.mail-sender-files': mail_sender_files,
         'patches.mail-sender-no-date': mail_sender_no_date,
         'patches.mail-output-options': mail_output_options,
         'patches.mail-output-binding': mail_output_binding,
         'patches.mail-required-values': mail_required_values,
         'patches.mail-revision-values': mail_revision_values,
         'patches.mail-file-operands': mail_file_operands,
         'patches.mail-undo-options': mail_undo_options,
         'patches.mail-creation-factor': mail_creation_factor,
         'patches.mail-stat-switches': mail_stat_switches,
         'patches.mail-clusters': mail_clusters,
         'patches.mail-cluster-output': mail_cluster_output,
         'patches.mail-cluster-tail': mail_cluster_tail,
         'patches.mail-end-options': mail_end_options,
         'patches.mail-flag-values': mail_flag_values,
         'patches.mail-option-typos': mail_option_typos,
         'patches.mail-completion': mail_completion,
         'patches.mail-progress': mail_progress,
         'patches.mail-context': mail_context,
         'patches.mail-algorithms': mail_algorithms,
         'patches.mail-whitespace': mail_whitespace,
         'patches.mail-cover-diff': mail_cover_diff,
         'patches.mail-interdiff-options': mail_interdiff_options,
         'patches.mail-stat-values': mail_stat_values,
         'patches.mail-stat-default': mail_stat_default,
         'patches.mail-diff-errors': mail_diff_errors,
         'patches.mail-diff-operands': mail_diff_operands,
         'patches.mail-pickaxe': mail_pickaxe,
         'patches.mail-pickaxe-modes': mail_pickaxe_modes,
         'patches.mail-pickaxe-fold': mail_pickaxe_fold,
         'patches.mail-pickaxe-operands': mail_pickaxe_operands,
         'patches.mail-pickaxe-conflicts': mail_pickaxe_conflicts,
         'patches.mail-objects': mail_objects,
         'patches.diff-objects': diff_objects,
         'patches.directory-objects': directory_objects,
         'patches.directory-records': directory_records,
         'patches.directory-status': directory_status,
         'patches.directory-patches': directory_patches,
         'patches.directory-weights': directory_weights,
         'patches.directory-moves': directory_moves,
         'patches.directory-stream': directory_stream,
         'patches.directory-pickaxe': directory_pickaxe,
         'patches.directory-selection': directory_selection,
         'patches.mail-directory-objects': mail_directory_objects,
         'patches.mail-directory-parts': mail_directory_parts,
         'patches.mail-sections': mail_sections,
         'patches.diff-pickaxe-lines': diff_pickaxe_lines,
         'patches.mail-detection': mail_detection,
         'patches.mail-copy-modes': mail_copy_modes,
         'patches.mail-scores': mail_scores,
         'patches.mail-rewrites': mail_rewrites,
         'patches.mail-rename-limit': mail_rename_limit,
         'patches.mail-diff-labels': mail_diff_labels,
         'patches.mail-diff-widths': mail_diff_widths,
         'patches.mail-diff-paths': mail_diff_paths,
         'patches.mail-detection-errors': mail_detection_errors,
         'patches.mail-counts': mail_counts,
         'patches.mail-oldest': mail_oldest,
         'patches.mail-oldest-matches': mail_oldest_matches,
         'patches.mail-oldest-encoding': mail_oldest_encoding,
         'patches.mail-oldest-output': mail_oldest_output,
         'patches.mail-oldest-errors': mail_oldest_errors,
         'patches.mail-tip-order': mail_tip_order,
         'patches.mail-tip-ranges': mail_tip_ranges,
         'patches.mail-tip-switches': mail_tip_switches,
         'patches.mail-identities': mail_identities,
         'patches.mail-search-modes': mail_search_modes,
         'patches.mail-search-logic': mail_search_logic,
         'patches.mail-search-limits': mail_search_limits,
         'patches.mail-search-operands': mail_search_operands,
         'patches.mail-search-notes': mail_search_notes,
         'patches.mail-note-sources': mail_note_sources,
         'patches.mail-ascii-output': mail_ascii_output,
         'patches.mail-western-output': mail_western_output,
         'patches.mail-central-output': mail_central_output,
         'patches.mail-encoded-source': mail_encoded_source,
         'patches.mail-encoding-selection': mail_encoding_selection,
         'patches.mail-encoding-oldest': mail_encoding_oldest,
         'patches.mail-encoding-parts': mail_encoding_parts,
         'patches.mail-encoding-headers': mail_encoding_headers,
         'patches.mail-note-encoding': mail_note_encoding,
         'patches.mail-note-filter': mail_note_filter,
         'patches.mail-note-fallback': mail_note_fallback,
         'patches.mail-encoding-files': mail_encoding_files,
         'patches.mail-encoding-labels': mail_encoding_labels,
         'patches.mail-note-separator': mail_note_separator,
         'patches.mail-note-empty': mail_note_empty,
         'patches.mail-subject-lines': mail_subject_lines,
         'patches.mail-body-blanks': mail_body_blanks,
         'patches.mail-empty-titles': mail_empty_titles,
         'patches.mail-signed-parts': mail_signed_parts,
         'patches.mail-signed-trailers': mail_signed_trailers,
         'patches.mail-signoff-dedup': mail_signoff_dedup,
         'patches.mail-signoff-config': mail_signoff_config,
         'patches.mail-signed-notes': mail_signed_notes,
         'patches.mail-part-signoff': mail_part_signoff,
         'patches.mail-limit-errors': mail_limit_errors,
         'patches.mail-skip-matches': mail_skip_matches,
         'patches.mail-cover-boundaries': mail_cover_boundaries,
         'patches.mail-reverse': mail_reverse,
         'patches.mail-dates': mail_dates,
         'patches.mail-skew': mail_skew,
         'patches.mail-parent-limits': mail_parent_limits,
         'patches.shallow-tree': shallow_tree,
         'patches.shallow-merge': shallow_merge,
         'patches.graft-single': graft_single,
         'patches.graft-merge': graft_merge,
         'patches.shallow-mail': shallow_mail,
         'patches.shallow-merge-mail': shallow_merge_mail,
         'patches.graft-single-mail': graft_single_mail,
         'patches.graft-merge-mail': graft_merge_mail,
         'patches.graft-patch-ids': graft_patch_ids,
         'patches.shallow-series': shallow_series,
         'patches.graft-requests': graft_requests,
         'patches.replacement-mail': replacement_mail,
         'patches.replacement-cover': replacement_cover,
         'patches.replacement-merges': replacement_merges,
         'patches.replacement-tip': replacement_tip,
         'patches.replacement-boundaries': replacement_boundaries,
         'patches.replacement-cherry': replacement_cherry,
         'patches.replacement-second-parent': replacement_second_parent,
         'patches.replacement-shallow': replacement_shallow,
         'patches.replacement-pairs': replacement_pairs,
         'patches.replacement-tree': replacement_tree,
         'patches.replacement-index': replacement_index,
         'patches.replacement-symmetric': replacement_symmetric,
         'patches.replacement-first': replacement_first,
         'patches.replacement-second': replacement_second,
         'patches.replacement-remerge': replacement_remerge,
         'patches.replacement-controls': replacement_controls,
         'patches.replacement-ranges': replacement_ranges,
         'patches.replacement-base': replacement_base,
         'patches.replacement-disabled': replacement_disabled,
         'patches.mail-merge-selection': mail_merge_selection,
         'patches.mail-merge-modes': mail_merge_modes,
         'patches.mail-merge-separate': mail_merge_separate,
         'patches.anchor-options': anchor_options,
         'patches.combined-anchors': combined_anchors,
         'patches.stream-anchors': stream_anchors,
         'patches.stage-anchors': stage_anchors,
         'patches.mail-merge-anchors': mail_merge_anchors,
         'patches.mail-merge-rotation': mail_merge_rotation,
         'patches.mail-merge-ordered-search': mail_merge_ordered_search,
         'patches.check-postimages': check_postimages,
         'patches.check-exact-lines': check_exact_lines,
         'patches.check-relative-paths': check_relative_paths,
         'patches.check-stream-attributes': check_stream_attributes,
         'patches.mail-merge-combined': mail_merge_combined,
         'patches.mail-merge-files': mail_merge_files,
         'patches.mail-merge-empty': mail_merge_empty,
         'patches.mail-merge-cover': mail_merge_cover,
         'patches.mail-merge-config': mail_merge_config,
         'patches.mail-merge-errors': mail_merge_errors,
         'patches.combined-labels': combined_labels,
         'patches.mail-merge-walk': mail_merge_walk,
         'patches.mail-output-nested': mail_output_nested,
         'patches.mail-output-config': mail_output_config,
         'patches.am-messages': am_messages,
         'patches.am-no-letters': am_no_letters,
         'patches.am-stgit-headers': am_stgit_headers,
         'patches.am-stgit-series': am_stgit_series,
         'patches.am-stgit-date': am_stgit_date,
         'patches.am-hg-series': am_hg_series,
         'patches.am-hg-recovery': am_hg_recovery,
         'patches.am-hg-dates': am_hg_dates,
         'patches.am-stdin-format': am_stdin_format,
         'patches.am-detect-errors': am_detect_errors,
         'patches.am-empty-conversion': am_empty_conversion,
         'patches.am-folded-headers': am_folded_headers,
         'patches.am-empty-dirty': am_empty_dirty,
         'patches.am-maildir-member': am_maildir_member,
         'patches.am-bare-member': am_bare_member,
         'patches.am-selection': am_selection,
         'patches.am-hook-edits': am_hook_edits,
         'patches.am-index-refresh': am_index_refresh,
         'patches.am-cleanup-refresh': am_cleanup_refresh,
         'patches.am-attributes': am_attributes,
         'patches.am-rules-same': lambda r: am_rule_change(r, same=True),
         'patches.am-rules-later': am_rule_change,
         'patches.am-rules-edit': lambda r: am_rule_change(r, 'd/', old=b'*.txt text eol=lf\n', same=True),
         'patches.am-rules-replace': lambda r: am_rule_change(r, old=b'*.txt text eol=crlf\n', three=True),
         'patches.am-rules-remove': lambda r: am_rule_change(r, 'd/', old=b'*.txt ident\n', new=None, three=True),
         'patches.am-rules-wide': lambda r: am_rule_change(r, 'd/', new=b'*.txt working-tree-encoding=UTF-16LE\n'),
         'patches.am-rules-layers': am_rule_layers,
         'patches.am-rules-conflict': am_rule_conflict,
         'patches.am-rules-transient': am_rule_transient,
         'patches.worktrees': patch_worktrees,
         'patches.am-sparse-structural': am_sparse_structural,
         'patches.am-sparse-move': am_sparse_move,
         'patches.apply-sparse-delete': apply_sparse_delete,
         'patches.apply-sparse-cached': apply_sparse_cached,
         'patches.apply-sparse-check': apply_sparse_check,
         'patches.apply-sparse-sibling': apply_sparse_sibling,
         'patches.diff-sparse-present': diff_sparse_present,
         'patches.combined-paths': combined_paths,
         'patches.reverse-combined': reverse_combined,
         'patches.reverse-multi': reverse_multi,
         'patches.reverse-selection': reverse_selection,
         'patches.reverse-copies': reverse_copies,
         'patches.reverse-stream': reverse_stream,
         'patches.reverse-separate': reverse_separate,
         'patches.separate-headings': separate_headings,
         'patches.separate-notes': separate_notes,
         'patches.separate-labels': separate_labels,
         'patches.separate-modes': separate_modes,
         'patches.separate-overrides': separate_overrides,
         'patches.separate-arguments': separate_arguments,
         'patches.separate-revisions': separate_revisions,
         'patches.separate-checks': separate_checks,
         'patches.separate-selection': separate_selection,
         'patches.separate-octopus': separate_octopus,
         'patches.stream-parent-modes': stream_parent_modes,
         'patches.separate-late-miss': separate_late_miss,
         'patches.remerge-directories': remerge_directories,
         'patches.remerge-sources': remerge_sources,
         'patches.remerge-source-paths': remerge_source_paths,
         'patches.remerge-rewrites': remerge_rewrites,
         'patches.stream-remerge-sources': stream_remerge_sources,
         'patches.remerge-directory-objects': remerge_directory_objects,
         'patches.rewrite-destinations': rewrite_destinations,
         'patches.rewrite-reverse-labels': rewrite_reverse_labels,
         'patches.stream-remerge': stream_remerge,
         'patches.stream-remerge-parents': stream_remerge_parents,
         'patches.stream-remerge-headings': stream_remerge_headings,
         'patches.stream-remerge-results': stream_remerge_results,
         'patches.stream-remerge-selection': stream_remerge_selection,
         'patches.stream-remerge-order': stream_remerge_order,
         'patches.stream-remerge-initial': stream_remerge_initial,
         'patches.stream-quick-selection': stream_quick_selection,
         'patches.remerge-modes': remerge_modes,
         'patches.remerge-headings': remerge_headings,
         'patches.remerge-selection': remerge_selection,
         'patches.remerge-quick': remerge_quick,
         'patches.remerge-checks': remerge_checks,
         'patches.remerge-notifications': remerge_notifications,
         'patches.remerge-labels': remerge_labels,
         'patches.remerge-paint': remerge_paint,
         'patches.remerge-octopus': remerge_octopus,
         'patches.reverse-remerge': reverse_remerge,
         'patches.remerge-order': remerge_order,
         'patches.remerge-headers': remerge_headers,
         'patches.remerge-clean-order': remerge_clean_order,
         'patches.multi-rotation': multi_rotation,
         'patches.multi-selection': multi_selection,
         'patches.multi-fast-stats': multi_fast_stats,
         'patches.multi-operands': multi_operands,
         'patches.multi-tags': multi_tags,
         'patches.multi-late-miss': multi_late_miss,
         'patches.multi-paths': multi_paths,
         'patches.combined-mode-lines': combined_mode_lines,
         'patches.multi-results': multi_results,
         'patches.multi-quick': multi_quick,
         'patches.combined-tree-results': combined_tree_results,
         'patches.combined-tree-quick': combined_tree_quick,
         'patches.combined-stream-quick': combined_stream_quick,
         'patches.combined-word-modes': combined_word_modes,
         'patches.combined-option-errors': combined_option_errors,
         'patches.combined-fast-rotation': combined_fast_rotation,
         'patches.combined-fast-stats': combined_fast_stats,
         'patches.combined-parent-rotation': combined_parent_rotation,
         'patches.combined-parent-order': combined_parent_order,
         'patches.combined-rotation-filter': combined_rotation_filter,
         'patches.combined-rotation-errors': combined_rotation_errors,
         'patches.combined-late-miss': combined_late_miss,
         'patches.combined-empty-rotation': combined_empty_rotation,
         'patches.combined-rotation-copies': combined_rotation_copies,
         'patches.combined-rotation-search': combined_rotation_search,
         'patches.stream-combined-order': stream_combined_order,
         'patches.stream-combined-rotation': stream_combined_rotation,
         'patches.stream-combined-initial': stream_combined_initial,
         'patches.combined-pickaxe': combined_pickaxe,
         'patches.combined-search-stats': combined_search_stats,
         'patches.combined-search-all': combined_search_all,
         'patches.combined-status': combined_status,
         'patches.combined-search-binary': combined_search_binary,
         'patches.combined-object-stats': combined_object_stats,
         'patches.combined-object-filters': combined_object_filters,
         'patches.mail-merge-objects': mail_merge_objects,
         'patches.combined-rewrites': combined_rewrites,
         'patches.combined-rewrite-filters': combined_rewrite_filters,
         'patches.combined-rewrite-sources': combined_rewrite_sources,
         'patches.mail-merge-rewrites': mail_merge_rewrites,
         'patches.combined-rename-limit': combined_rename_limit,
         'patches.separate-rename-limit': separate_rename_limit,
         'patches.separate-exact-limit': separate_exact_limit,
         'patches.separate-copy-limit': separate_copy_limit,
         'patches.separate-copy-degraded': separate_copy_degraded,
         'patches.top-level-copies': top_level_copies,
         'patches.combined-copies': combined_copies,
         'patches.combined-relative-copies': combined_relative_copies,
         'patches.combined-type-status': combined_type_status,
         'patches.combined-copy-sources': combined_copy_sources,
         'patches.combined-copy-renames': combined_copy_renames,
         'patches.mail-merge-copies': mail_merge_copies,
         'patches.mail-merge-parts': mail_merge_parts,
         'patches.mail-merge-inline': mail_merge_inline,
         'patches.separate-pickaxe': separate_pickaxe,
         'patches.mail-merge-pickaxe': mail_merge_pickaxe,
         'patches.combined-colour': combined_colour,
         'patches.combined-palette': combined_palette,
         'patches.combined-renamed': combined_renamed,
         'patches.conflict-colour': conflict_colour,
         'patches.tree-prefix': tree_prefix,
         'patches.tree-parent-prefix': tree_parent_prefix,
         'patches.tree-decorations': tree_decorations,
         'patches.stream-decorations': stream_decorations,
         'patches.tree-decoration-fields': tree_decoration_fields,
         'patches.tree-decoration-colour': tree_decoration_colour,
         'patches.tree-decoration-selection': tree_decoration_selection,
         'patches.tree-decoration-arguments': tree_decoration_arguments,
         'patches.tree-heading-verifier': tree_heading_verifier,
         'patches.signed-fields': signed_fields,
         'patches.signed-direct': signed_direct,
         'patches.signed-selection': signed_selection,
         'patches.signed-parents': signed_parents,
         'patches.signed-merges': signed_merges,
         'patches.signed-initial': signed_initial,
         'patches.tree-heading-styles': tree_heading_styles,
         'patches.tree-heading-ranges': tree_heading_ranges,
         'patches.tree-heading-options': tree_heading_options,
         'patches.tree-pretty-prefix': tree_pretty_prefix,
         'patches.tree-pretty-selection': tree_pretty_selection,
         'patches.tree-pretty-status': tree_pretty_status,
         'patches.combined-widths': combined_widths,
         'patches.combined-sections': combined_sections,
         'patches.conflict-widths': conflict_widths,
         'patches.diff-raw-widths': diff_raw_widths,
         'patches.stream-checks': stream_checks,
         'patches.stream-check-selection': stream_check_selection,
         'patches.stream-content-exit': stream_content_exit,
         'patches.stream-space-filters': stream_space_filters,
         'patches.stream-hunks': stream_hunks,
         'patches.stream-merge-filters': stream_merge_filters,
         'patches.stream-paint': stream_paint,
         'patches.stream-words': stream_words,
         'patches.stream-render-errors': stream_render_errors,
         'patches.stream-binary': stream_binary,
         'patches.stream-stats': stream_stats,
         'patches.stream-tree-pairs': stream_tree_pairs,
         'patches.stream-detection': stream_detection,
         'patches.stream-limits': stream_limits,
         'patches.stream-search': stream_search,
         'patches.stream-subjects': stream_subjects,
         'patches.stream-exit': stream_exit,
         'patches.stream-attributes': stream_attributes,
         'patches.stream-separate': stream_separate,
         'patches.stream-combined': stream_combined,
         'patches.stream-merge-search': stream_merge_search,
         'patches.stream-merge-copies': stream_merge_copies,
         'patches.stream-merge-advice': stream_merge_advice,
         'patches.stream-merge-empty-side': stream_merge_empty_side,
         'patches.stream-octopus': stream_octopus,
         'patches.stream-parent-replacements': stream_parent_replacements,
         'patches.stream-mail-bodies': stream_mail_bodies,
         'patches.stream-mail-headers': stream_mail_headers,
         'patches.stream-mail-encoding': stream_mail_encoding,
         'patches.stream-mail-empty': stream_mail_empty,
         'patches.stream-mail-notes': stream_mail_notes,
         'patches.stream-mail-merges': stream_mail_merges,
         'patches.stream-mail-alias': stream_mail_alias,
         'patches.stream-parent-ids': stream_parent_ids,
         'patches.stream-parent-labels': stream_parent_labels,
         'patches.stream-describe': stream_describe,
         'patches.stream-dates': stream_dates,
         'patches.stream-tabs': stream_tabs,
         'patches.stream-output-encoding': stream_output_encoding,
         'patches.stream-display-errors': stream_display_errors,
         'patches.stream-pretty-styles': stream_pretty_styles,
         'patches.stream-pretty-separators': stream_pretty_separators,
         'patches.stream-pretty-widths': stream_pretty_widths,
         'patches.stream-pretty-parents': stream_pretty_parents,
         'patches.stream-pretty-notes': stream_pretty_notes,
         'patches.stream-pretty-aliases': stream_pretty_aliases,
         'patches.stream-pretty-encoding': stream_pretty_encoding,
         'patches.stream-pretty-selection': stream_pretty_selection,
         'patches.stream-initial-commit': stream_initial_commit,
         'patches.stream-initial-pairs': stream_initial_pairs,
         'patches.stream-initial-ranges': stream_initial_ranges,
         'patches.stream-initial-advice': stream_initial_advice,
         'patches.stream-initial-exit': stream_initial_exit,
         'patches.stream-initial-errors': stream_initial_errors,
         'patches.stream-chunks': stream_chunks,
         'patches.stream-object-types': stream_object_types,
         'patches.pair-detection': pair_detection,
         'patches.pair-relative': pair_relative,
         'patches.pair-order': pair_order,
         'patches.pair-order-filters': pair_order_filters,
         'patches.pair-copy-order': pair_copy_order,
         'patches.pair-copy-search': pair_copy_search,
         'patches.diff-copy-selection': diff_copy_selection,
         'patches.pair-rewrites': pair_rewrites,
         'patches.pair-similarity': pair_similarity,
         'patches.pair-limits': pair_limits,
         'patches.pair-chunks': pair_chunks,
         'patches.pair-stats': pair_stats,
         'patches.pair-records': pair_records,
         'patches.pair-hunks': pair_hunks,
         'patches.pair-selection': pair_selection,
         'patches.pair-results': pair_results,
         'patches.pair-reverse': pair_reverse,
         'patches.pair-arguments': pair_arguments,
         'patches.plumbing-usage': plumbing_usage,
         'patches.plumbing-revisions': plumbing_revisions,
         'patches.stage-names': stage_names,
         'patches.stage-counts': stage_counts,
         'patches.stage-arguments': stage_arguments,
         'patches.stage-objects': stage_objects,
         'patches.stage-search': stage_search,
         'patches.stage-reverse': stage_reverse,
         'patches.stage-rotation': stage_rotation,
         'patches.stage-combined': stage_combined,
         'patches.stage-prefixes': stage_prefixes,
         'patches.stage-missing': stage_missing,
         'patches.stage-unchanged': stage_unchanged,
         'patches.stage-destinations': stage_destinations,
         'patches.stage-one-sided': stage_one_sided,
         'patches.stage-batches': stage_batches,
         'patches.plumbing-objects': plumbing_objects,
         'patches.worktree-object-ids': worktree_object_ids,
         'patches.stale-object-ids': stale_object_ids,
         'patches.intent-object-ids': intent_object_ids,
         'patches.detected-object-ids': detected_object_ids,
         'patches.plumbing-object-errors': plumbing_object_errors,
         'patches.plumbing-rotation': plumbing_rotation,
         'patches.rotation-selection': rotation_selection,
         'patches.tree-rotation': tree_rotation,
         'patches.stream-rotation': stream_rotation,
         'patches.stream-order-file': stream_order_file,
         'patches.stream-relative-paths': stream_relative_paths,
         'patches.filtered-raw-ids': filtered_raw_ids,
         'patches.preview-prefixes': preview_prefixes,
         'patches.diff-stream-widths': diff_stream_widths,
         'patches.diff-config-widths': diff_config_widths,
         'patches.filesystem-widths': filesystem_widths,
         'patches.commit-trailers': commit_trailers,
         'patches.everyday': everyday,
         'patches.filesystem-output': filesystem_output,
         'patches.filesystem-output-empty': filesystem_output_empty,
         'patches.filesystem-output-stream': filesystem_output_stream,
         'patches.filesystem-output-prefix': filesystem_output_prefix,
         'patches.filesystem-output-check': filesystem_output_check,
         'patches.filesystem-output-binary': filesystem_output_binary,
         'patches.quoted-labels': quoted_labels,
         'patches.coloured-labels': coloured_labels,
         'patches.filesystem-labels': filesystem_labels,
         'patches.record-prefixes': record_prefixes,
         'patches.filesystem-prefixes': filesystem_prefixes,
         'patches.check-prefixes': check_prefixes,
         'patches.combined-prefixes': combined_prefixes,
         'patches.combined-records': combined_records,
         'patches.diff-output-replace': diff_output_replace,
         'patches.filesystem-order': filesystem_order,
         'patches.filesystem-trailing': filesystem_trailing,
         'patches.filesystem-literals': filesystem_literals,
         'patches.filesystem-pathspec': filesystem_pathspec,
         'patches.filesystem-depth': filesystem_depth,
         'patches.filesystem-abbrev': filesystem_abbrev,
         'patches.filesystem-usage': filesystem_usage,
         'patches.filesystem-formats': filesystem_formats,
         'patches.filesystem-compact': filesystem_compact,
         'patches.filesystem-dirstat': filesystem_dirstat,
         'patches.filesystem': filesystem,
         'patches.builtin-attributes': builtin_attributes,
         'patches.algorithms': _patch_pairs.algorithms,
         'patches.apply-inputs': apply_inputs,
         'patches.am-upkeep': am_upkeep,
         'patches.am-copy-rules': am_copy_rules,
         'patches.selected-mail': selected_mail,
         'patches.reroll-mail': reroll_mail,
         'patches.sender-mail': sender_mail,
         'patches.signature-mail': signature_mail,
         'patches.patch-encoding': patch_encoding,
         'patches.am-no-utf8': am_no_utf8,
         'patches.mail-latin1': mail_latin1,
         'patches.diff-attr-staged': diff_attr_staged,
         'patches.diff-attr-missing': diff_attr_missing,
         'patches.diff-attr-delta': diff_attr_delta,
         'patches.diff-attr-files': diff_attr_files,
         'patches.diff-attr-unmerged': diff_attr_unmerged,
         'patches.diff-attr-history': diff_attr_history,
         'patches.diff-attr-copies': diff_attr_copies,
         'patches.diff-attr-reverse': diff_attr_reverse,
         'patches.diff-attr-absent-index': diff_attr_absent_index,
         'patches.diff-attr-absent-work': diff_attr_absent_work,
         'patches.diff-attr-absent-tree': diff_attr_absent_tree,
         'patches.diff-attr-absent-copies': diff_attr_absent_copies,
         'patches.diff-mode-work': diff_mode_work,
         'patches.diff-mode-index': diff_mode_index,
         'patches.diff-mode-tree': diff_mode_tree,
         'patches.diff-mode-absent': diff_mode_absent,
         'patches.diff-mode-exclusion': diff_mode_exclusion,
         'patches.diff-mode-batch': diff_mode_batch,
         'patches.diff-mode-pruning': diff_mode_pruning,
         'patches.diff-mode-subtree': diff_mode_subtree,
         'patches.diff-mode-deleted': diff_mode_deleted,
         'patches.diff-mode-copies': diff_mode_copies,
         'patches.diff-selection': diff_selection,
         'patches.pickaxe-filter': pickaxe_filter,
         'patches.rename-size': rename_size,
         'patches.indexed-rejects': indexed_rejects,
         'patches.verbose-apply': verbose_apply,
         'patches.mail-transport': mail_transport,
         'patches.series-comparison': series_comparison,
         'patches.stat-headers': stat_headers,
         'patches.sequence-summary': sequence_summary,
         'patches.rewrite-scores': rewrite_scores,
         'patches.rewrite-paths': rewrite_paths,
         'patches.merge-regions': merge_regions,
         'patches.ordered-summary': ordered_summary,
         'patches.staged-rename': staged_rename,
         'patches.missing-blobs': missing_blobs,
         'patches.diff-sources': diff_sources,
         'patches.trailer-edit': trailer_edit,
         'patches.trailer-repeat': trailer_repeat,
         'patches.trailer-files': trailer_files,
         'patches.trailer-drafts': trailer_drafts,
         'patches.trailer-reset': trailer_reset,
         'patches.am-resume': am_resume,
         'patches.am-retire': am_retire,
         'patches.am-stage-modes': am_stage_modes,
         'patches.am-mode-conflict': am_mode_conflict,
         'patches.am-binary-merge': am_binary_merge,
         'patches.am-mode-only': am_mode_only,
         'patches.am-add-conflict': am_add_conflict,
         'patches.am-deleted-preimage': am_deleted_preimage,
         'patches.am-clean-fallback': am_clean_fallback,
         'patches.am-merge-cache': am_merge_cache,
         'patches.am-added-paths': am_added_paths,
         'patches.am-torn-next': am_torn_next,
         'patches.am-torn-last': am_torn_last,
         'patches.am-abort': am_abort,
         'patches.ancestor-check': ancestor_check,
         'patches.ancestor-write': ancestor_write,
         'patches.ancestor-cached': ancestor_cached,
         'patches.ancestor-modes': ancestor_modes,
         'patches.ancestor-failed': ancestor_failed,
         'patches.ancestor-metadata': ancestor_metadata,
         'patches.ancestor-filtered': ancestor_filtered,
         'patches.ancestor-operands': ancestor_operands,
         'patches.ancestor-whitespace': ancestor_whitespace,
         'patches.ancestor-verbosity': ancestor_verbosity,
         'patches.apply-ancestor': apply_ancestor,
         'patches.ancestor-blob': ancestor_blob,
         'patches.apply-operands': apply_operands,
         'patches.inline-colour': inline_colour,
         'patches.apply-text': apply_text, 'patches.apply-paths': apply_paths,
         'patches.apply-binary': apply_binary, 'patches.apply-three': apply_three,
         'patches.format-patch': format_patch, 'patches.mailinfo': mailinfo, 'patches.mailsplit': mailsplit,
         'patches.mailinfo-outputs': mailinfo_outputs,
         'patches.mailinfo-empty': mailinfo_empty,
         'patches.mailinfo-discard': mailinfo_discard,
         'patches.mailsplit-collision': mailsplit_collision,
         'patches.mailsplit-missing': mailsplit_missing,
         'patches.mailsplit-numbering': mailsplit_numbering,
         'patches.mailsplit-offsets': mailsplit_offsets,
         'patches.mailsplit-members': mailsplit_members,
         'patches.am-link-series': am_link_series,
         'patches.am-link-copy': am_link_copy,
         'patches.am-link-occupied': am_link_occupied,
         'patches.am-link-dirty': am_link_dirty,
         'patches.am-link-placeholder': am_link_placeholder,
         'patches.am-link-racy': am_link_racy,
         'patches.apply-link-add': apply_link_add,
         'patches.apply-link-missing': apply_link_missing,
         'patches.apply-link-type': apply_link_type,
         'patches.apply-link-move': apply_link_move,
         'patches.apply-link-copy': apply_link_copy,
         'patches.apply-destination': apply_destination,
         'patches.apply-rename-preimage': apply_rename_preimage,
         'patches.apply-rename-reject': apply_rename_reject,
         'patches.apply-sparse-obstruction': apply_sparse_obstruction,
         'patches.am-stat-preimage': am_stat_preimage,
         'patches.am-racy-failure': am_racy_failure,
         'patches.am-intent-start': am_intent_start,
         'patches.am-sparse-visible': am_sparse_visible,
         'patches.am-sparse-dirty': am_sparse_dirty,
         'patches.am-sparse-mode': am_sparse_mode,
         'patches.am-sparse-abort': am_sparse_abort,
         'patches.am-sparse-full-index': am_sparse_full_index,
         'patches.am-sparse-expected': am_sparse_expected,
         'patches.am-sparse-siblings': am_sparse_siblings,
         'patches.am-sparse-advice': am_sparse_advice,
         'patches.am-sparse-occupied': am_sparse_occupied,
         'patches.apply-missing': apply_missing, 'patches.apply-multiple': apply_multiple,
         'patches.apply-series': apply_series, 'patches.column': columns,
         'patches.am': series, 'patches.am-conflict': am_conflict,
         'patches.bundle': bundle, 'patches.bundle-create': bundle_create,
         'patches.archive': archive, 'patches.tar-id': tar_id}
