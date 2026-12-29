"""Reduced reproductions from the arm64 official suite."""
import hashlib
import struct

from . import seed, step


def checkout_head(r):
    seed(r)
    yield step('checkout', '-f', 'HEAD')


def checkout_implicit(r):
    seed(r)
    yield step('checkout', '-f', '-q')


def checkout_unborn(r):
    yield step('checkout', '-b', 'upstream')


def checkout_unmerged(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD:a').strip()
    r.setup('update-index', '--force-remove', 'a')
    r.setup('update-index', '--index-info', data=b'100644 ' + oid + b' 2\ta\n')
    yield step('checkout', '-f', 'HEAD')


def checkout_skip(r):
    seed(r)
    r.setup('update-index', '--skip-worktree', 'a')
    yield step('checkout', '-f', 'HEAD')


def gitlink(r):
    seed(r)
    r.setup('update-index', '--add', '--cacheinfo', '160000', '1' * (40 if r.algo == 'sha1' else 64), 'sub')
    yield step('commit', '-m', 'link')


def update_gitlink(r):
    seed(r)
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'one')
    r.setup('add', 'sub')
    r.setup('commit', '-qm', 'link')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'two')
    yield step('diff', '--raw', '--no-abbrev')
    yield step('add', 'sub')


def gitlink_environment(r):
    seed(r)
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, 'sub')
    r.write('sub/doc', b'original\n')
    r.setup('-C', 'sub', 'add', 'doc')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.setup('add', 'sub')
    r.setup('commit', '-qm', 'link')
    r.setup('-C', 'sub', 'config', 'core.fsmonitor', '.git/monitor')
    r.setup('-C', 'sub', 'config', 'core.fsmonitorHookVersion', '2')
    r.write('sub/.git/monitor', br'''#!/bin/sh
printf '%s:%s:%s:%s:%s\n' "$GIT_DIR" "${GIT_INDEX_FILE+set}" "${GIT_OBJECT_DIRECTORY+set}" "${GIT_WORK_TREE+set}" "${GIT_COMMON_DIR+set}" >>.git/seen
printf 'token\000/\000'
''').chmod(0o755)
    git = r.root / '.git'
    parent = dict(GIT_INDEX_FILE=git / 'index', GIT_OBJECT_DIRECTORY=git / 'objects',
                  GIT_WORK_TREE=r.root, GIT_DIR=git, GIT_COMMON_DIR=git)
    r.env.update({key: str(value) for key, value in parent.items()})
    try:
        yield step('--no-optional-locks', 'status', '--porcelain=v2', '-z')
        r.write('sub/doc', b'changed in the child\n')
        yield step('--no-optional-locks', 'status', '--porcelain=v2', '-z')
    finally:
        for key in parent:
            r.env.pop(key)


def split_add(r):
    r.write('a', b'first\n')
    r.setup('config', 'splitIndex.maxPercentChange', '100')
    r.setup('update-index', '--split-index')
    yield step('add', 'a')


def bad_modes(r):
    yield step('cat-file', '-e', '-p')


def trace_setup(r):
    r.env['GIT_TRACE_SETUP'] = '1'
    try:
        yield step('symbolic-ref', 'HEAD')
    finally:
        r.env.pop('GIT_TRACE_SETUP')


def long_log(r):
    seed(r)
    r.write('msg', b'a' * 70000)
    yield step('commit', '--allow-empty', '-F', 'msg')


def encoding(r):
    r.write('.gitattributes', b'a text working-tree-encoding=SHIFT-JIS\n')
    r.write('a', b'hi\n')
    yield step('add', '.gitattributes', 'a')


def restore_monitor(r):
    seed(r)
    r.setup('config', 'core.fsmonitor', '.git/monitor')
    r.setup('config', 'core.fsmonitorHookVersion', '2')
    r.write('.git/monitor', b'#!/bin/sh\nprintf "fixed\\000"\n').chmod(0o755)
    yield step('restore', '-S', 'a')


def checkout_tag(r):
    seed(r)
    r.setup('tag', '-am', 'one', 'v')
    yield step('checkout', 'v')


def replace_blob(r):
    seed(r)
    old = r.setup('rev-parse', 'HEAD:a').strip().decode()
    new = r.setup('hash-object', '-w', '--stdin', data=b'new\n').strip().decode()
    r.setup('replace', old, new)
    yield step('cat-file', '-p', old)


def invalid_refspec(r):
    seed(r)
    r.setup('config', 'remote.frotz.url', '.')
    r.setup('config', 'remote.frotz.push', 'refs/heads/*:refs/remotes/frotz')
    yield step('ls-remote', 'frotz')


def fetch_setup(r):
    seed(r)
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, 'source')
    r.setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'one')
    r.setup('remote', 'add', 'origin', './source')


def fetch_no_head(r):
    fetch_setup(r)
    r.setup('config', 'remote.origin.followRemoteHEAD', 'never')
    yield step('fetch', 'origin')


def fetch_object_tags(r):
    fetch_setup(r)
    r.setup('-C', 'source', 'tag', 'tree', 'HEAD^{tree}')
    yield step('fetch', 'origin')


def fetch_oid(r):
    fetch_setup(r)
    oid = r.setup('-C', 'source', 'rev-parse', 'HEAD^{tree}').strip().decode()
    yield step('fetch', '--no-tags', 'origin', oid)


def sparse_add(r):
    seed(r)
    r.setup('update-index', '--skip-worktree', 'a')
    (r.cwd / 'a').unlink()
    yield step('add', 'a')


def conflicting_index(r):
    seed(r)
    # An ordinary update-index drops the conflicting path. Construct v2 entries
    # directly so that the validation belongs to write-tree, not the fixture.
    index = r.cwd / '.git/index'
    original = index.read_bytes()
    body = b'DIRC' + struct.pack('>II', 2, 2)
    for name, mode, spec in [(b'docs', 0o160000, 'HEAD'), (b'docs/file', 0o100644, 'HEAD:a')]:
        oid = bytes.fromhex(r.setup('rev-parse', spec).decode())
        entry = bytes(24) + struct.pack('>I', mode) + bytes(12) + oid + struct.pack('>H', len(name)) + name
        body += entry + bytes(8 - len(entry) % 8)
    index.write_bytes(body + hashlib.new(r.algo, body).digest())
    try:
        yield step('write-tree')
    finally:
        index.write_bytes(original)


def fetch_config(r):
    fetch_setup(r)
    yield step('-c', 'fetch.output=bad', 'fetch', 'origin')


def fetch_helper(r):
    fetch_setup(r)
    r.setup('config', 'remote.origin.vcs', 'missing-test-helper')
    yield step('fetch', 'origin')


def fetch_graph(r):
    fetch_setup(r)
    yield step('-c', 'fetch.writeCommitGraph=true', 'fetch', 'origin')


def fetch_legacy(r):
    fetch_setup(r)
    r.write('.git/branches/legacy', b'./source#main\n')
    yield step('fetch', 'legacy')


def fetch_prune(r):
    fetch_setup(r)
    r.setup('tag', 'stale')
    yield step('fetch', 'origin', '--prune', '--prune-tags')


def fetch_bundle(r):
    fetch_setup(r)
    r.setup('-C', 'source', 'bundle', 'create', '../source.bundle', '--all')
    yield step('fetch', './source.bundle', 'main:second')


def outside(r):
    r.cwd = r.base
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.parent)
    try:
        yield step('check-ref-format', 'refs/heads/a')
    finally:
        r.cwd = r.root


def shared_refs(r):
    r.setup('config', 'core.sharedRepository', 'group')
    seed(r)
    r.setup('tag', 'v')
    yield step('pack-refs')


def packed_delete(r):
    seed(r)
    r.setup('branch', 'extra')
    r.setup('pack-refs', '--all')
    path = r.cwd / '.git/packed-refs'
    if path.exists():
        path.write_bytes(path.read_bytes().replace(b'\n', b' marker \n', 1))
    yield step('update-ref', '-d', 'refs/heads/extra')


def fetch_locked(r):
    fetch_setup(r)
    r.setup('-C', 'source', 'branch', 'b')
    r.setup('-C', 'source', 'branch', 'c')
    lock = r.write('.git/refs/remotes/origin/b.lock', b'')
    try:
        yield step('fetch', 'origin')
    finally:
        lock.unlink(missing_ok=True)


def checkout_cwd(r):
    seed(r)
    r.setup('branch', 'prev')
    r.write('dir/file', b'x')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'two')
    r.cwd = r.root / 'dir'
    try:
        yield step('checkout', 'prev')
    finally:
        r.cwd = r.root


def textconv(r):
    seed(r)
    r.write('.gitattributes', b'a diff=words\n')
    r.setup('config', 'diff.words.textconv', 'sed s/first/transformed/')
    r.write('a', b'second\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'two')
    yield step('diff', 'HEAD^', 'HEAD')


def absolute_ls(r):
    seed(r)
    yield step('ls-files', str(r.cwd / 'a'))


def linked_gitdir(r):
    path = r.cwd / '.git'
    (r.cwd / 'other').mkdir()
    path.rename(r.cwd / 'other/.git')
    path.symlink_to('other/.git')
    yield step('rev-parse', '--git-dir')


def broken_ref(r):
    seed(r)
    if r.setup('rev-parse', '--show-ref-format').strip() == b'files':
        r.write('.git/refs/heads/bad', b'broken\n')
    yield step('show-ref')


def self_ref(r):
    seed(r)
    name = 'refs/heads/self'
    r.setup('symbolic-ref', name, name)
    yield step('symbolic-ref', '-d', name)


def dirty_checkout(r):
    seed(r)
    r.setup('branch', 'side')
    r.write('a', b'new\n')
    yield step('checkout', 'side')


def file_to_dir(r):
    path = r.write('x/a', b'x')
    r.setup('add', 'x/a')
    path.unlink()
    path.parent.rmdir()
    r.write('x', b'file')
    yield step('checkout-index', '-f', '-a')


def intent_rename(r):
    seed(r)
    (r.cwd / 'a').rename(r.cwd / 'b')
    r.setup('add', '-N', 'b')
    yield step('status', '--porcelain')


def implicit_tree(r):
    seed(r)
    empty = r.setup('hash-object', '-t', 'tree', '--stdin').decode().strip()
    yield step('diff-tree', empty, 'HEAD')


def orphan_delete(r):
    seed(r)
    r.setup('checkout', '--orphan', 'new')
    yield step('branch', '-d', 'main')


def typechange(r):
    seed(r)
    (r.cwd / 'a').unlink()
    r.setup('init', '-q', '--object-format=' + r.algo, 'a')
    r.setup('-C', 'a', 'commit', '--allow-empty', '-qm', 'sub')
    yield step('add', '-u')


def linked_branch(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '-b', 'side', 'wt')
    yield step('for-each-ref', '--format=%(worktreepath)', 'refs/heads/side')


def detached_branch(r):
    seed(r)
    r.setup('checkout', '--detach')
    yield step('branch')


def prefetch(r):
    fetch_setup(r)
    yield step('fetch', 'origin', '--prefetch', '--prune', '--no-tags',
               '--no-write-fetch-head', '--recurse-submodules=no')


def command(*args):
    def example(r):
        seed(r)
        yield step(*args)
    return example


cases = {'official-ci.' + f.__name__.replace('_', '-'): f for f in (
    checkout_head, checkout_implicit, checkout_unborn, checkout_unmerged, checkout_skip,
    gitlink, update_gitlink, gitlink_environment, split_add, bad_modes, trace_setup, fetch_no_head, fetch_object_tags,
    long_log, encoding, restore_monitor, checkout_tag, replace_blob, invalid_refspec, fetch_oid,
    sparse_add, conflicting_index, fetch_config, fetch_helper, fetch_graph, fetch_legacy,
    fetch_prune, fetch_bundle, outside, shared_refs, packed_delete, fetch_locked,
    checkout_cwd, textconv, absolute_ls, linked_gitdir, broken_ref, self_ref,
    dirty_checkout, file_to_dir, intent_rename, implicit_tree, orphan_delete,
    typechange, linked_branch, detached_branch, prefetch,
)}
cases.update({
    'official-ci.zero-abbrev': command('for-each-ref', '--format=%(objectname:short=0)'),
    'official-ci.var-nul': command('var', '-z', 'GIT_AUTHOR_IDENT'),
    'official-ci.block-size': command('-c', 'reftable.blockSize=16777216', 'pack-refs'),
    'official-ci.head-tag': command('tag', 'HEAD'),
    'official-ci.tag-filter': command('tag', '--points-at'),
    'official-ci.branch-sort': command('-c', 'branch.sort=bad-sort', 'branch'),
    'official-ci.branch-config': command('-c', 'branch.autoSetupRebase=bogus', 'branch'),
    'official-ci.diff-blobs': command('diff', 'HEAD:a', 'HEAD:a'),
    'official-ci.diff-index': command('diff-index', '--patch', '--cached', 'HEAD', 'a'),
    'official-ci.no-reflog': command('update-ref', '--no-create-reflog', 'refs/foo', 'HEAD'),
    'official-ci.relative-blob': command('rev-parse', 'HEAD:./a'),
    'official-ci.branch-merge-base': command('branch', 'x', 'main...'),
    'official-ci.cat-mailmap': command('cat-file', '--use-mailmap', '-p', 'HEAD'),
})
