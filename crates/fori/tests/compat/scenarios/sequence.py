from pathlib import Path

from . import cat, diff, seed, step


def merge_file(r):
    paths = ('left', 'base', 'right')
    blobs = []
    for path in paths:
        data = b'same\n' + path.encode() + b'\nend\n'
        r.write(path, data)
        blobs.append(r.setup('hash-object', '-w', path).strip().decode())
    yield step('merge-file', '-p', *paths)
    yield step('merge-file', '-p', '-L', 'ours', '-Lbase', '--diff3', '--marker-size=11', *paths)
    r.setup('config', 'merge.conflictStyle', 'zdiff3')
    yield step('merge-file', '--stdout', '--diff-algorithm', 'histogram', *paths)
    yield step('merge-file', '--object-id', '-p', *blobs)
    yield step('merge-file', '--object-id', '--union', *blobs)
    for name in ('linked', 'symbolic', 'special'):
        dest = r.root / name
        if name == 'linked':
            dest.hardlink_to(r.root / 'left')
        elif name == 'symbolic':
            dest.symlink_to('left')
        r.write(name, b'left with a longer trailing line\n')
        if name == 'special':
            dest.chmod(0o1755)
        inode = dest.stat().st_ino
        yield step('merge-file', '--theirs', name, 'base', 'right')
        assert dest.stat().st_ino == inode and dest.read_bytes() == (r.root / 'right').read_bytes()
        dest.unlink()
    r.write('left', b'same\nleft\nend\n')
    yield step('merge-file', '--theirs', *paths)
    yield step('merge-file', '-p', *paths)
    r.write('base', b'binary\0input')
    yield step('merge-file', '-p', *paths)
    yield step('merge-file', '-q', *paths)
    yield step('merge-file', '-p', 'base', 'missing', 'right')
    yield step('merge-file', '-p', 'missing', 'base', 'right')
    yield step('merge-file', '-q', 'left', 'missing', 'right')
    yield step('merge-file', '-p', '.', 'left', 'right')
    yield step('merge-file', '-p', '--object-id', 'missing', *blobs[1:])
    missing = '1' * len(blobs[0])
    yield step('merge-file', '-p', '--object-id', missing, *blobs[1:])
    yield step('merge-file', '-q', '--object-id', missing, *blobs[1:])
    tree = r.setup('mktree', data=b'').strip().decode()
    yield step('merge-file', '-p', '--object-id', tree, *blobs[1:])


def merge_tree(r):
    for name in ('file', 'delete', 'bin', 'rename', 'double', 'odd\tpath'):
        r.write(name, name.encode() + b'\n')
    r.write('.gitattributes', b'file conflict-marker-size=11\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'base')
    r.setup('switch', '-qc', 'side')
    for side in ('side', 'main'):
        if side == 'main':
            r.setup('switch', '-q', 'main')
            r.setup('rm', '-q', 'delete', 'rename')
        else:
            r.write('delete', b'changed\n')
            r.setup('mv', 'rename', 'new')
        r.setup('mv', 'double', 'double-' + side)
        for name in ('file', 'odd\tpath', 'add'):
            r.write(name, side.encode() + b'\n')
        r.write('bin', b'\0' + side.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', side)
    yield step('merge-tree', '--write-tree', 'main', 'side')
    yield step('merge-tree', '--name-only', '--no-messages', 'side', 'main')
    yield step('merge-tree', '--messages', '-z', 'main', 'main')
    r.setup('config', 'merge.conflictStyle', 'diff3')
    yield step('merge-tree', '--merge-base=base', '-z', 'main', 'side')
    yield step('merge-tree', '--stdin', '--messages', data=b'main side\nbase -- side main\nmain main\n')
    r.setup('replace', 'side', 'main')
    for enabled in ['true', 'false']:
        yield step('-c', 'core.useReplaceRefs=' + enabled, 'merge-tree', '--write-tree', 'base', 'side')


def rename_collision(r):
    r.write('a', b'a\n')
    r.write('b', b'b\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'other')
    for branch, src, deleted in [('main', 'a', 'b'), ('other', 'b', 'a')]:
        r.setup('switch', '-q', branch)
        r.setup('mv', src, 'dest')
        # mv can retain the source ctime. Record the destination's actual stat.
        r.setup('update-index', '--force-remove', 'dest')
        r.setup('add', 'dest')
        r.setup('rm', '-q', deleted)
        r.setup('commit', '-qm', branch)
    yield step('merge-tree', '-z', 'main', 'other')


def merge_blocked_cache(r):
    divergence(r, False)
    r.setup('read-tree', 'HEAD')
    r.write('topic/peer', b'preserve\n')
    r.setup('add', '-u')
    before = r.setup('rev-parse', 'HEAD')
    yield step('merge', '--no-edit', 'topic')
    assert r.setup('rev-parse', 'HEAD') == before
    assert (r.root/'topic/peer').read_bytes() == b'preserve\n'
    assert not (r.root/'.git/MERGE_HEAD').exists()


def tree_bad_inputs(r):
    divergence(r, True)
    yield step('merge-tree', '--merge-base=main', '--stdin')
    for spec, heads in [('main:file', ('main', 'topic')), ('main:', ('main~', 'main'))]:
        oid = r.setup('rev-parse', spec).strip().decode()
        path = r.root / '.git/objects' / oid[:2] / oid[2:]
        saved = r.root / '.git/test-missing'
        path.rename(saved)
        try:
            yield step('merge-tree', '--write-tree', *heads)
        finally:
            saved.rename(path)


def tree_attributes(r):
    for branch in ('base', 'left', 'right'):
        if branch != 'base':
            r.setup('switch', '-qc', branch, 'main')
        r.write('d/file', (branch + '\n').encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', branch)
    r.setup('switch', '-q', 'main')
    for path in ('d/.gitattributes', '.gitattributes'):
        r.write(path, b'file merge=union\n')
        r.setup('add', path)
        (r.root / path).unlink()
        yield step('merge-tree', '--write-tree', '--no-messages', '-z', 'left', 'right')
        r.setup('reset', '-q', 'HEAD', '--', path)
    r.setup('rm', '-qr', 'd')
    yield step('merge-tree', '--write-tree', '--no-messages', '-z', 'left', 'right')


def tree_dir_rename(r):
    r.write('old/a', b'A\n')
    r.write('old/b', b'B\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'left')
    r.setup('mv', 'old', 'next')
    r.write('next/new', b'other\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'left')
    r.setup('switch', '-qc', 'right', 'main')
    r.write('old/new', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'right')
    for mode in ('conflict', 'true', 'false'):
        r.setup('config', 'merge.directoryRenames', mode)
        yield step('merge-tree', '--write-tree', '-z', '--no-messages', '--merge-base=main', 'left', 'right')


def submodule(r):
    for n in range(1, 4):
        oid = r.setup('hash-object', '--stdin', data=str(n).encode()).strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', '160000,' + oid + ',sub')
        r.setup('commit', '-qm', str(n))
        if n == 1:
            r.setup('switch', '-qc', 'side')
        elif n == 2:
            r.setup('switch', '-q', 'main')
    yield step('merge-tree', '--write-tree', '-z', 'main', 'side')
    r.setup('config', 'advice.submoduleMergeConflict', 'false')
    yield step('merge-tree', '--write-tree', 'side', 'main')
    yield step('merge', '--no-edit', 'side')
    assert len(r.setup('ls-files', '-u').splitlines()) == 3
    r.setup('merge', '--abort')


def forward(r):
    r.write('a', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('a', b'next\n')
    r.write('b', b'added\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'next')
    r.setup('switch', '-q', 'main')
    r.write('.git/hooks/post-merge', b'#!/bin/sh\necho merged "$@" >&2\n')
    (r.root / '.git/hooks/post-merge').chmod(0o755)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho refs "$@" >&2\ncat >&2\n')
    (r.root / '.git/hooks/reference-transaction').chmod(0o755)
    r.write('local', b'untracked\n')
    yield step('merge', '--ff-only', '--no-stat', 'topic')
    yield step('merge', 'topic')


def divergence(r, conflict):
    r.write('file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('file' if conflict else 'topic', b'topic\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'topic')
    r.setup('switch', '-q', 'main')
    r.write('file', b'main\n')
    r.setup('commit', '-qam', 'main')


def checkout_blocked_removal(r):
    r.write('base', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('tracked/leaf', b'keep\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked leaf')
    (r.root / 'tracked').rename(r.root / 'untracked')
    (r.root / 'tracked').symlink_to('untracked')
    yield step('checkout', '-f', 'HEAD^')
    assert (r.root / 'untracked/leaf').read_bytes() == b'keep\n'
    assert r.setup('ls-files', '--', 'tracked/leaf') == b''


def reset_missing_case_alias(r):
    r.write('sample', b'preserved\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'lower case')
    r.setup('mv', 'sample', 'intermediate')
    r.setup('mv', 'intermediate', 'Sample')
    r.setup('commit', '-qm', 'upper case')
    (r.root / 'Sample').unlink()
    yield step('reset', '--hard', 'HEAD^')
    assert (r.root / 'sample').read_bytes() == b'preserved\n'
    assert r.setup('ls-files') == b'sample\n'


def recursive_space_option(r):
    r.write('file', b'left right\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'side')
    r.write('file', b'left  right\n')
    r.setup('commit', '-qam', 'space only')
    r.setup('switch', '-q', 'main')
    r.write('file', b'new right\n')
    r.setup('commit', '-qam', 'content')
    head = r.setup('rev-parse', 'HEAD')
    yield step('merge-recursive', '--ignore-space-change', 'HEAD^', '--', 'HEAD', 'side')
    assert r.setup('rev-parse', 'HEAD') == head
    assert r.setup('show', ':file') == b'new right\n'


def ignored(mode):
    def run(r):
        r.write('.gitignore', b'ignored\n')
        r.write('b', b'b\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'topic')
        r.write('ignored', b'incoming\n')
        r.setup('add', '-f', 'ignored')
        r.setup('commit', '-qm', 'incoming')
        if mode == 'revert':
            r.setup('rm', 'ignored')
            r.setup('commit', '-qm', 'removed')
            args = ['revert', '--no-edit', 'HEAD']
        else:
            r.setup('switch', '-q', 'main')
            if mode.startswith(('div', 'rebase')):
                r.write('c', b'c\n')
                r.setup('add', 'c')
                r.setup('commit', '-qm', 'main')
            if mode.startswith('rebase'):
                args = ['rebase']
            elif mode == 'pick':
                args = ['cherry-pick', '--no-edit']
            else:
                args = ['merge', '--no-edit', '--no-stat']
            if mode.endswith('stash'):
                r.write('b', b'dirty\n')
                args.append('--autostash')
            if mode.endswith('keep'):
                args.append('--no-overwrite-ignore')
            args.append('topic')
        r.write('ignored', b'valuable\n')
        yield step(*args)
        assert (r.root / 'ignored').read_bytes() == (b'valuable\n' if mode == 'ffkeep' else b'incoming\n')
        if mode.endswith('stash'):
            assert (r.root / 'b').read_bytes() == b'dirty\n'
    return run


def strategy_backup(staged):
    def run(r):
        divergence(r, True)
        if staged:
            r.write('space here', b'valuable\n')
            (r.root / 'space here').chmod(0o755)
            r.setup('add', '-A')
        else:
            r.write('file', b'valuable\n')
        yield step('merge', '--no-edit', 'topic')
        name = 'space here' if staged else 'file'
        assert (r.root / name).read_bytes() == b'valuable\n'
        assert r.setup('show', 'AUTO_MERGE:' + name) == b'valuable\n'
    return run


def staged_and_dirty_backup(r):
    divergence(r, True)
    r.write('shape/nested', b'staged\n')
    r.write('kept', b'unchanged\n')
    r.setup('add', 'shape/nested', 'kept')
    r.write('shape/nested', b'edited\n')
    yield step('merge', '--no-edit', 'topic')
    assert r.setup('show', ':shape/nested') == b'staged\n'
    assert (r.root / 'shape/nested').read_bytes() == b'edited\n'
    assert r.setup('show', 'AUTO_MERGE:shape/nested') == b'edited\n'
    assert b'ctime: 0:0' in r.setup('ls-files', '--debug', 'shape/nested')
    assert b'ctime: 0:0' not in r.setup('ls-files', '--debug', 'kept')


def squash_autostash(mode):
    def run(r):
        divergence(r, mode == 'conflict')
        if mode == 'ff':
            r.setup('reset', '-q', '--hard', 'main~')
        r.write('file', b'unstaged\n')
        yield step('merge', '--squash', '--autostash', 'topic')
        if mode == 'ff':
            assert (r.root / 'file').read_bytes() == b'unstaged\n'
        else:
            r.setup('rev-parse', '--verify', 'MERGE_AUTOSTASH')
    return run


def autostash_blocked(divergent):
    def run(r):
        r.write('a', b'initial\n')
        r.write('b', b'initial\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'initial')
        r.setup('switch', '-qc', 'topic')
        r.write('a', b'incoming\n')
        r.write('new', b'remote\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'incoming')
        r.setup('switch', '-q', 'main')
        if divergent:
            r.write('c', b'c\n')
            r.setup('add', 'c')
            r.setup('commit', '-qm', 'divergent')
        r.write('b', b'staged\n')
        r.setup('add', 'b')
        r.write('b', b'my edit\n')
        r.write('new', b'local\n')
        yield step('merge', '--autostash', '--no-edit', '--no-stat', 'topic')
        assert (r.root / 'new').read_bytes() == b'local\n'
        assert (r.root / 'b').read_bytes() == b'my edit\n'
    return run


def restore_conflict(action):
    def run(r):
        divergence(r, True)
        r.setup('reset', '--hard', 'HEAD~')
        if action != 'ff':
            r.write('local', b'local\n')
            r.setup('add', 'local')
            r.setup('commit', '-qm', 'local')
        r.write('file', b'unsaved\n')
        if action == 'rebase':
            yield step('rebase', '--autostash', 'topic')
        else:
            yield step('merge', '--autostash', '--no-edit', 'topic')
        assert r.setup('show', 'refs/stash:file') == b'unsaved\n'
        assert len(r.setup('ls-files', '-u').splitlines()) == 3
        assert b'unsaved' in (r.root / 'file').read_bytes()
    return run


def autostash(mode):
    def run(r):
        divergence(r, mode in ('abort', 'quit'))
        if mode == 'ff':
            r.setup('reset', '--hard', 'HEAD~')
        r.write('file', b'dirty\n')
        yield step('merge', '--autostash', '--no-edit', 'topic')
        if mode in ('abort', 'quit'):
            yield step('merge', '--' + mode)
        if mode != 'quit':
            assert (r.root / 'file').read_bytes() == b'dirty\n'
    return run


def squash(mode):
    def run(r):
        divergence(r, mode == 'conflict')
        if mode == 'forward':
            r.setup('reset', '--hard', 'main~')
        r.write('.git/hooks/post-merge', b'#!/bin/sh\necho merged "$@" >&2\n')
        (r.root / '.git/hooks/post-merge').chmod(0o755)
        yield step('merge', '--squash', 'topic')
    return run


def pending_hooks(r):
    import os
    divergence(r, False)
    index = r.root / '.git/index'
    stamp = (r.root / 'file').stat().st_mtime_ns
    os.utime(index, ns=(stamp, stamp))
    for hook in ('reference-transaction', 'post-index-change'):
        path = '.git/hooks/' + hook
        r.write(path, b'#!/bin/sh\necho "$0 $*" >&2\nif test "$1" = preparing; then cat >&2; fi\n')
        (r.root / path).chmod(0o755)
    yield step('merge', '--no-stat', '--no-commit', '--no-ff', '-m', 'join', 'topic')


def pending(r):
    divergence(r, False)
    yield step('merge', '--no-commit', 'topic')
    r.setup('commit', '--no-edit')
    yield step('merge', '--ff-only', 'topic')


def driver_failure(r):
    divergence(r, True)
    r.write('.gitattributes', b'file merge=stop\n')
    yield step('-c', 'merge.stop.driver=kill -TERM $$', 'merge', 'topic')


def conflict(r):
    divergence(r, True)
    yield step('merge', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.setup('commit', '--no-edit')
    yield step('merge', 'topic')


def quit_merge(r):
    divergence(r, True)
    r.setup('merge', '--no-commit', '-Xours', 'topic')
    yield step('merge', '--quit')


def ff_refused(r):
    divergence(r, False)
    yield step('merge', '--ff-only', 'topic')
    yield step('merge', '--no-ff', '--no-commit', '--into-name=next', 'topic')
    yield step('merge', '--quit')


def described_merge(r):
    divergence(r, False)
    r.setup('switch', '-q', 'topic')
    r.write('topic', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', '-am', 'tag message', '-m', 'more text', 'rel')
    r.setup('switch', '-q', 'main')
    yield step('merge', '--no-commit', '@{-1}~1')
    r.setup('merge', '--abort')
    yield step('merge', '--no-commit', '--log', 'rel')
    r.setup('merge', '--abort')
    yield step('merge', '--no-commit', '--no-ff', '--log', r.setup('rev-parse', 'rel').strip().decode())
    r.setup('merge', '--abort')
    yield step('merge', '--no-edit', '--log=1', '--into-name', 'destination', 'topic')


def fetched_forward(override):
    def run(r):
        divergence(r, False)
        r.setup('switch', '-qc', 'local', 'main^')
        r.setup('remote', 'add', 'origin', '.')
        r.setup('fetch', '-q', 'origin', 'main')
        tip = r.setup('rev-parse', 'main').strip()
        if override:
            r.env['GIT_REFLOG_ACTION'] = 'custom integration'
        yield step('merge', '-q', '--ff-only', 'FETCH_HEAD')
        action = b'custom integration' if override else b'merge '+tip
        for ref in ('HEAD', 'local'):
            assert r.setup('rev-parse', ref).strip() == tip
            assert r.setup('reflog', '-1', '--format=%gs', ref) == action+b': Fast-forward\n'
    return run


def fetched_merge(r):
    divergence(r, False)
    topic = r.setup('rev-parse', 'topic').strip()
    old = r.setup('rev-parse', 'main').strip()
    r.write('.git/FETCH_HEAD', topic + b"\t\tbranch 'topic' of test\n" +
            old + b"\tnot-for-merge\tbranch 'main' of test\n")
    r.env['GIT_REFLOG_ACTION'] = 'pull origin topic'
    yield step('merge', '--no-edit', 'FETCH_HEAD')


def ours_merge(r):
    divergence(r, True)
    yield step('merge', '-s', 'ours', '--no-edit', 'topic')


def rename_merge(r):
    r.write('dir/old', b'content\n')
    r.write('remove', b'gone\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.setup('mv', 'dir/old', 'dir/new')
    r.setup('rm', '-q', 'remove')
    r.write('added', b'created\n')
    r.setup('add', 'added')
    r.setup('commit', '-qm', 'move')
    r.setup('switch', '-q', 'main')
    r.write('dir/old', b'changed\n')
    r.setup('commit', '-qam', 'modify')
    yield step('merge', '--no-edit', 'topic')


def edit_merge(r):
    divergence(r, False)
    r.env['GIT_EDITOR'] = 'printf "edited message\\n" >'
    yield step('merge', '-e', 'topic')


def forced_merge(r):
    divergence(r, False)
    r.setup('reset', '-q', '--hard', 'HEAD^')
    yield step('merge', '--no-ff', '-m', 'deliberate merge', 'topic')


def conflict_cache(r):
    r.write('parent/conflict/file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('parent/conflict/file', b'topic\n')
    r.write('parent/clean/new', b'added\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'their edits')
    clean = r.setup('rev-parse', 'HEAD:parent/clean').strip().decode()
    r.setup('switch', '-q', 'main')
    r.write('parent/conflict/file', b'ours\n')
    r.setup('commit', '-qam', 'our edits')
    yield step('merge', '--no-edit', 'topic')
    index = r.state()['repo/.git/index'][1]
    rows, = (v[0] for key, v in index.items() if isinstance(key, tuple) and key[-1] == b'TREE')
    cache = {name: (count, oid) for name, count, _, oid in rows}
    for name in (b'', b'parent', b'conflict'):
        assert cache[name] == (-1, ''), rows
    assert cache[b'clean'] == (1, clean), rows
    assert r.setup('cat-file', '-t', clean) == b'tree\n'
    assert r.setup('ls-files', '--stage', 'parent/clean/new').split()[1] == r.setup('rev-parse', clean + ':new').strip()
    r.setup('merge', '--abort')


def unrelated_merge(r):
    divergence(r, False)
    r.setup('switch', '--orphan', 'independent')
    r.write('new', b'independent\n')
    r.setup('add', 'new')
    r.setup('commit', '-qm', 'other history')
    r.setup('switch', '-q', 'main')
    yield step('merge', '--no-edit', 'independent')
    r.write('message', b'join histories\n\nexplanation\n')
    yield step('merge', '--allow-unrelated-histories', '-F', 'message', 'independent')
    assert r.setup('log', '-1', '--format=%s').strip() == b'join histories'


def replay_mainline(r):
    divergence(r, False)
    r.setup('merge', '--no-edit', 'topic')
    r.setup('branch', 'both')
    r.setup('reset', '-q', '--hard', 'HEAD^1')
    r.env['GIT_EDITOR'] = 'printf "mainline pick\\n" >'
    yield step('cherry-pick', '-m', '1', '-e', 'both')
    yield step('revert', '--no-edit', '-m', '1', 'both')
    assert not (r.root / 'topic').exists()


def replay_editor(r):
    divergence(r, False)
    r.env['GIT_EDITOR'] = ':'
    r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho "$*" >&2\n')
    r.write('.git/hooks/post-commit', b'''#!/bin/sh
for name in MERGE_MSG AUTO_MERGE CHERRY_PICK_HEAD; do
    if test -e ".git/$name"; then echo "unexpected $name" >&2; fi
done
''')
    for hook in ('prepare-commit-msg', 'post-commit'):
        (r.root / '.git/hooks' / hook).chmod(0o755)
    yield step('cherry-pick', '-e', 'topic')
    yield step('revert', '-e', 'HEAD')
    yield step('revert', '--no-edit', 'HEAD')
    assert r.setup('log', '-1', '--format=%s').strip() == b'Reapply "topic"'


def merge_favor(r):
    divergence(r, True)
    yield step('merge', '--no-edit', '-s', 'ort', '-Xtheirs', 'topic')
    assert (r.root / 'file').read_bytes() == b'topic\n'


def auto_merge(r):
    divergence(r, False)
    yield step('merge', '--no-edit', 'topic')
    yield step('merge', 'topic')


def merge_hook(r):
    divergence(r, False)
    for hook in ('pre-merge-commit', 'prepare-commit-msg', 'commit-msg', 'post-merge'):
        path = '.git/hooks/' + hook
        r.write(path, b'#!/bin/sh\necho "$0 $*" >&2\n' +
                (b'echo amended > "$1"\n' if hook == 'prepare-commit-msg' else b''))
        (r.root / path).chmod(0o755)
    yield step('merge', '--no-stat', '--no-edit', 'topic')


def merge_ancestor_commit(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    tip = r.setup('rev-parse', 'HEAD').strip()
    r.write('.git/MERGE_HEAD', r.setup('rev-parse', 'HEAD^'))
    yield step('commit', '-qm', 'finish merge')
    assert r.setup('log', '-1', '--format=%P').strip() == tip
    assert r.setup('reflog', '-1', '--format=%gs') == b'commit (merge): finish merge\n'
    assert not (r.root/'.git/MERGE_HEAD').exists()
    after = r.setup('rev-parse', 'HEAD')
    yield step('commit', '-qm', 'ordinary empty')
    assert r.setup('rev-parse', 'HEAD') == after


def author_boundaries(r):
    r.write('file', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    for name, email, expected in [
            ('"A U. Thor"', 'author@example.org', b'A U. Thor <author@example.org>'),
            (";O'Neil, Jr.:", '"alias@example.org"', b"O'Neil, Jr. <alias@example.org>")]:
        yield step('commit', '--amend', '-q', '--author=' + name + ' <' + email + '>', '-F', '-', data=b'amended\n')
        assert r.setup('log', '-1', '--format=%an <%ae>').strip() == expected


def replay_gitlink(action, advice):
    def run(r):
        r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
        links = []
        for name in ('base', 'middle', 'tip'):
            r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', name)
            if not links:
                r.setup('submodule', 'add', './sub', 'sub')
            links.append(r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip())
            r.setup('add', 'sub')
            r.setup('commit', '-qm', name)
        if not advice:
            r.setup('config', 'advice.submoduleMergeConflict', 'false')
        if action == 'rebase':
            yield step('rebase', '--onto', 'HEAD^^', 'HEAD^', 'HEAD^0')
        else:
            r.setup('switch', '-q', '--detach', 'HEAD^^')
            yield step('cherry-pick', 'main')
        base, middle, tip = links
        assert r.setup('ls-files', '-s', 'sub') == b''.join(
            b'160000 %s %d\tsub\n' % (oid, stage) for stage, oid in enumerate((middle, base, tip), 1))
        assert r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip() == tip
    return run


COMMIT_CUT = ' ------------------------ >8 ------------------------\n'


def commit_verbose_cut(mode):
    def run(r):
        divergence(r, False)
        prefix = '//'
        r.setup('config', 'core.commentString', prefix)
        args = ['-v']
        if mode in ('configured', 'disabled'):
            r.setup('config', 'commit.verbose', 'true')
            args = ['--no-verbose'] if mode == 'disabled' else []
        if mode == 'plain':
            args = []
        if mode in ('whitespace', 'scissors', 'verbatim', 'strip'):
            args.append('--cleanup='+mode)
        before = 'title\n\n// keep\nbody\n'
        if mode in ('auto', 'auto-hook'):
            r.setup('config', 'core.commentChar', 'auto')
            prefix = ';'
            before = '# title\nbody\n'
        if mode in ('hook', 'auto-hook'):
            hook = '#!/bin/sh\nprintf "%s\\n" "'+prefix+COMMIT_CUT.rstrip()+'" tail >>"$1"\n'
            r.write('.git/hooks/commit-msg', hook.encode()).chmod(0o755)
        if mode == 'first':
            before = ''
        marker = prefix+COMMIT_CUT
        if mode == 'indented':
            marker = ' '+marker
        if mode == 'wrong':
            marker = '#'+COMMIT_CUT
        text = before+marker+'tail\n'
        old = r.setup('rev-parse', 'HEAD')
        yield step('commit', '--allow-empty', *args, '-m', before if mode in ('hook', 'auto-hook') else text)
        assert (r.root/'.git/COMMIT_EDITMSG').read_bytes() == text.encode()
        if mode == 'first':
            assert r.setup('rev-parse', 'HEAD') == old
            return
        # A semicolon present before prefix selection is occupied; one added by a hook is not.
        if mode in ('plain', 'disabled', 'indented', 'wrong', 'auto'):
            before = text
        if mode == 'strip':
            before = 'title\n\nbody\n'
        assert r.setup('log', '-1', '--format=%B') == before.encode()+b'\n'
    return run


def commit_verbose_draft(mode):
    def run(r):
        divergence(r, False)
        r.env['GIT_EDITOR'] = ':'
        r.setup('config', 'core.commentString', 'auto' if mode == 'auto' else '//')
        prefix = b';' if mode == 'auto' else b'//'
        if mode not in ('unstaged', 'empty'):
            r.write('file', b'# staged\n')
            r.setup('add', 'file')
        if mode not in ('staged', 'empty'):
            r.write('file', b'# unstaged\n')
        args = ['--cleanup=scissors'] if mode == 'scissors' else []
        yield step('commit', '--allow-empty', '-evv', *args, '-m', '# keep\nbody')
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        assert draft.count(prefix+COMMIT_CUT.encode()) == 1
        patch = draft.split(b'Everything below it will be ignored.\n', 1)[1]
        staged = prefix+b'\n'+prefix+b' Changes to be committed:\ndiff --git c/file i/file\n'
        unstaged = prefix+b' --------------------------------------------------\n'+prefix+b' Changes not staged for commit:\ndiff --git i/file w/file\n'
        assert (staged in patch) == (mode not in ('empty', 'unstaged'))
        assert (unstaged in patch) == (mode not in ('empty', 'staged'))
        if mode == 'auto':
            assert b'+# staged\n' in patch and b'+# unstaged\n' in patch
        assert r.setup('log', '-1', '--format=%B') == b'# keep\nbody\n\n'
    return run


def commit_instruction(mode, allow):
    def run(r):
        divergence(r, False)
        r.env['GIT_EDITOR'] = ':'
        r.setup('config', 'core.commentString', '//')
        yield step('commit', '-e', '--allow-empty', '--cleanup='+mode, '-m', 'title',
                   *(['--allow-empty-message'] if allow else []))
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        assert (b'// An empty message aborts the commit.\n' in draft) == (not allow)
        assert r.setup('log', '-1', '--format=%B') == draft+b'\n'
    return run


def commit_pick_cut(mode):
    def run(r):
        divergence(r, True)
        r.env['GIT_EDITOR'] = ':'
        r.setup('config', 'core.commentString', '//')
        if mode == 'existing':
            r.setup('config', 'commit.cleanup', 'scissors')
        assert r.call(r.git, ('cherry-pick', 'topic'))[0] == 1
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        yield step('commit', '--cleanup=scissors', *(['-v'] if mode == 'verbose' else []))
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        cut = b'//'+COMMIT_CUT.encode()
        assert draft.count(cut) == 1 and draft.index(cut) < draft.index(b'It looks like')
        expected = b'topic\n' if mode == 'existing' else b'topic\n\n// Conflicts:\n//\tfile\n'
        assert r.setup('log', '-1', '--format=%B') == expected+b'\n'
        assert r.setup('show', 'HEAD:file') == b'resolved\n'
    return run


def commit_cleanup_reset(r):
    divergence(r, False)
    r.setup('config', 'commit.cleanup', 'strip')
    for args in (['--cleanup'], ['--no-cleanup=x']):
        before = r.state(raw=True)
        yield step('commit', '--allow-empty', '-m', 'invalid', *args)
        assert r.state(raw=True) == before
    yield step('commit', '--allow-empty', '--cleanup=verbatim', '--no-cleanup', '-m', 'title\n# hidden')
    assert r.setup('log', '-1', '--format=%B') == b'title\n\n'
    yield step('commit', '--allow-empty', '--no-cleanup', '--cleanup', 'whitespace', '-m', 'title\n# retained')
    assert r.setup('log', '-1', '--format=%B') == b'title\n# retained\n\n'


def commit_draft_setup(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.setup('config', 'commit.template', 'config')
    r.setup('config', 'commit.status', 'false')
    for name in ('config', 'message', 'draft', 'sub/config', 'sub/draft', 'sub/message', '~/literal'):
        r.write(name, name.encode()+b'\n')
    r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
printf '%s\\n' "$2" >.git/origin
cp "$1" .git/initial
''').chmod(0o755)
    r.env['GIT_EDITOR'] = '''sh -c 'echo edited >>"$1"' -'''


def commit_filename(mode):
    def run(r):
        commit_draft_setup(r)
        missing = ':(optional)missing'
        present = ':(optional)message'
        if mode.startswith('sub-'):
            r.cwd = r.root/'sub'
        if mode in ('stdin-present', 'literal-dash', 'sub-dash'):
            (r.root/'-').write_bytes(b'literal\n')
        if mode == 'sub-dash':
            r.write('-', b'wrong\n')
        args, source, initial, edit = {
            'missing': (['-F', missing], 'template', 'config', True),
            'attached': (['-F'+present], 'message', 'message', False),
            'long': (['--file='+present], 'message', 'message', False),
            'repeat': (['--file', 'message', '-F', missing], 'message', 'message', False),
            'negate': (['-Fmessage', '--no-file'], 'message', 'message', False),
            'clear': (['-Fmessage', '--file='], 'template', 'config', True),
            'clear-text': (['-Fmessage', '--file=', '-m', 'chosen'], 'message', 'chosen', False),
            'reset': (['-mold', '-msecond', '--no-message'], 'template', 'config', True),
            'reset-text': (['--message=old', '--no-message', '-mnew', '--message', 'more'],
                           'message', 'new\n\nmore', False),
            'reset-file': (['-mold', '--no-message', '-Fmessage'], 'message', 'message', False),
            'optional-text': (['--file='+missing, '-mchosen'], 'message', 'chosen', False),
            'edited-file': (['-eF'+present], 'message', 'message', True),
            'template-config': (['-t', missing], 'template', 'config', True),
            'template-repeat': (['-tdraft', '--template='+missing], 'template', 'draft', True),
            'template-negate': (['-tdraft', '--no-template'], 'template', 'draft', True),
            'template-clear': (['-tdraft', '--template='], '', '', True),
            'template-override': (['--template', present], 'template', 'message', True),
            'template-literal': (['-t', '~/literal'], 'template', '~/literal', True),
            'template-ignored': (['-t', 'missing', '-mchosen'], 'message', 'chosen', False),
            'stdin-present': (['-F:(optional)-'], 'message', 'stdin', False),
            'stdin-absent': (['-F:(optional)-'], 'template', 'config', True),
            'literal-dash': (['-F', './-'], 'message', 'literal', False),
            'sub-config': (['--no-template'], 'template', 'config', True),
            'sub-dash': (['-t', '-'], 'template', 'literal', True),
            'sub-file': (['--file', present], 'message', 'sub/message', False),
            'sub-template': (['-t', 'draft'], 'template', 'sub/draft', True),
            'sub-fallback': (['--template='+missing], 'template', 'config', True),
        }[mode]
        yield step('commit', '--allow-empty', *args, data=b'stdin\n')
        draft = (initial+'\n').encode() if initial else b''
        assert (r.root/'.git/origin').read_bytes() == source.encode()+b'\n'
        assert (r.root/'.git/initial').read_bytes() == draft
        assert r.setup('log', '-1', '--format=%B') == draft+(b'edited\n' if edit else b'')+b'\n'
    return run


def merge_template_match(r):
    divergence(r, True)
    interrupted(r, 'merge', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.setup('config', 'commit.status', 'false')
    r.setup('config', 'commit.template', '.git/template')
    r.write('.git/template', b'old\n# advice\n')
    r.write('.git/MERGE_MSG', b'old\n')
    r.env['GIT_EDITOR'] = ':'
    before = r.setup('rev-parse', 'HEAD')
    yield step('merge', '--continue')
    assert r.setup('rev-parse', 'HEAD') == before and r.setup('show', ':file') == b'resolved\n'
    assert r.setup('rev-parse', 'MERGE_HEAD') == r.setup('rev-parse', 'topic')
    r.write('.git/template', b'changed\n')
    yield step('merge', '--continue')
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')
    assert r.setup('log', '-1', '--format=%B') == b'old\n\n'


def template_hook(command, mode):
    def run(r):
        divergence(r, True)
        git = r.root/'.git'
        head = r.setup('rev-parse', 'HEAD')
        original = (git/'COMMIT_EDITMSG').read_bytes()
        args = ['commit']
        if command != 'commit':
            interrupted(r, command, 'topic')
            args = [command, '--continue']
            (git/'MERGE_MSG').unlink()
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        r.env['GIT_EDITOR'] = ':'
        r.setup('config', 'commit.status', 'false')
        r.setup('config', 'commit.template', (':(optional)' if mode == 'optional' else '')+'.git/t')
        if mode not in ('create', 'optional', 'veto'):
            r.write('.git/t', b'' if mode == 'fill' else b'old\n')
        if mode == 'comments':
            r.write('.git/t', b'# advice\n')
        if mode in ('merge', 'squash'):
            r.write('.git/'+mode.upper()+'_MSG', b'old\n')
        if mode == 'cli':
            r.setup('config', 'commit.template', 'missing')
            args += ['--no-edit', '-t', '.git/t']
        if mode == 'link':
            (git/'link').symlink_to('t')
            args += ['-t', '.git/link']
        if mode == 'auto':
            r.setup('config', 'core.commentChar', 'auto')
        if mode == 'allow':
            args.append('--allow-empty-message')
        if mode == 'verbatim':
            args.append('--cleanup=verbatim')
        pre = {'replace': 'echo new >.git/t', 'create': 'echo made >.git/t', 'optional': 'echo made >.git/t',
               'remove': 'rm .git/t', 'veto': 'exit 1', 'auto': 'echo "# title" >.git/t'}.get(mode, ':')
        r.write('.git/hooks/pre-commit', ('#!/bin/sh\necho pre >.git/order\n'+pre+'\n').encode()).chmod(0o755)
        match = 'echo edited >>"$1"; cp "$1" .git/t'
        prepare = {'prepare': 'echo changed >.git/t', 'empty': ': >.git/t', 'fill': 'echo filled >"$1"; cp "$1" .git/t',
                   'replace': 'echo added >>"$1"', 'create': 'echo added >>"$1"', 'optional': 'echo added >>"$1"',
                   'auto': 'echo added >>"$1"', 'allow': match, 'verbatim': match, 'match': match}.get(mode, ':')
        r.write('.git/hooks/prepare-commit-msg', ('#!/bin/sh\necho "prepare:$2" >>.git/order\ncp "$1" .git/initial\n'+prepare+'\n').encode()).chmod(0o755)
        if mode == 'editor':
            r.env['GIT_EDITOR'] = "sh -c '"+match+"' -"
        verify = {'delete': 'rm .git/t', 'cli': match, 'link': 'echo changed >.git/t'}.get(mode, ':')
        r.write('.git/hooks/commit-msg', ('#!/bin/sh\necho verify >>.git/order\n'+verify+'\n').encode()).chmod(0o755)
        yield step(*args)
        assert r.setup('show', ':file') == b'resolved\n'
        if mode in ('remove', 'veto'):
            assert (git/'order').read_bytes() == b'pre\n' and (git/'COMMIT_EDITMSG').read_bytes() == original
        else:
            source = {'optional': '', 'merge': 'merge', 'squash': 'squash'}.get(mode, 'template')
            assert (git/'order').read_text() == 'pre\nprepare:'+source+'\nverify\n'
            initial = {'create': b'made\n', 'replace': b'new\n', 'auto': b'# title\n', 'optional': b'', 'fill': b'',
                       'comments': b'# advice\n'}
            assert (git/'initial').read_bytes() == initial.get(mode, b'old\n')
        success = {'create': b'made\nadded', 'replace': b'new\nadded', 'auto': b'# title\nadded', 'optional': b'added',
                   'prepare': b'old', 'empty': b'old', 'delete': b'old', 'link': b'old',
                   'allow': b'old\nedited', 'verbatim': b'old\nedited'}
        if mode in success:
            assert r.setup('log', '-1', '--format=%B') == success[mode]+b'\n\n'
            assert r.setup('show', 'HEAD:file') == b'resolved\n'
        else:
            assert r.setup('rev-parse', 'HEAD') == head
            if command != 'commit':
                marker = 'CHERRY_PICK_HEAD' if command == 'cherry-pick' else 'REVERT_HEAD'
                assert r.setup('rev-parse', marker) == r.setup('rev-parse', 'topic')
    return run


def commit_unedited_template(mode):
    def run(r):
        commit_draft_setup(r)
        r.env['GIT_EDITOR'] = 'false'
        original = b'title  \n' if mode == 'signoff-only' else b'title  \n\n# note\n'
        r.write('draft', original)
        args = {'unchanged': [], 'allow': ['--allow-empty-message'], 'verbatim': ['--cleanup=verbatim'],
                'strip': ['--cleanup=strip'], 'hook': [], 'signoff': ['-s'], 'signoff-only': ['-s']}[mode]
        if mode == 'hook':
            r.write('.git/hooks/commit-msg', b'#!/bin/sh\necho added >>"$1"\n').chmod(0o755)
        before = r.setup('rev-parse', 'HEAD')
        yield step('commit', '--allow-empty', '--no-edit', '-t', 'draft', *args)
        assert (r.root/'.git/origin').read_bytes() == b'template\n'
        initial = original
        if mode.startswith('signoff'):
            initial = b'title  \n\nSigned-off-by: Test <test@example.org>\n'
            if mode == 'signoff':
                initial += b'\n# note\n'
        assert (r.root/'.git/initial').read_bytes() == initial
        if mode in ('allow', 'verbatim', 'hook', 'signoff'):
            expected = initial if mode == 'verbatim' else initial.replace(b'title  ', b'title')
            assert r.setup('log', '-1', '--format=%B') == expected+(b'added\n' if mode == 'hook' else b'')+b'\n'
        else:
            assert r.setup('rev-parse', 'HEAD') == before
    return run


def commit_filename_errors(r):
    commit_draft_setup(r)
    r.write('.git/hooks/pre-commit', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
    before = r.state(raw=True)
    for flag in ('--file', '--template', '--message', '-m', '-t', '-F', '--no-file=x', '--no-template=x', '--no-message=x'):
        yield step('commit', '--allow-empty', flag)
        assert r.state(raw=True) == before
    for flag in ('--no-file', '--file=:(optional)missing'):
        yield step('commit', '--allow-empty', '-Fmessage', flag, '-mconflict')
        assert r.state(raw=True) == before


def commit_scope(r):
    import os
    # Keep the original stat entries older than the index on both sides.
    for name in ('one', 'two', 'three'):
        os.utime(r.write(name, b'base\n'), (1000000000, 1000000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    os.utime(r.write('one', b'index\n'), (1000000001, 1000000001))
    r.setup('add', 'one')
    r.write('one', b'work\n')
    r.write('two', b'work\n')
    r.write('.git/list', b'two\n')
    r.write('.git/empty', b'')
    r.write('.git/nul', b'two\0')


def commit_source(mode):
    def run(r):
        commit_scope(r)
        source = '--pathspec-from-file='
        missing = source+':(optional).git/gone'
        present = source+':(optional).git/list'
        first = source+'.git/list'
        clear = source
        negate = '--no-pathspec-from-file'
        nul = '--pathspec-file-nul'
        # Distinguish committing the staged version, selecting worktree paths,
        # and selecting nothing even though an unrelated change is staged.
        args, one, two = {
            'missing': ([missing], 'index', 'base'),
            'clear': ([first, clear], 'index', 'base'),
            'clear-missing': ([source+'.git/gone', clear], 'index', 'base'),
            'empty': ([source+':(optional).git/empty'], 'index', 'base'),
            'negated': ([negate], 'index', 'base'),
            'present': ([present], 'base', 'work'),
            'separate': (['--pathspec-from-file', ':(optional).git/list'], 'base', 'work'),
            'retain': ([first, missing], 'base', 'work'),
            'retain-negated': ([first, negate], 'base', 'work'),
            'replace': ([source+'.git/gone', present], 'base', 'work'),
            'nul': ([nul, source+':(optional).git/nul'], 'base', 'work'),
            'cancel-nul': ([first, nul, '--no-pathspec-file-nul'], 'base', 'work'),
            'explicit': ([missing, '--', 'one'], 'work', 'base'),
            'include': (['-i', present], 'index', 'work'),
            'cancel-include': (['-i', present, '--no-include'], 'base', 'work'),
            'cancel-only': (['-o', missing, '--no-only'], 'index', 'base'),
            'all': (['-a', missing], 'work', 'work'),
            'cancel-all': (['-a', '--no-all', present], 'base', 'work'),
            'amend': (['--amend', '-o', missing], 'base', 'base'),
            'allow-empty': (['--allow-empty', '-o', missing], 'base', 'base'),
            'stdin': ([source+'-', missing], 'base', 'work'),
            'optional-stdin': ([source+':(optional)-'], 'index', 'base'),
        }[mode]
        before = r.setup('rev-parse', 'HEAD')
        yield step('commit', '-m', 'selected', *args, data=b'two\n')
        assert r.setup('rev-parse', 'HEAD') != before
        assert r.setup('show', 'HEAD:one') == (one+'\n').encode()
        assert r.setup('show', 'HEAD:two') == (two+'\n').encode()
        assert r.setup('show', ':one') == (b'work\n' if one == 'work' else b'index\n')
        assert r.setup('show', ':two') == (two+'\n').encode()
        assert r.setup('show', 'HEAD:three') == b'base\n'
        assert all((r.root/name).read_bytes() == b'work\n' for name in ('one', 'two'))
    return run


def commit_source_errors(r):
    commit_scope(r)
    source = '--pathspec-from-file='
    missing = source+':(optional).git/gone'
    present = source+':(optional).git/list'
    r.write('.git/hooks/pre-commit', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
    before = r.state(raw=True)
    for args in ([missing, '--include'], [missing, '--only'], [missing, '--pathspec-file-nul'],
                 [present, '-a'], [present, '--patch'], [present, '--interactive'], [present, '--', 'one'],
                 [present, '--no-pathspec-from-file', 'one'], [source+':(optional).git/empty', '-a'],
                 ['--pathspec-file-nul=x'], ['--no-pathspec-file-nul=x'], ['--no-pathspec-from-file=x'],
                 ['--pathspec-from-file']):
        yield step('commit', '-m', 'reject', *args)
        assert r.state(raw=True) == before


def commit_source_preview(mode):
    def run(r):
        commit_scope(r)
        before = r.setup('rev-parse', 'HEAD')
        missing = '--pathspec-from-file=:(optional).git/gone'
        args = {'only': ['--allow-empty', '-o', missing], 'staged': [missing],
                'selected': ['--pathspec-from-file=:(optional).git/list'],
                'cleared': ['--pathspec-from-file=.git/list', '--pathspec-from-file=']}[mode]
        yield step('commit', '--short', *args)
        assert r.setup('rev-parse', 'HEAD') == before
        assert r.setup('show', ':one') == b'index\n' and r.setup('show', ':two') == b'base\n'
        assert not (r.root/'.git/index.lock').exists()
    return run


def commit_partial_pending(op):
    def run(r):
        divergence(r, True)
        assert r.call(r.git, (op, 'topic'))[0] == 1
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        hook = r.write('.git/hooks/pre-commit', b'#!/bin/sh\ntouch ran\n')
        hook.chmod(0o755)
        before = r.state(raw=True)
        empty = ['--only', '--allow-empty']
        missing = '--pathspec-from-file=:(optional).git/gone'
        for args in ([*empty, '-m', 'reject'], [*empty, missing, '-m', 'reject'],
                     [*empty, '--no-edit'], [*empty, '--short'], [*empty, missing, '--dry-run'],
                     ['--only', '-m', 'reject', 'file'], ['--short', 'file']):
            yield step('commit', *args)
            assert r.state(raw=True) == before
        hook.unlink()
        yield step('commit', '-m', 'resolved')
        assert r.setup('show', 'HEAD:file') == b'resolved\n'
        assert not (r.root/'.git/MERGE_MSG').exists()
    return run


def commit_pathspec_errors(r):
    divergence(r, False)
    r.write('list', b'file\n')
    r.write('empty', b'')
    before = r.setup('rev-parse', 'HEAD')
    for args in (['--interactive'], ['--patch'], ['--all'], ['--', 'file']):
        yield step('commit', '-m', 'reject', '--pathspec-from-file=list', *args)
    yield step('commit', '-m', 'reject', '--pathspec-file-nul')
    for mode in ('--include', '--only'):
        yield step('commit', '-m', 'reject', '--pathspec-from-file=empty', mode)
    assert r.setup('rev-parse', 'HEAD') == before


def partial_client(r):
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    # A temporary URL in the clone reflog changes compressed table sizes and
    # can cross the geometric compaction threshold between comparison sides.
    url = r.root.as_uri()
    r.setup('-c', f'url.{url}.insteadOf=fixture:source', 'clone', '-q', '--filter=blob:none',
            '--no-checkout', '--ref-format='+refs, 'fixture:source', '../partial')
    client = ['-C', '../partial']
    assert r.setup(*client, 'reflog', '-1', '--format=%gs', 'HEAD') == b'clone: from fixture:source\n'
    r.setup(*client, 'remote', 'set-url', 'origin', url)
    return client


def promised_series(command, mode):
    def run(r):
        paths = ('a', 'd/b')
        repeat = mode == 'repeat'
        revert = command == 'revert'
        conflict = mode in ('continue', 'skip', 'abort')
        first, second = reversed(paths) if revert else paths

        def content(path, start, end, middle=None):
            middle = middle or (start if repeat else 'constant')
            return f'{start}\ncommon\n{middle}\nseparator\n{end}\n{path}\n'.encode()

        for path in paths:
            r.write(path, content(path, 'base', 'old'))
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'topic')
        for path in paths:
            r.write(path, content(path, 'base', 'unused'))
        r.setup('commit', '-qam', 'intermediate')
        for path in paths:
            start = 'conflict' if conflict and path == first else 'topic' if revert else 'base'
            r.write(path, content(path, start, 'new'))
        r.setup('commit', '-qam', 'destination')
        r.setup('switch', '-q', 'topic')
        for path in paths:
            if repeat:
                for name in paths:
                    r.write(name, content(name, 'topic', 'old', 'base' if path == paths[0] else 'topic'))
            else:
                r.write(path, content(path, 'topic', 'old'))
            r.setup('commit', '-qam', 'change '+path)
        client = partial_client(r)
        for ref in ('topic', 'main'):
            r.setup(*client, 'checkout', '-q', 'origin/'+ref)
        dest = r.base/'partial'
        old = r.setup(*client, 'rev-parse', 'HEAD')

        def missing():
            lines = r.setup(*client, 'rev-list', '--all', '--objects', '--missing=print').splitlines()
            return {line[1:] for line in lines if line.startswith(b'?')}

        unused = {r.setup('rev-parse', 'main~:'+path).strip() for path in paths}
        needed = {path: r.setup('rev-parse', 'main~2:'+path).strip() for path in paths}
        intermediate = {r.setup('rev-parse', 'topic~:'+path).strip() for path in paths} if repeat else set()
        assert missing() == unused | set(needed.values()) | intermediate
        options = ['--no-edit'] if revert else []
        tips = ['origin/topic~', 'origin/topic']
        if revert:
            tips.reverse()
        if mode == 'index':
            options.append('-n')
            r.write('../partial/d/extra', b'keep staged\n')
            r.setup(*client, 'add', 'd/extra')
        yield step(*client, command, *options, *tips)
        if conflict:
            assert missing() == unused | {needed[second]}
            assert r.setup(*client, 'ls-files', '-u', first)
            if mode == 'continue':
                r.write('../partial/'+first, b'resolved\n')
                r.setup(*client, 'add', first)
            yield step(*client, command, '--'+mode)
        assert missing() == (unused | {needed[second]} if mode == 'abort' else unused)
        assert not (dest/'.git/sequencer').exists()
        if mode in ('index', 'abort'):
            assert r.setup(*client, 'rev-parse', 'HEAD') == old
        else:
            count = b'1\n' if mode == 'skip' else b'2\n'
            assert r.setup(*client, 'rev-list', '--count', 'origin/main..HEAD') == count
        if mode == 'index':
            assert r.setup(*client, 'show', ':d/extra') == b'keep staged\n'
            assert r.setup(*client, 'diff', '--cached', '--name-only') == b'a\nd/b\nd/extra\n'
        else:
            assert not r.setup(*client, 'status', '--porcelain')
        for path in paths:
            expected = content(path, 'base' if revert else 'topic', 'new')
            if mode == 'abort' or (mode == 'skip' and path == first):
                expected = r.setup('show', 'main:'+path)
            if mode == 'continue' and path == first:
                expected = b'resolved\n'
            assert (dest/path).read_bytes() == expected
        r.setup(*client, 'fsck', '--strict')
    return run


def promised_replay(command):
    def run(r):
        # The base is needed for the three-way merge; the intermediate
        # version on the destination branch must never be fetched.
        def write(first, last):
            for path in ('a', 'd/b'):
                r.write(path, f'{first}\ncommon\n{last}\n'.encode() + path.encode() + b'\n')

        write('base', 'old')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'topic')
        write('base', 'unused')
        r.setup('commit', '-qam', 'intermediate')
        write('topic' if command == 'revert' else 'base', 'new')
        r.setup('commit', '-qam', 'destination')
        r.setup('switch', '-q', 'topic')
        write('topic', 'old')
        r.setup('commit', '-qam', 'pick')
        client = partial_client(r)
        for ref in ('main', 'topic') if command == 'rebase' else ('topic', 'main'):
            r.setup(*client, 'checkout', '-q', 'origin/' + ref)

        def missing():
            lines = r.setup(*client, 'rev-list', '--all', '--objects', '--missing=print').splitlines()
            return {line[1:] for line in lines if line.startswith(b'?')}

        def blobs(ref):
            return {r.setup('rev-parse', ref + ':' + path).strip() for path in ('a', 'd/b')}

        unused = blobs('main~')
        assert missing() == unused | blobs('main~2')
        if command == 'rebase':
            yield step(*client, 'rebase', '--merge', '--reapply-cherry-picks', 'origin/main')
        elif command == 'revert':
            yield step(*client, 'revert', '--no-edit', 'origin/topic')
        else:
            yield step(*client, 'cherry-pick', 'origin/topic')
        assert missing() == unused
        first = 'base' if command == 'revert' else 'topic'
        for path in ('a', 'd/b'):
            assert (r.base/'partial'/path).read_bytes() == f'{first}\ncommon\nnew\n{path}\n'.encode()
        assert not r.setup(*client, 'status', '--porcelain')
        r.setup(*client, 'fsck', '--strict')
    return run


def replay_missing_mode(r):
    divergence(r, False)
    yield step('replay', 'main..topic')


def unborn_merge(r):
    r.write('dir/file', b'first\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'first')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('switch', '--orphan', 'empty')
    r.write('.git/hooks/post-merge', b'#!/bin/sh\necho unexpected >&2\n')
    (r.root / '.git/hooks/post-merge').chmod(0o755)
    yield step('merge', '--squash', 'origin/main')
    yield step('merge', '--no-ff', 'origin/main')
    yield step('merge', 'origin/main')
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'main')
    assert (r.root / 'dir/file').read_bytes() == b'first\n'
    assert r.setup('reflog', '-1', '--format=%gs') == b'initial pull\n'


def detached_merge(r):
    divergence(r, False)
    r.setup('switch', '-q', '--detach')
    yield step('merge', '--no-edit', 'topic')
    assert r.setup('log', '-1', '--format=%s') == b"Merge branch 'topic' into HEAD\n"
    assert r.setup('rev-parse', 'HEAD^1') == r.setup('rev-parse', 'main')
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')


def suppress_destination(r):
    divergence(r, False)
    r.setup('config', 'merge.suppressDest', 'release/*')
    for dest, suffix in [('main', ' into main'), ('release/v1', ''), ('release/old/v1', ' into release/old/v1')]:
        yield step('merge', '--no-commit', '--into-name', dest, 'topic')
        assert (r.root / '.git/MERGE_MSG').read_bytes().strip() == ("Merge branch 'topic'" + suffix).encode()
        r.setup('merge', '--abort')
    r.setup('config', '--add', 'merge.suppressDest', '')
    yield step('merge', '--no-commit', '--into-name', 'release/v1', 'topic')
    assert (r.root / '.git/MERGE_MSG').read_bytes().strip() == b"Merge branch 'topic' into release/v1"
    r.setup('merge', '--abort')


def upstream_merge(mode):
    def run(r):
        divergence(r, mode == 'conflict')
        branch = 'main'
        if mode == 'dotted':
            branch = 'release.V2'
            r.setup('branch', '-m', branch)
        if mode in ('ff', 'no-ff'):
            r.setup('reset', '--hard', 'HEAD^')
        if mode == 'unborn':
            r.setup('switch', '--orphan', 'empty')
            branch = 'empty'
        key = 'branch.'+branch
        target = 'refs/heads/topic'
        source = 'topic' if mode == 'short' else target
        remote = '.'
        if mode in ('remote', 'exact', 'order', 'dot-fetch', 'shorthand'):
            remote = '.' if mode == 'dot-fetch' else 'server.one'
            target = 'refs/remotes/server/topic'
            mapping = '+refs/heads/*:refs/remotes/server/*'
            if mode == 'exact':
                target = 'refs/heads/copy'
                mapping = source+':'+target
            if mode == 'shorthand':
                mapping = source+':server/topic'
            r.setup('update-ref', target, 'topic')
            r.setup('config', 'remote.'+remote+'.fetch', mapping)
            if mode == 'order':
                r.setup('config', '--add', 'remote.'+remote+'.fetch', source+':refs/heads/main')
        if mode == 'tag':
            r.setup('tag', 'release', 'topic')
            source, target = 'release', 'refs/tags/release'
        if mode == 'options':
            r.setup('config', key+'.mergeoptions', '--no-stat --no-edit')
        if mode == 'override':
            r.setup('config', key+'.remote', 'other')
        r.setup('config', '--add', key+'.remote', remote)
        r.setup('config', key+'.merge', source)
        r.env['GIT_MERGE_AUTOEDIT'] = 'no'
        args = {'ff': ['--ff-only'], 'no-ff': ['--no-ff'], 'end': ['--'], 'squash': ['--squash'],
                'pending': ['--no-commit'], 'override': ['--no-stat', '-m', 'joined']}.get(mode, [])
        yield step('merge', *args)
        if mode == 'squash':
            assert r.setup('diff', '--cached', '--name-only') == b'topic\n'
            assert not (r.root/'.git/MERGE_HEAD').exists()
            return
        if mode in ('pending', 'conflict'):
            assert (r.root/'.git/MERGE_HEAD').read_bytes() == r.setup('rev-parse', 'topic')
            if mode == 'conflict':
                yield step('merge', '--abort')
                assert (r.root/'file').read_bytes() == b'main\n'
                return
            r.env['GIT_EDITOR'] = ':'
            yield step('merge', '--continue')
        if mode in ('ff', 'unborn'):
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'topic')
        else:
            assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')
            if mode not in ('override', 'shorthand'):
                assert target.encode() in r.setup('log', '-1', '--format=%s')
        if mode not in ('unborn', 'pending'):
            name = 'server/topic' if mode == 'shorthand' else target
            assert r.setup('reflog', '-1', '--format=%gs').startswith(b'merge '+name.encode()+b':')
    return run


def upstream_group(mode):
    def run(r):
        next(merge_octopus_progress(r))
        r.env['GIT_MERGE_AUTOEDIT'] = 'no'
        remote = mode == 'remote'
        r.setup('config', 'branch.main.remote', 'server' if remote else '.')
        if remote:
            r.setup('config', 'remote.server.fetch', '+refs/heads/*:refs/remotes/server/*')
            for name in ('topic', 'other'):
                r.setup('update-ref', 'refs/remotes/server/'+name, name)
        heads = {'reduced': ['main', 'topic'], 'duplicate': ['topic', 'topic'],
                 'reverse': ['other', 'topic'], 'repeated': ['topic', 'other', 'topic']}.get(mode, ['topic', 'other'])
        for name in heads:
            r.setup('config', '--add', 'branch.main.merge', 'refs/heads/'+name)
        parents = list(dict.fromkeys(['main', *heads]))
        expected = r.setup('rev-parse', *parents).splitlines()
        yield step('merge', *(['--no-commit'] if mode == 'pending' else []))
        if mode == 'pending':
            assert (r.root/'.git/MERGE_HEAD').read_bytes().splitlines() == expected[1:]
            yield step('commit', '-m', 'joined')
        assert r.setup('rev-list', '--parents', '-1', 'HEAD').split()[1:] == expected
    return run


def upstream_error(mode):
    def run(r):
        divergence(r, False)
        if mode == 'detached':
            r.setup('switch', '-q', '--detach')
        if mode not in ('none', 'no-remote'):
            remote = 'server' if mode in ('unmapped', 'partial', 'short') else '.'
            r.setup('config', 'branch.main.remote', remote)
        if mode not in ('none', 'no-merge'):
            source = {'first': 'gone', 'missing': 'refs/heads/gone', 'short': 'topic'}.get(mode, 'refs/heads/topic')
            r.setup('config', 'branch.main.merge', source)
        if mode in ('partial', 'last', 'first'):
            r.setup('config', '--add', 'branch.main.merge', 'refs/heads/topic' if mode == 'first' else 'refs/heads/gone')
        if mode in ('short', 'partial'):
            r.setup('config', 'remote.server.fetch', 'refs/heads/topic:refs/remotes/server/topic')
            r.setup('update-ref', 'refs/remotes/server/topic', 'topic')
        if mode in ('disabled', 'invalid', 'explicit-invalid'):
            r.setup('config', 'merge.defaultToUpstream', 'false' if mode == 'disabled' else 'sometimes')
        before = r.setup('rev-parse', 'HEAD')
        r.write('.git/hooks/pre-merge-commit', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
        yield step('merge', *(['topic'] if mode == 'explicit-invalid' else []))
        assert r.setup('rev-parse', 'HEAD') == before and not (r.root/'ran').exists()
        assert not any((r.root/'.git'/name).exists() for name in ('ORIG_HEAD', 'MERGE_HEAD', 'MERGE_MSG'))
        assert not r.setup('status', '--porcelain')
    return run


def tracking_draft(mode):
    def run(r):
        divergence(r, False)
        r.env['GIT_EDITOR'] = ':'
        r.setup('branch', 'base', 'main^')
        if mode == 'behind':
            r.setup('reset', '-q', '--hard', 'base')
        if mode == 'custom':
            r.setup('config', 'core.commentString', '//')
        if mode == 'quiet':
            r.setup('config', 'advice.statusHints', 'false')
        target = {'ahead': 'base', 'gone': 'missing', 'quiet': 'missing'}.get(mode, 'topic')
        r.setup('config', 'branch.main.remote', '.')
        r.setup('config', 'branch.main.merge', 'refs/heads/'+target)
        if mode == 'revert':
            yield step('revert', '-e', 'HEAD')
        else:
            yield step('cherry-pick', '-e', 'topic')
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        assert (b'// ' if mode == 'custom' else b'# ')+b'Your branch' in draft
        assert b'Your branch' not in r.setup('log', '-1', '--format=%B')
    return run


def previous_merge(mode):
    def run(r):
        if mode == 'none':
            r.setup('commit', '--allow-empty', '-qm', 'root')
        else:
            divergence(r, False)
        r.setup('config', 'merge.defaultToUpstream', 'false')
        args = {'end': ['--', '-'], 'multi': ['-', 'topic'], 'explicit': ['topic']}.get(mode, ['-'])
        yield step('merge', '--no-edit', *args)
        if mode in ('multi', 'none'):
            assert not (r.root/'.git/ORIG_HEAD').exists()
        else:
            assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')
            assert r.setup('log', '-1', '--format=%s') == b"Merge branch 'topic'\n"
            if mode != 'explicit':
                assert r.setup('reflog', '-1', '--format=%gs').startswith(b'merge @{-1}:')
    return run


def branch_options(r):
    divergence(r, False)
    for invalid in ('echo "', 'echo \\'):
        r.setup('config', 'branch.main.mergeoptions', invalid)
        yield step('merge', 'main')
        assert not (r.root / '.git/ORIG_HEAD').exists()
    r.setup('config', 'branch.main.mergeoptions', '"--ff-only" --no-stat')
    yield step('merge', 'topic')
    yield step('merge', '--no-ff', '--no-edit', 'topic')
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')


def merge_hook_changes(r):
    divergence(r, False)
    r.env['TEST_GIT'] = str(r.git)
    for hook, script in (
        ('pre-merge-commit', b'echo staged >file && "$TEST_GIT" add file'),
        ('post-merge', b'echo unstaged >file'),
    ):
        path = '.git/hooks/' + hook
        r.write(path, b'#!/bin/sh\n' + script + b'\n')
        (r.root / path).chmod(0o755)
    yield step('merge', '--no-stat', '--no-edit', 'topic')
    assert r.setup('show', 'HEAD:file') == b'main\n'
    assert r.setup('show', ':file') == b'staged\n'
    assert (r.root / 'file').read_bytes() == b'unstaged\n'


def veto(r):
    divergence(r, False)
    r.write('.git/hooks/pre-merge-commit', b'#!/bin/sh\nexit 1\n')
    (r.root / '.git/hooks/pre-merge-commit').chmod(0o755)
    yield step('merge', '--no-edit', 'topic')
    yield step('merge', '--quit')


def abort_merge(r):
    divergence(r, True)
    code, _, _ = r.call(r.git, ('merge', 'topic'))
    assert code == 1
    r.write('other', b'local\n')
    yield step('merge', '--abort')


def replay(r):
    divergence(r, False)
    yield step('cherry-pick', '-x', 'topic')
    yield step('revert', '--no-edit', 'HEAD')
    yield step('cherry-pick', '-n', 'topic')


def replay_conflict(r):
    divergence(r, True)
    yield step('cherry-pick', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.setup('cherry-pick', '--continue')
    yield step('revert', 'topic')
    yield step('revert', '--quit')


def replay_rules(mode):
    def run(r):
        attr = 'd/.gitattributes' if mode.startswith('dir') else '.gitattributes'
        r.write('d/file', b'base\n')
        if not mode.endswith('add'):
            r.write(attr, b'file merge=union\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'right')
        if mode.endswith('add'):
            r.write(attr, b'file merge=union\n')
            r.setup('add', attr)
        elif mode.endswith('drop'):
            r.setup('rm', '-q', attr)
        if mode != 'removed':
            r.setup('commit', '-qm', 'first')
        r.write('d/file', b'theirs\n')
        r.setup('commit', '-qam', 'right')
        r.setup('switch', '-q', 'main')
        r.write('d/file', b'ours\n')
        r.setup('commit', '-qam', 'left')
        if mode == 'removed':
            (r.root / attr).unlink()
            yield step('cherry-pick', '--no-edit', 'right')
        else:
            yield step('cherry-pick', '--no-edit', 'right~', 'right')
        assert bool(r.setup('ls-files', '-u')) != mode.endswith('add')
    return run


def deferred(r):
    r.write('file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('file', b'first\n')
    r.setup('commit', '-qam', 'first')
    r.write('file', b'next\n')
    r.setup('commit', '-qam', 'second')
    r.setup('switch', '-q', 'main')
    yield step('cherry-pick', '-n', 'main..topic')
    assert r.setup('show', ':file') == b'next\n'


def rebase_editor_failure(r):
    r.setup('commit', '--allow-empty', '-qm', 'one')
    for editor in ('false', ': >'):
        r.env['GIT_SEQUENCE_EDITOR'] = editor
        yield step('rebase', '-i', 'HEAD')
        assert not (r.root / '.git/rebase-merge').exists()


def merge_stat_config(r):
    divergence(r, False)
    r.setup('branch', 'base', 'main~')
    for key, style in [('stat', 'diffstat'), ('diffstat', 'false'), ('stat', 'future')]:
        r.setup('reset', '-q', '--hard', 'base')
        r.setup('config', 'merge.' + key, style)
        yield step('merge', 'topic')
        r.setup('config', '--unset', 'merge.' + key)


def rebase_empty(policy):
    def run(r):
        r.write('numbers', b'1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n')
        r.write('letters', b'a\nb\nc\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'upstream')
        r.write('letters', b'a\nb\n')
        r.setup('commit', '-qam', 'letters')
        r.write('numbers', b'1\n2\n3\n4\nfive\n6\n7\n8\n9\nten\n')
        r.setup('commit', '-qam', 'five and ten')
        r.setup('switch', '-q', 'main')
        r.write('numbers', b'1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n')
        r.setup('commit', '-qam', 'five')
        r.setup('commit', '--allow-empty', '-qm', 'intentionally empty')
        r.write('letters', b'a\nb\n')
        r.setup('commit', '-qam', 'same patch, new message')
        args, count = {
            'skip': (['--merge', '--empty=stop'], b'1'),
            'ask': (['--merge', '--empty', 'ASK'], b'1'),
            'interactive': (['-i'], b'1'),
            'exec': (['--exec', 'true'], b'2'),
            'reapply': (['--reapply-cherry-picks', '--empty=keep'], b'3'),
            'discard': (['--no-keep-empty'], b'0'),
        }.get(policy, (['--merge', '--empty=' + policy], b'2' if policy == 'keep' else b'1'))
        r.env['GIT_SEQUENCE_EDITOR'] = ':'
        yield step('rebase', *args, 'upstream')
        if policy in ('stop', 'interactive', 'ask'):
            r.setup('rebase', '--skip')
        elif policy == 'skip':
            yield step('rebase', '--skip')
        assert r.setup('rev-list', '--count', 'upstream..HEAD').strip() == count
    return run


def rebase_fork_tag(r):
    r.setup('commit', '--allow-empty', '-qm', 'one')
    r.setup('tag', 'B')
    yield step('rebase', '--merge', '--fork-point', '--onto', 'B', 'B')


def rebase_dots(r):
    r.setup('commit', '--allow-empty', '-qm', 'one')
    r.setup('branch', 'B')
    for onto in ('B...', '...B', 'B...main'):
        yield step('rebase', '--merge', '--onto', onto, 'B')


def replay_range(r):
    divergence(r, False)
    r.setup('switch', '-q', 'topic')
    r.write('file', b'next\n')
    r.setup('commit', '-qam', 'second')
    r.setup('switch', '-q', 'main')
    yield step('cherry-pick', '-x', 'main..topic')
    yield step('cherry-pick', '--quit')


def interrupted(r, command, *args):
    code, _, _ = r.call(r.git, (command,) + args)
    assert code == 1


CUT_LINE = b' ------------------------ >8 ------------------------\n'


def comment_resolution(command, mode):
    def run(r):
        divergence(r, True)
        r.setup('config', 'core.commentString', '//')
        args = [command]
        if mode in ('scissors', 'override', 'git'):
            r.setup('config', 'commit.cleanup', 'scissors')
        if mode == 'override':
            args += ['--no-edit', '--cleanup=strip']
        elif mode == 'flag':
            args += ['--no-edit', '--cleanup=scissors']
        args.append('topic')
        if mode == 'git':
            interrupted(r, *args)
        else:
            yield step(*args)
        draft = (r.root/'.git/MERGE_MSG').read_bytes()
        assert draft.endswith(b'// Conflicts:\n//\tfile\n')
        assert draft.count(b'//'+CUT_LINE) == (mode in ('scissors', 'flag', 'git'))
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        yield step(command, '--continue')
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode == 'override':
            # --cleanup=strip suppressed the cut; configured scissors first applies after the hints.
            assert body == draft == b"Merge branch 'topic'\n\n// Conflicts:\n//\tfile\n"
        else:
            assert b'Conflicts:' not in body and b'>8' not in body
        assert not (r.root/'.git/MERGE_MSG').exists()
        if command == 'merge' and mode in ('scissors', 'git', 'override'):
            assert (r.root/'.git/COMMIT_EDITMSG').read_bytes().count(b'//'+CUT_LINE) == 1
    return run


def multiline_conflict(command):
    def run(r):
        name = 'first\nsecond\n\n\tthird'
        r.setup('config', 'core.commentChar', '%')
        r.write(name, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'topic')
        r.write(name, b'side\n')
        r.setup('commit', '-qam', 'topic')
        r.setup('switch', '-q', 'main')
        r.write(name, b'main\n')
        r.setup('commit', '-qam', 'main')
        yield step(command, 'topic')
        draft = (r.root/'.git/MERGE_MSG').read_bytes()
        assert draft.endswith(b'% Conflicts:\n%\tfirst\n% second\n%\n%\tthird\n')
        r.write(name, b'resolved\n')
        r.setup('add', '.')
        yield step(command, '--continue')
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        assert b'second' not in body and b'third' not in body
    return run


def comment_editor(command, mode):
    def run(r):
        divergence(r, False)
        r.setup('config', 'core.commentString', '//')
        if mode == 'scissors':
            r.setup('config', 'commit.cleanup', mode)
        r.env['GIT_EDITOR'] = 'cp "$1" saved-draft; :'
        yield step(command, '--edit', 'HEAD' if command == 'revert' else 'topic')
        raw = (r.root/'saved-draft').read_bytes()
        assert raw.count(b'//'+CUT_LINE) == (mode == 'scissors')
        if mode == 'scissors':
            assert b'// Everything below it will be ignored.\n' in raw
        else:
            assert b"with '//' will be ignored" in raw
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        assert b'//' not in body
    return run


def comment_cut(command):
    def run(r):
        divergence(r, False)
        r.setup('config', 'core.commentString', '//')
        r.setup('config', 'commit.cleanup', 'scissors')
        keep = b'subject\n\n#'+CUT_LINE+b'not //'+CUT_LINE+b'kept\n'
        r.write('replacement', keep+b'//'+CUT_LINE+b'discarded\n')
        r.env['GIT_EDITOR'] = 'cp replacement'
        args = ['--allow-empty', '--edit', '-m', 'initial'] if command == 'commit' else ['--edit', 'topic']
        yield step(command, *args)
        assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == keep
    return run


AUTO_BODY = b'# heading\n; next\nbody\n'
AUTO_FULL = b''.join(bytes([ch])+b' used\n' for ch in b'#;@!$%^&|:')


def auto_pick_source(r, body, conflict=False):
    divergence(r, conflict)
    r.setup('switch', '-q', 'topic')
    r.setup('commit', '--amend', '--cleanup=verbatim', '-qm', body.decode())
    r.setup('switch', '-q', 'main')
    r.setup('config', 'core.commentChar', 'auto')
    r.env['GIT_EDITOR'] = ':'


def auto_pick(mode):
    def run(r):
        body = AUTO_BODY
        expected = body
        prefix = b'@'
        if mode == 'trailing':
            body = b'title\n\n# trailing\n'
            expected, prefix = b'title\n', b'#'
        elif mode == 'first':
            body = expected = b'# title\n'
            prefix = b';'
        elif mode == 'cut':
            body = b'title\n# note\n#'+CUT_LINE+b'body\n'
            expected, prefix = b'title\nbody\n', b'#'
        elif mode == 'last':
            body = expected = AUTO_FULL[:-len(b': used\n')]
            prefix = b':'
        auto_pick_source(r, body)
        if mode == 'scissors':
            r.setup('config', 'commit.cleanup', 'scissors')
        if mode == 'nostatus':
            r.setup('config', 'commit.status', 'false')
        if mode == 'editor':
            r.env['GIT_EDITOR'] = "printf '# original\\n@ remove\\n; keep\\n' >"
            expected = b'# original\n; keep\n'
        if mode == 'direct':
            yield step('cherry-pick', '--cleanup=strip', 'topic')
            expected = b'; next\nbody\n'
        else:
            yield step('cherry-pick', '--edit', 'topic')
            draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
            if mode == 'nostatus':
                assert draft == body
            elif mode == 'scissors':
                assert draft.startswith(body+prefix+CUT_LINE)
            elif mode != 'editor':
                assert draft.startswith(body+prefix+b'\n'+prefix+b' It looks like')
        assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == expected
    return run


def auto_commit(mode):
    def run(r):
        divergence(r, False)
        r.setup('config', 'core.commentString', 'auto')
        r.env['GIT_EDITOR'] = ':'
        raw, expected = {
            'old': (b'title\n\n# trailing\nConflicts:\n\tfile\n', b'title\n\nConflicts:\n\tfile\n'),
            'tail': (b'title\n\n# tail\n', b'title\n'),
            'body': (AUTO_BODY, AUTO_BODY),
            'cut': (b'title\n# note\n#'+CUT_LINE+b'body\n', b'title\nbody\n'),
        }[mode]
        yield step('commit', '--allow-empty', '-e', '-m', raw.decode())
        assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == expected
    return run


def auto_commit_draft(mode):
    def run(r):
        divergence(r, False)
        r.setup('config', 'core.commentChar', 'auto')
        r.env['GIT_EDITOR'] = ':'
        raw = AUTO_BODY
        args = ['commit', '--allow-empty']
        if mode == 'verbose':
            r.write('file', b'# literal patch line\n')
            r.setup('add', 'file')
            args += ['-e', '-v']
        elif mode == 'trailer':
            raw = b'heading\n\n# now internal\n'
            args += ['-e', '--trailer', 'Key: test']
        else:
            args.append('--cleanup=strip')
        yield step(*args, '-m', raw.decode())
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        if mode == 'trailer':
            assert b'Key: test' in body
        else:
            assert body == raw
        if mode == 'verbose':
            assert b'@'+CUT_LINE in draft and b'+# literal patch line\n' in draft
    return run


def comment_aliases(auto, conflict):
    def run(r):
        divergence(r, conflict)
        r.setup('config', 'core.commentString', '//' if auto else 'auto')
        r.setup('config', 'core.commentChar', 'auto' if auto else '%')
        r.env['GIT_EDITOR'] = ':'
        if conflict:
            yield step('cherry-pick', 'topic')
            prefix = b'#' if auto else b'%'
            assert (r.root/'.git/MERGE_MSG').read_bytes() == b'topic\n\n'+prefix+b' Conflicts:\n'+prefix+b'\tfile\n'
            yield step('cherry-pick', '--abort')
        else:
            yield step('commit', '--allow-empty', '-e', '-m', AUTO_BODY.decode())
            prefix = b'@' if auto else b'%'
            assert prefix+b' On branch main\n' in (r.root/'.git/COMMIT_EDITMSG').read_bytes()
            assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == AUTO_BODY
    return run


def auto_commit_exhausted(edit):
    def run(r):
        divergence(r, False)
        r.setup('config', 'core.commentChar', 'auto')
        tip = r.setup('rev-parse', 'HEAD')
        r.env['GIT_EDITOR'] = 'touch editor-ran; :'
        r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\ntouch hook-ran\n').chmod(0o755)
        yield step('commit', '--allow-empty', '-e' if edit else '--no-edit', '-m', AUTO_FULL.decode())
        assert r.setup('rev-parse', 'HEAD') == tip
        assert (r.root/'.git/COMMIT_EDITMSG').read_bytes() == AUTO_FULL
        assert not (r.root/'editor-ran').exists() and not (r.root/'hook-ran').exists()
    return run


def auto_continue(command, mode):
    def run(r):
        auto_pick_source(r, AUTO_BODY, True)
        interrupted(r, command, 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        raw = AUTO_BODY if mode != 'tail' else b'title\n'
        r.write('.git/MERGE_MSG', raw+b'\n# Conflicts:\n#\tfile\n')
        if mode == 'edit':
            r.env['GIT_EDITOR'] = "printf '# subject\\n@ remove\\n' >"
        yield step(command, '--continue')
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode == 'edit':
            assert body == b'# subject\n'
        elif mode == 'tail':
            assert body == b'title\n'
        else:
            assert body == raw+b'\n# Conflicts:\n#\tfile\n'
        assert not (r.root/'.git/MERGE_MSG').exists()
    return run


def auto_exhausted(mode):
    def run(r):
        auto_pick_source(r, AUTO_FULL, mode != 'pick')
        if mode != 'pick':
            interrupted(r, mode, 'topic')
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            r.write('.git/MERGE_MSG', AUTO_FULL)
        tip = r.setup('rev-parse', 'HEAD')
        r.env['GIT_EDITOR'] = 'touch editor-ran; :'
        r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\ntouch hook-ran\n').chmod(0o755)
        if mode == 'pick':
            yield step('cherry-pick', '-e', 'topic')
        else:
            yield step(mode, '--continue')
        assert r.setup('rev-parse', 'HEAD') == tip
        assert (r.root/'.git/COMMIT_EDITMSG').read_bytes() == AUTO_FULL
        assert not (r.root/'editor-ran').exists() and not (r.root/'hook-ran').exists()
        assert r.setup('diff', '--cached', '--name-only') == (b'topic\n' if mode == 'pick' else b'file\n')
        r.setup('config', 'core.commentChar', '?')
        r.write('.git/MERGE_MSG', b'repaired\n')
        yield step('cherry-pick' if mode == 'pick' else mode, '--continue')
        assert r.setup('rev-parse', 'HEAD^1') == tip and (r.root/'hook-ran').exists()
    return run


def auto_reference(r):
    divergence(r, False)
    r.setup('config', 'core.commentString', 'auto')
    r.env['GIT_EDITOR'] = ':'
    yield step('revert', '--edit', '--reference', 'HEAD')
    assert r.setup('log', '-1', '--format=%s').startswith(b'# *** SAY WHY')
    assert b"; with ';' will be ignored" in (r.root/'.git/COMMIT_EDITMSG').read_bytes()


def merge_cleanup(mode, status):
    def run(r):
        divergence(r, False)
        parents = r.setup('rev-parse', 'main', 'topic').splitlines()
        r.setup('merge', '--no-commit', 'topic')
        r.setup('config', 'core.commentString', '//')
        r.setup('config', 'commit.status', str(status).lower())
        if mode != 'unset':
            r.setup('config', 'commit.cleanup', mode)
        raw = b'\n\n  heading  \nsecond\n\n\n// note  \n# keep  \n\n\nbody  '
        normalized = b'  heading\nsecond\n\n// note\n# keep\n\nbody\n'
        r.write('.git/MERGE_MSG', raw)
        r.env['GIT_EDITOR'] = ':'
        yield step('merge', '--continue')
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        expected = raw if mode == 'verbatim' else normalized
        if status:
            assert draft.startswith(expected+b'//')
            assert draft.count(b'//'+CUT_LINE) == (mode == 'scissors')
            assert (b'will be kept;' in draft) == (mode in ('whitespace', 'verbatim'))
        else:
            assert draft == expected
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode in ('unset', 'strip', 'default'):
            assert body == normalized.replace(b'// note\n', b'')
        elif mode == 'verbatim':
            assert body == draft
        elif mode == 'scissors' or not status:
            assert body == normalized
        else:
            assert body.startswith(normalized) and b'will be kept;' in body
        assert r.setup('rev-parse', 'HEAD^1', 'HEAD^2').splitlines() == parents
        assert not (r.root/'.git/MERGE_HEAD').exists()
    return run


def merge_cleanup_hook(mode):
    def run(r):
        divergence(r, True)
        interrupted(r, 'merge', 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        r.setup('config', 'commit.cleanup', mode)
        r.setup('config', 'commit.status', 'false')
        raw = b'\nmessage   \n\n\n# source  \n'
        r.write('.git/MERGE_MSG', raw)
        r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
cp "$1" prepared && printf '# hook  \\n' >>"$1"
''').chmod(0o755)
        r.env['GIT_EDITOR'] = 'printf "edited  \\n" >>'
        yield step('merge', '--continue')
        before = raw if mode == 'verbatim' else b'message\n\n# source\n'
        assert (r.root/'prepared').read_bytes() == before
        edited = before+b'# hook  \nedited  \n'
        assert (r.root/'.git/COMMIT_EDITMSG').read_bytes() == edited
        expected = b'message\n\n# source\n# hook\nedited\n'
        if mode == 'strip':
            expected = b'message\n\nedited\n'
        assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == (edited if mode == 'verbatim' else expected)
    return run


def merge_cleanup_retry(mode):
    def run(r):
        divergence(r, False)
        r.setup('merge', '--no-commit', 'topic')
        r.setup('config', 'commit.status', 'false')
        r.setup('config', 'commit.cleanup', mode)
        original = r.setup('rev-parse', 'HEAD', 'MERGE_HEAD')
        staged = r.setup('ls-files', '-s')
        raw = {'verbatim': b'', 'strip': b'# comment\n', 'invalid': b'good\n'}[mode]
        r.write('.git/MERGE_MSG', raw)
        r.env['GIT_EDITOR'] = ':'
        yield step('merge', '--continue')
        assert r.setup('rev-parse', 'HEAD', 'MERGE_HEAD') == original
        assert r.setup('ls-files', '-s') == staged and (r.root/'.git/MERGE_MSG').read_bytes() == raw
        r.setup('config', 'commit.cleanup', 'verbatim')
        r.write('.git/MERGE_MSG', SIGNOFF_ONLY)
        yield step('merge', '--continue')
        assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == SIGNOFF_ONLY
    return run


def edited_verbatim_log(command):
    def run(r):
        divergence(r, False)
        r.setup('config', 'commit.cleanup', 'verbatim')
        r.env['GIT_EDITOR'] = "printf '\\n  line one  \\nline two\\n' >"
        yield step(command, '-e', 'topic' if command == 'cherry-pick' else 'HEAD')
        assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == b'\n  line one  \nline two\n'
        assert r.setup('reflog', '-1', '--format=%gs').endswith(b':\n')
    return run


def merge_cleanup_cut(r):
    divergence(r, False)
    r.setup('merge', '--no-commit', 'topic')
    r.setup('config', 'commit.cleanup', 'scissors')
    r.write('.git/MERGE_MSG', b'merge\n#'+CUT_LINE.rstrip()+b'   \nextra\n')
    r.env['GIT_EDITOR'] = ':'
    yield step('merge', '--continue')
    assert (r.root/'.git/COMMIT_EDITMSG').read_bytes().startswith(b'merge\n#'+CUT_LINE+b'extra\n#'+CUT_LINE)
    assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == b'merge\n'


def scissors_continue(mode):
    def run(r):
        divergence(r, mode != 'clean')
        if mode != 'late':
            r.setup('config', 'commit.cleanup', 'scissors')
        if mode == 'clean':
            r.setup('merge', '--no-commit', 'topic')
        else:
            interrupted(r, 'merge', 'topic')
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        if mode == 'late':
            r.setup('config', 'commit.cleanup', 'scissors')
        yield step('merge', '--continue')
        assert (r.root / '.git/COMMIT_EDITMSG').read_bytes().count(b' >8 ') == 1
        assert (b'# Conflicts:' in r.setup('log', '-1', '--format=%B')) == (mode == 'late')
    return run


def resolved(command):
    def run(r):
        divergence(r, True)
        interrupted(r, command, 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        yield step(command, '--continue')
    return run


def last_pick(r):
    divergence(r, True)
    interrupted(r, 'cherry-pick', 'main..topic')
    assert (r.root / '.git/sequencer/todo').is_file()
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.write('.git/hooks/post-commit', b'#!/bin/sh\nif test -d .git/sequencer; then echo remaining; else echo done; fi >seen\n').chmod(0o755)
    yield step('cherry-pick', '--continue')
    assert (r.root / 'seen').read_bytes() == b'done\n'
    assert not (r.root / '.git/sequencer').exists()


def range_continue(r):
    divergence(r, True)
    r.setup('switch', '-q', 'topic')
    r.write('extra', b'next\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'second')
    r.setup('switch', '-q', 'main')
    interrupted(r, 'cherry-pick', '-x', 'main..topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('cherry-pick', '--continue')


def random_history(action):
    def run(r):
        import random
        rng = random.Random(20301)
        r.write('readme', b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'root')
        r.setup('branch', 'topic')
        for side in ('topic', 'main'):
            r.setup('switch', '-q', side)
            for n in range(4):
                path = '%s/%d' % (side, rng.randrange(3))
                r.write(path, ('%d\n' % rng.getrandbits(32)).encode())
                r.setup('add', path)
                r.setup('commit', '-qm', '%s-%d' % (side, n))
        yield step(action, 'topic')
    return run


def rebase_shared_branch(r):
    divergence(r, False)
    r.setup('worktree', 'add', '-q', '-f', '../linked', 'main')
    for cwd in (r.root, r.base / 'linked'):
        r.cwd = cwd
        yield step('rebase', 'main', 'main')


def linked_replay(r):
    divergence(r, True)
    r.setup('worktree', 'add', '-q', '-b', 'linked', '../linked', 'main')
    r.cwd = r.base / 'linked'
    yield step('cherry-pick', 'topic')
    yield step('cherry-pick', '--abort')


def rerere_commit(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    yield step('commit', '--allow-empty', '-qm', 'empty')
    interrupted(r, 'merge', '--squash', 'topic')
    r.write('file', b'resolution\n')
    r.setup('add', 'file')
    hook = '.git/hooks/post-commit'
    r.write(hook, b'#!/bin/sh\ntest ! -e .git/MERGE_MSG && test ! -s .git/MERGE_RR && cat .git/rr-cache/*/postimage >.git/seen\n')
    (r.root / hook).chmod(0o755)
    yield step('commit', '-qm', 'remember')
    assert (r.root / '.git/seen').read_bytes() == b'resolution\n'


def staged_replay(r):
    divergence(r, False)
    r.write('extra_file', b'local\n')
    r.setup('add', 'extra_file')
    for command in ('revert', 'cherry-pick'):
        yield step(command, 'HEAD')
        yield step(command, 'HEAD~..HEAD')
        r.setup(command, '--quit')
    yield step('rebase', 'topic')
    assert r.setup('show', ':extra_file') == b'local\n'


def dirty_replay(r):
    divergence(r, False)
    r.write('file', b'preserve local edit\n')
    yield step('cherry-pick', 'topic')
    assert (r.root / 'file').read_bytes() == b'preserve local edit\n'


def blocked_replay(r):
    divergence(r, True)
    dirty = b'binary\0local edit\n'
    r.write('file', dirty)
    yield step('revert', '--no-edit', 'HEAD')
    yield step('cherry-pick', '-n', 'topic')
    yield step('cherry-pick', 'main..topic')
    assert (r.root / 'file').read_bytes() == dirty
    assert (r.root / '.git/sequencer/todo').is_file()
    r.setup('cherry-pick', '--quit')


def short_exec(attached):
    def run(r):
        divergence(r, False)
        r.setup('config', 'rebase.abbreviateCommands', 'true')
        r.env['GIT_SEQUENCE_EDITOR'] = 'cp "$1" .git/editor-input; :'
        args = ['-ixtrue'] if attached else ['-ix', 'true']
        yield step('rebase', *args, 'topic')
        lines = (r.root / '.git/editor-input').read_bytes().splitlines()
        assert lines[0].startswith(b'p ') and lines[1] == b'x true'
    return run


REBASE_SWITCHES = {
    'graph': ('-fir', 'topic'), 'after': ('topic', '-qfi'), 'quiet': ('-fiq', 'topic'),
    'last-quiet': ('-vq', 'topic'), 'last-verbose': ('-qv', 'topic'), 'stat': ('-fnv', 'topic'),
    'no-quiet': ('-iq', '--no-quiet', 'topic'), 'no-verbose': ('-iv', '--no-verbose', 'topic'),
    'keep': ('--no-keep-empty', '-ik', 'topic'), 'discard': ('-ik', '--no-keep-empty', 'topic'),
    'merge': ('-fmsort', 'topic'), 'strategy': ('-ims', 'recursive', 'topic'),
    'ours': ('-fmXours', 'topic'), 'theirs': ('-miXours', '-X', 'theirs', 'topic'),
    'ours-keep': ('-imXours', 'topic'),
    'clear-strategy': ('-isbad', '--no-strategy', 'topic'),
    'clear-option': ('-iXbad', '--no-strategy-option', '-Xours', 'topic'),
    'context': ('-qC1', 'topic'), 'separate-context': ('-qC', '1', 'topic'),
    'disable-graph': ('-fir', '--no-rebase-merges', 'topic'), 'empty-mode': ('--rebase-merges=', 'topic'),
    'optional': ('-ir', 'rebase-cousins'), 'cousins': ('-firrebase-cousins', 'start'),
    'no-cousins': ('-firno-rebase-cousins', 'start'), 'previous': ('-fi', '-'),
    'end': ('-qf', '--', 'topic'), 'end-previous': ('-qi', '--', '-'), 'end-branch': ('-f', '--', 'topic', 'main'),
    'exec': ('-fixecho first >>calls', '-x', 'echo second >>calls', 'topic'),
    'clear-exec': ('-ixfalse', '--no-exec', '-xtrue', 'topic'),
    'exec-value': ('topic', '-fix', 'echo first >>calls'),
    'shell': ('-fix', 'printf "%s\\n" "$0" >calls', 'topic'),
    'force': ('-if', 'HEAD^'), 'clear-force': ('-if', '--no-force-rebase', 'HEAD^'),
    'ff': ('-if', '--ff', 'HEAD^'),
}


def rebase_switches(mode):
    def run(r):
        if mode in ('cousins', 'no-cousins'):
            merge_spine(r)
        else:
            divergence(r, mode in ('ours', 'ours-keep', 'theirs', 'clear-option'))
        if mode == 'ours-keep':
            r.write('keep', b'keep\n')
            r.setup('add', 'keep')
            r.setup('commit', '--amend', '-qm', 'main')
        if mode == 'optional':
            r.setup('branch', 'rebase-cousins', 'topic')
        if mode in ('keep', 'discard'):
            r.setup('commit', '--allow-empty', '-qm', 'empty')
        r.env.update(GIT_SEQUENCE_EDITOR='cp "$1" seen; :', GIT_COMMITTER_DATE='1700001000 +0000')
        original = r.setup('rev-parse', 'HEAD')
        yield step('rebase', *REBASE_SWITCHES[mode])
        if mode == 'clear-option':
            assert (r.root/'.git/rebase-merge/done').read_bytes().startswith(b'pick ')
            yield step('rebase', '--skip')
        assert not (r.root/'.git/rebase-merge').exists() and not (r.root/'.git/rebase-apply').exists()
        if mode in ('force', 'clear-force', 'ff'):
            assert (original == r.setup('rev-parse', 'HEAD')) == (mode != 'force')
        elif mode in ('cousins', 'no-cousins'):
            assert r.setup('rev-list', '--count', '--merges', 'HEAD') == b'2\n'
        elif mode in ('ours', 'clear-option'):
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'topic')
        else:
            assert r.setup('rev-parse', 'HEAD^^' if mode == 'keep' else 'HEAD^') == r.setup('rev-parse', 'topic')
        if mode == 'ours-keep':
            assert r.setup('show', 'HEAD:keep') == b'keep\n'
        if mode in ('ours', 'ours-keep', 'clear-option', 'theirs'):
            assert r.setup('show', 'HEAD:file') == (b'main\n' if mode == 'theirs' else b'topic\n')
        if mode in ('exec', 'exec-value', 'shell'):
            expected = {'exec': b'first\nsecond\n', 'exec-value': b'first\n',
                        'shell': REBASE_SWITCHES['shell'][1].encode()+b'\n'}
            assert (r.root/'calls').read_bytes() == expected[mode]
    return run


def rebase_switch_errors(r):
    divergence(r, False)
    r.env['GIT_SEQUENCE_EDITOR'] = 'touch seen; :'
    for flag in ('-fx', '-fs', '-fX', '-qC', '--strategy', '--strategy-option', '-iz', '-ip', '-qC3x',
                 '-ri', '-irq', '-r=rebase-cousins', '-firbad', '--rebase-merges=unknown'):
        before = r.state(raw=True)
        yield step('rebase', 'topic', flag)
        assert not (r.root/'seen').exists() and r.state(raw=True) == before, flag
    for args in (('-ir', 'rebase-cousins'), ('-qi', '--', '--not-a-branch')):
        before = r.state(raw=True)
        yield step('rebase', *args)
        assert not (r.root/'seen').exists() and r.state(raw=True) == before, args
    yield step('rebase', '-fir', 'topic')
    assert (r.root/'seen').read_bytes() == b''


def rebase_exec_launch(mode):
    def run(r):
        divergence(r, False)
        r.env['GIT_SEQUENCE_EDITOR'] = ':'
        command = {'builtin': ':', 'missing': './absent', 'option': '--no-verify', 'retry': 'exit', 'denied': './blocked'}[mode]
        if mode == 'denied':
            r.write('blocked', b'#!/bin/sh\ntouch ran\n')
        args = ['-fix', command, '-x', 'echo tail >calls', 'topic']
        if mode == 'retry':
            args.insert(0, '--reschedule-failed-exec')
        yield step('rebase', *args)
        directory = r.root/'.git/rebase-merge'
        pending = (directory/'git-rebase-todo').read_bytes().splitlines()
        assert pending[-1] == b'exec echo tail >calls' and len(pending) == 1+(mode == 'retry'), pending
        assert not (r.root/'calls').exists() and not (r.root/'ran').exists()
        if mode == 'retry':
            assert pending[0] == b'exec exit'
            yield step('rebase', '--abort')
        else:
            yield step('rebase', '--continue')
            assert (r.root/'calls').read_bytes() == b'tail\n'
        assert not directory.exists()
    return run


def rebase_usage(r):
    divergence(r, True)
    for args in [('-i', '--exec'), ('-x',), ('--onto', 'topic', '--root', 'main', 'main'),
                 ('--onto', 'invalid-ref', 'HEAD', 'HEAD'), ('-Cnot-a-number', 'HEAD'), ('--whitespace=bad', 'HEAD')]:
        yield step('rebase', *args)
    interrupted(r, 'rebase', '--apply', 'topic')
    for control in ('--abort', '--skip', '--continue'):
        yield step('rebase', '-v', control)
        yield step('rebase', control, '-v')
    yield step('rebase', '--abort')


def invalid_exec(r):
    divergence(r, False)
    for command in ('', ' ', 'a\nb'):
        yield step('rebase', '-x', command, '@')
        assert not (r.root / '.git/rebase-merge').exists()


def lock_next_todo(command):
    def run(r):
        divergence(r, False)
        r.setup('switch', '-q', 'topic')
        r.write('b', b'next\n')
        r.setup('add', 'b')
        r.setup('commit', '-qm', 'second')
        if command == 'rebase':
            name = '.git/rebase-merge/git-rebase-todo'
            target = 'main'
        else:
            r.setup('switch', '-q', 'main')
            name = '.git/sequencer/todo'
            target = 'main..topic'
        hook = r.write('.git/hooks/post-commit', ('#!/bin/sh\n' +
                       'echo writer >' + name + '.lock\n' +
                       'cp ' + name + ' .git/held-todo\n').encode())
        hook.chmod(0o755)
        yield step(command, target)
        assert r.setup('log', '-1', '--format=%s').strip() == b'topic'
        assert not (r.root / 'b').exists()
        assert (r.root / name).read_bytes() == (r.root / '.git/held-todo').read_bytes()
        lock = r.root / (name + '.lock')
        assert lock.read_bytes() == b'writer\n'
        hook.unlink()
        lock.unlink()
        r.setup(command, '--continue')
        assert (r.root / 'b').read_bytes() == b'next\n'
    return run


def replay_sign(command, enabled):
    def run(r):
        divergence(r, False)
        r.write('.git/signer', b'''#!/bin/sh
cat >>.git/signed-payload
echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
echo '-----BEGIN PGP SIGNATURE-----'
echo 'fixture'
echo '-----END PGP SIGNATURE-----'
''').chmod(0o755)
        r.setup('config', 'gpg.program', './.git/signer')
        r.setup('config', 'commit.gpgSign', 'true')
        r.env['GIT_EDITOR'] = ':'
        args = ['--edit', '--no-gpg-sign', '-SABC'] if enabled else ['--gpg-sign', '--no-gpg-sign']
        yield step(command, *args, 'main..topic' if command == 'cherry-pick' else 'HEAD')
        assert (r.root / '.git/signed-payload').exists() == enabled
    return run


REPLAY_SIGNER = b'''#!/bin/sh
test ! -f .git/broken || exit 1
for last; do :; done
case "$1" in
--status-fd=2)
    printf '%s|' "$3" >>.git/signed-keys
    cat >>.git/signed-payload
    echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
    printf '%s\n' '-----BEGIN PGP SIGNATURE-----' fixture '-----END PGP SIGNATURE-----';;
-Y)
    printf '%s|' "$6" >>.git/signed-keys
    cat "$last" >>.git/signed-payload
    printf '%s\n' '-----BEGIN SSH SIGNATURE-----' fixture '-----END SSH SIGNATURE-----' >"$last.sig";;
*) exit 1;;
esac
'''


def replay_signer(r, form='openpgp'):
    r.write('.git/signer', REPLAY_SIGNER).chmod(0o755)
    r.setup('config', 'gpg.format', form)
    r.setup('config', 'gpg.'+form+'.program', './.git/signer')
    r.setup('config', 'user.signingKey', 'configured')


def signed_history(r, command):
    """Three commits to replay. The second conflicts, the others apply cleanly."""
    r.write('file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    for name, data in (('first', b'first\n'), ('file', b'topic\n'), ('last', b'last\n')):
        r.write(name, data)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'change '+name)
    if command == 'cherry-pick':
        r.setup('switch', '-q', 'main')
    r.write('file', b'ours\n')
    r.setup('commit', '-qam', 'ours')
    r.setup('tag', 'start')
    return 'main..topic' if command == 'cherry-pick' else 'main..topic~'


def signed_commits(r):
    ids = r.setup('rev-list', '--reverse', 'start..HEAD').decode().split()
    key = b'\ngpgsig ' if r.algo == 'sha1' else b'\ngpgsig-sha256 '
    return [key in r.setup('cat-file', 'commit', oid).split(b'\n\n')[0] for oid in ids]


def signed_series(command, mode):
    # Configuration, options at the start, options on continue, signed commits and their keys.
    odd = ' a"b#;\\c\t '
    config, start, resume, signed, keys = {
        'option': (False, ['-SABC'], [], [1, 0, 1], ['ABC', 'ABC']),
        'long': (False, ['--no-gpg-sign', '--gpg-sign=ABC'], [], [1, 0, 1], ['ABC', 'ABC']),
        'default': (False, ['--gpg-sign'], [], [1, 0, 1], ['configured']*2),
        'config': (True, [], [], [1, 1, 1], ['configured']*3),
        'both': (True, ['-SABC'], [], [1, 1, 1], ['ABC', 'configured', 'ABC']),
        'off': (True, ['--no-gpg-sign'], [], [0, 1, 1], ['configured']*2),
        'late': (False, [], ['-SABC'], [0, 0, 1], ['ABC']),
        'late-off': (True, ['--no-gpg-sign'], ['--no-gpg-sign'], [0, 1, 0], ['configured']),
        'saved': (False, ['-SABC'], ['--gpg-sign=other'], [1, 0, 1], ['ABC', 'ABC']),
        'quoted': (False, ['-S'+odd, '--strategy=recursive', '-Xno-renames'], [], [1, 0, 1], [odd, odd]),
        'ssh': (True, [], [], [1, 1, 1], ['configured']*3),
        'x509': (True, ['-SABC'], [], [1, 1, 1], ['ABC', 'configured', 'ABC']),
        'skip': (False, ['-SABC'], [], [1, 1], ['ABC', 'ABC']),
        'abort': (True, [], [], [], ['configured']),
    }[mode.removesuffix('-from-git').removesuffix('-to-git')]

    def run(r):
        target = signed_history(r, command)
        replay_signer(r, mode if mode in ('ssh', 'x509') else 'openpgp')
        r.setup('config', 'commit.gpgSign', str(config).lower())
        args = [command, '--no-edit', *start, target]
        if mode.endswith('-from-git'):
            interrupted(r, *args)
        else:
            yield step(*args)
        # The resolution is made by an ordinary commit.
        assert signed_commits(r) == [bool(signed[0]) if signed else True]
        if mode in ('skip', 'abort'):
            yield step(command, '--'+mode, *resume)
        else:
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            if mode.endswith('-to-git'):
                r.setup(command, '--continue', *resume)
            else:
                yield step(command, *resume, '--continue')
        assert signed_commits(r) == [bool(n) for n in signed]
        assert (r.root/'.git/signed-keys').read_bytes() == ''.join(k+'|' for k in keys).encode()
        assert not (r.root/'.git/sequencer').exists() and not r.setup('status', '--porcelain')
    return run


def replay_sign_failure(command, mode):
    def run(r):
        target = signed_history(r, command)
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', 'true')
        git = r.root/'.git'
        pick = command == 'cherry-pick'
        trust = mode.startswith('trust')
        resolution = mode.endswith('resolution')
        if resolution:
            interrupted(r, command, '--no-edit', target)
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        head = r.setup('rev-parse', 'HEAD')
        if mode == 'missing':
            r.setup('config', 'gpg.openpgp.program', './.git/absent')
        elif mode == 'format':
            r.setup('config', 'gpg.format', 'unknown')
        elif trust:
            r.setup('config', 'gpg.minTrustLevel', 'unknown')
        else:
            r.write('.git/broken', b'')
        if resolution:
            yield step(command, '--continue')
        elif mode == 'single':
            yield step(command, '--no-edit', 'topic' if pick else 'topic~')
        elif mode.endswith('edit'):
            r.env['GIT_EDITOR'] = ':'
            yield step(command, '--edit', 'topic' if pick else 'topic~')
        else:
            yield step(command, '--no-edit', target)
        assert r.setup('rev-parse', 'HEAD') == head
        assert (git/'MERGE_MSG').exists() and (git/'sequencer').exists() == (mode not in ('single', 'edit', 'trust-edit'))
        assert r.setup('diff', '--cached', '--name-only')
        (git/'broken').unlink(missing_ok=True)
        replay_signer(r)
        if trust:
            r.setup('config', '--unset', 'gpg.minTrustLevel')
        if resolution or pick:
            yield step(command, '--continue')
            assert r.setup('rev-parse', 'HEAD') != head and all(signed_commits(r))
        if (git/'sequencer').exists():
            yield step(command, '--abort')
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'start')
        assert not (git/'sequencer').exists()
    return run


def pick_in_exec(r):
    divergence(r, True)
    interrupted(r, 'rebase', '-x', 'false', 'HEAD^')
    done = r.root / '.git/rebase-merge/done'
    parent = done.read_bytes()
    yield step('cherry-pick', 'topic')
    r.setup('rev-parse', '--verify', 'CHERRY_PICK_HEAD')
    yield step('cherry-pick', '--abort')
    assert done.read_bytes() == parent
    yield step('rebase', '--abort')


def loose_range(r):
    divergence(r, False)
    tree = r.setup('rev-parse', 'HEAD:')
    yield step('cherry-pick', 'main..topic')
    assert (r.root / 'file').read_bytes() == b'main\n'
    assert (r.root / 'topic').read_bytes() == b'topic\n'
    yield step('revert', '--no-edit', 'HEAD^..HEAD')
    assert r.setup('rev-parse', 'HEAD:') == tree


def packed_replay(r):
    divergence(r, False)
    r.setup('repack', '-adq')
    tree = r.setup('rev-parse', 'HEAD:')
    yield step('cherry-pick', 'main..topic')
    assert (r.root / 'topic').read_bytes() == b'topic\n'
    yield step('revert', '--no-edit', 'HEAD')
    assert r.setup('rev-parse', 'HEAD:') == tree


def pick_options(r):
    divergence(r, False)
    for args in [('-m',), ('-m', 'foo', 'topic'), ('-m0', 'topic'), ('--mainline=-1', 'topic'),
                 ('--ff', '-s', 'topic'), ('--ff', '-x', 'topic')]:
        yield step('cherry-pick', *args)
    yield step('cherry-pick', '-m1', '-x', '-s', 'topic')
    assert b')\nSigned-off-by:' in r.setup('log', '-1', '--format=%B')


def pick_forward(mode):
    def run(r):
        divergence(r, False)
        target = 'topic'
        args = []
        if mode == 'unborn':
            r.setup('switch', '--orphan', 'unborn')
            target = 'topic^'
        elif mode == 'merge':
            r.setup('merge', '-q', 'topic')
            r.setup('switch', '-q', 'topic')
            target = 'main'
            args = ['-m', '2']
        elif mode == 'direct':
            r.setup('reset', '--hard', 'topic^')
        yield step('cherry-pick', '--ff', *args, target)
        assert (r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', target)) == (mode != 'diverged')
    return run


def pick_forward_series(mode):
    def run(r):
        for name in ('base', 'first', 'second', 'third'):
            r.write(name+'.txt', name.encode()+b'\n')
            r.setup('add', name+'.txt')
            r.setup('commit', '-qm', name)
            r.setup('tag', name)
        r.setup('reset', '-q', '--hard', 'base')
        args = ['base..third']
        if mode == 'one':
            args = ['base..first']
        elif mode == 'single-blocked':
            r.write('first.txt', b'peer\n')
            args = ['first']
        elif mode == 'unborn':
            r.setup('switch', '--orphan', 'new')
            args = ['base', 'first', 'second', 'third']
        elif mode == 'drop':
            args = ['--empty=drop', 'base', 'first', 'second', 'third']
        elif mode == 'mainline':
            r.setup('switch', '-qc', 'side', 'second')
            r.write('side.txt', b'side\n')
            r.setup('add', 'side.txt')
            r.setup('commit', '-qm', 'side')
            r.setup('merge', '-q', 'third')
            r.setup('switch', '-q', 'main')
            args = ['-m1', 'first', 'second', 'side^1', 'side']
        elif mode == 'mixed':
            args = ['first', 'third', 'second']
        elif mode == 'empty':
            r.setup('commit', '--allow-empty', '-qm', 'empty')
            r.setup('tag', 'empty')
            r.setup('reset', '-q', '--hard', 'base')
            args = ['empty', 'first']
        elif mode == 'staged':
            r.write('base.txt', b'local\n')
            r.setup('add', 'base.txt')
        elif mode == 'blocked':
            r.write('second.txt', b'peer\n')
        elif mode in ('skip', 'continue', 'abort'):
            r.write('first.txt', b'conflict\n')
            r.setup('add', 'first.txt')
            r.setup('commit', '-qm', 'side')
            r.setup('tag', 'side')
            r.setup('reset', '-q', '--hard', 'base')
            args = ['first', 'side', 'second', 'third']
        yield step('cherry-pick', '--ff', *args)
        seq = r.root/'.git/sequencer'
        if mode == 'single-blocked':
            assert not seq.exists() and (r.root/'first.txt').read_bytes() == b'peer\n'
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'base')
            return
        if mode in ('staged', 'blocked', 'skip', 'continue', 'abort'):
            assert (seq/'opts').read_bytes() == b'[options]\n\tallow-ff = true\n'
            assert (seq/'head').read_bytes() == r.setup('rev-parse', 'base')
            assert (seq/'abort-safety').read_bytes() == r.setup('rev-parse', 'base' if mode == 'staged' else 'first')
            if mode == 'staged':
                assert r.setup('show', ':base.txt') == b'local\n'
                return
            if mode == 'blocked':
                assert (r.root/'second.txt').read_bytes() == b'peer\n'
                assert (seq/'todo').read_bytes().splitlines()[0].endswith(b' second')
                return
            assert r.setup('ls-files', '-u')
            if mode == 'continue':
                r.write('first.txt', b'resolved\n')
                r.setup('add', 'first.txt')
            yield step('cherry-pick', '--'+mode)
        assert not seq.exists()
        if mode in ('mixed', 'empty', 'continue'):
            assert r.setup('rev-parse', 'HEAD') != r.setup('rev-parse', 'first' if mode == 'empty' else 'third')
        else:
            tip = {'one': 'first', 'abort': 'base', 'mainline': 'side'}.get(mode, 'third')
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', tip)
    return run


def replay_input(kind):
    def run(r):
        for name in ('base', 'first', 'second', 'third'):
            r.write(name+'.txt', name.encode()+b'\n')
            r.setup('add', name+'.txt')
            r.setup('commit', '-qm', name)
            r.setup('tag', name)
        if kind.startswith('revert'):
            if kind == 'revert-count':
                yield step('revert', '--no-edit', '-2', 'third')
            else:
                yield step('revert', '--no-edit', '--stdin', data=b'third\nsecond\n')
            assert r.setup('write-tree') == r.setup('rev-parse', 'first^{tree}')
            assert r.setup('rev-parse', 'HEAD~2') == r.setup('rev-parse', 'third')
            return
        r.setup('reset', '-q', '--hard', 'base')
        seq = r.root/'.git/sequencer'
        if kind == 'invalid':
            for data in (b'', b'first\nmissing\n', b'first\n--bad\n'):
                yield step('cherry-pick', '--stdin', data=data)
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'base')
                assert not seq.exists() and not (r.root/'first.txt').exists()
            return
        if kind == 'bounds':
            for args in (['-0', 'third'], ['-2147483648', 'third'], ['--max-count=bad', '-1', 'third'],
                         ['--stdin', '--stdin']):
                yield step('cherry-pick', *args, data=b'first\n')
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'base')
                assert not seq.exists() and not (r.root/'first.txt').exists()
            return
        if kind in ('resume', 'resume-count'):
            r.write('second.txt', b'local\n')
            r.setup('add', 'second.txt')
            r.setup('commit', '-qm', 'local')
            if kind == 'resume':
                yield step('cherry-pick', '--stdin', data=b'first\nsecond\nthird\n')
            else:
                yield step('cherry-pick', '-3', 'third')
            assert [line.split()[-1] for line in (seq/'todo').read_bytes().splitlines()] == [b'second', b'third']
            assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == r.setup('rev-parse', 'second')
            r.write('second.txt', b'resolved\n')
            r.setup('add', 'second.txt')
            yield step('cherry-pick', '--continue')
            assert not seq.exists() and r.setup('show', 'HEAD:second.txt') == b'resolved\n'
            assert r.setup('log', '-1', '--format=%s') == b'third\n'
            return
        if kind in ('one', 'alias', 'stdin-one', 'parents'):
            r.write('first.txt', b'peer\n')
            args = {'one': ['-1', 'first'], 'alias': ['first', 'third~2'], 'stdin-one': ['--stdin'],
                    'parents': ['second^@']}[kind]
            yield step('cherry-pick', '--ff', *args, data=b'first\n--not\n' if kind == 'stdin-one' else b'')
            assert (r.root/'first.txt').read_bytes() == b'peer\n'
            if kind == 'stdin-one':
                assert not seq.exists()
            else:
                assert len((seq/'todo').read_bytes().splitlines()) == 1
                assert (seq/'head').read_bytes() == r.setup('rev-parse', 'base')
            return
        args, data, expected = {
            'count': (['-3', 'third'], b'', b'first second third'),
            'limit': (['--max-count=2', 'base..third'], b'', b'second third'),
            'signed': (['--max-count=-1', 'base..third'], b'', b'first second third'),
            'reverse': (['--reverse', '--max-count', '2', 'third'], b'', b'third second'),
            'stdin': (['--stdin'], r.setup('rev-list', '--reverse', 'base..third'), b'first second third'),
            'splice': (['first', '--stdin', 'third'], b'second\r\n', b'first second third'),
            'duplicate': (['--stdin'], b'first\nthird~2\nthird', b'first third'),
            'blank': (['--stdin'], b'first\n\nthird\n', b'first'),
            'exclude': (['--stdin'], b'third\n--not\nfirst\n', b'second third'),
            'explicit': (['--reverse', 'first', 'second', 'first'], b'', b'second first'),
            'isolated': (['third', '--not', '--stdin'], b'first\n', b'third first'),
            'cancel': (['--stdin'], b'--not\n^third\n', b'third'),
            'parent-range': (['third^-'], b'', b'third'),
            'exclude-parents': (['third^!'], b'', b'third'),
        }[kind]
        yield step('cherry-pick', *args, data=data)
        assert not seq.exists()
        assert r.setup('log', '--reverse', '--format=%s', 'base..HEAD').splitlines() == expected.split()
    return run


def replay_walk(mode):
    def run(r):
        def commit(name, time):
            r.env['GIT_COMMITTER_DATE'] = f'{1700000000 + time} +0000'
            r.write(name+'.txt', name.encode()+b'\n')
            r.setup('add', name+'.txt')
            r.setup('commit', '-qm', name)
            r.setup('tag', 'set/'+name)
        commit('base', 0)
        commit('one', 100)
        commit('two', 300)
        r.setup('switch', '-qc', 'side', 'set/base')
        commit('other', 200)
        r.setup('switch', '-q', 'main')
        r.env['GIT_COMMITTER_DATE'] = '1700000400 +0000'
        r.setup('merge', '--no-ff', '-qm', 'join', 'side')
        r.setup('tag', 'join')
        if mode.startswith('revert'):
            if mode == 'revert-limit':
                yield step('revert', '--no-edit', '-2', 'side', 'set/two')
                assert r.setup('write-tree') == r.setup('rev-parse', 'set/one^{tree}')
            else:
                yield step('revert', '--no-edit', '-m1', '--first-parent', 'set/base..join')
                assert r.setup('write-tree') == r.setup('rev-parse', 'set/base^{tree}')
            return
        r.setup('reset', '-q', '--hard', 'set/base')
        if mode == 'group-invalid':
            r.setup('tag', 'set/tree', 'side^{tree}')
            before = r.setup('rev-parse', 'HEAD')
            for args in (['--tags=set'], ['--glob=refs/tags/set/*'], ['--stdin']):
                yield step('cherry-pick', *args, data=b'set/one\n--tags=set\n' if args == ['--stdin'] else b'')
                assert r.setup('rev-parse', 'HEAD') == before and not (r.root/'.git/sequencer').exists()
                assert r.setup('status', '--porcelain') == b''
            yield step('rev-list', '--count', '--tags=set')
            return
        if mode == 'empty':
            for args in (['--merges', 'side'], ['--max-parents=0', 'set/one', 'side'],
                         ['--no-walk=bad', 'side'], ['--skip=1', 'set/base..join']):
                yield step('cherry-pick', *args)
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'set/base')
                assert not (r.root/'.git/sequencer').exists()
            return
        if mode in ('resume', 'skip'):
            r.write('other.txt', b'local\n')
            r.setup('add', 'other.txt')
            r.setup('commit', '-qm', 'local')
            yield step('cherry-pick', '--no-merges', '-3', 'side', 'set/two')
            seq = r.root/'.git/sequencer'
            assert (seq/'abort-safety').read_bytes() == r.setup('rev-parse', 'HEAD')
            assert [line.split()[-1] for line in (seq/'todo').read_bytes().splitlines()] == [b'other', b'two']
            if mode == 'resume':
                r.write('other.txt', b'resolved\n')
                r.setup('add', 'other.txt')
                yield step('cherry-pick', '--continue')
            else:
                yield step('cherry-pick', '--skip')
            assert r.setup('log', '-1', '--format=%s') == b'two\n' and not seq.exists()
            assert (r.root/'other.txt').read_bytes() == (b'local\n' if mode == 'skip' else b'resolved\n')
            return
        if mode in ('single', 'many', 'empty-group', 'one-group'):
            r.write('two.txt', b'foreign\n')
            args = {'single': ['-2', '--no-walk', 'set/two'], 'many': ['-1', 'side', 'set/two'],
                    'empty-group': ['set/two', '--tags=absent'], 'one-group': ['--tags=set/t*']}[mode]
            yield step('cherry-pick', *args)
            todo = r.root/'.git/sequencer/todo'
            assert (r.root/'two.txt').read_bytes() == b'foreign\n'
            if mode in ('single', 'empty-group'):
                assert not todo.exists()
            else:
                assert [line.split()[-1] for line in todo.read_bytes().splitlines()] == [b'two']
            return
        span = 'set/base..join'
        args, expected = {
            'limit': (['-2', 'side', 'set/two'], 'other two'),
            'reverse': (['--reverse', '-2', 'set/two', 'side'], 'two other'),
            'overlap': (['-2', 'set/one', 'set/two', 'set/two'], 'one two'),
            'first': (['--first-parent', '-m1', span], 'one two join'),
            'only': (['--merges', '-m1', span], 'join'),
            'parents': (['--min-parents=2', '--max-parents=2', '-m1', span], 'join'),
            'linear': (['--no-merges', '--first-parent', span], 'one two'),
            'date': (['--date-order', '--no-merges', span], 'one other two'),
            'topo': (['--topo-order', '--no-merges', span], 'one two other'),
            'since': (['--since=@1700000150', '--no-merges', span], 'other two'),
            'until': (['--until=@1700000250', span], 'one other'),
            'filter': (['--since-as-filter=@1700000150', 'set/one', 'side'], 'other'),
            'sorted': (['--no-walk=sorted', 'set/one', 'set/two', 'side'], 'two other one'),
            'unsorted': (['--no-walk=unsorted', 'set/one', 'set/two', 'side'], 'one two other'),
            'late': (['set/one..set/two', 'side', 'set/one', '--no-walk'], 'two other'),
            'resume-walk': (['--no-walk', '--do-walk', '--min-parents=1', 'set/two'], 'one two'),
            'count-walk': (['--no-walk', '-2', 'set/two'], 'one two'),
            'reset-parents': (['--merges', '--no-min-parents', '--no-merges', span], 'one other two'),
            'exclude-first': (['--exclude-first-parent-only', 'side', '^join'], 'other'),
            'stdin': (['--stdin'], 'two other'),
            'tags': (['--exclude=set/base', '--tags=set'], 'one other two'),
            'branches': (['--exclude=main', '--branches'], 'other'),
            'stdin-group': (['--stdin'], 'one other two'),
            'glob': (['--glob=refs/tags/set/o*'], 'one other'),
        }[mode]
        data = {'stdin': b'--no-walk=sorted\nside\nset/two\n', 'stdin-group': b'--exclude=set/base\n--tags=set\n'}
        yield step('cherry-pick', *args, data=data.get(mode, b''))
        assert r.setup('log', '--reverse', '--format=%s', 'set/base..HEAD').splitlines() == expected.encode().split()
        assert not (r.root/'.git/sequencer').exists()
    return run


def replay_advice(command, mode):
    def run(r):
        divergence(r, True)
        options = []
        if mode == 'help':
            r.env['GIT_CHERRY_PICK_HELP'] = 'Resolve it here.\nThen resume.'
        elif mode == 'config':
            r.setup('config', 'commit.cleanup', 'scissors')
        else:
            options = ['--cleanup=scissors']
        yield step(command, *options, 'topic')
        if mode == 'help':
            name = 'CHERRY_PICK_HEAD' if command == 'cherry-pick' else 'REVERT_HEAD'
            assert (r.call(r.git, ('rev-parse', '--verify', name))[0] == 0) == (command == 'revert')
        else:
            text = (r.root / '.git/MERGE_MSG').read_bytes()
            assert text.count(b'>8') == 1 and text.endswith(b'#\n# Conflicts:\n#\tfile\n')
    return run


def locked_todo(command):
    def run(r):
        divergence(r, True)
        r.setup('switch', '-q', 'topic')
        r.write('b', b'next\n')
        r.setup('add', 'b')
        r.setup('commit', '-qm', 'second')
        if command == 'rebase':
            interrupted(r, command, 'main')
            name = '.git/rebase-merge/git-rebase-todo'
        else:
            r.setup('switch', '-q', 'main')
            interrupted(r, command, 'main..topic')
            name = '.git/sequencer/todo'
        tip = r.setup('rev-parse', 'HEAD')
        journal = (r.root / name).parent
        keep = ('git-rebase-todo', 'done', 'orig-head', 'head-name', 'msgnum') if command == 'rebase' else (
            'todo', 'head', 'abort-safety')
        before = {path: (journal / path).read_bytes() for path in keep}
        r.write(name + '.lock', b'other writer\n')
        yield step(command, '--skip')
        assert r.setup('rev-parse', 'HEAD') == tip and not (r.root / 'b').exists()
        assert all((journal / path).read_bytes() == data for path, data in before.items())
        assert (r.root / (name + '.lock')).read_bytes() == b'other writer\n'
        (r.root / (name + '.lock')).unlink()
        yield step(command, '--continue')
        assert (r.root / 'b').read_bytes() == b'next\n'
    return run


def locked_replay(r):
    divergence(r, False)
    lock = r.write('.git/index.lock', b'held')
    yield step('cherry-pick', 'topic')
    assert lock.read_bytes() == b'held'
    yield step('cherry-pick', 'main..topic')
    assert lock.read_bytes() == b'held'


def root_equivalent(branch, interactive):
    def run(r):
        for name, path, text in [('one', 'a', '1'), ('two', 'a', '2'), ('three', 'b', '3'),
                                 ('equivalent', 'a', '1'), ('four', 'b', '4')]:
            if name == 'three':
                r.setup('switch', '--orphan', 'other')
            r.write(path, text.encode() + b'\n')
            r.setup('add', path)
            r.setup('commit', '-qm', name)
        if branch:
            r.setup('switch', '-q', 'main')
        r.write('.git/hooks/pre-rebase', b'#!/bin/sh\necho "$1,$2" >.git/PRE-REBASE-INPUT\n').chmod(0o755)
        r.env['GIT_SEQUENCE_EDITOR'] = ':'
        args = ['-i'] if interactive else []
        yield step('rebase', *args, '--root', '--onto', 'main', *(['other'] if branch else []))
        assert r.setup('log', '--format=%s') == b'four\nthree\ntwo\none\n'
        assert (r.root / '.git/PRE-REBASE-INPUT').read_bytes() == (b'--root,other\n' if branch else b'--root,\n')
    return run


def root_graph(mode):
    def run(r):
        r.setup('mktree', data=b'')
        args = ['-i', '-r', '--root']
        editor = 'cp "$1" seen; :'
        if mode in ('one', 'empty-root', 'drop-root', 'empty-linear'):
            if mode == 'one':
                r.write('file', b'one\n')
                r.setup('add', 'file')
            r.setup('commit', '--allow-empty', '-qm', 'one')
        elif mode in ('point', 'tail', 'move', 'before', 'after', 'abort', 'side', 'side-abort'):
            rebase_fork(r)
        else:
            divergence(r, False)
        if mode in ('join', 'force', 'unnamed', 'nonjoin', 'cousins', 'short', 'format'):
            r.setup('merge', '-qm', 'join', 'topic')
        if mode == 'tail':
            r.write('more', b'tail\n')
            r.setup('commit', '-qam', 'tail')
        if mode == 'unnamed':
            r.setup('branch', '-D', 'topic')
        if mode in ('onto', 'move', 'unrelated', 'second-root'):
            r.setup('switch', '--orphan', 'new-base')
            r.write('extra', b'base\n')
            r.setup('add', 'extra')
            r.setup('commit', '-qm', 'new')
            r.setup('switch', '-q', 'main')
            if mode in ('unrelated', 'second-root'):
                r.setup('merge', '--allow-unrelated-histories', '-qm', 'unrelated', 'new-base')
            else:
                args.extend(['--onto', 'new-base'])
        if mode == 'other':
            args.extend(['--onto', 'topic'])
        if mode == 'empty':
            r.setup('commit', '--allow-empty', '-qm', 'empty')
        if mode == 'drop-root':
            args.append('--no-keep-empty')
        if mode in ('non', 'nonjoin'):
            args.remove('-i')
        if mode in ('amend-linear', 'empty-linear'):
            args.remove('-r')
        if mode in ('exec', 'amend', 'amend-linear'):
            r.env['TEST_GIT'] = str(r.git)
            args.extend(['-x', 'echo yes >>calls' if mode == 'exec' else '"$TEST_GIT" commit -q --amend -m edited'])
        if mode == 'short':
            r.setup('config', 'rebase.abbreviateCommands', 'true')
        if mode == 'format':
            r.setup('config', 'rebase.instructionFormat', '%an %h %s')
        if mode == 'cousins':
            args[1] = '--rebase-merges=rebase-cousins'
        stops = {'break': 3, 'before': 1, 'after': 4, 'abort': 4, 'skip': 1, 'side': 8, 'side-abort': 8, 'second-root': 8}
        if mode in stops:
            editor += '''; awk '{print} NR==%d {print "break"}' "$1" >new && mv new "$1"; :''' % stops[mode]
        if mode not in ('same', 'join', 'non', 'nonjoin'):
            args.insert(0, '-f')
        r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0000')
        original = r.setup('rev-parse', 'HEAD')
        count = int(r.setup('rev-list', '--count', 'HEAD'))
        yield step('rebase', *args)
        directory = r.root/'.git/rebase-merge'
        if '-i' in args:
            rows = (r.root/'seen').read_bytes().split(b'# Rebase')[0].splitlines()
            if mode in ('empty-root', 'empty-linear'):
                assert any(row.endswith(b' # one # empty') for row in rows), rows
            if '-r' in args and '--onto' not in args:
                expected = 2 if mode in ('unrelated', 'second-root') else 1
                assert sum(row in (b'reset [new root]', b't [new root]') for row in rows) == expected, rows
            if mode in ('cousins', 'move', 'other', 'onto'):
                assert b'reset onto' in rows and b'reset [new root]' not in rows
        if mode in stops:
            assert (directory/'squash-onto').read_bytes() == (directory/'onto').read_bytes()
            op = '--abort' if mode in ('abort', 'side-abort') else '--skip' if mode == 'skip' else '--continue'
            yield step('rebase', op)
        assert not directory.exists() and not r.setup('for-each-ref', 'refs/rewritten')
        if mode in ('abort', 'side-abort'):
            assert r.setup('rev-parse', 'HEAD') == original
        if mode in ('onto', 'move', 'other'):
            count += 1
        assert int(r.setup('rev-list', '--count', 'HEAD')) == count
        roots = r.setup('rev-list', '--max-parents=0', 'HEAD').splitlines()
        assert len(roots) == (2 if mode in ('unrelated', 'second-root') else 1)
        if mode in ('amend', 'amend-linear'):
            assert r.setup('log', '--format=%s').splitlines() == [b'edited', b'edited']
    return run


def rebase_root_blocked(mode):
    def run(r):
        r.write('a', b'a\n')
        r.setup('add', 'a')
        r.setup('commit', '-qm', 'a')
        r.setup('rm', 'a')
        r.setup('commit', '-qm', 'remove')
        r.write('a', b'keep\n')
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                        'printf "' + mode + ' ${a#pick }\\n$b\\n" > "$1"; :')
        r.env['GIT_EDITOR'] = 'echo changed >> "$1"; :'
        yield step('rebase', '-i', '--root')
        assert (r.root / 'a').read_bytes() == b'keep\n'
        assert (r.root / '.git/rebase-merge/squash-onto').read_bytes() == r.setup('rev-parse', 'HEAD')
        (r.root / 'a').unlink()
        yield step('rebase', '--continue')
        assert r.setup('rev-list', '--count', 'HEAD') == b'2\n'
        assert not (r.root / 'a').exists()
    return run


def rebase_root_order(mode):
    def run(r):
        for name in ('a', 'b', 'c'):
            r.write(name, name.encode() + b'\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        script = {'reword': 'reword ${a#pick }\\n$b', 'new': '$b', 'newword': 'reword ${b#pick }',
                  'reorder': '$c\\n$a\\n$b', 'move': '$b\\n$c'}[mode]
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; read -r c; } < "$1"; '
                                        'printf "' + script + '\\n" > "$1"; :')
        r.env['GIT_EDITOR'] = 'echo changed >> "$1"; :'
        yield step('rebase', '-i', '--root')
        subjects = r.setup('log', '--reverse', '--format=%s').splitlines()
        expected = {'reword': b'ab', 'new': b'b', 'newword': b'b', 'reorder': b'cab', 'move': b'bc'}[mode]
        assert b''.join(subjects) == expected and len(subjects) == len(expected)
        assert sorted(r.setup('ls-files').splitlines()) == sorted(subjects)
    return run


def rebase_bases(r):
    divergence(r, False)
    yield step('rebase', '--keep-base', 'topic')
    yield step('rebase', '--fork-point', 'topic')
    yield step('rebase', '--root')


def rebase_root_apply(r):
    args, data = next(rebase_root_onto(r))
    yield ('rebase', '--apply', *args[1:]), data
    assert r.setup('rev-parse', 'HEAD~2') == r.setup('rev-parse', 'new-base')


def rebase_root_onto(r):
    divergence(r, False)
    r.setup('switch', '--orphan', 'new-base')
    r.write('extra', b'new base\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'new base')
    r.setup('switch', '-q', 'main')
    yield step('rebase', '--root', '--onto', 'new-base')


def rebase_edit(detached):
    def run(r):
        divergence(r, False)
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        if detached:
            r.setup('checkout', '-q', 'main^0')
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                        'printf "%s\\nedit %s\\n" "$a" "${b#pick }" > "$1"; :')
        yield step('rebase', '-i', 'HEAD~2')
        yield step('rebase', '--abort')
    return run


def future_graph(kind):
    def run(r):
        divergence(r, False)
        for name in ('two', 'three'):
            r.write('file', name.encode() + b'\n')
            r.setup('commit', '-qam', name)
        oid = r.setup('rev-parse', 'topic').strip()
        tip = r.setup('rev-parse', 'main').strip()
        tail = {
            'merge': b'merge ' + oid + b' ' + tip + b'\n',
            'reset': b'reset ' + oid + b'\nmerge -C main topic # title\n',
            'update': b'update-ref refs/heads/topic\nreset cafe\n',
        }[kind]
        r.setup('branch', 'cafe', 'topic')
        r.write('todo', b'edit main^^ # main\nedit main^ # two\n' + tail)
        r.env['GIT_SEQUENCE_EDITOR'] = 'cat todo >"$1"; :'
        yield step('rebase', '-i', 'HEAD~3')
        r.setup('commit', '--amend', '-qm', 'edited')
        yield step('rebase', '--continue')
        assert (r.root / '.git/rebase-merge/msgnum').read_bytes() == b'2\n'
        r.setup('rebase', '--abort')
    return run


def other_branch(mode):
    def run(r):
        divergence(r, mode == 'conflict')
        r.setup('branch', 'base', 'main~')
        if mode != 'current':
            r.setup('switch', '-qc', 'here', 'base')
        for hook in ('pre-rebase', 'post-checkout'):
            path = '.git/hooks/' + hook
            r.write(path, b'#!/bin/sh\necho ' + hook.encode() + b' "$@" >&2\n')
            (r.root / path).chmod(0o755)
        upstream, target = {'same': ('base', 'main'), 'ff': ('main', 'base'),
                            'detached': ('topic', 'main^0')}.get(mode, ('topic', 'main'))
        yield step('rebase', '--merge', upstream, target)
        if mode == 'conflict':
            assert (r.root / '.git/rebase-merge/head-name').read_bytes() == b'refs/heads/main\n'
            yield step('rebase', '--abort')
        if mode != 'detached':
            assert r.setup('symbolic-ref', 'HEAD').strip() == b'refs/heads/' + target.encode()
    return run


def upstream_advanced(r):
    divergence(r, False)
    old = r.setup('reflog', '--format=%H %gs')
    for backend in ('--merge', '--apply'):
        for fork in ('--fork-point', '--no-fork-point'):
            yield step('rebase', backend, fork, '--onto', 'topic...', 'topic')
            assert r.setup('reflog', '--format=%H %gs') == old


def tracked_rebase(kind):
    def run(r):
        divergence(r, False)
        args = []
        if kind == 'missing':
            yield step('rebase')
            r.setup('switch', '-q', '--detach')
            yield step('rebase')
            return
        if kind == 'remote':
            r.setup('remote', 'add', 'origin', '.')
            r.setup('update-ref', 'refs/remotes/origin/topic', 'topic')
            r.setup('branch', '--set-upstream-to=origin/topic')
        else:
            r.setup('branch', '--set-upstream-to=topic')
            if kind == 'deleted':
                r.setup('branch', '-D', 'topic')
            if kind == 'keep':
                args.append('--keep-base')
            if kind == 'explicit':
                args.append('--no-fork-point')
        yield step('rebase', *args)
        if kind not in ('keep', 'deleted'):
            assert r.setup('rev-parse', 'HEAD~') == r.setup('rev-parse', 'topic')
    return run


def local_upstream(kind):
    def run(r):
        divergence(r, False)
        original = r.setup('rev-parse', 'HEAD')
        r.setup('config', 'branch.main.remote', '.')
        name = 'config' if kind == 'metadata' else 'local'
        r.setup('config', 'branch.main.merge', name)
        if kind == 'remote':
            r.setup('update-ref', 'refs/remotes/local', 'topic')
        elif kind in ('tag', 'metadata'):
            r.setup('tag', name, 'topic')
        elif kind != 'missing':
            r.setup('branch', 'local', 'topic')
            r.setup('tag', 'local', 'topic' if kind in ('same', 'quiet-same') else 'main')
        if kind.startswith('quiet-'):
            r.setup('config', 'core.warnAmbiguousRefs', 'false')
        if kind == 'qualified':
            r.setup('config', 'branch.main.merge', 'refs/heads/local')
        args = ['--no-fork-point'] if kind == 'no-fork' else []
        if kind in ('explicit', 'quiet-explicit'):
            args = ['--fork-point', 'local']
        refs = ('for-each-ref', '--format=%(refname) %(objectname)', 'refs/heads/'+name, 'refs/tags/'+name)
        peers = r.setup(*refs)
        yield step('rebase', *args)
        assert r.setup(*refs) == peers
        if kind in ('tag', 'metadata', 'remote', 'quiet-same', 'qualified'):
            assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
        else:
            assert r.setup('rev-parse', 'HEAD') == original
            assert not (r.root/'topic').exists()
        assert not (r.root/'.git/rebase-merge').exists()
    return run


def noop_range(r):
    divergence(r, False)
    r.setup('checkout', '-qb', 'other', 'main~')
    r.env['GIT_SEQUENCE_EDITOR'] = 'cat "$1" >view; :'
    for _ in range(2):
        yield step('rebase', '-i', 'main')
        assert (r.root / 'view').read_bytes().startswith(b'noop\n\n# Rebase ')
        assert r.setup('rev-parse', 'other') == r.setup('rev-parse', 'main')
        assert r.setup('rev-parse', '--symbolic-full-name', '@{-1}') == b'refs/heads/main\n'


def attached_abort(r):
    divergence(r, False)
    original = r.setup('rev-parse', 'HEAD')
    r.env['GIT_SEQUENCE_EDITOR'] = 'sed "s/^pick /edit /" "$1" >new && mv new "$1"; :'
    r.setup('rebase', '-i', 'topic')
    edited = r.setup('rev-parse', 'HEAD')
    assert original != edited
    r.setup('checkout', '-qb', 'temporary')
    yield step('rebase', '--abort')
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert r.setup('rev-parse', 'main') == original
    assert r.setup('rev-parse', 'temporary') == edited
    assert not (r.root / '.git/rebase-merge').exists()


def detached_abort(r):
    divergence(r, False)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    r.setup('checkout', '-q', 'main^0')
    r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                    'printf "%s\\nedit %s\\n" "$a" "${b#pick }" > "$1"; :')
    r.setup('rebase', '-i', 'HEAD~2')
    yield step('rebase', '--abort')


def rebase_other_stash(mode):
    def run(r):
        divergence(r, mode == 'abort')
        old = r.setup('rev-parse', 'main')
        r.write('file', b'dirty\n')
        args = {'noop': ['main'], 'checkout': ['topic', 'topic'], 'ff': ['topic', 'main^'],
                'exec': ['--exec', 'true', 'main', 'topic'], 'normal': ['main', 'topic'],
                'abort': ['main', 'topic']}[mode]
        yield step('rebase', '--autostash', *args)
        if mode == 'abort':
            yield step('rebase', '--abort')
        assert r.setup('rev-parse', 'main') == old
        assert not (r.root / '.git/rebase-merge').exists()
        if mode in ('abort', 'checkout', 'ff'):
            assert r.setup('show', 'stash:file') == b'dirty\n'
            assert r.setup('ls-files', '-u')
        else:
            assert (r.root / 'file').read_bytes() == b'dirty\n'
    return run


def rebase_autostash(conflict):
    def run(r):
        divergence(r, conflict)
        r.write('file', b'dirty\n')
        yield step('rebase', '--autostash', 'topic')
        if conflict:
            yield step('rebase', '--abort')
        assert (r.root / 'file').read_bytes() == b'dirty\n'
    return run


def rebase_return_observer(apply):
    def run(r):
        divergence(r, True)
        r.write('tail', b'clean\n')
        r.setup('add', 'tail')
        r.setup('commit', '-qm', 'tail')
        r.write('tail', b'saved\n')
        interrupted(r, 'rebase', '--apply' if apply else '--merge', '--autostash', 'topic')
        r.write('.git/hooks/post-rewrite', b'''#!/bin/sh
{ git symbolic-ref -q HEAD || echo detached; cat tail; } >.git/observed
cat >.git/mapping
''').chmod(0o755)
        yield step('rebase', '--skip')
        expected = b'detached' if apply else b'refs/heads/main'
        assert (r.root/'.git/observed').read_bytes() == expected + b'\nclean\n'
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert (r.root/'tail').read_bytes() == b'saved\n'
    return run


def rebase_custom_reflog(backend, control):
    def run(r):
        divergence(r, True)
        r.write('tail', b'tail\n')
        r.setup('add', 'tail')
        r.setup('commit', '-qm', 'tail')
        r.env['GIT_REFLOG_ACTION'] = 'custom operation'
        if backend == 'apply':
            interrupted(r, 'rebase', '--apply', 'topic')
        else:
            yield step('rebase', '--merge', 'topic')
        if control == 'continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        yield step('rebase', '--' + control)
        assert r.setup('reflog', '-1', '--format=%gs').startswith(b'custom operation (')
    return run


def apply_stale_head(r):
    divergence(r, False)
    r.setup('update-ref', 'REBASE_HEAD', 'HEAD')
    yield step('rebase', '--apply', 'topic')
    assert not (r.root / '.git/rebase-apply').exists()
    yield step('rev-parse', '--verify', 'REBASE_HEAD')


def apply_add_conflict(r):
    divergence(r, False)
    r.write('topic', b'different\n')
    r.setup('add', 'topic')
    r.setup('commit', '-qm', 'conflicting addition')
    r.write('extra', b'extra\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'tail')
    yield step('rebase', '--apply', 'topic')
    assert (r.root / '.git/rebase-apply/next').read_bytes() == b'2\n'
    r.write('topic', b'resolved\n')
    r.setup('add', 'topic')
    yield step('rebase', '--continue')


def apply_second_conflict(control):
    def run(r):
        divergence(r, True)
        r.write('file', b'next\n')
        r.setup('commit', '-qam', 'next')
        yield step('rebase', '--apply', 'topic')
        if control == '--continue':
            r.write('file', b'fix\n')
            r.setup('add', 'file')
        yield step('rebase', control)
        assert (r.root / '.git/rebase-apply/next').read_bytes() == b'2\n'
        yield step('rebase', '--abort')
    return run


def configured_backend(backend, *options):
    def run(r):
        divergence(r, True)
        r.setup('config', 'rebase.backend', 'apply')
        original = r.setup('rev-parse', 'HEAD')
        yield step('rebase', *options, 'topic')
        git = r.root/'.git'
        assert (git/'rebase-apply').is_dir() == (backend == 'apply')
        assert (git/'rebase-merge').is_dir() == (backend == 'merge')
        if backend in ('apply', 'merge'):
            assert r.setup('rev-parse', 'REBASE_HEAD') == original
            yield step('rebase', '--abort')
        if backend == 'theirs':
            assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
        elif backend == 'ours':
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'topic')
        else:
            assert r.setup('rev-parse', 'HEAD') == original
        assert not r.setup('status', '--porcelain')
    return run


def rebase_apply_companion(r):
    r.write('base', b'base\n')
    r.setup('add', 'base')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('file', b'other\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'other')
    r.setup('switch', '-q', 'main')
    r.write('file', b'local\n')
    r.write('added', b'companion\n')
    r.setup('add', 'file', 'added')
    r.setup('commit', '-qm', 'both')
    r.write('base', b'dirty\n')
    yield step('rebase', '--apply', '--autostash', 'topic')
    assert r.setup('ls-files', '-u', 'file') and r.setup('show', ':added') == b'companion\n'
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('rebase', '--continue')
    assert (r.root/'base').read_bytes() == b'dirty\n'


def rebase_apply_obstructed(control):
    def run(r):
        divergence(r, True)
        r.write('cow', b'moo\n')
        r.setup('add', 'cow')
        r.setup('commit', '-qm', 'second', '--author=Other <other@example.org>')
        interrupted(r, 'rebase', '--apply', 'topic')
        r.write('cow', b'local\n')
        if control == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        yield step('rebase', control)
        assert (r.root / 'cow').read_bytes() == b'local\n'
        assert (r.root / '.git/rebase-apply/final-commit').read_bytes() == b'second\n'
        r.write('cow', b'moo\n')
        r.setup('add', 'cow')
        yield step('rebase', '--continue')
        assert r.setup('log', '-1', '--format=%s %an') == b'second Other\n'
    return run


def rebase_apply_recover(control, start=False):
    def run(r):
        divergence(r, True)
        if control == '--skip':
            r.write('cow', b'moo\n')
            r.setup('add', 'cow')
            r.setup('commit', '-qm', 'this should not be skipped')
        if start:
            yield step('rebase', '--apply', 'topic')
            assert (r.root / '.git/rebase-apply/patch-merge-index').exists()
        else:
            interrupted(r, 'rebase', '--apply', 'topic')
        if control == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        yield step('rebase', control)
        assert not (r.root / '.git/rebase-apply').exists()
    return run


def resumed_labels(mode):
    def run(r):
        divergence(r, False)
        rows = {
            'initial': 'label home\nlabel twin',
            'short': 'l home\nl twin',
            'pick': 'pick main\nlabel home\nlabel twin',
            'reword': 'reword main\nlabel home\nlabel twin',
            'exec': 'pick main\nexec git commit -q --amend -m revised\nlabel home\nlabel twin',
            'reset': 'pick main\nreset topic\nlabel home\nlabel twin',
            'abort': 'pick main\nlabel home\nlabel twin',
            'quit': 'pick main\nlabel home\nlabel twin',
        }[mode]
        r.env.update(GIT_SEQUENCE_EDITOR='printf "%s\\n" "$PROGRAM" >"$1"; :',
                     PROGRAM=rows+'\nbreak\nreset home\nreset twin', GIT_EDITOR='echo revised >"$1"; :')
        r.setup('rebase', '-ir', 'topic')
        tip = r.setup('rev-parse', 'refs/rewritten/home')
        assert r.setup('rev-parse', 'refs/rewritten/twin') == tip
        original = r.setup('rev-parse', 'main')
        yield step('rebase', '--'+mode if mode in ('abort', 'quit') else '--continue')
        assert r.setup('rev-parse', 'HEAD') == (original if mode == 'abort' else tip)
        assert not r.setup('for-each-ref', 'refs/rewritten/')
    return run


def rebase_labels(control):
    def run(r):
        divergence(r, True)
        if control == 'detached':
            r.setup('switch', '-q', '--detach')
            interrupted(r, 'rebase', '--rebase-merges', 'topic')
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            yield step('rebase', '--continue')
        elif control == 'start':
            yield step('rebase', '--rebase-merges', 'topic')
            r.setup('rebase', '--abort')
        else:
            interrupted(r, 'rebase', '--rebase-merges', 'topic')
            if control == 'continue':
                r.write('file', b'resolved\n')
                r.setup('add', 'file')
            yield step('rebase', '--' + control)
        assert not r.setup('for-each-ref', 'refs/rewritten')
    return run


def rebase_fork_resolve(where):
    def run(r):
        divergence(r, where == 'common')
        for branch in ('side', 'main'):
            if branch == 'side':
                r.setup('switch', '-qc', 'side')
            else:
                r.setup('switch', '-q', 'main')
            path = 'topic' if branch == where else branch + '-file'
            r.write(path, (branch + '\n').encode())
            r.setup('add', path)
            r.setup('commit', '-qm', branch + ' work')
        r.setup('merge', '-q', '--no-edit', 'side')
        interrupted(r, 'rebase', '--rebase-merges', 'topic')
        path = 'file' if where == 'common' else 'topic'
        r.write(path, b'resolved\n')
        r.setup('add', path)
        yield step('rebase', '--continue')
        assert r.setup('rev-parse', 'HEAD^1~') == r.setup('rev-parse', 'HEAD^2~')
        assert r.setup('rev-parse', 'HEAD^2~2') == r.setup('rev-parse', 'topic')
        assert r.setup('show', 'HEAD:' + path) == b'resolved\n'
        assert not r.setup('for-each-ref', 'refs/rewritten')
        r.setup('fsck', '--full', '--strict')
    return run


def rebase_fork(r):
    divergence(r, False)
    r.setup('switch', '-qc', 'side')
    r.write('side-file', b'side\n')
    r.setup('add', 'side-file')
    r.setup('commit', '-qm', 'side work')
    r.setup('switch', '-q', 'main')
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    r.setup('merge', '-q', '--no-edit', 'side')


def rebase_graph(r, edit=False, tail=False):
    rebase_fork(r)
    if tail:
        r.write('more', b'after merge\n')
        r.setup('commit', '-qam', 'after merge')
    merge = 'HEAD~' if tail else 'HEAD'
    if edit == 'pause':
        r.env['GIT_SEQUENCE_EDITOR'] = ('grep -v "^#" "$1" | sed "4s/^pick /edit /" >new && mv new "$1"; :')
        yield step('rebase', '-i', '--rebase-merges', 'HEAD~2')
        assert (r.root / '.git/rebase-merge/amend').is_file()
        yield step('rebase', '--continue')
        assert not (r.root / '.git/rebase-merge').exists()
        return
    if edit:
        r.env['GIT_SEQUENCE_EDITOR'] = 'sed "s/^merge -C /merge -c /" "$1" >new && mv new "$1"; :'
        r.env['GIT_EDITOR'] = 'cat "$1" >view; echo edited >"$1"; :'
        yield step('rebase', '-i', '--rebase-merges', 'topic')
        assert r.setup('log', '-1', '--format=%s', merge).strip() == b'edited'
    else:
        yield step('rebase', '--rebase-merges', 'topic')
    assert r.setup('rev-parse', merge + '^1~') == r.setup('rev-parse', merge + '^2~')
    assert r.setup('rev-parse', merge + '^1~2') == r.setup('rev-parse', 'topic')


def apply_saved_author(r):
    divergence(r, True)
    interrupted(r, 'rebase', '--apply', 'topic')
    r.write('.git/rebase-apply/author-script', b"GIT_AUTHOR_NAME='New Name'\nGIT_AUTHOR_EMAIL='new@example.org'\n"
            b"GIT_AUTHOR_DATE='@1672531200 +0000'\n")
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('rebase', '--continue')
    assert r.setup('log', '-1', '--format=%an %ae %at') == b'New Name new@example.org 1672531200\n'


def apply_redundant(mode):
    def run(r):
        r.write('file', b'base\n')
        r.write('before', b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'topic')
        r.write('file', b'other\n')
        r.write('upstream', b'unrelated\n')
        if mode in ('start', 'skip'):
            r.write('added', b'already\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'upstream')
        r.setup('switch', '-q', 'main')
        if mode != 'start':
            r.write('file', b'local\n')
            r.setup('commit', '-qam', 'local')

        def same_change():
            if mode == 'delete':
                r.setup('rm', '-q', 'before')
            else:
                r.write('before' if mode == 'modify' else 'added', b'already\n')
            r.setup('add', '.')

        same_change()
        r.setup('commit', '-qm', 'redundant')
        redundant = r.setup('rev-parse', 'HEAD').strip()
        r.write('after', b'last\n')
        r.setup('add', 'after')
        r.setup('commit', '-qm', 'last')
        r.write('.git/hooks/post-rewrite', b'#!/bin/sh\ncat >.git/mapping\ncp -R .git/rebase-apply .git/seen\n').chmod(0o755)
        if mode == 'start':
            yield step('rebase', '--apply', 'topic')
        else:
            interrupted(r, 'rebase', '--apply', 'topic')
            if mode == 'quiet':
                r.write('.git/rebase-apply/quiet', b't\n')
            if mode != 'skip':
                r.write('file', b'resolved\n')
                same_change()
            yield step('rebase', '--skip' if mode == 'skip' else '--continue')
        seen = r.root/'.git/seen'
        mapping = (r.root/'.git/mapping').read_bytes().splitlines()
        assert len(mapping) == (1 if mode == 'start' else 2)
        assert all(not line.startswith(redundant + b' ') for line in mapping)
        assert (seen/'next').read_bytes() == (b'3\n' if mode == 'start' else b'4\n')
        assert (seen/'abort-safety').read_bytes() == r.setup('rev-parse', 'main')
        assert not any((seen/key).exists() for key in ('author-script', 'final-commit', 'original-commit'))
        assert r.setup('log', '--format=%s', 'topic..main') == (
            b'last\n' if mode in ('start', 'skip') else b'last\nlocal\n')
        assert (r.root/'after').read_bytes() == b'last\n' and not r.setup('status', '--porcelain')
    return run


def apply_series(mode):
    def run(r):
        divergence(r, False)
        r.write('extra', b'extra\n')
        r.setup('add', 'extra')
        r.setup('commit', '-qm', 'add extra', '-m', 'From the second patch.')
        r.write('.git/hooks/post-rewrite', b'#!/bin/sh\ncat >.git/mapping\ncp -R .git/rebase-apply .git/seen\n').chmod(0o755)
        args = {'diverged': ['topic'], 'upstream': ['--no-ff', 'HEAD~2'],
                'quiet': ['-q', 'topic'], 'onto': ['--onto', 'topic', 'HEAD^']}[mode]
        yield step('rebase', '--apply', *args)
        assert not (r.root / '.git/rebase-apply').exists()
        assert (r.root / '.git/seen/next').read_bytes() == (b'2\n' if mode == 'onto' else b'3\n')
    return run


def apply_forward(options):
    def run(r):
        for name in ('base', 'here', 'forward'):
            r.write(name + '.txt', b'one\n')
            r.setup('add', name + '.txt')
            r.setup('commit', '-qm', name)
            r.setup('tag', name)
        r.setup('reset', '--hard', 'here')
        r.setup('switch', '-qc', 'topic')
        for hook in ('pre-rebase', 'post-checkout', 'post-rewrite', 'post-applypatch'):
            r.write('.git/hooks/' + hook, b'#!/bin/sh\necho ' + hook.encode() + b' "$@" >>events\n').chmod(0o755)
        yield step('rebase', '--apply', *options)
        assert not (r.root / '.git/rebase-apply').exists()
    return run


def rebase_read_tree(r):
    divergence(r, True)
    r.setup('read-tree', '--empty')
    r.setup('read-tree', 'HEAD')
    yield step('rebase', 'topic')
    assert (r.root / '.git/rebase-merge/stopped-sha').is_file()
    assert b'<<<<<<< HEAD' in (r.root / 'file').read_bytes()
    yield step('rebase', '--abort')
    assert (r.root / 'file').read_bytes() == b'main\n'


def missing_todo(mode):
    def run(r):
        for name in ('A', 'B', 'C', 'D'):
            r.write(name, b'line\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        r.setup('config', 'rebase.missingCommitsCheck', 'warn' if mode == 'warn' else 'error')
        def editor(script):
            r.env['GIT_SEQUENCE_EDITOR'] = f'sed -n "{script}" "$1" >edit && mv edit "$1"; :'
        editor('1s/^pick /pickled /;p' if mode == 'invalid' else '1p;3p')
        yield step('rebase', '-i', '--root')
        if mode == 'invalid':
            editor('2p;3p')
            yield step('rebase', '--edit-todo')
        if mode != 'warn':
            journal = r.root / '.git/rebase-merge'
            assert (journal / 'dropped').exists()
            yield step('rebase', '--continue')
            (journal / 'git-rebase-todo').write_bytes((journal / 'git-rebase-todo.backup').read_bytes())
            editor('2s/^pick /drop /;4s/^pick /drop /;p')
            yield step('rebase', '--edit-todo')
            assert not (journal / 'dropped').exists()
            yield step('rebase', '--continue')
        assert r.setup('log', '--format=%s') == b'C\nA\n'
    return run


def flatten_merges(advanced):
    def run(r):
        def commit(name):
            r.write(name, name.encode() + b'\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        commit('base')
        r.setup('switch', '-qc', 'work')
        for number in ('one', 'two'):
            r.setup('switch', '-qc', number)
            commit('side-' + number)
            r.setup('switch', '-q', 'work')
            commit('local-' + number)
            r.setup('merge', '--no-edit', number)
        if advanced:
            r.setup('switch', '-q', 'main')
            commit('upstream')
            r.setup('switch', '-q', 'work')
        yield step('rebase', 'main')
        assert r.setup('rev-list', '--count', 'main..HEAD').strip() == b'4'
        assert not r.setup('rev-list', '--merges', 'main..HEAD')
    return run


def rebase_notes(fold):
    def run(r):
        r.setup('config', 'notes.rewrite.rebase', 'true')
        r.setup('config', 'notes.rewriteRef', 'refs/notes/*')
        for name in ('one', 'two', 'three'):
            r.write(name, name.encode() + b'\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        r.setup('notes', 'add', '-m', 'last', 'HEAD')
        if fold:
            r.setup('notes', 'add', '-m', 'earlier', 'HEAD^')
            r.env['GIT_SEQUENCE_EDITOR'] = 'sed "2s/^pick /fixup /" "$1" >edit && mv edit "$1"; :'
            r.env['GIT_NOTES_REWRITE_MODE'] = 'concatenate'
            yield step('rebase', '-i', 'HEAD~2')
            assert r.setup('notes', 'show') == b'earlier\n\nlast\n'
        else:
            r.env['GIT_SEQUENCE_EDITOR'] = ':'
            yield step('rebase', '-i', '--onto', 'HEAD~2', 'HEAD^')
            assert r.setup('notes', 'show') == b'last\n'
    return run


def rebase_reword_fold_reload(r):
    for name in ('base', 'first', 'second', 'third'):
        r.write('file', name.encode() + b'\n')
        r.setup('add', 'file')
        r.setup('commit', '-qm', name)
    r.env['GIT_SEQUENCE_EDITOR'] = 'printf "reword main~2\\nsquash main~\\nfixup main\\n" >"$1"; :'
    r.env['GIT_EDITOR'] = 'echo "exec echo $(cat file) >>seen" >>.git/rebase-merge/git-rebase-todo; :'
    yield step('rebase', '-i', 'HEAD~3')
    assert (r.root/'seen').read_bytes() == b'first\nthird\n'


def rebase_reword_reload(r):
    divergence(r, False)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                    'printf "reword %s\\nreword %s\\n" "${a#pick }" "${b#pick }" > "$1"; :')
    r.env['GIT_EDITOR'] = ('t=.git/rebase-merge/git-rebase-todo; '
                           '{ echo "exec echo replayed >>seen"; cat "$t"; } > "$t.new" && '
                           'mv "$t.new" "$t" && echo edited >> "$1"; :')
    yield step('rebase', '-i', 'HEAD~2')
    assert (r.root / 'seen').read_bytes() == b'replayed\nreplayed\n'


def rebase_draft(r, verb, body):
    divergence(r, verb == 'continue')
    if verb == 'continue':
        r.setup('commit', '--amend', '--cleanup=verbatim', '-qm', body.decode())
        interrupted(r, 'rebase', 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        args = ('rebase', '--continue')
    else:
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '--cleanup=verbatim', '-qm', body.decode())
        r.env['GIT_SEQUENCE_EDITOR'] = 'echo pick main~ >"$1"; echo '+verb+' main >>"$1"; :'
        args = ('rebase', '-i', 'HEAD~2')
    r.setup('config', 'core.commentChar', 'auto')
    r.env['GIT_EDITOR'] = ':'
    return args


REBASE_RAW = b'title  \n\n# note\n\n\nend  \n'
REBASE_SPACE = b'title\n\n# note\n\nend\n'
REBASE_STRIP = b'title\n\nend\n'


def rebase_cleanup(verb, mode, status=True):
    def run(r):
        args = rebase_draft(r, verb, REBASE_RAW)
        r.setup('config', 'core.commentChar', '#')
        r.setup('config', 'commit.cleanup', mode)
        r.setup('config', 'commit.status', str(status).lower())
        yield step(*args)
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        expected = REBASE_RAW if mode == 'verbatim' else REBASE_SPACE
        if verb == 'continue':
            expected += b'\n# Conflicts:\n#\tfile\n'
        elif verb == 'squash':
            expected = (b'# This is a combination of 2 commits.\n# This is the 1st commit message:\n\nmain\n\n'
                        b'# This is the commit message #2:\n\n'+expected)
        if status:
            assert draft.startswith(expected+b'\n#')
            assert draft.count(b'#'+CUT_LINE) == (mode == 'scissors')
            assert (b'will be kept;' in draft) == (mode in ('whitespace', 'verbatim'))
        else:
            assert draft == expected
        if mode in ('strip', 'default'):
            assert body == (b'main\n\n' if verb == 'squash' else b'')+REBASE_STRIP
        elif mode == 'scissors':
            assert body == expected
        else:
            assert body == draft
        assert not (r.root/'.git/rebase-merge').exists()
    return run


def rebase_direct_cleanup(mode, verb='pick'):
    def run(r):
        raw = b'// title\n\nkeep  \n//'+CUT_LINE+b'after  \n'
        rebase_draft(r, verb, raw)
        r.setup('config', 'core.commentString', '//')
        r.setup('config', 'commit.cleanup', mode)
        yield step('rebase', '-i', 'topic')
        body = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode == 'strip':
            assert body == b'keep\nafter\n'
        elif mode in ('verbatim', 'default'):
            assert body == raw
        else:
            assert body == raw.replace(b'  \n', b'\n')
    return run


def rebase_cleanup_hook(mode):
    def run(r):
        rebase_draft(r, 'pick', REBASE_RAW)
        r.setup('config', 'core.commentChar', '#')
        r.setup('config', 'commit.cleanup', mode)
        r.write('.git/hooks/prepare-commit-msg',
                b'#!/bin/sh\ncp "$1" seen\nprintf "# hook  \\nappended  \\n" >>"$1"\n').chmod(0o755)
        yield step('rebase', 'topic')
        assert (r.root/'seen').read_bytes() == REBASE_RAW
        text = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode == 'strip':
            assert text == REBASE_STRIP+b'appended\n'
        elif mode == 'verbatim':
            assert text == REBASE_RAW+b'# hook  \nappended  \n'
        else:
            assert text == REBASE_SPACE+b'# hook\nappended\n'
    return run


def rebase_cleanup_conflict(mode):
    def run(r):
        divergence(r, True)
        r.setup('commit', '--amend', '--cleanup=verbatim', '-qm', 'title\n\n// note\n')
        r.setup('config', 'core.commentString', '//')
        r.setup('config', 'commit.cleanup', mode)
        r.env['GIT_EDITOR'] = ':'
        yield step('rebase', 'topic')
        pending = (r.root/'.git/rebase-merge/message').read_bytes()
        assert pending == (r.root/'.git/MERGE_MSG').read_bytes()
        assert pending.count(b'//'+CUT_LINE) == (mode == 'scissors')
        assert pending.endswith(b'// Conflicts:\n//\tfile\n')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        yield step('rebase', '--continue')
        text = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        assert text == (b'title\n' if mode == 'strip' else b'title\n\n// note\n')
    return run


def rebase_cleanup_empty(verb):
    def run(r):
        rebase_draft(r, verb, b'# title\n')
        r.setup('config', 'core.commentChar', '#')
        r.setup('config', 'commit.cleanup', 'strip')
        r.setup('config', 'commit.status', 'false')
        yield step('rebase', '-i', 'topic')
        assert r.setup('cat-file', 'commit', 'HEAD').endswith(b'\n\n')
        if verb == 'reword':
            assert (r.root/'.git/rebase-merge/stopped-sha').is_file()
            yield step('rebase', '--abort')
        assert not (r.root/'.git/rebase-merge').exists()
    return run


def rebase_cleanup_signoff(r):
    args = rebase_draft(r, 'reword', AUTO_BODY)
    r.setup('config', 'commit.cleanup', 'verbatim')
    r.env['GIT_EDITOR'] = 'echo Signed-off-by: somebody >"$1"; :'
    yield step(*args)
    assert r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1] == b'Signed-off-by: somebody\n'


def rebase_cleanup_edit(mode):
    def run(r):
        args = rebase_draft(r, 'reword', AUTO_BODY)
        r.setup('config', 'commit.cleanup', mode)
        r.env['GIT_EDITOR'] = 'printf "  edited  \\n@ note\\n\\n\\nend  \\n" >"$1"; :'
        yield step(*args)
        text = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode == 'verbatim':
            assert text == b'  edited  \n@ note\n\n\nend  \n'
        elif mode == 'strip':
            assert text == b'  edited\n\nend\n'
        else:
            assert text == b'  edited\n@ note\n\nend\n'
    return run


def rebase_auto(verb, mode='body'):
    def run(r):
        body, expected, prefix = AUTO_BODY, AUTO_BODY, b'@'
        if mode == 'first':
            body = expected = b'# keep\n'
            prefix = b';'
        elif mode == 'tail':
            body, expected, prefix = b'title\n\n# old\n', b'title\n', b'#'
        elif mode == 'spaces':
            body, expected = b'  spaced   \n\n\nbody  \n', b'  spaced\n\nbody\n'
            prefix = b'#'
        elif mode == 'last':
            body = expected = AUTO_FULL[:-len(b': used\n')]
            prefix = b':'
        args = rebase_draft(r, verb, body)
        if mode == 'status':
            r.setup('config', 'commit.status', 'false')
        if mode == 'alias':
            r.setup('config', 'core.commentString', '//')
            prefix = b'//'
        if mode == 'editor':
            r.env['GIT_EDITOR'] = 'printf "# edited\\n@ discard\\n; kept\\n" >"$1"; :'
            expected = b'# edited\n; kept\n'
        if mode == 'hook':
            r.write('.git/hooks/prepare-commit-msg',
                    b'#!/bin/sh\nprintf "# prepared\\n@ discard\\n" >"$1"\n').chmod(0o755)
            expected = b'# prepared\n'
        yield step(*args)
        text = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        if mode not in ('editor', 'hook', 'status'):
            assert b'\n'+prefix+b' Please enter the commit message' in draft
            assert b'\n'+prefix+b" with '"+prefix+b"' will be ignored" in draft
        if mode == 'status':
            assert draft == body
        if mode == 'spaces':
            assert draft.startswith(expected+b'\n# Please')
        if verb == 'continue' and mode not in ('editor', 'hook'):
            expected += b'\n# Conflicts:\n#\tfile\n'
        if verb in ('squash', 'fixup -c') and mode == 'body':
            assert text.startswith(b'# This is a combination of 2 commits.\n')
            assert text.endswith(b'\n\n'+body)
        else:
            assert text == expected
        assert not (r.root/'.git/rebase-merge').exists()
    return run


def rebase_message_failure(verb, exhausted, replay=False):
    def run(r):
        args = rebase_draft(r, verb, AUTO_FULL if exhausted else AUTO_BODY)
        if replay:
            args = ('rebase', '-i', 'topic')
        original = r.setup('rev-parse', 'main')
        if exhausted:
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho "$2" >>hook-ran\n').chmod(0o755)
            r.env['GIT_EDITOR'] = 'touch editor-ran; :'
        else:
            r.env['GIT_EDITOR'] = 'echo Signed-off-by: somebody >"$1"; :'
        yield step(*args)
        assert (r.root/'.git/rebase-merge').is_dir()
        assert r.setup('rev-parse', 'main') == original
        if exhausted:
            assert not (r.root/'editor-ran').exists()
            # On a different base both picks run the message hook before the reword amendment.
            hooks = r.root/'hook-ran'
            if replay:
                assert hooks.read_bytes() == b'message\nmessage\n'
            else:
                assert not hooks.exists()
            assert AUTO_FULL in (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        if verb == 'continue':
            assert r.setup('diff', '--cached', '--name-only') == b'file\n'
            r.setup('config', 'core.commentChar', '?')
            r.env['GIT_EDITOR'] = 'echo repaired >"$1"; :'
            yield step('rebase', '--continue')
            assert r.setup('log', '-1', '--format=%s') == b'repaired\n'
        else:
            yield step('rebase', '--abort')
            assert r.setup('rev-parse', 'HEAD') == original
        assert not (r.root/'.git/rebase-merge').exists()
    return run


def rebase_message(fold):
    def run(r):
        divergence(r, False)
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        if fold:
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "%s\\n' + fold + ' %s\\n" "$a" "${b#pick }" > "$1"; :')
        else:
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "reword %s\\n%s\\n" "${a#pick }" "$b" > "$1"; :')
            r.env['GIT_EDITOR'] = 'echo edited > "$1"; :'
        yield step('rebase', '-i', 'topic')
    return run


def capture_rewrites(r):
    r.write('.git/hooks/post-rewrite', b'#!/bin/sh\nif test "$1" = rebase; then cat >rewrites; fi\n')
    (r.root / '.git/hooks/post-rewrite').chmod(0o755)


def rebase_rerere_lock(action):
    def run(r):
        divergence(r, True)
        r.setup('config', 'rerere.enabled', 'true')
        r.setup('config', 'rerere.lockTimeout', '0')
        interrupted(r, 'rebase', 'topic')
        git = r.root / '.git'
        rr = (git / 'MERGE_RR').read_bytes()
        stages = r.setup('ls-files', '-u')
        assert rr and stages
        r.write('.git/MERGE_RR.lock', b'held\n')
        yield step('rebase', '--' + action)
        assert (git / 'rebase-merge').is_dir() and (git / 'MERGE_RR').read_bytes() == rr
        assert r.setup('ls-files', '-u') == stages
        (git / 'MERGE_RR.lock').unlink()
        yield step('rebase', '--' + action)
        assert not (git / 'rebase-merge').exists() and not (git / 'MERGE_RR').exists()
    return run


def rebase_amend_staged(target):
    def run(r):
        divergence(r, False)
        capture_rewrites(r)
        source = r.setup('rev-parse', 'HEAD').strip()
        r.env['GIT_SEQUENCE_EDITOR'] = ('read -r a < "$1"; '
                                        'printf "edit %s\\n" "${a#pick }" > "$1"; :')
        r.setup('rebase', '-i', target)
        parent = r.setup('rev-parse', 'HEAD^')
        r.write('more', b'new content\n')
        r.setup('add', 'more')
        yield step('rebase', '--continue')
        assert r.setup('rev-parse', 'HEAD^') == parent
        assert r.setup('show', 'HEAD:more') == b'new content\n'
        assert (r.root / 'rewrites').read_bytes() == source + b' ' + r.setup('rev-parse', 'HEAD')
    return run


def interrupted_squash(reorder):
    def run(r):
        for name in ('one', 'two', 'three', 'four'):
            r.write('conflict', name.encode() + b'\n')
            r.setup('add', 'conflict')
            r.setup('commit', '-qm', name)
        base = r.setup('rev-parse', 'HEAD~3')
        args = '"$c" "${a#pick }"' if reorder else '"$a" "${c#pick }"'
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; read -r c; } < "$1"; '
                                        'printf "%s\\nsquash %s\\n%s\\n" ' + args + ' "$b" > "$1"; :')
        yield step('rebase', '-i', 'HEAD~3')
        contents = [b'one\ntwo\nfour\n', b'resolved\n']
        if reorder:
            contents.insert(0, b'one\nfour\n')
        for data in contents:
            assert r.setup('ls-files', '-u')
            r.write('conflict', data)
            r.setup('add', 'conflict')
            yield step('rebase', '--continue')
        assert r.setup('rev-parse', 'HEAD~2') == base
    return run


def rebase_fold_conflict(pattern):
    def run(r):
        r.setup('commit', '-qm', 'base', '--allow-empty')
        capture_rewrites(r)
        for name in ('one', 'two', 'three', 'four'):
            r.write('conflict', name.encode() + b'\n')
            r.setup('add', 'conflict')
            r.setup('commit', '-qm', name)
        commands = ''.join(('squash ' if x == 's' else 'fixup ') + '%s\\n' for x in pattern)
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; read -r c; read -r d; } < "$1"; '
                                        'printf "%s\\n' + commands + '" "$a" "${c#pick }"' +
                                        (' "${d#pick }"' if len(pattern) > 1 else '') + ' > "$1"; :')
        r.env['GIT_EDITOR'] = 'echo edit >> calls; echo ONCE >> "$1"; :'
        yield step('rebase', '-i', 'HEAD~4')
        assert (r.root / '.git/rebase-merge/current-fixups').is_file()
        r.write('conflict', b'three\n')
        r.setup('add', 'conflict')
        yield step('rebase', '--continue')
        assert r.setup('log', '-1', '--format=%B').count(b'ONCE') == (2 if pattern == 'fs' else 1)
        mappings = (r.root / 'rewrites').read_bytes().splitlines()
        assert len(mappings) == len(pattern) + 1 and {row.split()[1] for row in mappings} == {r.setup('rev-parse', 'HEAD').strip()}
    return run


def rebase_chain(commands, skips):
    def run(r):
        r.setup('commit', '-qm', 'base', '--allow-empty')
        for i in range(4):
            r.write('file', f'{i}\n'.encode())
            r.setup('add', 'file')
            r.setup('commit', '-qm', f'part {i}')
            r.setup('tag', f'v{i}')
        verbs = {'s': 'squash ', 'f': 'fixup ', 'c': 'fixup -c', 'C': 'fixup -C'}
        todo = 'pick v0\n' + ''.join(verbs[x] + 'v' + i + '\n' for x, i in zip(commands[::2], commands[1::2]))
        r.env['GIT_SEQUENCE_EDITOR'] = 'printf "' + todo + '" > "$1"; :'
        r.env['GIT_EDITOR'] = 'echo edit >> calls; :'
        yield step('rebase', '-i', 'HEAD~4')
        for _ in range(skips):
            assert (r.root / '.git/rebase-merge/message-squash').is_file()
            assert not (r.root / 'calls').exists()
            yield step('rebase', '--skip')
        assert not (r.root / '.git/rebase-merge').exists()
        if commands == 'f1s3':
            assert not (r.root / 'calls').exists()
            assert r.setup('log', '-1', '--format=%B').strip() == b'part 0'
        else:
            assert (r.root / 'calls').read_bytes() == b'edit\n'
    return run


def rebase_multi_fold(pattern):
    def run(r):
        divergence(r, False)
        capture_rewrites(r)
        for name in ('b', 'c', 'd'):
            r.write(name, b'new\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        commands = ''.join(('squash ' if x == 's' else 'fixup ') + '%s\\n' for x in pattern)
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; read -r c; read -r d; } < "$1"; '
                                        'printf "%s\\n' + commands + '" "$a" "${b#pick }" "${c#pick }" "${d#pick }" > "$1"; :')
        r.env['GIT_EDITOR'] = 'echo edit >> calls; echo ONCE >> "$1"; :'
        yield step('rebase', '-i', 'HEAD~4')
        calls = r.root / 'calls'
        if 's' in pattern:
            assert calls.read_bytes() == b'edit\n'
            assert (r.root / '.git/COMMIT_EDITMSG').read_bytes().startswith(b'# This is a combination of 4 commits.\n')
        else:
            assert not calls.exists()
        mappings = (r.root / 'rewrites').read_bytes().splitlines()
        assert len(mappings) == 4 and {row.split()[1] for row in mappings} == {r.setup('rev-parse', 'HEAD').strip()}
    return run


def rebase_squash_resolution(r):
    divergence(r, True)
    capture_rewrites(r)
    r.write('more', b'next\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'next')
    commits = r.setup('rev-list', '--reverse', 'topic..HEAD').splitlines()
    r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                    'printf "%s\\nsquash %s\\n" "$a" "${b#pick }" > "$1"; :')
    interrupted(r, 'rebase', '-i', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('rebase', '--continue')
    new = r.setup('rev-parse', 'HEAD').strip()
    assert (r.root / 'rewrites').read_bytes().splitlines() == [old + b' ' + new for old in commits]
    assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')


def rebase_skip_mapping(r):
    divergence(r, True)
    capture_rewrites(r)
    source = r.setup('rev-parse', 'HEAD').strip()
    interrupted(r, 'rebase', 'topic')
    yield step('rebase', '--skip')
    assert (r.root / 'rewrites').read_bytes() == source + b' ' + r.setup('rev-parse', 'topic')


INSTRUCTIONS = {
    'short': '%h %t %p', 'full': '%H %T %P', 'hash': '#%s [%an]', 'author': '%an %ae %cn %ce %at',
    'date': '%ad %cs %ai', 'percent': '%% %x5b%f%x5d', 'tabs': '%s%x09%ae', 'padding': '%<(10)%an %s',
    'decor': '%d %s %D', 'notes': '%N %S %s', 'space': '%s  ', 'map': '%aN %aE %an %ae', 'default': '',
    'empty': '#%s', 'small': '%h %s', 'fold': '(%an) %s', 'resume': '%an: %s', 'abort': '%an: %s',
    'graph': '%h %s', 'unnamed': '%an %s', 'point': '%h %s', 'branches': '%s%d', 'break': '%an %s',
    'conflict': '%h %an %s', 'skip': '%s [%ae]', 'apply': '%s%nignored', 'update': '%s%d',
}


def instruction_format(mode):
    def run(r):
        args = ['-i', '-f', 'HEAD^']
        editor = 'cp "$1" instructions; :'
        if mode in ('graph', 'unnamed', 'branches', 'break'):
            merge_spine(r)
            args = ['-i', '-f', '-r', 'start']
            if mode == 'unnamed':
                r.setup('branch', '-D', 'topic', 'other')
            if mode == 'branches':
                r.setup('tag', 'v1', 'topic')
                r.setup('branch', 'alias', 'topic')
        elif mode == 'point':
            rebase_fork(r)
            args = ['-i', '-f', '-r', 'topic']
        else:
            divergence(r, mode in ('conflict', 'skip'))
            if mode == 'fold':
                r.write('file', b'fold\n')
                r.setup('commit', '-qam', 'fixup! main')
                args = ['-i', '-f', '--autosquash', 'HEAD~2']
            elif mode == 'map':
                r.write('.mailmap', b'New <new@test> <test@example.org>\n')
            elif mode == 'small':
                r.setup('config', 'core.abbrev', '10')
                r.setup('config', 'rebase.abbreviateCommands', 'true')
            elif mode == 'empty':
                r.setup('commit', '--allow-empty', '-qm', 'empty')
                r.setup('config', 'core.commentString', '//')
            elif mode in ('conflict', 'skip'):
                args = ['--merge', 'topic']
            elif mode == 'apply':
                args = ['--apply', 'topic']
            elif mode in ('resume', 'abort', 'update'):
                r.setup('branch', 'middle')
                r.setup('commit', '--allow-empty', '-qm', 'tail')
                args = ['-i', '-f', 'HEAD~2']
                if mode == 'update':
                    args.insert(0, '--update-refs')
        if mode in ('resume', 'abort', 'break'):
            editor += '''; awk '{print} !seen && /^pick / {print "break"; seen=1}' "$1" >new && mv new "$1"; :'''
        r.setup('config', 'rebase.instructionFormat', INSTRUCTIONS[mode])
        r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0000', GIT_EDITOR=':')
        before = r.setup('rev-parse', 'HEAD').strip()
        yield step('rebase', *args)
        directory = r.root/'.git/rebase-merge'
        if '-i' in args:
            rows = (r.root/'instructions').read_bytes().splitlines()
            if mode in ('short', 'small'):
                assert rows[0].split()[3] == before, rows
            if mode == 'map':
                assert b'# New new@test Test test@example.org' in rows[0]
            if mode == 'unnamed':
                assert b'label Test-first' in rows and b'label Test-second' in rows
            if mode == 'empty':
                assert rows[0].endswith(b' #empty // empty')
        if mode in ('resume', 'abort', 'break', 'conflict', 'skip'):
            assert directory.exists()
            r.setup('config', 'rebase.instructionFormat', 'invalid')
            if mode == 'conflict':
                r.write('file', b'resolved\n')
                r.setup('add', 'file')
            yield step('rebase', '--'+mode if mode in ('abort', 'skip') else '--continue')
        assert not directory.exists() and not (r.root/'.git/rebase-apply').exists()
        assert (r.setup('rev-parse', 'HEAD').strip() == before) == (mode == 'abort')
    return run


def invalid_instruction_format(r):
    divergence(r, False)
    r.setup('config', 'rebase.instructionFormat', 'literal')
    yield step('rebase', '-i', '--force-rebase', 'HEAD^')
    assert not (r.root / '.git/rebase-merge').exists()


def autosquash_subject(r):
    divergence(r, False)
    r.setup('commit', '--amend', '-qm', 'wrapped\nsubject')
    r.write('file', b'changed\n')
    r.setup('commit', '-qam', 'squash! wrapped subject', '-m', 'keep this paragraph')
    yield step('rebase', '--autosquash', 'HEAD~2')
    assert r.setup('log', '-1', '--format=%B').strip() == b'wrapped\nsubject\n\nkeep this paragraph'


def rebase_fixup(autosquash):
    def run(r):
        divergence(r, False)
        capture_rewrites(r)
        first = r.setup('rev-parse', 'HEAD').strip()
        if autosquash:
            r.write('more', b'more\n')
            r.setup('add', 'more')
            r.setup('commit', '-qm', 'more')
        r.write('file', b'fixed main\n')
        r.setup('commit', '-qam', 'fixup! main')
        fixup = r.setup('rev-parse', 'HEAD').strip()
        if autosquash:
            yield step('rebase', '--autosquash', 'topic')
        else:
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "%s\\nfixup %s\\n" "$a" "${b#pick }" > "$1"; :')
            yield step('rebase', '-i', 'HEAD~2')
        assert r.setup('log', '-1', '--format=%s', '--', 'file') == b'main\n'
        new = r.setup('rev-parse', 'HEAD^' if autosquash else 'HEAD').strip()
        assert (r.root / 'rewrites').read_bytes().splitlines()[:2] == [first + b' ' + new, fixup + b' ' + new]
    return run


def rebase_resolve_undo(r):
    divergence(r, True)
    interrupted(r, 'rebase', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', '--', 'file')
    stages = r.setup('ls-files', '--resolve-undo')
    assert len(stages.splitlines()) == 3
    yield step('rebase', '--continue')
    assert r.setup('ls-files', '--resolve-undo') == stages


def todo_comments(prefix):
    def run(r):
        divergence(r, False)
        r.setup('config', 'core.commentChar', prefix)
        r.env['GIT_SEQUENCE_EDITOR'] = 'cp "$1" .git/script; :'
        yield step('rebase', '-i', 'HEAD^')
        actual = (r.root / '.git/script').read_bytes()
        assert (b'# Commands:' if prefix == 'auto' else b'! Commands:') in actual
    return run


def invalid_todo(mode):
    def run(r):
        divergence(r, False)
        if mode == 'merge':
            r.setup('merge', '-q', 'topic')
            oid = r.setup('rev-parse', 'HEAD').strip().decode()
            todo = ''.join(op + ' ' + oid + '\n' for op in ('pick', 'reword', 'edit', 'fixup', 'squash', 'drop'))
        else:
            todo = {'names': 'label #\nlabel :bad\nupdate-ref :bad\nupdate-ref topic\n',
                    'fixup': 'fixup HEAD\npick HEAD^\n', 'oid': 'edit XXXXXXX false commit\n'}[mode]
        r.write('.git/proposed', todo.encode())
        r.env['GIT_SEQUENCE_EDITOR'] = 'cp .git/proposed "$1"; :'
        yield step('rebase', '-i', 'HEAD')
        assert (r.root / '.git/rebase-merge/git-rebase-todo').read_bytes() == todo.encode()
        yield step('rebase', '--abort')
    return run


def graph_updates(mode):
    def run(r):
        args = ['rebase', '-f', '-i', '-r', '--update-refs', 'start']
        linear = mode.startswith('linear') or mode == 'simple'
        if linear:
            divergence(r, False)
            args[-1] = 'topic'
            if mode != 'simple':
                args.remove('-r')
        else:
            merge_spine(r)
            r.setup('branch', 'middle', 'HEAD^')
            if mode == 'one':
                r.setup('reset', '-q', '--hard', 'HEAD^')
            if mode == 'root':
                r.setup('mktree', data=b'')
                args[-1] = '--root'
            if mode == 'empty':
                args[-1] = 'HEAD'
        r.setup('branch', 'alias')
        original = r.setup('rev-parse', 'main', 'topic')
        if mode == 'multi':
            r.setup('branch', 'also', 'topic')
            r.setup('branch', 'twice', 'HEAD^')
        if mode.startswith('non'):
            args.remove('-i')
        if mode in ('short', 'non-short'):
            r.setup('config', 'rebase.abbreviateCommands', 'true')
        if mode == 'custom':
            r.setup('config', 'core.commentString', '//')
        if mode == 'config':
            args.remove('--update-refs')
            r.setup('config', 'rebase.updateRefs', 'true')
        if mode in ('hook', 'rename'):
            command = b'added topic' if mode == 'hook' else b'-m topic renamed'
            r.write('.git/hooks/pre-rebase', b'#!/bin/sh\n"$TEST_GIT" branch '+command+b'\n').chmod(0o755)
        if mode.endswith('amend'):
            args += ['-x', '"$TEST_GIT" commit -q --amend -m edited']
        failed = mode in ('fail', 'non-fail', 'non-short', 'linear-fail')
        if failed:
            args += ['-x', 'false']
        editor = 'cp "$1" .git/seen; :'
        if mode in ('pause', 'abort', 'mid'):
            row = 3 if mode == 'mid' else 1
            editor += f'''; awk '{{print}} /^update-ref/ && ++n=={row} {{print "break"}}' "$1" >new && mv new "$1"; :'''
        if mode in ('custom', 'short', 'linear-end'):
            editor += '; echo break >>"$1"; :'
        if mode == 'delete':
            editor += '; grep -v "^update-ref refs/heads/topic" "$1" >new && mv new "$1"; :'
        r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0000', TEST_GIT=str(r.git))
        yield step(*args)
        journal = r.root/'.git/rebase-merge'
        if failed:
            key = b'alias' if linear else b'topic'
            assert (journal/'git-rebase-todo').read_bytes().startswith(b'update-ref refs/heads/'+key+b'\n')
            assert (journal/'done').read_bytes().endswith(b'exec false\n')
        if failed or mode in ('pause', 'abort', 'mid', 'custom', 'short', 'linear-end'):
            assert r.setup('rev-parse', 'main', 'topic') == original
            yield step('rebase', '--abort' if failed or mode == 'abort' else '--continue')
        assert not journal.exists()
        assert r.setup('rev-parse', 'alias') == r.setup('rev-parse', 'HEAD')
        if failed or mode in ('abort', 'empty'):
            assert r.setup('rev-parse', 'main', 'topic') == original
        elif not linear:
            tip = 'HEAD' if mode == 'one' else 'HEAD^'
            assert r.setup('rev-parse', 'middle') == r.setup('rev-parse', tip)
            side = r.setup('rev-parse', tip+'^2')
            if mode == 'delete':
                assert r.setup('rev-parse', 'topic') != side
            else:
                assert r.setup('rev-parse', 'renamed' if mode == 'rename' else 'topic') == side
            if mode == 'hook':
                assert r.setup('rev-parse', 'added') == side
            if mode == 'multi':
                assert r.setup('rev-parse', 'also', 'twice') == r.setup('rev-parse', 'topic', 'middle')
            if mode != 'one':
                assert r.setup('rev-parse', 'other') == r.setup('rev-parse', 'HEAD^2')
    return run


def saved_checkpoint(r, mode, producer):
    divergence(r, False)
    r.setup('branch', 'mid')
    r.setup('branch', 'tail')
    mid = 'update-ref refs/heads/mid'
    tail = 'update-ref refs/heads/tail'
    amend = 'exec git commit -q --amend -m revised'
    rows = {
        'initial': [mid],
        'pick': ['pick main', mid],
        'reword': ['reword main', mid],
        'siblings': ['pick main', mid, tail],
        'before': ['pick main', mid, 'label home'],
        'after': ['pick main', 'label home', mid],
        'reset': ['label home', 'pick main', 'reset home', mid],
        'fork': ['pick main', 'label home', 'reset topic', 'reset home', mid],
        'repeat': [mid, 'pick main', mid],
        'pending': [mid, 'break', 'pick main', mid],
        'exec': ['pick main', amend, mid],
        'exec-pair': ['pick main', amend, mid, tail],
        'before-exec': ['pick main', mid, amend],
        'new': ['pick main', 'update-ref refs/heads/new'],
    }[mode]
    if mode != 'pending':
        rows += ['break', 'noop']
    r.env.update(GIT_SEQUENCE_EDITOR='printf "%s\\n" "$PROGRAM" >"$1"; :', PROGRAM='\n'.join(rows),
                 GIT_EDITOR='echo revised >"$1"; :')
    code, _, err = r.call(producer, ['rebase', '-ir', '--update-refs', 'topic'])
    assert code == 0, (mode, code, err)
    path = r.root/'.git/rebase-merge/update-refs'
    branch = 'new' if mode == 'new' else 'mid'
    lines = path.read_bytes().splitlines(keepends=True)
    row = lines.index(('refs/heads/'+branch+'\n').encode())+2
    assert lines[row].strip() != b'0'*len(lines[row].strip())
    return path, branch, lines, row


def resume_checkpoint(mode):
    def run(r):
        path, branch, lines, row = saved_checkpoint(r, mode, r.git)
        yield step('rebase', '--continue')
        assert not path.parent.exists()
        expected = r.setup('rev-parse', 'HEAD') if mode == 'pending' else lines[row]
        assert r.setup('rev-parse', branch) == expected
        if mode in ('siblings', 'exec-pair'):
            assert r.setup('rev-parse', 'tail') == expected
    return run


def update_checkpoints(mode):
    def run(r):
        divergence(r, False)
        r.setup('branch', 'mid')
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        if mode == 'fold':
            r.write('file', b'folded\n')
            r.setup('commit', '-qam', 'fixup! main')
            r.setup('branch', 'end')
            r.env['GIT_SEQUENCE_EDITOR'] = ':'
            yield step('rebase', '-i', '--update-refs', '--autosquash', 'topic')
            assert r.setup('rev-parse', 'mid') == r.setup('rev-parse', 'HEAD^')
            assert r.setup('rev-parse', 'end') == r.setup('rev-parse', 'HEAD')
        else:
            r.setup('branch', 'unseen', 'topic')
            r.env['GIT_SEQUENCE_EDITOR'] = 'printf "break\\npick HEAD\\nupdate-ref refs/heads/mid\\n" >"$1"; :'
            yield step('rebase', '-i', '--update-refs', 'topic')
            r.env['GIT_SEQUENCE_EDITOR'] = 'printf "update-ref refs/heads/unseen\\nupdate-ref refs/heads/new\\n" >"$1"; :'
            yield step('rebase', '--edit-todo')
            state = (r.root / '.git/rebase-merge/update-refs').read_bytes()
            assert b'refs/heads/mid' not in state and b'refs/heads/unseen' in state
            if mode == 'edit-continue':
                prior = r.setup('rev-parse', 'refs/heads/mid')
                yield step('rebase', '--continue')
                assert not (r.root / '.git/rebase-merge').exists()
                assert r.setup('rev-parse', 'refs/heads/new') == r.setup('rev-parse', 'HEAD')
                assert r.setup('rev-parse', 'refs/heads/mid') == prior
            else:
                yield step('rebase', '--abort')
    return run


def update_editor(mode):
    def run(r):
        divergence(r, False)
        r.setup('branch', 'mid')
        r.setup('branch', 'tail')
        old = r.setup('rev-parse', 'mid').strip()
        r.env['TEST_GIT'] = str(r.git)
        if mode == 'pre':
            r.write('.git/hooks/pre-rebase', b'#!/bin/sh\n"$TEST_GIT" update-ref refs/heads/mid topic\n').chmod(0o755)
            yield step('rebase', '--update-refs', 'topic')
            assert r.setup('rev-parse', 'mid') == r.setup('rev-parse', 'topic')
            assert r.setup('rev-parse', 'tail') == r.setup('rev-parse', 'HEAD')
            assert not (r.root/'.git/rebase-merge').exists()
            return
        action = {
            'move': '"$TEST_GIT" update-ref refs/heads/mid topic',
            'delete': '"$TEST_GIT" update-ref -d refs/heads/mid',
            'drop': 'grep -v refs/heads/mid "$1" >tmp && mv tmp "$1"',
            'break': 'printf "break\\n" >tmp && cat "$1" >>tmp && mv tmp "$1"',
        }[mode]
        r.env['GIT_SEQUENCE_EDITOR'] = 'cp .git/rebase-merge/update-refs .git/seen && ' + action + '; :'
        yield step('rebase', '-i', '--update-refs', 'topic')
        assert (r.root/'.git/seen').read_bytes().splitlines() == [
            item for key in (b'mid', b'tail') for item in (b'refs/heads/'+key, old, b'0'*len(old))]
        if mode == 'break':
            yield step('rebase', '--continue')
        head = r.setup('rev-parse', 'HEAD').strip()
        assert head != old and r.setup('rev-parse', 'tail').strip() == head
        if mode == 'delete':
            assert r.call(r.git, ['show-ref', '--verify', '--quiet', 'refs/heads/mid'])[0] == 1
        else:
            expected = {'move': r.setup('rev-parse', 'topic').strip(), 'drop': old, 'break': head}
            assert r.setup('rev-parse', 'mid').strip() == expected[mode]
        if mode in ('move', 'delete'):
            assert (r.root/'.git/rebase-merge/update-refs').is_file()
            yield step('rebase', '--quit')
    return run


def rebase_updates(conflict):
    def run(r):
        divergence(r, conflict)
        r.setup('branch', 'mid')
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        r.setup('branch', 'last')
        yield step('rebase', '--update-refs', 'topic')
        if conflict:
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            yield step('rebase', '--continue')
        assert r.setup('rev-parse', 'mid') == r.setup('rev-parse', 'HEAD~')
        assert r.setup('rev-parse', 'last') == r.setup('rev-parse', 'HEAD')
    return run


def rebase_exec_reload(mode):
    def run(r):
        divergence(r, False)
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        r.env['TEST_GIT'] = str(r.git)
        command = {
            'amend': '"$TEST_GIT" commit -q --amend -m edited',
            'commit': ('if test ! -e more; then echo x >extra; "$TEST_GIT" add extra; '
                       '"$TEST_GIT" commit -qm extra; fi'),
            'todo': 'echo break >.git/rebase-merge/git-rebase-todo',
        }[mode]
        yield step('rebase', '--exec', command, 'topic')
        if mode == 'todo':
            assert (r.root / '.git/rebase-merge/msgnum').read_bytes() == b'3\n'
            r.setup('rebase', '--abort')
        else:
            expect = [b'edited', b'edited'] if mode == 'amend' else [b'more', b'extra']
            assert r.setup('log', '-2', '--format=%s').splitlines() == expect
    return run


def reschedule_merge(r):
    def commit(name, path):
        r.write(path, name.encode() + b'\n')
        r.setup('add', path)
        r.setup('commit', '-qm', name)
        r.setup('tag', name)
    for name in 'ABCD':
        commit(name, 'main-file')
    r.setup('switch', '-q', '--detach', 'A')
    commit('E', 'side-file')
    r.setup('switch', '-q', '--detach', 'B')
    r.setup('merge', '-q', '--no-edit', 'E')
    r.setup('tag', 'join')
    for name in 'GHI':
        commit(name, name)
    r.setup('switch', '-q', 'main')
    capture_rewrites(r)
    r.env['GIT_SEQUENCE_EDITOR'] = ('printf "exec >side-file\\nmerge -C join E\\nexec >G\\npick G\\n'
                                    'exec >H 2>I\\npick H\\nfixup I\\n" > "$1"; :')
    for n, path in enumerate(('side-file', 'G', 'H', 'I')):
        yield step('rebase', *(['-i', 'D', 'D'] if not n else ['--continue']))
        assert (r.root / path).read_bytes() == b''
        if not n:
            assert (r.root / '.git/MERGE_HEAD').read_bytes() == r.setup('rev-parse', 'E').strip()
            assert (r.root / '.git/MERGE_MODE').read_bytes() == b'no-ff'
        (r.root / path).unlink()
    yield step('rebase', '--continue')
    expected = b''.join(r.setup('rev-parse', source).strip() + b' ' + r.setup('rev-parse', target)
                        for source, target in [('join', 'HEAD~2'), ('G', 'HEAD~'), ('H', 'HEAD'), ('I', 'HEAD')])
    assert (r.root / 'rewrites').read_bytes() == expected


def retry_linear(repeated):
    def run(r):
        divergence(r, True)
        capture_rewrites(r)
        for name in ('b', 'c'):
            r.write(name, name.encode() + b'\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        sources = r.setup('rev-list', '--reverse', 'topic..main').splitlines()
        interrupted(r, 'rebase', 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        d = r.root / '.git/rebase-merge'
        for name in (('b', 'c') if repeated else ('b',)):
            r.write(name, b'private\n')
            for _ in range(2 if repeated else 1):
                yield step('rebase', '--continue')
                line = (d / 'git-rebase-todo').read_bytes().splitlines()[0]
                assert (d / 'done').read_bytes().splitlines()[-1] == line
                assert r.setup('rev-parse', 'REBASE_HEAD').strip() == line.split()[1]
                assert (r.root / name).read_bytes() == b'private\n'
            (r.root / name).unlink()
        yield step('rebase', '--continue')
        targets = r.setup('rev-list', '--reverse', 'topic..main').splitlines()
        assert len(sources) == len(targets) == 3 and not d.exists()
        assert (r.root / 'rewrites').read_bytes().splitlines() == [a + b' ' + b for a, b in zip(sources, targets)]
    return run


def reschedule_pick(mode):
    def run(r):
        divergence(r, False)
        capture_rewrites(r)
        for name in ('b', 'c'):
            r.write(name, name.encode() + b'\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
        edit = mode in ('edit', 'squash')
        first = 'edit %s\\n' if edit else 'exec >b\\n%s\\n'
        second = 'squash %s\\n' if mode == 'squash' else '%s\\n'
        args = ('"${a#pick }"' if edit else '"$a"') + (' "${b#pick }"' if mode == 'squash' else ' "$b"')
        r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; read -r c; } < "$1"; '
                                        'printf "' + first + second + '%s\\n" ' + args + ' "$c" > "$1"; :')
        start = ('rebase', '-i', 'topic' if mode == 'divergent' else 'HEAD~3')
        if edit:
            r.setup(*start)
            r.write('b', b'')
            yield step('rebase', '--continue')
        else:
            yield step(*start)
        d = r.root / '.git/rebase-merge'
        assert (d / 'done').read_bytes().splitlines()[-1] == (d / 'git-rebase-todo').read_bytes().splitlines()[0]
        assert r.setup('rev-parse', 'REBASE_HEAD') == r.setup('rev-parse', 'main^')
        assert not (d / 'patch').exists() and (r.root / 'b').read_bytes() == b''
        (r.root / 'b').unlink()
        yield step('rebase', '--continue')
        assert (r.root / 'b').read_bytes() == b'b\n' and (r.root / 'c').read_bytes() == b'c\n'
    return run


def replay_strategy(command):
    def run(r):
        divergence(r, True)
        if command == 'rebase':
            r.write('extra', b'x\n')
            r.setup('add', 'extra')
            r.setup('commit', '-qm', 'extra')
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "edit %s\\n%s\\n" "${b#pick }" "$a" > "$1"; :')
            yield step('rebase', '-i', '--strategy=recursive', '-Xtheirs', 'topic')
            assert (r.root / '.git/rebase-merge/strategy_opts').read_bytes() == b'"theirs"\n'
            yield step('rebase', '--continue')
            assert (r.root / 'file').read_bytes() == b'main\n'
            assert (r.root / '.git/COMMIT_EDITMSG').read_bytes() == b'extra\n'
        elif command == 'range':
            r.setup('switch', '-q', 'topic')
            r.write('new', b'new\n')
            r.setup('add', 'new')
            r.setup('commit', '-qm', 'extra')
            r.setup('switch', '-q', 'main')
            yield step('cherry-pick', '--strategy=ort', '-Xno-renames', 'main..topic')
            yield step('cherry-pick', '--skip')
        else:
            yield step(command, '--strategy=ort', '-X', 'theirs', 'topic')
            assert (r.root / 'file').read_bytes() == (b'topic\n' if command == 'cherry-pick' else b'base\n')
    return run


def rebase_verbose(conflict):
    def run(r):
        divergence(r, conflict)
        yield step('rebase', '-v', '-i', 'topic')
        if conflict:
            assert (r.root / '.git/rebase-merge/verbose').read_bytes() == b''
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            yield step('rebase', '--continue')
        assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
    return run


def rebase_exec_staged(r):
    divergence(r, False)
    interrupted(r, 'rebase', '--exec', 'false', 'HEAD^')
    r.write('added', b'local\n')
    r.setup('add', 'added')
    tip = r.setup('rev-parse', 'HEAD')
    yield step('rebase', '--continue')
    assert r.setup('rev-parse', 'HEAD') == tip and r.setup('show', ':added') == b'local\n'
    assert (r.root / '.git/rebase-merge').is_dir()


def rebase_exec_fast_forward(r):
    divergence(r, False)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    old = r.setup('rev-parse', 'HEAD')
    r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                    'printf "%s\\nexec false\\n%s\\n" "$a" "$b" > "$1"; :')
    interrupted(r, 'rebase', '-i', 'HEAD~2')
    r.env['GIT_COMMITTER_DATE'] = '1700000800 +0000'
    yield step('rebase', '--continue')
    assert r.setup('rev-parse', 'HEAD') == old
    yield step('rebase', '-xecho one', '@^')


def rebase_exec_dirty(r):
    divergence(r, False)
    for command in ('echo dirty >file', 'echo dirty >file; exit 5'):
        yield step('rebase', '--exec', command, 'topic')
        assert (r.root / 'file').read_bytes() == b'dirty\n'
        r.setup('rebase', '--abort')


def rebase_retry_dirty(r):
    divergence(r, False)
    yield step('rebase', '--reschedule-failed-exec', '-x', 'echo dirty >file && false', 'HEAD^')
    done = r.root / '.git/rebase-merge/done'
    before = done.read_bytes()
    yield step('rebase', '--continue')
    assert done.read_bytes() == before


def rebase_retry(mode):
    def run(r):
        divergence(r, False)
        if mode != 'switch':
            r.setup('config', 'rebase.rescheduleFailedExec', 'true')
        flags = {'switch': ['--reschedule-failed-exec'], 'config': [], 'negative': ['--no-reschedule-failed-exec']}
        yield step('rebase', '-x', 'false', *flags[mode], 'HEAD^')
        todo = r.root / '.git/rebase-merge/git-rebase-todo'
        assert (b'exec false' in todo.read_bytes()) == (mode != 'negative')
        yield step('rebase', '--continue')
    return run


def rebase_exec(r):
    divergence(r, False)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    yield step('rebase', '--exec', 'if test -f more; then echo second; else echo first; fi', 'topic')


def rebase_interactive(r):
    divergence(r, False)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                    'printf "%s\\n%s\\n" "$b" "$a" > "$1"; :')
    yield step('rebase', '-i', 'topic')
    assert r.setup('log', '-2', '--format=%s').splitlines() == [b'main', b'more']


def rebase_edit_todo(r):
    divergence(r, True)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    interrupted(r, 'rebase', 'topic')
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo break >> "$1"; :'
    yield step('rebase', '--edit-todo')
    r.setup('rebase', '--abort')


def rebase_hooks(r):
    divergence(r, False)
    r.write('.git/hooks/pre-rebase', b'#!/bin/sh\necho "base: $*" >&2\nexit 1\n')
    r.write('.git/hooks/post-rewrite', b'#!/bin/sh\necho "$1" >&2\nwhile read a b; do echo "$a -> $b" >&2; done\n')
    r.write('.git/hooks/post-checkout', b'''#!/bin/sh
echo "checkout: $*" >&2
cat file topic >checkout-view
test -s .git/rebase-merge/git-rebase-todo && echo todo >>checkout-view
test -e .git/rebase-merge/end && echo started >>checkout-view
exit 1
''')
    for hook in ('pre-rebase', 'post-checkout', 'post-rewrite'):
        (r.root / '.git/hooks' / hook).chmod(0o755)
    yield step('rebase', 'topic')
    yield step('rebase', '--no-verify', 'topic')
    assert (r.root / 'checkout-view').read_bytes() == b'base\ntopic\ntodo\n'


def rebase_hook_edits(r):
    divergence(r, False)
    r.setup('switch', '-q', 'topic')
    r.setup('reset', '-q', '--hard', 'main~1')
    r.write('topic', b'topic\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'topic')
    r.setup('switch', '-q', 'main')
    r.write('file', b'base\n')
    r.write('other', b'main\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'main keeps the file')
    r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho hook >>file\n')
    (r.root / '.git/hooks/post-checkout').chmod(0o755)
    yield step('rebase', 'topic')
    assert (r.root / 'file').read_bytes().endswith(b'hook\n')
    r.setup('restore', 'file')
    yield step('rebase', '--continue')


def rebase_under_am(r):
    divergence(r, False)
    r.setup('format-patch', '-q', '-1', 'topic', '-o', '.git/patches')
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo break >> "$1"; :'
    r.setup('rebase', '-i', 'topic')
    r.write('file', b'staged\n')
    r.setup('add', 'file')
    yield step('am', '.git/patches/0001-topic.patch')
    for action in ('--abort', '--continue', '--quit'):
        yield step('rebase', action)
    assert (r.root / 'file').read_bytes() == b'staged\n'


def rebase_blocked_stash(r):
    divergence(r, False)
    r.write('topic', b'untracked\n')
    yield step('rebase', '--autostash', 'topic')
    assert not (r.root / '.git/rebase-merge').exists()
    r.write('file', b'local changes\n')
    yield step('rebase', '--autostash', 'topic')
    assert not (r.root / '.git/rebase-merge').exists()
    assert (r.root / 'file').read_bytes() == b'local changes\n'
    assert (r.root / 'topic').read_bytes() == b'untracked\n'


def rebase_obstruction(r):
    divergence(r, True)
    r.setup('switch', '-q', 'topic')
    r.write('shape', b'upstream\n')
    r.setup('add', 'shape')
    r.setup('commit', '-qm', 'add shape')
    r.setup('switch', '-q', 'main')
    r.write('shape/keep', b'local\n')
    yield step('rebase', 'topic')
    assert (r.root / 'shape/keep').read_bytes() == b'local\n'
    (r.root / 'shape/keep').unlink()
    (r.root / 'shape').rmdir()
    r.write('shape', b'local\n')
    yield step('rebase', 'topic')
    assert (r.root / 'shape').read_bytes() == b'local\n'


def rebase_post_commit(r):
    divergence(r, False)
    r.write('file', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('.git/hooks/post-commit', b'''#!/bin/sh
cat file topic .git/HEAD .git/CHERRY_PICK_HEAD .git/rebase-merge/author-script .git/MERGE_MSG >>seen
exit 1
''')
    (r.root / '.git/hooks/post-commit').chmod(0o755)
    yield step('rebase', 'topic')
    seen = (r.root / 'seen').read_bytes()
    assert seen.startswith(b'main\ntopic\n') and b'second\ntopic\n' in seen


def rebase_series(r):
    divergence(r, False)
    r.write('more', b'addition\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    yield step('rebase', 'topic')
    yield step('rebase', 'topic')
    r.setup('switch', '-q', 'topic')
    yield step('rebase', 'main')


def rebase_conflict(control):
    def run(r):
        divergence(r, True)
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        yield step('rebase', 'topic')
        if control == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        r.setup('rebase', control)
        yield step('merge-tree', '--write-tree', 'main', 'topic')
    return run


def obstruct(r, kind, prefix=''):
    if kind == 'ignored':
        r.write(prefix + '.gitignore', b'/file\n')
    r.write(prefix + ('file/child' if kind == 'directory' else 'file'), b'precious\0bytes\n')


def recovery_obstruction(command, action, kind):
    def run(r):
        divergence(r, True)
        if command == 'am':
            mail = r.setup('format-patch', '--stdout', '-1', 'topic')
            assert r.call(r.git, ('am', '-3'), mail)[0] == 128
        elif command == 'apply':
            interrupted(r, 'rebase', '--apply', 'topic')
        else:
            interrupted(r, command, 'topic')
        r.setup('rm', '-f', 'file')
        obstruct(r, kind)
        yield step('rebase' if command == 'apply' else command, '--' + action)
    return run


def reset_obstruction(mode, kind):
    def run(r):
        r.write('base', b'base\n')
        r.setup('add', 'base')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'target')
        r.write('file', b'tracked\n')
        r.write('base', b'incoming\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'target')
        if mode in ('merge-auto', 'rebase-auto', 'checkout-auto', 'stash-push'):
            if mode == 'merge-auto':
                r.setup('switch', '-qc', 'ahead')
                r.setup('commit', '--allow-empty', '-qm', 'ahead')
                r.setup('switch', '-q', 'target')
            r.setup('rm', 'file')
            r.write('base', b'dirty\n')
            args = {'merge-auto': ('merge', '--autostash', 'ahead'),
                    'rebase-auto': ('rebase', '--autostash', 'main'),
                    'checkout-auto': ('checkout', '-m', 'main'),
                    'stash-push': ('stash', 'push')}[mode]
        else:
            r.setup('switch', '-q', 'main')
            if mode in ('stash-apply', 'stash-pop'):
                r.setup('checkout', 'target', '--', 'file')
                r.setup('stash', 'push')
            elif mode in ('extra-apply', 'extra-pop'):
                r.write('file', b'saved\n')
                r.setup('stash', 'push', '-u')
            args = {'hard': ('reset', '--hard', 'target'), 'merge': ('reset', '--merge', 'target'),
                    'keep': ('reset', '--keep', 'target'), 'read-tree': ('read-tree', '--reset', '-u', 'target'),
                    'switch': ('switch', '-f', 'target'), 'discard': ('switch', '--discard-changes', 'target'),
                    'preserve': ('switch', '--discard-changes', '--no-overwrite-ignore', 'target'),
                    'stash-apply': ('stash', 'apply'), 'stash-pop': ('stash', 'pop'),
                    'extra-apply': ('stash', 'apply'), 'extra-pop': ('stash', 'pop')}[mode]
        obstruct(r, kind)
        yield step(*args)
    return run


def stash_pop_dirty_child(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/file', b'base\n')
    r.setup('-C', 'sub', 'add', 'file')
    r.setup('-C', 'sub', 'commit', '-qm', 'base')
    r.setup('submodule', 'add', './sub', 'sub')
    r.write('file', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.setup('config', 'submodule.recurse', 'true')
    r.write('file', b'saved\n')
    r.write('sub/file', b'child edit\n')
    r.setup('stash', 'push', '-q')
    yield step('stash', 'pop')
    assert (r.root/'sub/file').read_bytes() == b'child edit\n'
    assert (r.root/'file').read_bytes() == b'saved\n' and not r.setup('stash', 'list')


def nested_obstruction(mode, kind):
    def run(r):
        if mode == 'worktree':
            divergence(r, False)
            obstruct(r, kind, '../linked/')
            yield step('worktree', 'add', '--detach', '../linked', 'main')
            return
        r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
        for name in ('base', 'file'):
            r.write('sub/' + name, b'tracked\n')
            r.setup('-C', 'sub', 'add', name)
            r.setup('-C', 'sub', 'commit', '-qm', name)
            if name == 'base':
                r.setup('submodule', 'add', './sub', 'sub')
            r.setup('add', 'sub')
            r.setup('commit', '-qm', name)
        r.setup('submodule', 'absorbgitdirs', 'sub')
        r.setup('-C', 'sub', 'checkout', '-q', '--detach', 'HEAD^')
        if mode == 'nested':
            r.setup('switch', '-q', '--detach', 'HEAD^')
        obstruct(r, kind, 'sub/')
        if mode == 'nested':
            yield step('reset', '-q', '--hard', '--recurse-submodules', 'main')
        else:
            yield step('submodule', 'update', '--force', 'sub')
    return run


def rebase_abort_untracked(r):
    divergence(r, True)
    interrupted(r, 'rebase', 'topic')
    r.setup('rm', 'file')
    r.write('file', b'precious\n')
    yield step('rebase', '--abort')
    assert (r.root / 'file').read_bytes() == b'precious\n'
    assert (r.root / '.git/rebase-merge').is_dir()


def rebase_broken_author(r):
    divergence(r, True)
    interrupted(r, 'rebase', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    script = '.git/rebase-merge/author-script'
    original = (r.root / script).read_bytes()
    for data in (original.split(b'\n', 1)[1], original * 2, original + b"UNKNOWN='value'\n"):
        r.write(script, data)
        yield step('rebase', '--continue')
        assert (r.root / '.git/rebase-merge').is_dir()


def rebase_saved_trailers(r):
    divergence(r, True)
    r.write('more', b'more\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'later')
    interrupted(r, 'rebase', '--trailer', 'Review: Example', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('rebase', '--continue')
    assert r.setup('log', '-2', '--format=%B').count(b'Review: Example') == 2


def rebase_edited_author(r):
    divergence(r, True)
    interrupted(r, 'rebase', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.write('.git/rebase-merge/author-script',
            b"GIT_AUTHOR_DATE='@1234567890 -0430'\nGIT_AUTHOR_EMAIL='edited@example.invalid'\n"
            br"GIT_AUTHOR_NAME='O'\''Brien'\!''")
    yield step('rebase', '--continue')
    assert b"author O'Brien! <edited@example.invalid> 1234567890 -0430\n" in r.setup('cat-file', 'commit', 'HEAD')


def revert_draft(r):
    divergence(r, False)
    r.env['GIT_EDITOR'] = 'false'
    interrupted(r, '-c', 'core.commentChar=%', 'revert', '--edit', '--reference', 'HEAD')
    assert not (r.root / '.git/REVERT_HEAD').exists()
    r.env['GIT_EDITOR'] = ':'
    yield step('-c', 'core.commentChar=%', 'commit', '-n', '-e', '--no-status')
    assert r.setup('log', '-1', '--format=%B').startswith(b'This reverts commit ')


def apply_saved(mode, control):
    def run(r):
        divergence(r, True)
        args = ['rebase', '--apply']
        if mode == 'auto':
            r.write('other', b'base')
            r.setup('add', 'other')
            r.setup('commit', '-qm', 'other')
            r.write('other', b'dirty')
            args.append('--autostash')
        else:
            r.setup('config', 'rerere.enabled', 'true')
        yield step(*args, 'topic')
        assert (r.root / '.git/rebase-apply/patch-merge-index').is_file()
        if control == 'continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        yield step('rebase', '--' + control)
        assert not (r.root / '.git/rebase-apply').exists()
        if mode == 'auto':
            assert (r.root / 'other').read_bytes() == b'dirty'
    return run


def rebase_index_time(r, racy):
    import os
    stamp = max(p.stat().st_mtime_ns for p in r.root.iterdir() if p.is_file())
    if not racy:
        stamp += 3_000_000_000
    os.utime(r.root / '.git/index', ns=(stamp, stamp))


def rebase_observed_steps(fast_forward):
    def run(r):
        divergence(r, False)
        if fast_forward:
            r.setup('reset', '--hard', 'HEAD^')
            r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1 $(cut -d\" \" -f3)" >>events\n').chmod(0o755)
        else:
            r.write('second', b'2')
            r.setup('add', 'second')
            r.setup('commit', '-qm', 'second')
        rebase_index_time(r, True)
        r.write('.git/hooks/post-index-change', b'''#!/bin/sh
printf '%s %s' "$*" "$(cat file)" >>events
for f in done end author-script; do
    if test -f .git/rebase-merge/$f; then printf ' %s' "$f" >>events; fi
done
echo >>events
''').chmod(0o755)
        yield step('rebase', 'topic')
        events = (r.root / 'events').read_bytes()
        if fast_forward:
            assert b'prepared refs/heads/main' in events
        else:
            assert events.count(b'1 0 main done end author-script') == 2
    return run


def rebase_transaction_pick(r):
    divergence(r, False)
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
if test "$1" = prepared; then
    cut -d' ' -f3 >>events
    cat file >>events
    test ! -f .git/MERGE_MSG || echo message >>events
fi
''').chmod(0o755)
    yield step('rebase', 'topic')
    assert b'CHERRY_PICK_HEAD\nmain\nmessage\nHEAD\nmain\nmessage\n' in (r.root / 'events').read_bytes()


def rebase_fork_ambiguous(r):
    divergence(r, False)
    r.setup('tag', 'topic')
    before = r.setup('rev-parse', 'HEAD')
    yield step('rebase', '--fork-point', '--onto', 'HEAD^', 'topic')
    yield step('rebase', '--fork-point', '--root')
    assert r.setup('rev-parse', 'HEAD') == before


def rebase_observed_commit(veto):
    def run(r):
        divergence(r, False)
        rebase_index_time(r, False)
        r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
if test "$1" = prepared; then cut -d' ' -f3 >>events; fi
''').chmod(0o755)
        r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "index $*" >>events\n').chmod(0o755)
        hook = r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
echo prepare >>events
test -f .git/MERGE_MSG && test -f .git/rebase-merge/author-script || exit 1
echo edited >"$1"
''' + (b'exit 1\n' if veto else b''))
        hook.chmod(0o755)
        r.write('.git/hooks/post-commit', b'#!/bin/sh\necho post >>events\n').chmod(0o755)
        yield step('rebase', 'topic')
        events = (r.root / 'events').read_bytes()
        if veto:
            assert events.endswith(b'CHERRY_PICK_HEAD\nprepare\nREBASE_HEAD\n')
            hook.unlink()
            yield step('rebase', '--abort')
        else:
            assert b'CHERRY_PICK_HEAD\nprepare\nHEAD\npost\nCHERRY_PICK_HEAD\n' in events
            assert r.setup('log', '-1', '--format=%s') == b'edited\n'
    return run


def rebase_observed_stash(r):
    divergence(r, False)
    r.write('file', b'dirty\n')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
if test "$1" = prepared; then
    test -f .git/rebase-merge/autostash || exit 1
    cut -d' ' -f3 >>events
    cat file >>events
fi
''').chmod(0o755)
    yield step('rebase', '--autostash', 'topic')
    assert (r.root / 'events').read_bytes().endswith(b'AUTO_MERGE\ndirty\n')
    assert (r.root / 'file').read_bytes() == b'dirty\n'


def rebase_backend_options(r):
    divergence(r, False)
    before = r.setup('rev-parse', 'HEAD')
    yield step('rebase', '--apply', '--keep-empty', 'topic')
    yield step('rebase', '-C4', '--exec', 'true', 'topic')
    yield step('-c', 'rebase.updateRefs=true', 'rebase', '--whitespace=fix', 'topic')
    assert r.setup('rev-parse', 'HEAD') == before


def rebase_patch_fix(r):
    divergence(r, False)
    r.write('file', b'main \nnew\n\n')
    r.setup('commit', '-qam', 'extend')
    yield step('rebase', '--whitespace=fix', 'HEAD^^')
    assert (r.root / 'file').read_bytes() == b'main\nnew\n'


def rebase_patch_context(r):
    divergence(r, True)
    yield step('rebase', '-C4', 'topic')
    assert b'-C4' in (r.root / '.git/rebase-apply/apply-opt').read_bytes()
    yield step('rebase', '--abort')


def rebase_patch_threeway(r):
    r.write('file', b'a\nb\nc\nd\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('file', b'A\nb\nc\nd\n')
    r.setup('commit', '-qam', 'first')
    r.setup('switch', '-q', 'main')
    r.write('file', b'a\nb\nc\nD\n')
    r.setup('commit', '-qam', 'last')
    yield step('rebase', '-C4', 'topic')
    assert (r.root / 'file').read_bytes() == b'A\nb\nc\nD\n'


def dated_rebase(mode):
    def run(r):
        r.env.update(GIT_AUTHOR_DATE='1600000000 -0730', GIT_COMMITTER_DATE='1600000200 +0130',
                     GIT_AUTHOR_NAME='Original')
        linear = mode.startswith(('linear', 'fold', 'break'))
        if linear:
            divergence(r, False)
            args = ['rebase', '-i', 'HEAD^' if mode.startswith('break') else 'topic']
        else:
            merge_spine(r)
            args = ['rebase', '-i', '-r', 'start']
        r.env.update(GIT_AUTHOR_DATE='1700000000 +0000', GIT_COMMITTER_DATE='1700001000 +0200',
                     GIT_AUTHOR_NAME='New', GIT_SEQUENCE_EDITOR=':', GIT_EDITOR=':')
        if mode not in ('sign', 'sign-env', 'break-sign', 'reset', 'ignore', 'trailer'):
            args.append('--committer-date-is-author-date')
        if mode in ('sign', 'sign-env', 'both', 'root', 'update', 'hook', 'last', 'strategy', 'fail', 'break-sign',
                    'break-both', 'pause', 'stop', 'before', 'after'):
            args.append('--signoff')
        if mode in ('cancel', 'linear-no', 'again'):
            args.append('--no-committer-date-is-author-date')
        if mode == 'again':
            args.append('--committer-date-is-author-date')
        if mode in ('reset', 'linear-reset'):
            args += ['--reset-author-date', '--no-ignore-date']
        if mode == 'ignore':
            args += ['--ignore-date', '--no-reset-author-date']
        if mode == 'root':
            r.setup('mktree', data=b'')
            args[3] = '--root'
        if mode == 'non':
            args.remove('-i')
        if mode == 'strategy':
            args += ['-s', 'ort']
        if mode == 'short':
            r.setup('config', 'rebase.abbreviateCommands', 'true')
        if mode == 'update':
            args.append('--update-refs')
        if mode == 'trailer':
            args += ['--trailer', 'Test: value']
        if mode == 'hook':
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho edited >>"$1"\n').chmod(0o755)
        if mode == 'last':
            r.env.update(GIT_SEQUENCE_EDITOR='sed "/second/s/merge -C/merge -c/" "$1" >new && mv new "$1"; :',
                         GIT_EDITOR='echo edited >>"$1"; :')
        if mode == 'fail':
            args += ['-x', 'test -f .git/called || { touch .git/called; exit 1; }']
        if mode.startswith('fold'):
            r.env['GIT_AUTHOR_DATE'] = '1650000000 +0330'
            r.write('side', b'fold\n')
            r.setup('add', 'side')
            r.setup('commit', '-qm', 'fixup! main')
            args.append('--autosquash')
            verb = {'fold-edit': 'squash', 'fold-replace': 'fixup -C', 'fold-reword': 'fixup -c'}.get(mode)
            if verb:
                r.env['GIT_SEQUENCE_EDITOR'] = f'sed "s/^fixup /{verb} /" "$1" >new && mv new "$1"; :'
        if mode.endswith('-env'):
            for hook in ('prepare-commit-msg', 'post-commit'):
                r.write('.git/hooks/'+hook, b'''#!/bin/sh
echo "${0##*/} $GIT_AUTHOR_NAME $GIT_AUTHOR_DATE $GIT_COMMITTER_DATE" >>.git/calls
''').chmod(0o755)
        pauses = {'stop': 1, 'pause': 3, 'before': 9, 'after': 10, 'fold-pause': 1}
        if mode in pauses:
            n = pauses[mode]
            r.env['GIT_SEQUENCE_EDITOR'] = f'''awk '{{print}} /^[a-z]/ && ++n=={n} {{print "break"}}' "$1" >new && mv new "$1"; :'''
        if mode.startswith('break'):
            r.env['GIT_SEQUENCE_EDITOR'] = 'echo break >new && cat "$1" >>new && mv new "$1"; :'
        yield step(*args)
        journal = r.root/'.git/rebase-merge'
        if mode in pauses or mode.startswith('break') or mode == 'fail':
            assert (journal/'cdate_is_adate').exists() == ('--committer-date-is-author-date' in args)
            assert (journal/'signoff').exists() == ('--signoff' in args)
            yield step('rebase', '--continue')
        assert not journal.exists()
        raw = r.setup('cat-file', 'commit', 'HEAD')
        assert b'author Original <test@example.org> 1600000000 -0730\n' in raw
        if mode.endswith('-env'):
            calls = (r.root/'.git/calls').read_bytes().splitlines()
            assert len(calls) == (2 if linear else 8)
            assert calls[0] == b'prepare-commit-msg New 1700000000 +0000 1700001000 +0200'
            if not linear:
                assert calls[-1].startswith(b'post-commit Original @1600000000 -0730 ')
        if mode not in ('sign', 'sign-env', 'break-sign', 'reset', 'ignore', 'trailer', 'cancel', 'linear-no'):
            date = b'1650000000 +0330' if mode in ('fold-edit', 'fold-reword') else b'1600000000 -0730'
            assert b'committer Test <test@example.org> '+date+b'\n' in raw
        if '--signoff' in args:
            trailer = b'Signed-off-by: Test <test@example.org>'
            if linear:
                assert trailer in raw
            else:
                assert trailer not in raw and trailer not in r.setup('cat-file', 'commit', 'HEAD^')
                for side in ('HEAD^2', 'HEAD^^2'):
                    assert r.setup('cat-file', 'commit', side).count(trailer) == 1
        if mode == 'update':
            assert r.setup('rev-parse', 'topic', 'other') == r.setup('rev-parse', 'HEAD^^2', 'HEAD^2')
    return run


def rebase_reset_dates(r):
    divergence(r, True)
    yield step('rebase', '--ignore-date', '--committer-date-is-author-date', 'topic')
    for name in ('ignore_date', 'cdate_is_adate'):
        assert (r.root / '.git/rebase-merge' / name).exists()
    yield step('rebase', '--abort')


def empty_graph_editor(mode):
    def run(r):
        divergence(r, False)
        args = ['-ir', 'HEAD']
        program = {
            'cancel': '', 'invalid': 'nonsense', 'noop': 'noop', 'drop': 'drop topic',
            'exec': 'exec echo ran >result', 'pick': 'pick topic', 'join': 'merge -C HEAD topic',
            'edit': 'edit topic', 'after': 'pick topic\nbreak', 'abort': 'pick topic\nbreak',
            'before': 'break\nlabel onto\nreset onto', 'middle': 'label onto\nbreak\nreset onto',
            'last': 'label onto\nreset onto\nbreak', 'labels': 'label here\nreset here',
        }.get(mode)
        editor = 'cp "$1" seen; :'
        if mode == 'other':
            args = ['-ir', 'topic', 'topic']
        elif mode == 'move':
            args = ['-ir', '--onto', 'topic', 'HEAD']
        elif mode == 'short':
            r.setup('config', 'rebase.abbreviateCommands', 'true')
        elif mode == 'fail':
            editor = 'false'
        elif mode == 'filtered':
            r.setup('commit', '--allow-empty', '-qm', 'empty')
            args = ['-ir', '--no-keep-empty', 'HEAD^']
        elif mode == 'equivalent':
            r.setup('switch', '-qc', 'up', 'topic')
            r.setup('cherry-pick', 'main')
            r.setup('switch', '-q', 'main')
            args = ['-ir', 'up']
        if program is not None:
            editor += "; printf '%s\\n' '"+program+"' >\"$1\"; :"
        if mode == 'config':
            r.setup('config', 'sequence.editor', editor)
            r.env.pop('GIT_SEQUENCE_EDITOR', None)
        else:
            r.env['GIT_SEQUENCE_EDITOR'] = editor
        r.env['GIT_COMMITTER_DATE'] = '1700001000 +0000'
        before = r.setup('rev-parse', 'HEAD')
        yield step('rebase', *args)
        directory = r.root/'.git/rebase-merge'
        if mode != 'fail':
            commands = (r.root/'seen').read_bytes().split(b'# Rebase')[0]
            expected = b'l onto\n\n' if mode == 'short' else b'label onto\n\n'
            if mode in ('filtered', 'equivalent'):
                expected += b'reset onto\n\n'
            assert commands == expected, commands
        if mode in ('before', 'middle', 'last', 'after', 'abort', 'edit', 'invalid'):
            assert directory.exists()
            yield step('rebase', '--abort' if mode in ('abort', 'invalid') else '--continue')
        assert not directory.exists() and not r.setup('for-each-ref', 'refs/rewritten')
        if mode in ('pick', 'edit', 'after', 'join'):
            assert r.setup('rev-parse', 'HEAD^') == before
        elif mode in ('move', 'other'):
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'topic')
        elif mode not in ('filtered', 'equivalent'):
            assert r.setup('rev-parse', 'HEAD') == before
    return run


def graph_exec(mode):
    def run(r):
        args = ['-i', '-f', '-r']
        base = 'start'
        count = 4
        if mode in ('none', 'linear', 'filtered'):
            divergence(r, False)
            base = 'HEAD' if mode == 'none' else 'topic'
            count = int(mode == 'linear')
            if mode == 'filtered':
                r.setup('commit', '--allow-empty', '-qm', 'empty')
                args.append('--no-keep-empty')
                base = 'HEAD^'
        elif mode in ('shared', 'short', 'fail', 'reschedule', 'abort', 'delete'):
            rebase_fork(r)
            base = 'topic'
        else:
            merge_spine(r)
        editor = 'cp "$1" seen; :'
        command = 'echo yes >>calls'
        if mode == 'noninteractive':
            args.remove('-i')
        elif mode == 'cousins':
            args[2] = '--rebase-merges=rebase-cousins'
        elif mode == 'short':
            r.setup('config', 'rebase.abbreviateCommands', 'true')
        elif mode == 'double':
            args.extend(['-x', 'echo first >>calls'])
        elif mode in ('fail', 'reschedule', 'abort'):
            command = 'test -f calls || { echo fail >calls; false; }'
            if mode == 'reschedule':
                args.append('--reschedule-failed-exec')
        elif mode == 'delete':
            editor += '; grep -v "^exec " "$1" >new && mv new "$1"; :'
            count = 0
        elif mode == 'amend':
            command = '"$TEST_GIT" commit -q --amend -m edited'
            r.env['TEST_GIT'] = str(r.git)
        elif mode == 'stop':
            command = 'echo break >.git/rebase-merge/git-rebase-todo'
        r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0000')
        before = r.setup('rev-parse', 'HEAD')
        yield step('rebase', *args, '--exec', command, base)
        directory = r.root/'.git/rebase-merge'
        if '-i' in args:
            rows = (r.root/'seen').read_bytes().split(b'# Rebase')[0].splitlines()
            picks = [i for i, row in enumerate(rows) if row.startswith((b'pick ', b'merge ', b'p ', b'm '))]
            commands = [i for i, row in enumerate(rows) if row.startswith((b'exec ', b'x '))]
            assert commands == [i+j for i in picks for j in ([1, 2] if mode == 'double' else [1])], rows
        if mode in ('fail', 'reschedule', 'abort', 'stop'):
            assert directory.exists()
            yield step('rebase', '--abort' if mode in ('abort', 'stop') else '--continue')
        assert not directory.exists() and not r.setup('for-each-ref', 'refs/rewritten')
        if mode in ('abort', 'stop'):
            assert r.setup('rev-parse', 'HEAD') == before
        if mode == 'amend':
            assert r.setup('log', '-1', '--format=%s').strip() == b'edited'
        if command == 'echo yes >>calls':
            calls = r.root/'calls'
            expected = b'first\nyes\n' if mode == 'double' else b'yes\n'
            assert (calls.read_bytes() if calls.exists() else b'') == expected*count
    return run


def rebase_empty_graph(r):
    divergence(r, False)
    before = r.setup('rev-parse', 'HEAD')
    yield step('rebase', '-ir', 'HEAD')
    assert r.setup('rev-parse', 'HEAD') == before


def rebase_move_cousin(r):
    divergence(r, False)
    r.setup('merge', '--no-ff', '-qm', 'join', 'topic')
    yield step('rebase', '--rebase-merges=rebase-cousins', 'HEAD^')
    assert r.setup('rev-parse', 'HEAD^2^') == r.setup('rev-parse', 'HEAD^')


def rebase_move_root(r):
    divergence(r, False)
    r.setup('switch', '--orphan', 'separate')
    r.write('separate', b'root\n')
    r.setup('add', 'separate')
    r.setup('commit', '-qm', 'root')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--allow-unrelated-histories', '-qm', 'join', 'separate')
    yield step('rebase', '--rebase-merges=rebase-cousins', 'HEAD^')
    assert r.setup('rev-parse', 'HEAD^2^') == r.setup('rev-parse', 'HEAD^')


def rebase_manual_commit(r):
    divergence(r, True)
    yield step('rebase', '-i', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho "$2" >"$1"\n').chmod(0o755)
    yield step('commit')
    assert r.setup('log', '-1', '--format=%s') == b'merge\n'
    yield step('rebase', '--continue')


def replay_previous(r):
    divergence(r, False)
    yield step('cherry-pick', '-')
    assert r.setup('log', '-1', '--format=%s') == b'topic\n'


def replay_rerere_override(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    yield step('cherry-pick', '--no-rerere-autoupdate', 'topic', 'topic^')
    assert b'allow-rerere-auto = false' in (r.root / '.git/sequencer/opts').read_bytes()
    yield step('cherry-pick', '--abort')


def rebase_rerere_override(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    yield step('rebase', '--apply', '--rerere-autoupdate', 'topic')
    assert (r.root / '.git/rebase-apply/rerere-autoupdate').read_bytes() == b't\n'
    yield step('rebase', '--abort')
    yield step('rebase', '--merge', '--no-rerere-autoupdate', 'topic')
    assert (r.root / '.git/rebase-merge/allow_rerere_autoupdate').read_bytes() == b'--no-rerere-autoupdate\n'
    yield step('rebase', '--skip')


def rebase_cousin(r, shared=False):
    divergence(r, False)
    r.setup('switch', '-qc', 'side', 'topic^')
    r.write('topic', b'conflicting\n')
    r.setup('add', 'topic')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    if shared:
        r.setup('reset', '--hard', 'HEAD^')
    else:
        r.setup('switch', '-q', 'topic')
        r.setup('rebase', '-q', 'main')
        r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-ff', '-qm', 'merge side', 'side')
    before = r.setup('rev-parse', 'HEAD')
    yield step('rebase', '-ir', '-Xtheirs', 'topic')
    if shared:
        assert r.setup('rev-parse', 'HEAD^2^') == r.setup('rev-parse', 'topic')
    else:
        assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'side')
    assert (r.root / 'topic').read_bytes() == b'conflicting\n'
    yield step('reset', '--hard', '@{1}')
    assert r.setup('rev-parse', 'HEAD') == before


def merge_sparse_template(r):
    from .sparse_index import merge_inside
    yield from merge_inside(r)
    r.write('inside/file', b'resolved\n')
    yield step('add', 'inside/file')
    yield step('merge', '--continue')
    draft = (r.root / '.git/COMMIT_EDITMSG').read_bytes()
    assert b'# You are in a sparse checkout with 50% of tracked files present.\n#\n# Changes to be committed:' in draft


def signature_inputs(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    for key in ('gpg.program', 'gpg.x509.program', 'gpg.ssh.program'):
        r.setup('config', key, './.git/provider')
    r.setup('config', 'gpg.ssh.allowedSignersFile', '.git/allowed')
    r.write('.git/allowed', b'')
    r.write('.git/provider', b'''#!/bin/sh
case "$2" in
find-principals) echo find >>.git/calls; echo test; exit;;
verify) echo ssh >>.git/calls; cat >/dev/null; echo 'Good "git" signature for test with ED25519 key SHA256:test'; exit;;
esac
name=$(tail -1)
echo "$name" >>.git/calls
echo '[GNUPG:] NEWSIG'
if test "$name" = bad; then echo '[GNUPG:] BADSIG ABC Test'; exit 1; fi
echo '[GNUPG:] GOODSIG ABC Test'
echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC'
echo '[GNUPG:] TRUST_FULLY 0 pgp'
echo fixture >&2
''').chmod(0o755)
    return r.root/'.git/calls'


def signature_object(r, name, armor=b'-----BEGIN PGP SIGNATURE-----', signer=None, tag=False, tree=None):
    ident = b'Test <test@example.org> 1700000000 +0000\n'
    if signer is None:
        signer = (b'tagger ' if tag else b'committer ') + ident
    head = r.setup('rev-parse', 'HEAD')
    if tag:
        raw = b'object '+head+b'type commit\ntag sample\n'+signer+b'\n'+name.encode()+b'\n'+armor+b'\n'
    else:
        key = b'gpgsig ' if r.algo == 'sha1' else b'gpgsig-sha256 '
        raw = (b'tree '+(tree or r.setup('rev-parse', 'HEAD^{tree}'))+b'parent '+head+b'author '+ident+signer+
               key+armor+b'\n\n'+name.encode()+b'\n')
    return r.setup('hash-object', '--literally', '-w', '-t', 'tag' if tag else 'commit', '--stdin', data=raw).strip().decode()


def verification_config(mode):
    def run(r):
        calls = signature_inputs(r)
        start = r.setup('rev-parse', 'HEAD')
        signed = signature_object(r, 'signed')
        tag = signature_object(r, 'tag', tag=True)
        r.setup('update-ref', 'refs/tags/signed', tag)
        r.setup('tag', '-am', 'plain', 'plain')
        r.setup('branch', 'side', signed)
        invalid = ['-c', 'gpg.minTrustLevel=invalid']
        if mode == 'unsigned':
            for args in (('verify-commit', '-v', 'HEAD'), ('verify-tag', '-v', 'plain'), ('tag', '-v', 'plain'),
                         ('merge', '--verify-signatures', 'HEAD'), ('merge', '--no-verify-signatures', 'side')):
                yield step(*invalid, *args)
            assert r.setup('rev-parse', 'HEAD').strip().decode() == signed and not calls.exists()
            return
        if mode == 'valid':
            # Providers are chosen by the signature, not the configured default signing format.
            r.setup('config', 'gpg.program', './absent')
            r.setup('config', 'gpg.openpgp.program', './.git/provider')
            flags = ['-c', 'gpg.format=ssh', '-c', 'gpg.minTrustLevel=ultimate', '-c', 'gpg.minTrustLevel=FuLLy']
            yield step(*flags, 'verify-commit', '-v', signed, signed)
            yield step(*flags, 'verify-tag', '--format=%(tag)', 'signed')
            yield step(*flags, 'merge', '--verify-signatures', 'side')
            assert calls.read_bytes() == b'signed\nsigned\ntag\nsigned\n'
            assert r.setup('rev-parse', 'HEAD').strip().decode() == signed
            return
        if mode == 'mixed':
            yield step(*invalid, 'verify-tag', '-v', 'plain', 'signed')
            yield step(*invalid, 'tag', '-v', 'plain', 'signed')
            yield step(*invalid, 'verify-commit', '-v', 'HEAD', signed)
            yield step(*invalid, 'verify-commit', '-v', signature_object(r, 'bad', b'junk'))
        elif mode == 'pull':
            yield step(*invalid, 'pull', '--verify-signatures', '.', 'side')
            assert (r.root/'.git/FETCH_HEAD').read_bytes().startswith(signed.encode()+b'\t')
        else:
            if mode == 'file':
                r.setup('config', '--add', 'gpg.format', 'SSH')
                r.setup('config', '--add', 'gpg.format', 'ssh')
                flags = []
            elif mode == 'trust':
                flags = [*invalid, '-c', 'gpg.minTrustLevel=fully']
            elif mode == 'format':
                flags = ['-c', 'gpg.format=OpenPGP', '-c', 'gpg.format=openpgp']
            elif mode == 'path':
                flags = ['-c', 'gpg.x509.program=~no-such-verifier-user/key', '-c', 'gpg.x509.program=unused']
            else:
                flags = ['-c', mode, '-c', mode+'=unused']
            for args in (('verify-commit', '-v', signed), ('verify-tag', '--raw', 'signed'),
                         ('tag', '-v', 'signed'), ('merge', '--verify-signatures', 'side')):
                yield step(*flags, *args)
        assert not calls.exists() and r.setup('rev-parse', 'HEAD') == start
        assert r.call(r.git, ['rev-parse', '-q', '--verify', 'ORIG_HEAD'])[0] == 1
    return run


def unavailable_verifier(mode):
    def run(r):
        calls = signature_inputs(r)
        signed = signature_object(r, 'signed')
        ssh = signature_object(r, 'ssh', b'-----BEGIN SSH SIGNATURE-----')
        r.setup('update-ref', 'refs/tags/signed', signature_object(r, 'tag', tag=True))
        second = signature_object(r, 'second', b'-----BEGIN SSH SIGNATURE-----', tag=True)
        r.setup('update-ref', 'refs/tags/second', second)
        r.write('locked', b'not executable\n').chmod(0o644)
        path = {'empty': '', 'missing': './missing', 'denied': './locked'}[mode]
        flags = ['-c', 'gpg.program='+path]
        for cmd in (('verify-tag', '-v'), ('tag', '-v'), ('verify-tag', '--format=%(tag)'),
                    ('tag', '-v', '--format=%(tag)'), ('verify-tag', '--raw')):
            yield step(*flags, *cmd, 'signed', 'second')
            assert calls.read_bytes() == b'find\nssh\n'
            calls.unlink()
        yield step(*flags, 'merge', '--verify-signatures', signed)
        assert r.call(r.git, ['rev-parse', '-q', '--verify', 'ORIG_HEAD'])[0] == 1
        yield step('-c', 'gpg.ssh.program='+path, 'verify-commit', '-v', ssh)
        assert not calls.exists()
        yield step(*flags, 'verify-commit', '-v', signed, ssh)
        assert calls.read_bytes() == b'find\nssh\n'
    return run


def ssh_verification(mode):
    def run(r):
        calls = signature_inputs(r)
        r.env.update(TZ='Asia/Tokyo', MODE=mode)
        if mode == 'revocation':
            r.setup('config', 'gpg.ssh.revocationFile', '.git/revoked')
            r.write('.git/revoked', b'')
        r.write('.git/provider', b'''#!/bin/sh
for arg; do
    case "$arg" in /*) arg=TEMP;; esac
    printf '%s|' "$arg" >>.git/calls
done
echo >>.git/calls
case "$2" in
find-principals)
    case "$MODE" in
    usage) echo 'usage: example' >&2; exit 1;;
    empty) exit 0;;
    crlf) printf '\\r\\np\\r\\n';;
    multi) printf 'other\\np\\n';;
    *) echo p;;
    esac;;
verify) cat >/dev/null; test "$8" = p || exit 1; echo 'Good "git" signature for p with ED25519 key SHA256:test';;
check-novalidate) cat >/dev/null; echo untrusted;;
esac
''').chmod(0o755)
        signer = b'committer Example <t> 0 +0000\n' if mode == 'zero' else None
        oid = signature_object(r, 'ssh', b'-----BEGIN SSH SIGNATURE-----', signer)
        yield step('verify-commit', '--raw', oid)
        option = '' if mode == 'zero' else '-Overify-time=20231115071320'
        expected = [f'-Y|find-principals|-f|.git/allowed|-s|TEMP|{option}|']
        if mode == 'empty':
            expected.append(f'-Y|check-novalidate|-n|git|-s|TEMP|{option}|')
        elif mode != 'usage':
            for name in (['other', 'p'] if mode == 'multi' else ['p']):
                suffix = '-r|.git/revoked|' if mode == 'revocation' else ''
                expected.append(f'-Y|verify|-n|git|-f|.git/allowed|-I|{name}|-s|TEMP|{option}|{suffix}')
        assert calls.read_bytes() == ('\n'.join(expected)+'\n').encode()
    return run


def verify_armor(mode):
    def run(r):
        calls = signature_inputs(r)
        marker = {'unknown': b'unknown', 'empty': b'', 'late': b'junk\n -----BEGIN PGP SIGNATURE-----',
                  'indented': b' -----BEGIN PGP SIGNATURE-----', 'ssh': b'-----BEGIN SSH SIGNATURE-----',
                  'message': b'-----BEGIN PGP MESSAGE-----', 'x509': b'-----BEGIN SIGNED MESSAGE-----',
                  'suffix': b'-----BEGIN PGP SIGNATURE-----suffix'}[mode]
        obj = signature_object(r, 'signed', marker)
        start = r.setup('rev-parse', 'HEAD')
        if mode in ('unknown', 'empty', 'late', 'indented'):
            good = signature_object(r, 'later')
            for args in (('verify-commit', '-v', obj, good), ('verify-commit', '--raw', obj),
                         ('merge', '--verify-signatures', '--ff-only', obj)):
                yield step(*args)
                assert not calls.exists() and r.setup('rev-parse', 'HEAD') == start
            yield step('verify-commit', good)
            assert calls.read_bytes() == b'later\n'
        else:
            expected = b'find\nssh\n' if mode == 'ssh' else b'signed\n'
            yield step('verify-commit', '-v', obj)
            assert calls.read_bytes() == expected
            yield step('merge', '--verify-signatures', '--ff-only', obj)
            assert calls.read_bytes() == expected*2 and r.setup('rev-parse', 'HEAD').strip().decode() == obj
    return run


def verify_replacement(mode):
    def run(r):
        calls = signature_inputs(r)
        start = r.setup('rev-parse', 'HEAD')
        original = signature_object(r, 'bad' if mode == 'good' else 'one')
        r.write('tracked', b'replacement\n')
        r.setup('add', 'tracked')
        tree = r.setup('write-tree')
        r.setup('reset', '-q', '--hard', 'HEAD')
        if mode == 'unsigned':
            replacement = r.setup('commit-tree', tree.strip().decode(), '-p', 'HEAD', '-m', 'unsigned').strip().decode()
        else:
            replacement = signature_object(r, 'bad' if mode in ('bad', 'disabled') else 'two', tree=tree)
        r.setup('replace', original, replacement)
        r.setup('branch', 'incoming', original)
        args = ['-c', 'core.useReplaceRefs=false'] if mode == 'disabled' else []
        heads = ['incoming']
        if mode == 'group':
            r.setup('branch', 'other', signature_object(r, 'three'))
            heads.append('other')
        elif mode in ('unborn', 'pull'):
            r.setup('switch', '-q', '--orphan', 'empty')
        elif mode == 'chain':
            r.setup('replace', replacement, signature_object(r, 'last', tree=tree))
        if mode == 'pull':
            yield step('pull', '--verify-signatures', '.', 'incoming')
        else:
            yield step(*args, 'merge', '--verify-signatures', '--no-edit', *heads)
        if mode == 'unsigned':
            assert not calls.exists()
        else:
            expected = {'bad': b'bad\n', 'disabled': b'one\n', 'group': b'two\nthree\n', 'chain': b'last\n'}
            assert calls.read_bytes() == expected.get(mode, b'two\n')
        if mode in ('bad', 'unsigned'):
            assert r.setup('rev-parse', 'HEAD') == start
        elif mode == 'group':
            assert r.setup('log', '-1', '--format=%P').split() == r.setup('rev-parse', *heads).split()
        else:
            assert r.setup('rev-parse', 'HEAD').strip().decode() == original
        if mode in ('bad', 'unsigned', 'disabled'):
            assert not (r.root/'tracked').exists() and not r.setup('ls-files')
        else:
            assert (r.root/'tracked').read_bytes() == b'replacement\n' and r.setup('write-tree') == tree
    return run


def verify_merge_heads(mode):
    def run(r):
        calls = signature_inputs(r)
        start = r.setup('rev-parse', 'HEAD')
        opts = {'quiet': ['-q'], 'ours': ['-s', 'ours'], 'ort': ['-s', 'ort'], 'pending': ['--no-commit'],
                'ff': ['--ff-only'], 'ff-bad': ['--ff-only']}.get(mode, [])
        heads = {'first': 'bad one', 'second': 'one bad', 'last': 'one two bad', 'ff-bad': 'one bad',
                 'unknown': 'unknown one', 'later': 'one unknown', 'reverse': 'three two one',
                 'duplicate': 'one two one', 'reduced': 'main one main two'}.get(mode, 'one two').split()
        for name in dict.fromkeys(heads):
            if name != 'main':
                oid = signature_object(r, name, b'unknown') if name == 'unknown' else signature_object(r, name)
                r.setup('branch', name, oid)
        yield step('merge', '--verify-signatures', '--no-edit', *opts, *heads)
        expected = {'first': 'bad', 'second': 'one bad', 'last': 'one two bad', 'ff-bad': 'one bad',
                    'unknown': '', 'later': 'one', 'reverse': 'three two one'}.get(mode, 'one two')
        if expected:
            assert calls.read_text().splitlines() == expected.split()
        else:
            assert not calls.exists()
        if 'bad' in heads or 'unknown' in heads:
            assert r.setup('rev-parse', 'HEAD') == start
            assert not (r.root/'.git/MERGE_HEAD').exists()
            assert r.call(r.git, ['rev-parse', '-q', '--verify', 'ORIG_HEAD'])[0] == 1
        elif mode == 'pending':
            yield step('merge', '--abort')
            assert r.setup('rev-parse', 'HEAD') == start
        elif mode not in ('ff', 'ort'):
            parents = ([start.strip()] if mode == 'ours' else []) + r.setup('rev-parse', *expected.split()).split()
            assert r.setup('log', '-1', '--format=%P').split() == parents
    return run


def merge_reduced_heads(r):
    divergence(r, False)
    yield step('merge', '--no-edit', 'main', 'topic')
    assert len(r.setup('rev-list', '--parents', '-1', 'HEAD').split()) == 3
    yield step('merge', 'main', 'topic')
    r.setup('branch', 'left', 'HEAD^')
    r.setup('reset', '--hard', 'topic^')
    yield step('merge', '--no-edit', 'left', 'topic')
    assert r.setup('log', '-1', '--format=%P') == r.setup('rev-parse', 'left', 'topic').replace(b'\n', b' ', 1)


def merge_octopus_progress(r):
    divergence(r, False)
    r.setup('switch', '-qc', 'other', 'topic^')
    r.write('other', b'other\n')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'other')
    r.setup('switch', '-q', 'main')
    yield step('merge', '-q', 'topic', 'other')
    assert len(r.setup('rev-list', '--parents', '-1', 'HEAD').split()) == 4


def octopus_crisscross(mode):
    def run(r):
        def record(path, message):
            r.write(path, message.encode() + b'\n')
            r.setup('add', path)
            r.setup('commit', '-qm', message)
        record('root', 'root')
        r.setup('tag', 'base')
        record('left', 'A')
        r.setup('branch', 'a')
        r.setup('switch', '-qc', 'side', 'base')
        record('right', 'B')
        r.setup('branch', 'b')
        r.setup('merge', '--no-edit', 'a')
        record('right', 'side')
        r.setup('switch', '-q', 'main')
        r.setup('merge', '--no-edit', 'b')
        record('left', 'main')
        r.setup('switch', '-qc', 'third', 'base')
        record('extra', 'third')
        r.setup('switch', '-q', 'main')
        assert len(r.setup('merge-base', '--all', 'main', 'side').split()) == 2
        before = r.setup('rev-parse', 'HEAD')
        options = {'stop': ('--no-ff', '--no-commit'), 'squash': ('--squash',), 'only': ('--ff-only',)}
        if mode == 'pull':
            yield step('pull', '--no-rebase', '--no-edit', '.', 'side', 'third')
        else:
            yield step('merge', '-m', 'join', *options.get(mode, ()), 'side', 'third', 'base')
        if mode == 'only':
            assert r.setup('rev-parse', 'HEAD') == before and not r.setup('status', '--porcelain')
            return
        assert r.setup('show', ':left') == b'main\n' and r.setup('show', ':right') == b'side\n'
        assert r.setup('show', ':extra') == b'third\n'
        if mode in ('stop', 'squash'):
            assert r.setup('rev-parse', 'HEAD') == before
            assert (r.root/'.git/MERGE_HEAD').exists() == (mode == 'stop')
        else:
            assert r.setup('rev-parse', 'HEAD^2', 'HEAD^3') == r.setup('rev-parse', 'side', 'third')
    return run


def revert_to_empty(r):
    for name in ('one', 'two'):
        r.write(name, b'x\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
    yield step('revert', '--no-edit', 'HEAD', 'HEAD~')
    assert not r.setup('ls-tree', 'HEAD')
    r.setup('fsck', '--full', '--strict')


def am_stale_next(r):
    r.write('second', b'base\n')
    r.setup('add', 'second')
    r.setup('commit', '-qm', 'base')
    r.write('first', b'resolved\n')
    r.setup('add', 'first')
    r.setup('commit', '-qm', 'first')
    r.write('second', b'incoming\n')
    r.setup('commit', '-qam', 'second')
    letters = r.setup('format-patch', '--stdout', '-2')
    r.setup('reset', '--hard', 'HEAD~2')
    r.write('second', b'local\n')
    r.setup('commit', '-qam', 'local')
    # Stop with the first mail staged but HEAD not yet published.
    hook = r.write('.git/hooks/pre-applypatch', b'#!/bin/sh\nexit 1\n')
    hook.chmod(0o755)
    assert r.call(r.git, ('am', '-3'), letters)[0] == 1
    hook.unlink()
    (r.root / 'second').unlink()
    r.write('second', b'local\n')
    yield step('am', '--continue')
    assert r.setup('show', 'HEAD:first') == b'resolved\n'
    assert r.setup('show', ':3:second') == b'incoming\n'


def octopus_pending(mode):
    def run(r):
        next(merge_octopus_progress(r))
        target = 'other'
        if mode in ('later', 'no-ff'):
            target = 'later'
            r.setup('switch', '-qc', target)
            r.write('extra', b'extra\n')
            r.setup('add', 'extra')
            r.setup('commit', '-qm', 'descendant')
            r.setup('switch', '-q', 'main')
        before = r.setup('rev-parse', 'HEAD').strip()
        yield step('merge', '--no-commit', *(['--no-ff'] if mode == 'no-ff' else []), 'topic', target)
        parents = r.setup('rev-parse', 'topic', target).split()
        assert (r.root / '.git/MERGE_HEAD').read_bytes().splitlines() == parents
        yield step('commit', '-m', 'joined') if mode == 'commit' else step('merge', '--continue')
        assert r.setup('rev-list', '--parents', '-1', 'HEAD').split()[1:] == ([] if mode == 'later' else [before]) + parents
    return run


def octopus_add_add(r):
    next(merge_octopus_progress(r))
    for branch, text in [('main', 'ours'), ('other', 'theirs')]:
        r.setup('switch', '-q', branch)
        r.write('shared', text.encode() + b'\n')
        r.setup('add', 'shared')
        r.setup('commit', '-qm', text)
    r.setup('switch', '-q', 'main')
    yield step('merge', '--no-edit', 'topic', 'other')
    assert r.setup('show', ':2:shared') == b'ours\n' and r.setup('show', ':3:shared') == b'theirs\n'
    r.write('shared', b'both\n')
    yield step('add', 'shared')
    yield step('merge', '--continue')
    assert r.setup('rev-parse', 'HEAD^2', 'HEAD^3') == r.setup('rev-parse', 'topic', 'other')


def octopus_content(mode):
    def run(r):
        data = b'one\n2\n3\n4\n5\n6\n7\n8\nend\n'
        def record(path, body, subject):
            r.write(path, body)
            r.setup('add', path)
            r.setup('commit', '-qm', subject)
        record('file', data, 'base')
        r.setup('branch', 'base')
        record('file', data.replace(b'one', b'first'), 'main')
        r.setup('switch', '-qc', 'topic', 'base')
        record('topic', b'topic\n', 'topic')
        r.setup('switch', '-qc', 'other', 'base')
        record('file', data.replace(b'end', b'last') if mode == 'auto' else b'other\n', 'other')
        r.setup('switch', '-q', 'main')
        if mode == 'resolve':
            interrupted(r, 'merge', 'topic', 'other')
            r.write('file', b'resolved\n')
            yield step('add', 'file')
            yield step('merge', '--continue')
            assert len(r.setup('rev-list', '--parents', '-1', 'HEAD').split()) == 4
        elif mode == 'early':
            yield step('merge', '--no-edit', 'other', 'topic')
            assert not (r.root / '.git/MERGE_HEAD').exists() and not r.setup('status', '--porcelain')
        else:
            yield step('merge', '--no-edit', 'topic', 'other')
            assert r.setup('ls-files', '--resolve-undo') and r.setup('show', 'HEAD:file') == data.replace(b'one', b'first').replace(b'end', b'last')
    return run


def octopus_paths(spec, options=()):
    """Each head is a list of (path, body); a body of None removes the path."""
    def run(r):
        base, *heads = spec
        def commit(rows, subject):
            for path, body in rows:
                if body is None:
                    r.setup('rm', '-qr', path)
                    continue
                # A file and a directory of one name replace each other.
                for parent in list(Path(path).parents)[:-1]:
                    if (r.root / parent).is_file():
                        r.setup('rm', '-q', str(parent))
                if (r.root / path).is_dir():
                    r.setup('rm', '-qr', path)
                if body.startswith(b'-> '):
                    (r.root / path).unlink(missing_ok=True)
                    (r.root / path).symlink_to(body[3:].decode())
                elif body == b'mode +x':
                    r.setup('update-index', '--chmod=+x', path)
                    (r.root / path).chmod(0o755)
                    continue
                else:
                    (r.root / path).parent.mkdir(parents=True, exist_ok=True)
                    r.write(path, body)
                r.setup('add', path)
            r.setup('commit', '-qm', subject, '--allow-empty')
        commit(base + [('keep', b'keep\n')], 'base')
        r.setup('branch', 'root')
        for number, rows in enumerate(heads[1:], 1):
            r.setup('switch', '-qc', f'h{number}', 'root')
            commit(rows, f'h{number}')
        r.setup('switch', '-q', 'main')
        commit(heads[0] + [('ours', b'ours\n')], 'ours')
        yield step('merge', '--no-edit', *options, *(f'h{n}' for n in range(1, len(heads))))
        yield step('status', '--porcelain')
    return run


def octopus_later_change(r):
    next(merge_octopus_progress(r))
    r.setup('switch', '-qc', 'later', 'topic')
    (r.root / 'sub/deep').mkdir(parents=True)
    r.write('sub/deep/new', b'1\n2\n3\n4\n5\n')
    r.setup('add', 'sub')
    r.setup('commit', '-qm', 'add')
    r.setup('switch', '-qc', 'last', 'later')
    r.write('sub/deep/new', b'1\n2\n3\n4\nfive\n')
    r.setup('commit', '-qam', 'change')
    r.setup('switch', '-q', 'later')
    r.write('sub/deep/new', b'one\n2\n3\n4\n5\n')
    r.setup('commit', '-qam', 'other change')
    r.setup('switch', '-q', 'main')
    yield step('merge', '--no-edit', 'later', 'last')


def octopus_many_bases(r):
    r.write('file', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip()
    bases = [r.setup('commit-tree', '-p', 'HEAD', '-m', f'b{n}', tree).strip() for n in range(7)]
    parents = [part for base in bases for part in (b'-p', base)]
    for name in ('main', 'one', 'two'):
        tip = r.setup('commit-tree', *parents, '-m', name, tree).strip()
        r.setup('update-ref', 'refs/heads/' + name, tip)
    yield step('merge', '--no-edit', 'one', 'two')


def octopus_strategies(configured, args):
    def run(r):
        next(merge_octopus_progress(r))
        if configured:
            r.setup('config', 'pull.octopus', configured)
        yield step('merge', '--no-edit', *args, 'topic', 'other')
    return run


def octopus_signed_tags(options):
    def run(r):
        signature_inputs(r)
        for name in ('one', 'two', 'three'):
            r.setup('switch', '-qc', name + '-side', 'main')
            r.write(name, name.encode() + b'\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)
            if name == 'three':
                r.setup('tag', '-am', 'plain message', name)
            else:
                r.setup('update-ref', 'refs/tags/' + name, signature_object(r, name, tag=True))
            r.setup('switch', '-q', 'main')
        r.write('ours', b'ours\n')
        r.setup('add', 'ours')
        r.setup('commit', '-qm', 'ours')
        yield step('merge', '--no-edit', *options, 'one', 'two', 'three')
        yield step('cat-file', 'commit', 'HEAD')
    return run


def rebase_failed_editor(verb):
    def run(r):
        divergence(r, False)
        r.write('q', b'q\n')
        r.setup('add', 'q')
        r.setup('commit', '-qm', 'q')
        r.env['GIT_SEQUENCE_EDITOR'] = 'sed "2s/^pick/' + verb + '/" "$1" >tmp && mv tmp "$1"; :'
        r.env['GIT_EDITOR'] = 'false'
        yield step('rebase', '-i', 'HEAD~2')
        assert (r.root / '.git/rebase-merge/stopped-sha').read_bytes() == r.setup('rev-parse', 'REBASE_HEAD')
        yield step('status')
        r.env['GIT_EDITOR'] = ':'
        yield step('rebase', '--continue')
    return run


def rebase_merge_status(r):
    next(reschedule_merge(r))
    interrupted(r, 'rebase', '-i', 'D', 'D')
    yield step('status')


def rebase_force_base(root):
    def run(r):
        divergence(r, False)
        if root:
            yield step('rebase', '--root', '--force-rebase', '--stat')
        else:
            yield step('rebase', '--keep-base', '--signoff', 'topic')
    return run


def merge_tags(r):
    next(merge_octopus_progress(r))
    r.setup('tag', '-am', 'first message', 'one', 'topic')
    r.setup('tag', '-am', 'second message', 'two', 'other')
    yield step('merge', '--no-edit', 'one', 'two')
    assert r.setup('rev-parse', 'HEAD^2', 'HEAD^3') == r.setup('rev-parse', 'topic', 'other')
    assert b'second message' in r.setup('log', '-1', '--format=%B')


def merge_fetch_group(r):
    divergence(r, False)
    r.write('.git/FETCH_HEAD', b''.join(r.setup('rev-parse', name).strip() + b"\t\tbranch '" + name.encode() + b"' of .\n" for name in ('topic', 'topic', 'main')))
    yield step('merge', '--no-edit', 'FETCH_HEAD')
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')


def merge_detached(action):
    def run(r):
        divergence(r, False)
        r.setup('switch', '-q', '--detach', 'main')
        yield step('merge', '--no-commit', '--no-ff', 'topic')
        yield step('merge', '--' + action)
        assert not (r.root / '.git/MERGE_HEAD').exists()
        assert r.setup('rev-parse', 'HEAD' if action == 'abort' else 'HEAD^') == r.setup('rev-parse', 'main')
        assert r.call(r.git, ('symbolic-ref', '-q', 'HEAD'))[0] == 1
    return run


def merge_fetch_remotes(r):
    next(merge_octopus_progress(r))
    topic, other = (r.setup('rev-parse', ref).strip() for ref in ('topic', 'other'))
    r.write('.git/FETCH_HEAD', topic + b"\t\tbranch 'topic' of east\n" + other + b"\t\tbranch 'other' of west\n" +
            topic + b"\t\tbranch 'alias' of east\n")
    yield step('merge', '--no-edit', 'FETCH_HEAD')
    assert r.setup('log', '-1', '--format=%s') == b"Merge branches 'topic' and 'alias' of east; branch 'other' of west\n"


def merge_remote_tracking(r):
    next(merge_octopus_progress(r))
    r.setup('update-ref', 'refs/remotes/east/topic', 'topic')
    r.setup('update-ref', 'refs/remotes/west/other', 'other')
    yield step('merge', '--no-edit', 'east/topic', 'west/other')
    assert r.setup('log', '-1', '--format=%s') == b"Merge remote-tracking branches 'east/topic' and 'west/other'\n"


def merge_fetch_octopus(r):
    next(merge_octopus_progress(r))
    r.write('.git/FETCH_HEAD', b''.join(r.setup('rev-parse', name).strip() + b"\t\tbranch '" + name.encode() + b"' of .\n" for name in ('topic', 'other')))
    yield step('merge', '--no-edit', 'FETCH_HEAD')
    assert r.setup('rev-parse', 'HEAD^2', 'HEAD^3') == r.setup('rev-parse', 'topic', 'other')


def merge_builtin(method):
    def run(r):
        next(merge_octopus_progress(r))
        extra = ['other'] if method == 'ours' else []
        yield step('merge', '--no-edit', '-s', method, 'topic', *extra)
        assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')
    return run


def merge_verbatim(r):
    divergence(r, False)
    r.write('body', b'\n# text\n\n')
    yield step('merge', '--cleanup=verbatim', '-F', 'body', 'topic')
    assert r.setup('cat-file', 'commit', 'HEAD').endswith(b'\n# text\n\n')


def am_original_before_counters(r):
    divergence(r, False)
    mail = r.setup('format-patch', '--stdout', '-1', 'topic')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
if test "$1" = prepared && grep -q ' ORIG_HEAD$'; then
    if test -e .git/rebase-apply/next || test -e .git/rebase-apply/last; then
        echo live
    else
        echo setup
    fi >observed
fi
exit 0
''').chmod(0o755)
    yield step('am', data=mail)
    assert (r.root / 'observed').read_bytes() == b'setup\n'


def interrupted_setup(r):
    divergence(r, False)
    for command in ('--abort', '--quit'):
        r.write('.git/rebase-apply/0001', b'mail\n')
        r.write('.git/rebase-apply/0002', b'second\n')
        r.write('.git/rebase-apply/0003', b'third\n')
        r.write('.git/rebase-apply/applying', b'')
        yield step('am', command)
        assert not (r.root / '.git/rebase-apply').exists()
    r.write('.git/rebase-merge/head-name', b'refs/heads/main\n')
    yield step('rebase', '--continue')
    yield step('rebase', '--abort')
    yield step('rebase', '--quit')


def rebase_unmerged(r):
    divergence(r, True)
    interrupted(r, 'merge', 'topic')
    before = r.state()
    yield step('rebase', 'topic')
    assert r.state() == before


def interrupted_header(orig, action):
    def run(r):
        import os
        divergence(r, True)
        head = r.setup('rev-parse', 'HEAD')
        r.write('.git/rebase-merge/head-name', b'refs/heads/main\n')
        if orig:
            r.write('.git/rebase-merge/orig-head', head)
        os.utime(r.root / 'file', (1700000000, 1700000000))
        yield step('rebase', action)
        assert r.setup('rev-parse', 'HEAD') == head and (r.root / 'file').read_bytes() == b'main\n'
        assert not (r.root / '.git/rebase-merge/onto').exists()
        yield step('rebase', '--quit')
    return run


def interrupted_todo(r):
    divergence(r, True)
    original = r.setup('rev-parse', 'HEAD')
    r.setup('switch', '-q', '--detach', 'topic')
    for name, data in [('head-name', b'refs/heads/main\n'), ('onto', r.setup('rev-parse', 'HEAD')),
                       ('orig-head', original), ('git-rebase-todo', b''), ('end', b'1\n'), ('interactive', b'')]:
        r.write('.git/rebase-merge/' + name, data)
    yield step('rebase', '--continue')
    assert r.setup('rev-parse', 'main') == original
    assert (r.root / '.git/rebase-merge').is_dir()
    yield step('rebase', '--abort')


def interrupted_author(r):
    divergence(r, True)
    assert r.call(r.git, ('am', '-3'), r.setup('format-patch', '--stdout', '-1', 'topic'))[0] == 128
    r.write('.git/rebase-apply/author-script', b'')
    yield step('am', '--quit')
    assert (r.root / '.git/rebase-apply').is_dir()


def rebase_observed_noop(r, racy=True):
    divergence(r, False)
    rebase_index_time(r, racy)
    for hook in ('post-index-change', 'reference-transaction', 'pre-rebase'):
        r.write('.git/hooks/' + hook, b'#!/bin/sh\necho "${0##*/} $*" >>events\nif test "$1" = prepared; then cut -d" " -f3 >>events; fi\n').chmod(0o755)
    yield step('rebase', 'HEAD')
    events = (r.root / 'events').read_bytes()
    assert events.startswith(b'post-index-change 0 0\n') == racy
    assert b'pre-rebase' not in events and b'REBASE_HEAD\n' in events and b'AUTO_MERGE\n' in events


def rebase_saved_veto(r):
    divergence(r, False)
    r.write('file', b'dirty\n')
    r.write('.git/hooks/pre-rebase', b'#!/bin/sh\ncat file >seen\nexit 1\n').chmod(0o755)
    yield step('rebase', '--autostash', 'topic')
    assert (r.root / 'seen').read_bytes() == b'main\n'
    assert (r.root / 'file').read_bytes() == b'dirty\n'
    assert not (r.root / '.git/rebase-merge').exists()


def rebase_saved_other_veto(r):
    divergence(r, False)
    r.write('file', b'private edit\n')
    r.write('.git/hooks/pre-rebase', b'#!/bin/sh\ncat file >seen\nexit 1\n').chmod(0o755)
    yield step('rebase', '--apply', '--autostash', 'main', 'topic')
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert (r.root/'seen').read_bytes() == b'main\n'
    assert (r.root/'file').read_bytes() == b'private edit\n'
    assert not list((r.root/'.git').glob('rebase-*'))


def rebase_saved_forward(r):
    divergence(r, False)
    r.setup('reset', '--hard', 'main^')
    r.write('file', b'private edit\n')
    yield step('rebase', '--apply', '--autostash', 'topic')
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert r.setup('rev-parse', 'main') == r.setup('rev-parse', 'topic')
    assert (r.root/'file').read_bytes() == b'private edit\n'
    assert not list((r.root/'.git').glob('rebase-*'))


def replay_unborn(r):
    divergence(r, False)
    r.setup('switch', '--orphan', 'empty')
    assert r.call(r.git, ('cherry-pick', 'main'))[0] == 1
    yield step('cherry-pick', '--abort')
    assert r.setup('rev-parse', '--verify', 'CHERRY_PICK_HEAD') == r.setup('rev-parse', 'main')
    yield step('cherry-pick', '--skip')
    assert not r.setup('ls-files') and not (r.root / 'file').exists()


RESET_ROWS = {
    'external': 'reset topic', 'full': 'reset refs/heads/topic # external', 'tag': 'reset v1',
    'parent': 'reset topic^', 'double': 'reset topic\nreset extra', 'same': 'reset main',
    'head': 'pick extra\nreset HEAD', 'after-pick': 'pick extra\nreset topic',
    'onto': 'label onto\npick extra\nreset onto', 'saved': 'pick topic\nlabel saved\npick extra\nreset saved',
    'abbrev': 'l onto\np extra\nt onto', 'before': 'break\nreset topic', 'after': 'reset topic\nbreak',
    'stop': 'label onto\npick extra\nreset onto\nbreak', 'resume': 'label onto\npick extra\nbreak\nreset onto',
    'abort': 'pick extra\nbreak\nreset topic', 'exec': 'reset topic\nexec echo yes >calls',
    'stash': 'reset topic', 'stash-clean': 'pick topic\nlabel saved\npick extra\nreset saved',
    'obstruction': 'reset topic', 'late': 'exec echo peer >topic\nreset topic',
    'alias': 'label onto\nreset topic\nlabel side\nreset onto\nreset side',
    'alias-pick': 'label onto\nreset topic\nlabel side\nreset onto\nreset side\npick extra',
    'alias-resume': 'label onto\nreset topic\nlabel side\nreset onto\nbreak\nreset side\npick extra',
    'alias-double': 'reset topic\nlabel one\nreset one\nlabel two\nreset extra\nreset two\npick extra',
    'alias-base': 'label onto\nreset topic\nlabel side\nbreak\nreset onto\npick extra',
    'alias-shadow': 'label topic\nreset extra\nreset topic',
}


def reset_program(r, program):
    divergence(r, False)
    r.setup('tag', '-a', 'v1', '-m', 'v', 'topic')
    r.setup('switch', '-qc', 'extra', 'topic^')
    r.write('extra', b'added\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'extra')
    r.setup('switch', '-q', 'main')
    r.env.update(GIT_SEQUENCE_EDITOR='printf "%s\\n" "$PROGRAM" >"$1"; :', PROGRAM=program,
                 GIT_COMMITTER_DATE='1700001000 +0000')


def final_reset(mode):
    def run(r):
        program = RESET_ROWS[mode]
        reset_program(r, program)
        args = ['rebase', '-ir', 'HEAD']
        if mode in ('stash', 'stash-clean'):
            r.write('file', b'dirty\n')
            args.insert(1, '--autostash')
        if mode == 'obstruction':
            r.write('topic', b'peer\n')
        before = r.setup('rev-parse', 'HEAD')
        yield step(*args)
        directory = r.root/'.git/rebase-merge'
        if mode in ('obstruction', 'late'):
            assert (r.root/'topic').read_bytes() == b'peer\n'
            assert (directory/'git-rebase-todo').read_bytes().startswith(b'reset topic\n')
            yield step('rebase', '--abort')
            assert (r.root/'topic').read_bytes() == b'peer\n'
        elif 'break' in program:
            assert directory.is_dir()
            yield step('rebase', '--abort' if mode == 'abort' else '--continue')
        assert not directory.exists() and not r.setup('for-each-ref', 'refs/rewritten')
        if mode in ('alias-pick', 'alias-resume', 'alias-double'):
            assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
            assert r.setup('ls-tree', '--name-only', 'HEAD').splitlines() == [b'extra', b'file', b'topic']
        elif mode in ('alias-base', 'head', 'saved', 'stash-clean'):
            assert r.setup('rev-parse', 'HEAD^') == before
        elif mode in ('onto', 'abbrev', 'same', 'stop', 'resume', 'abort', 'obstruction', 'late', 'alias-shadow'):
            assert r.setup('rev-parse', 'HEAD') == before
        else:
            target = {'parent': 'topic^', 'double': 'extra'}.get(mode, 'topic')
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', target)
        if mode == 'stash-clean':
            assert (r.root/'file').read_bytes() == b'dirty\n'
    return run


def resolution_reset(mode):
    def run(r):
        rows = {
            'onto': 'reset onto', 'external': 'reset topic', 'original': 'reset main',
            'alias': 'reset topic\nlabel side\nreset onto\nreset side',
            'second': 'pick extra\nreset onto', 'linear': 'label resolved\nreset resolved',
        }[mode]
        reset_program(r, 'label onto\npick conflict\n'+rows+'\npick extra')
        r.setup('switch', '-qc', 'conflict', 'topic^')
        r.write('file', b'conflict\n')
        r.setup('commit', '-qam', 'conflict')
        r.setup('switch', '-q', 'main')
        r.env['GIT_EDITOR'] = ':'
        before = r.setup('rev-parse', 'main')
        yield step('rebase', '-ir', 'HEAD')
        assert r.setup('ls-files', '-u')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        yield step('rebase', '--continue')
        assert not (r.root/'.git/rebase-merge').exists()
        assert not r.setup('for-each-ref', 'refs/rewritten')
        if mode == 'linear':
            assert r.setup('show', 'HEAD^:file') == b'resolved\n'
        elif mode in ('external', 'alias'):
            assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
        else:
            assert r.setup('rev-parse', 'HEAD^') == before
        assert r.setup('diff-tree', '--no-commit-id', '--name-only', '-r', 'HEAD') == b'extra\n'
    return run


def rebase_external_reset(r):
    divergence(r, False)
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo reset refs/heads/topic >"$1"; echo pick $(git rev-parse main) >>"$1"; :'
    yield step('rebase', '-ir', 'HEAD^')
    assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')


def merge_spine(r):
    divergence(r, False)
    r.setup('branch', 'start')
    r.setup('merge', '-qm', 'first', 'topic')
    r.setup('switch', '-qc', 'other', 'topic^')
    r.write('next', b'next\n')
    r.setup('add', 'next')
    r.setup('commit', '-qm', 'other')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '-qm', 'second', 'other')


def rebase_merge_spine(r):
    merge_spine(r)
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo merge -c main^ topic >"$1"; echo merge -c main other >>"$1"; :'
    r.env['GIT_EDITOR'] = 'echo edited >>"$1"; :'
    yield step('rebase', '-i', '-r', 'start')
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'other')
    assert r.setup('log', '--first-parent', '-2', '--format=%B').count(b'edited') == 2


def graph_reword(mode):
    def run(r):
        merge_spine(r)
        args = ['rebase', '-ir', 'start']
        if mode in ('root', 'root-side', 'branch-point'):
            args[-1] = '--root'
            r.setup('mktree', data=b'')
        if mode in ('force', 'hook', 'force-side', 'forced-tail'):
            args.append('-f')
        if mode in ('tail', 'forced-tail'):
            r.write('last', b'last\n')
            r.setup('add', 'last')
            r.setup('commit', '-qm', 'last')
        if mode == 'signed':
            args.append('--signoff')
        if mode in ('update', 'side-update'):
            r.setup('branch', 'middle', 'HEAD^')
            args.append('--update-refs')
        if mode == 'hook':
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho hook >>"$1"\n').chmod(0o755)
        if mode == 'exec':
            args += ['-x', 'echo ran >>.git/calls']
        script = '/first/s/^merge -C/merge -c/'
        if mode in ('both', 'pause', 'abort'):
            script = 's/^merge -C/merge -c/'
        if mode in ('side', 'hook', 'force-side', 'side-update', 'side-pause', 'side-abort', 'side-same'):
            script = 's/^pick /reword /'
        if mode in ('one-side', 'root-side', 'short', 'custom', 'stage'):
            script = '/topic/s/^pick /reword /'
        if mode == 'branch-point':
            script = '/base/s/^pick /reword /'
        if mode == 'short':
            r.setup('config', 'rebase.abbreviateCommands', 'true')
            script = '/topic/s/^p /r /'
        if mode == 'custom':
            r.setup('config', 'core.commentString', '//')
        if mode == 'stage':
            r.env['TEST_GIT'] = str(r.git)
            r.write('.git/hooks/pre-commit', b'#!/bin/sh\necho staged >topic && "$TEST_GIT" add topic\n').chmod(0o755)
        editor = f'sed "{script}" "$1" >new && mv new "$1"; :'
        paused = mode.endswith(('pause', 'abort'))
        if paused:
            verb = 'reword' if mode.startswith('side') else 'merge'
            editor += f'''; awk '{{print}} /^{verb}/ && ++n==1 {{print "break"}}' "$1" >new && mv new "$1"; :'''
        r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_EDITOR='echo edited >>"$1"; :')
        if mode not in ('same', 'side-same'):
            r.env['GIT_COMMITTER_DATE'] = '1700001000 +0000'
        if mode in ('noop', 'same', 'side-same'):
            r.env['GIT_EDITOR'] = ':'
        old = r.setup('rev-parse', 'HEAD')
        yield step(*args)
        directory = r.root/'.git/rebase-merge'
        if paused:
            assert directory.exists() and r.setup('rev-parse', 'main') == old
            yield step('rebase', '--abort' if mode.endswith('abort') else '--continue')
        assert not directory.exists() and not r.setup('for-each-ref', 'refs/rewritten')
        if mode.endswith('abort') or mode in ('same', 'side-same'):
            assert r.setup('rev-parse', 'HEAD') == old
            return
        tip = 'HEAD^' if mode in ('tail', 'forced-tail') else 'HEAD'
        if mode != 'noop':
            count = 2 if mode in ('both', 'pause', 'side', 'hook', 'force-side', 'side-update', 'side-pause') else 1
            assert r.setup('log', '--format=%B', 'HEAD').count(b'edited') == count
        if mode in ('update', 'side-update'):
            assert r.setup('rev-parse', 'middle', 'topic', 'other') == r.setup('rev-parse', tip+'^', tip+'^^2', tip+'^2')
        if mode in ('one-side', 'short', 'custom', 'stage'):
            assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'other')
            assert r.setup('rev-parse', 'HEAD^^2') != r.setup('rev-parse', 'topic')
        if mode == 'stage':
            assert r.setup('show', 'HEAD:topic') == b'staged\n'
        if mode == 'exec':
            assert (r.root/'.git/calls').read_bytes() == b'ran\n'*4
    return run


def generated_labels(mode):
    def run(r):
        shared = mode in ('point', 'point-limit')
        multi = mode in ('collision', 'prefix', 'fork', 'fork-late', 'resume', 'abort')
        if shared:
            rebase_fork(r)
            r.setup('branch', '-m', 'side', 'branch-point')
            expected = ['branch-point-2', 'branch-point'] if mode == 'point' else ['bra-2', 'bra']
        else:
            merge_spine(r)
            if not multi:
                r.setup('reset', '-q', '--hard', 'HEAD^')
            short = r.setup('rev-parse', '--short', 'topic').strip().decode()
            fork = r.setup('rev-parse', '--short', 'topic^').strip().decode()
            full = 'a' * (40 if r.algo == 'sha1' else 64)
            subjects = {'quote': ("Merge remote-tracking branch 'up/main'", 'up-main'),
                        'pull': ('Merge pull request #2 from group/some.branch', 'group-some-branch'),
                        'title': ('!! Copy: changed?', 'Copy-changed-'), 'empty': ('!!!', 'rev-'+short)}
            if mode in subjects:
                title, key = subjects[mode]
                r.setup('branch', '-D', 'topic')
                r.setup('commit', '--amend', '-qm', title)
                expected = [key]
            elif multi:
                first, second, expected = {
                    'prefix': ('abcdef', 'abcdeZ', ['abcd', 'abcd-2']),
                    'fork': (fork, 'other2', [fork, 'other2']),
                    'fork-late': ('first', fork, ['first', fork]),
                }.get(mode, ('same/a', 'same.a', ['same-a', 'same-a-2']))
                r.setup('branch', '-m', 'topic', first)
                r.setup('branch', '-m', 'other', second)
            else:
                branch, key = {
                    'path': ('feature/api.v2', 'feature-api-v2'), 'dash': ('one_two---3', 'one-two-3'),
                    'reserved': ('onto', 'onto-2'), 'hash': (full, full+'-2'), 'punct': ('___', 'rev-'+short),
                    'limit': ('abcdef', 'abc'), 'long': ('x'*240, 'x'*233), 'invalid': ('abc', None),
                    'exact': ('ab\u754cde', 'ab\u754c'), 'split': ('ab\u754cde', 'ab'),
                    'zero': ('abc', 'rev-'+short), 'negative': ('abc', 'abc'),
                }[mode]
                r.setup('branch', '-m', 'topic', branch)
                expected = [key]
        limit = {'prefix': '5', 'point-limit': '4', 'limit': '4', 'exact': '5', 'split': '4',
                 'zero': '0', 'negative': '-1', 'invalid': 'bad'}.get(mode)
        if limit:
            r.setup('config', 'rebase.maxLabelLength', limit)
        editor = 'grep -E "^(label|reset|merge|# Branch) " "$1" >.git/seen; :'
        if mode in ('resume', 'abort'):
            editor += '''; awk '{print} /^label same-a-2$/ {print "break"}' "$1" >new && mv new "$1"; :'''
        r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0000')
        before = r.setup('rev-parse', 'HEAD')
        yield step('rebase', '-f', '-i', '-r', 'topic' if shared else 'start')
        seen = r.root/'.git/seen'
        if mode == 'invalid':
            assert not seen.exists() and before == r.setup('rev-parse', 'HEAD')
            assert not (r.root/'.git/rebase-merge').exists()
            return
        rows = seen.read_text().splitlines()
        assert [s[6:] for s in rows if s.startswith('label ')] == ['onto', *expected], rows
        sides = expected[1:] if shared else expected
        assert [s[9:] for s in rows if s.startswith('# Branch ')] == sides, rows
        assert [s.split()[3] for s in rows if s.startswith('merge ')] == sides, rows
        if shared:
            assert 'reset '+expected[0]+' # main' in rows, rows
        if mode in ('fork', 'fork-late'):
            longer = r.setup('rev-parse', 'start^').strip().decode()[:len(fork)+1]
            assert rows.count('reset '+longer+' # base') == 2, rows
        if mode in ('resume', 'abort'):
            assert r.setup('rev-parse', 'refs/rewritten/same-a-2') == r.setup('rev-parse', 'HEAD')
            yield step('rebase', '--continue' if mode == 'resume' else '--abort')
        assert not r.setup('for-each-ref', 'refs/rewritten')
        assert not (r.root/'.git/rebase-merge').exists()
        assert (r.setup('rev-parse', 'HEAD') == before) == (mode == 'abort')
    return run


def rebase_spine(mode):
    def run(r):
        r.setup('mktree', data=b'')
        merge_spine(r)
        args = ['-f', '-i', '-r', '--root']

        def add(name):
            r.write(name, b'added\n')
            r.setup('add', name)
            r.setup('commit', '-qm', name)

        if mode in ('one', 'more', 'range', 'divergent'):
            r.setup('reset', '-q', '--hard', 'start')
            if mode != 'one':
                add('more')
            r.setup('merge', '-qm', 'join', 'topic')
        if mode in ('parent', 'one', 'more'):
            args.extend(['--onto', 'start'])
        if mode in ('range', 'divergent'):
            args[-1] = 'start' if mode == 'range' else 'other'
        if mode == 'same':
            args.remove('-f')
        if mode == 'noninteractive':
            args.remove('-i')
        if mode == 'cousins':
            args[2] = '--rebase-merges=rebase-cousins'
        if mode in ('third', 'unrelated', 'onto', 'onto-fork', 'upstream-fork'):
            if mode in ('third', 'onto-fork', 'upstream-fork'):
                r.setup('switch', '-qc', 'extra', 'start^')
            else:
                r.setup('switch', '--orphan', 'extra')
            add('extra')
            r.setup('switch', '-q', 'main')
            if mode == 'upstream-fork':
                args[-1] = 'extra'
            elif mode in ('onto', 'onto-fork'):
                args.extend(['--onto', 'extra'])
            else:
                r.setup('merge', '--allow-unrelated-histories', '-qm', 'third', 'extra')
        if mode in ('early', 'late', 'between', 'selected', 'both'):
            r.setup('reset', '-q', '--hard', 'start')
            add('middle')
            r.setup('branch', 'middle')
            add('tip')
            if mode == 'selected':
                args[-1] = 'start^'
            for side in ('topic', 'other'):
                if mode == 'both' or (mode == 'early') == (side == 'topic'):
                    fork = 'HEAD' if mode == 'between' else 'middle' if side == 'topic' else 'start'
                    r.setup('switch', '-qC', side, fork)
                    add(side)
                    r.setup('switch', '-q', 'main')
                    if mode == 'between':
                        add('after')
                r.setup('merge', '-qm', 'join '+side, side)
        if mode == 'tail':
            add('tail')
        if mode in ('filtered-main', 'filtered-side'):
            r.setup('reset', '-q', '--hard', 'start')
            r.setup('commit', '--allow-empty', '-qm', 'empty')
            r.setup('merge', '-qm', 'first', 'topic')
            if mode == 'filtered-side':
                r.setup('switch', '-q', 'other')
                r.setup('commit', '--allow-empty', '-qm', 'skip')
                add('more')
                r.setup('switch', '-q', 'main')
            r.setup('merge', '-qm', 'second', 'other')
            args.append('--no-keep-empty')
        if mode in ('empty', 'filtered'):
            r.setup('commit', '--allow-empty', '-qm', 'empty')
            if mode == 'filtered':
                args.append('--no-keep-empty')
        if mode == 'short':
            r.setup('config', 'rebase.abbreviateCommands', 'true')
        if mode == 'collision':
            r.setup('branch', '-m', 'topic', 'branch-point')
        if mode == 'limit':
            r.setup('config', 'rebase.maxLabelLength', '4')
        if mode == 'custom':
            r.setup('config', 'core.commentString', '//')
        if mode == 'hook':
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho extra >>"$1"\n').chmod(0o755)
        if mode in ('exec', 'amend'):
            args.extend(['-x', 'echo call >>.git/calls' if mode == 'exec' else '"$TEST_GIT" commit -q --amend -m edit'])
        r.setup('branch', 'saved')
        editor = 'cp "$1" .git/seen; :'
        pause = mode.startswith(('break-', 'abort-'))
        if pause:
            editor += '''; awk '{print} /^[a-z]/ && ++n==%d {print "break"}' "$1" >new && mv new "$1"; :''' % int(mode.split('-')[1])
        r.env.update(GIT_SEQUENCE_EDITOR=editor, TEST_GIT=str(r.git), GIT_COMMITTER_DATE='1700001000 +0000')
        yield step('rebase', *args)
        if pause:
            assert (r.root/'.git/rebase-merge/done').read_bytes().endswith(b'break\n')
            yield step('rebase', '--abort' if mode.startswith('abort-') else '--continue')
        assert not r.setup('for-each-ref', 'refs/rewritten') and not (r.root/'.git/rebase-merge').exists()
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        if mode in ('one', 'more', 'range', 'parent'):
            assert r.setup('rev-parse', 'HEAD^2^') == r.setup('rev-parse', 'start^')
        if mode == 'custom':
            assert (r.root/'.git/seen').read_bytes().count(b'// Branch ') == 2
        if mode == 'exec':
            assert (r.root/'.git/calls').read_bytes() == b'call\n'*6
        if mode in ('onto', 'onto-fork', 'upstream-fork'):
            assert r.setup('show', 'HEAD:extra') == b'added\n'
            if mode != 'onto':
                assert r.setup('rev-parse', 'HEAD^2^') == r.setup('rev-parse', 'extra')
        elif mode == 'divergent':
            assert r.setup('rev-parse', 'HEAD^2^') == r.setup('rev-parse', 'other')
        else:
            assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'saved^{tree}')
        if mode == 'same' or mode.startswith('abort-'):
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'saved')
        if mode.startswith('filtered'):
            assert r.setup('log', '-1', '--format=%s') == b'second\n'
            assert not {b'empty', b'skip'}.intersection(r.setup('log', '--format=%s').splitlines())
        assert r.setup('rev-list', '--count', '--merges', 'HEAD') == r.setup('rev-list', '--count', '--merges', 'saved')
        assert len(r.setup('rev-list', '--max-parents=0', 'HEAD').splitlines()) == (2 if mode == 'unrelated' else 1)
    return run


def rebase_branches(mode):
    def run(r):
        merge_spine(r)
        args = ['rebase', '-f', '-i', '-r', 'start']
        if mode in ('same', 'manual'):
            args.remove('-f')
        elif mode == 'noninteractive':
            args.remove('-i')
        elif mode.startswith('cousins'):
            args[3] = '--rebase-merges=rebase-cousins'
        elif mode == 'main':
            args[-1] = 'start^'
        elif mode == 'onto':
            r.setup('switch', '-qc', 'dest', 'start')
            r.write('dest', b'dest\n')
            r.setup('add', 'dest')
            r.setup('commit', '-qm', 'dest')
            r.setup('switch', '-q', 'main')
            args.extend(['--onto', 'dest'])
        elif mode in ('middle', 'tail', 'third', 'long'):
            if mode == 'middle':
                r.setup('reset', '-q', '--hard', 'HEAD^')
            elif mode == 'third':
                r.setup('switch', '-qc', 'extra', 'start')
            elif mode == 'long':
                r.setup('switch', '-q', 'other')
            r.write('more', b'more\n')
            r.setup('add', 'more')
            r.setup('commit', '-qm', 'more')
            if mode in ('third', 'long'):
                r.setup('switch', '-q', 'main')
                if mode == 'long':
                    r.setup('reset', '-q', '--hard', 'HEAD^')
            if mode != 'tail':
                r.setup('merge', '-qm', 'third' if mode == 'third' else 'second', 'extra' if mode == 'third' else 'other')
        elif mode == 'unnamed':
            r.setup('branch', '-D', 'topic', 'other')
        elif mode == 'hook':
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho changed >>"$1"\n').chmod(0o755)
        r.setup('branch', 'saved')
        r.env.update(GIT_EDITOR=':', GIT_COMMITTER_DATE='1700001000 +0000', GIT_SEQUENCE_EDITOR=':')
        if mode == 'manual':
            fork = r.setup('rev-parse', 'topic^').strip().decode()
            rows = ['label onto', 'reset '+fork, 'pick topic', 'label topic', 'reset '+fork, 'pick other',
                    'label other', 'reset onto', 'merge -C main^ topic', 'merge -C main other']
            r.env['GIT_SEQUENCE_EDITOR'] = 'printf "%s\\n" ' + ' '.join("'"+row+"'" for row in rows) + ' >"$1"; :'
        pause = mode.startswith(('break-', 'abort-', 'cousins-'))
        if pause:
            after = int(mode.split('-')[1])
            r.env['GIT_SEQUENCE_EDITOR'] = ('''awk '{print} /^[a-z]/ && ++n==%d {print "break"}' "$1" '''
                                            '''>"$1.new" && mv "$1.new" "$1"; :''' % after)
        yield step(*args)
        if pause:
            assert (r.root/'.git/rebase-merge/done').read_bytes().endswith(b'break\n')
            yield step('rebase', '--abort' if mode.startswith('abort-') else '--continue')
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert not r.setup('for-each-ref', 'refs/rewritten') and not (r.root/'.git/rebase-merge').exists()
        assert r.setup('show', 'HEAD:file') == b'main\n' and not r.setup('status', '--porcelain')
        if mode == 'onto':
            assert r.setup('show', 'HEAD:dest') == b'dest\n'
        else:
            assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'saved^{tree}')
        if mode in ('same', 'manual') or mode.startswith('abort-'):
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'saved')
        elif not pause:
            def sides(ref):
                parents = r.setup('log', '--format=%P', '--first-parent', '--merges', 'start..'+ref)
                return [line.split()[1] for line in parents.splitlines()]
            old, new = sides('saved'), sides('HEAD')
            assert len(old) == len(new) == (3 if mode == 'third' else 2)
            assert set(old).isdisjoint(new)
    return run


def am_nul_subject(r):
    divergence(r, False)
    mail = r.setup('format-patch', '--stdout', '-1', 'topic')
    mail = mail.replace(b'[PATCH] topic', b'[PATCH] =?UTF-8?q?a=00b?=')
    before = r.setup('rev-parse', 'HEAD')
    yield step('am', data=mail)
    assert r.setup('rev-parse', 'HEAD') == before
    yield step('am', '--abort')


def am_nul_body(r):
    divergence(r, False)
    before = r.setup('rev-parse', 'HEAD')
    mail = r.setup('format-patch', '--stdout', '-1', 'topic')
    mail = mail.replace(b'\n---\n', b'\nabc\0def\n---\n', 1)
    yield step('am', data=mail)
    assert r.setup('rev-parse', 'HEAD') == before
    assert (r.root / '.git/rebase-apply/final-commit').read_bytes() == b'topic\n\nabc\0def\n'
    yield step('am', '--abort')
    assert not (r.root / 'topic').exists()


def apply_auto_obstruction(r):
    divergence(r, False)
    r.write('file', b'dirty\n')
    r.write('topic', b'block\n')
    yield step('rebase', '--apply', '--autostash', 'topic')
    assert (r.root / 'file').read_bytes() == b'dirty\n'
    assert (r.root / 'topic').read_bytes() == b'block\n'
    assert not (r.root / '.git/rebase-apply').exists()


def am_fallback(r):
    divergence(r, True)
    mail = r.setup('format-patch', '--stdout', '-1', 'topic')
    yield step('am', '-3', data=mail)
    assert (r.root / '.git/rebase-apply/patch-merge-index').is_file()
    assert r.setup('show', 'AUTO_MERGE:file') == (r.root / 'file').read_bytes()
    yield step('am', '--abort')


def direct_rebase_draft(r, mode):
    r.env.update(GIT_EDITOR=':', GIT_SEQUENCE_EDITOR=':')
    if mode == 'empty':
        return next(rebase_empty('stop')(r))[0]
    divergence(r, mode == 'resume')
    args = ['rebase', 'topic']
    if mode.startswith('merge'):
        r.setup('branch', 'start')
        r.setup('merge', '-qm', 'join', 'topic')
        r.env['GIT_SEQUENCE_EDITOR'] = 'echo merge -C main topic >"$1"; :'
        if mode == 'merge-series':
            r.setup('switch', '-qc', 'other', 'topic^')
            r.write('next', b'next\n')
            r.setup('add', 'next')
            r.setup('commit', '-qm', 'other')
            # Supply the second join through the editor, not a forced multi-branch rewrite.
            r.setup('switch', '-qc', 'saved', 'main')
            r.setup('merge', '-qm', 'second', 'other')
            r.setup('switch', '-q', 'main')
            r.env['GIT_SEQUENCE_EDITOR'] = 'echo merge -C main topic >"$1"; echo merge -C saved other >>"$1"; :'
        args = ['rebase', '-f', '-i', '-r', 'start']
    elif mode in ('series', 'exec', 'reword', 'resume'):
        r.write('last', b'last\n')
        r.setup('add', 'last')
        r.setup('commit', '-qm', 'last')
        if mode == 'resume':
            interrupted(r, 'rebase', 'topic')
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            args = ['rebase', '--continue']
        if mode == 'exec':
            args += ['--exec', 'echo from-exec >.git/COMMIT_EDITMSG']
        if mode == 'reword':
            args.insert(1, '-i')
            r.env['GIT_SEQUENCE_EDITOR'] = 'echo reword main~ >"$1"; echo pick main >>"$1"; :'
            r.env['GIT_EDITOR'] = 'echo amended >>"$1"; :'
    elif mode in ('interactive', 'unused'):
        args.insert(1, '-i')
    if mode not in ('merge', 'merge-series', 'unused'):
        r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
set -e
echo "$2" >>.git/events
cp "$1" "$1.new"
echo changed >>"$1.new"
mv "$1.new" "$1"
rm -f .git/prepared
ln "$1" .git/prepared
''').chmod(0o755)
    return args


def amend_before_join(r, content=b'base\n'):
    direct_rebase_draft(r, 'merge-series')
    r.setup('branch', 'first')
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo edit start >"$1"; echo merge -C first first >>"$1"; :'
    yield step('rebase', '-i', '-r', 'start~')
    r.write('new', b'new\n')
    r.write('file', content)
    r.setup('add', 'new', 'file')
    yield step('rebase', '--continue')
    # The amended parent discarded the original main change. The merge restores it.
    assert r.setup('show', 'HEAD^:file') == b'base\n'
    assert r.setup('show', 'HEAD:file') == b'main\n'
    assert r.setup('show', 'HEAD:new') == b'new\n'
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'first')
    assert r.setup('rev-parse', 'HEAD~2') == r.setup('rev-parse', 'start~')


def private_joins(mode):
    def run(r):
        args = direct_rebase_draft(r, 'merge-series')
        r.setup('branch', 'first')
        # The first planned commit must not already be readable by its object id.
        if mode != 'hook-stored':
            r.env['GIT_COMMITTER_DATE'] = '1700001000 +0000'
        rows = ['merge -C first topic', 'merge -C saved other']
        left, right = 'topic', 'other'
        if mode == 'swap':
            r.setup('reset', '-q', '--hard', 'saved')
            args.remove('-f')
            rows = ['merge -C first other', 'merge -C saved topic']
            left, right = right, left
        elif mode == 'descendant':
            rows = ['merge -C first first']
        elif mode in ('delete', 'modify', 'third'):
            r.setup('switch', '-qc', 'side', 'topic')
            if mode == 'modify':
                r.write('topic', b'advanced\n')
            else:
                r.setup('rm', '-q', 'topic')
            r.setup('commit', '-qam', 'advance')
            r.setup('switch', '-q', 'main')
            if mode == 'third':
                rows.append('merge -C first side')
            else:
                rows[1] = 'merge -C saved side'
                right = 'side'
        elif mode in ('pick', 'hook-pick'):
            rows[0] = 'pick topic'
        elif mode == 'tail':
            r.setup('commit', '--allow-empty', '-qm', 'tail')
            rows.append('pick main')
        elif mode in ('break', 'abort'):
            rows.insert(1, 'break')
        elif mode in ('resolve', 'skip'):
            r.setup('switch', '-qc', 'clash', 'topic^')
            r.write('file', b'clash\n')
            r.setup('commit', '-qam', 'clash')
            r.setup('switch', '-q', 'main')
            rows.insert(0, 'pick clash # clash')
        elif mode == 'edit':
            rows[0] = 'merge -c first topic'
            r.env['GIT_EDITOR'] = 'echo edited >>"$1"; :'
        if mode in ('hook-tail', 'hook-edit', 'hook-both'):
            if mode == 'hook-tail':
                rows[1] = 'pick other'
            else:
                rows[0] = 'merge -c first topic'
            if mode == 'hook-both':
                rows[1] = 'merge -c saved other'
            # The hook changes the first id; a no-op amendment keeps that id.
            r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
echo "$2" >>.git/events
if ! test -e .git/hit; then echo kept >>"$1"; touch .git/hit; fi
''').chmod(0o755)
        elif mode.startswith('hook'):
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho hook >>"$1"\n').chmod(0o755)
        r.env['GIT_SEQUENCE_EDITOR'] = 'printf "%s\\n" ' + ' '.join("'"+row+"'" for row in rows) + ' >"$1"; :'
        def rev(name):
            return r.setup('rev-parse', name)
        yield step(*args)
        if mode in ('break', 'abort'):
            assert rev('HEAD^2') == rev('topic') and rev('HEAD') != rev('first')
            if mode == 'abort':
                yield step('rebase', '--abort')
                assert rev('HEAD') == rev('first') and not r.setup('status', '--porcelain')
                return
            yield step('rebase', '--continue')
        if mode in ('resolve', 'skip'):
            assert r.setup('ls-files', '-u')
            if mode == 'resolve':
                r.write('file', b'fixed\n')
                r.setup('add', 'file')
            yield step('rebase', '--continue' if mode == 'resolve' else '--skip')
        assert not (r.root/'.git/rebase-merge').exists()
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        if mode == 'descendant':
            assert rev('HEAD^') == rev('start') and rev('HEAD^2') == rev('first')
            return
        if mode == 'hook-tail':
            assert rev('HEAD^^') == rev('start') and rev('HEAD^^2') == rev('topic')
            assert r.setup('log', '-1', '--format=%B', 'HEAD^') == b'join\nkept\n\n'
            assert rev('HEAD^{tree}') == rev('saved^{tree}')
            return
        join = 'HEAD~' if mode in ('tail', 'third') else 'HEAD'
        assert rev(join+'^2') == rev(right)
        if mode == 'skip':
            # Git resumes without -f and can fast-forward both original joins.
            assert rev('HEAD') == rev('saved') and rev('HEAD^') == rev('first')
        else:
            assert rev(join+'^') != rev('first')
        if mode in ('pick', 'hook-pick'):
            assert len(r.setup('log', '-1', '--format=%P', join+'^').split()) == 1
        else:
            assert rev(join+'^^2') == rev(left)
        assert rev(join+'~2'+('~' if mode == 'resolve' else '')) == rev('start')
        assert r.setup('show', 'HEAD:file') == (b'fixed\n' if mode == 'resolve' else b'main\n')
        if mode in ('hook-edit', 'hook-both'):
            assert r.setup('log', '-1', '--format=%B', 'HEAD^') == b'join\nkept\n\n'
            events = b'message\ncommit\nmessage\n' + (b'commit\n' if mode == 'hook-both' else b'')
            assert (r.root/'.git/events').read_bytes() == events
        elif mode.startswith('hook'):
            assert r.setup('log', '--first-parent', '-2', '--format=%B').count(b'hook') == 2
        if mode == 'edit':
            assert b'edited' in r.setup('log', '-1', '--format=%B', 'HEAD^')
        if mode in ('delete', 'third'):
            assert not (r.root/'topic').exists() and not r.setup('ls-files', 'topic')
        if mode == 'modify':
            assert r.setup('show', 'HEAD:topic') == b'advanced\n'
        if mode == 'third':
            assert rev('HEAD^2') == rev('side')
        if mode == 'tail':
            assert r.setup('log', '-1', '--format=%s') == b'tail\n'
    return run


def rebase_atomic_draft(mode):
    def run(r):
        args = direct_rebase_draft(r, mode)
        git = r.root/'.git'
        draft = git/'COMMIT_EDITMSG'
        if mode == 'unused':
            draft.unlink()
            draft.symlink_to('unrelated')
        yield step(*args)
        assert not (git/'rebase-merge').exists()
        if mode == 'unused':
            assert draft.is_symlink() and not (git/'unrelated').exists()
            assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
            return
        if mode == 'merge-series':
            assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'other')
            assert r.setup('rev-parse', 'HEAD^^2') == r.setup('rev-parse', 'topic')
            assert draft.read_bytes() == b'second\n'
            return
        if mode.startswith('merge'):
            assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'topic')
        if mode == 'merge':
            assert draft.read_bytes() == b'join\n'
            return
        assert r.setup('log', '-1', '--format=%B').endswith(b'changed\n\n')
        if mode == 'exec':
            assert draft.read_bytes() == b'from-exec\n'
        else:
            assert draft.samefile(git/'prepared')
        if mode in ('series', 'exec'):
            assert (git/'events').read_bytes() == b'message\nmessage\n'
        if mode == 'resume':
            assert r.setup('show', 'HEAD:file') == b'resolved\n'
            assert len((git/'events').read_bytes().splitlines()) == 2
        if mode == 'reword':
            assert b'amended' in r.setup('log', '-1', '--format=%B', 'HEAD~')
    return run


def rebase_prepare_hook(veto):
    def run(r):
        divergence(r, False)
        r.write('other', b'x')
        r.setup('add', 'other')
        r.setup('commit', '-qm', 'last')
        hook = r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho "$2 $GIT_EDITOR" >>events\necho changed > "$1"\n' + (b'exit 1\n' if veto else b''))
        hook.chmod(0o755)
        yield step('rebase', '-i', 'topic')
        if veto:
            assert (r.root / '.git/rebase-merge/stopped-sha').exists()
            hook.unlink()
            yield step('rebase', '--continue')
        else:
            assert r.setup('log', '-2', '--format=%s') == b'changed\nchanged\n'
            assert (r.root / 'events').read_bytes() == b'message :\n' * 2
    return run


def rebase_post_replace(r):
    divergence(r, False)
    r.write('other', b'x')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'last')
    r.write('.git/hooks/post-commit', b'''#!/bin/sh
test -e seen || {
    touch seen && git update-ref HEAD "$(git commit-tree -m replacement -p HEAD^ HEAD^{tree})"
}
''').chmod(0o755)
    yield step('rebase', '-i', 'topic')
    assert r.setup('log', '-3', '--format=%s') == b'last\nreplacement\ntopic\n'


def rebase_reword_staged(r):
    divergence(r, False)
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo reword main > "$1"; :'
    r.write('.git/hooks/pre-commit', b'#!/bin/sh\necho staged >extra && git add extra\n').chmod(0o755)
    yield step('rebase', '-i', 'HEAD~')
    assert r.setup('show', 'HEAD:extra') == b'staged\n' and not r.setup('status', '--porcelain')


def rebase_reword_hooks(r):
    divergence(r, False)
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo reword main > "$1"; :'
    r.env['GIT_EDITOR'] = 'true'
    for hook in ('pre-commit', 'prepare-commit-msg', 'commit-msg', 'post-commit', 'post-rewrite'):
        r.write('.git/hooks/' + hook, b'#!/bin/sh\necho "${0##*/} $@ $GIT_EDITOR" >>events\n').chmod(0o755)
    yield step('rebase', '-i', 'topic')
    calls = (r.root / 'events').read_bytes()
    assert b'prepare-commit-msg .git/COMMIT_EDITMSG commit HEAD true\n' in calls
    assert calls.count(b'post-commit ') == 2


def rebase_empty_rr(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    interrupted(r, 'rebase', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('rebase', '--continue')
    assert (r.root / '.git/MERGE_RR').read_bytes() == b''


def rebase_repaired_name(r):
    divergence(r, False)
    r.env['GIT_SEQUENCE_EDITOR'] = 'echo bogus HEAD > "$1"; :'
    interrupted(r, 'rebase', '-i', 'HEAD^')
    r.write('.git/rebase-merge/git-rebase-todo', b'pick HEAD\n')
    yield step('rebase', '--continue')
    assert (r.root / '.git/rebase-merge/done').read_bytes() == b'pick HEAD\n'
    assert (r.root / '.git/rebase-merge/patch').read_bytes() == b''


def rebase_squash_obstruction(r):
    divergence(r, False)
    for path in ('b', 'c'):
        r.write(path, b'new\n')
        r.setup('add', path)
        r.setup('commit', '-qm', path)
    r.env['GIT_SEQUENCE_EDITOR'] = 'printf "edit main~2\\nsquash main~1\\npick main\\n" > "$1"; :'
    r.setup('rebase', '-i', 'HEAD~3')
    r.write('b', b'block')
    interrupted(r, 'rebase', '--continue')
    yield step('rebase', '--skip')
    assert (r.root / '.git/rebase-merge/current-fixups').read_bytes().count(b'squash ') == 2


def revert_cancel(r):
    divergence(r, False)
    r.env['GIT_EDITOR'] = 'false'
    yield step('revert', '--edit', '--reference', 'HEAD')


def fixup_reword(r):
    divergence(r, False)
    yield step('commit', '--fixup=reword:HEAD')
    assert b'nothing to commit' not in (r.root/'.git/COMMIT_EDITMSG').read_bytes()
    yield step('rebase', '-i', '--autosquash', 'HEAD~2')


def amend_saved_author(r):
    divergence(r, False)
    r.env['GIT_AUTHOR_DATE'] = 'invalid'
    yield step('commit', '--amend', '--no-gpg-sign', '-e')


def rebase_resolution_hook(r):
    divergence(r, True)
    interrupted(r, 'rebase', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho "$2 ${GIT_EDITOR-unset}" >hook-output\n').chmod(0o755)
    r.env['GIT_EDITOR'] = 'true'
    yield step('rebase', '--continue')
    assert (r.root / 'hook-output').read_bytes() == b'message true\n'


def replay_status(r):
    divergence(r, True)
    interrupted(r, 'cherry-pick', '-s', 'topic')
    yield step('commit', '-a', '-s')
    draft = (r.root / '.git/COMMIT_EDITMSG').read_bytes()
    assert b'CHERRY_PICK_HEAD' in draft and b'Changes to be committed:' in draft and b'Unmerged paths:' not in draft


def revert_reference(r):
    divergence(r, False)
    yield step('-c', 'core.commentChar=%', 'revert', '--edit', '--reference', 'HEAD')
    assert b' (main, ' in r.setup('log', '-1', '--format=%B')


def rebase_trailer_start(r):
    divergence(r, True)
    yield step('rebase', '--trailer', 'Review: Example', 'topic')
    assert (r.root / '.git/rebase-merge/trailer').read_bytes() == b'Review: Example\n'


def replay_switches(command, mode):
    def run(r):
        pick = command == 'cherry-pick'
        divergence(r, mode == 'strategy')
        target = 'topic' if pick else 'HEAD'
        original = r.setup('rev-parse', 'HEAD')
        if mode == 'strategy':
            args = ['-sxXtheirs'] if pick else ['-srX', 'theirs']
        elif mode == 'stage':
            args = ['-nsr']
        elif mode == 'cancel':
            args = ['-nse', '--commit', '--no-signoff', '--no-edit']
        elif mode == 'reset':
            args = ['-nsm2', '--no-no-commit', '--no-mainline']
        elif mode == 'signing':
            args = ['-sSnext', '--no-gpg-sign']
        elif mode == 'optional':
            args = ['-sS', '--no-gpg-sign']
        else:
            args = ['-rxs'] if pick else ['-rs', '--reference']
        yield step(command, *args, target)
        if mode == 'stage':
            assert r.setup('rev-parse', 'HEAD') == original
            assert r.setup('diff', '--cached', '--name-only') == (b'topic\n' if pick else b'file\n')
        else:
            assert r.setup('rev-parse', 'HEAD^') == original
            msg = r.setup('log', '-1', '--format=%B')
            assert msg.count(b'Signed-off-by:') == (mode != 'cancel')
            assert (b'(cherry picked from commit ' in msg) == (pick and mode in ('strategy', 'origin'))
    return run


def replay_second_parent(command, spelling):
    def run(r):
        divergence(r, False)
        r.setup('merge', '-qm', 'both', 'topic')
        r.setup('tag', 'both')
        if command == 'cherry-pick':
            r.setup('reset', '--hard', 'both^2')
        original = r.setup('rev-parse', 'HEAD')
        args = {'joined': ['-rsm2'], 'separate': ['-sm', '2'], 'plus': ['-s', '--mainline=+2'],
                'override': ['-m1', '-sm', '  +02']}[spelling]
        yield step(command, *args, 'both')
        assert r.setup('rev-parse', 'HEAD^') == original
        tree = 'both' if command == 'cherry-pick' else 'both^2'
        assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', tree+'^{tree}')
        assert r.setup('log', '-1', '--format=%B').count(b'Signed-off-by:') == 1
    return run


def replay_switch_errors(command):
    def run(r):
        divergence(r, False)
        original = r.setup('rev-parse', 'HEAD')
        pick = command == 'cherry-pick'
        target = 'topic' if pick else 'HEAD'
        for option in ('-sm', '-rsX'):
            yield step(command, option)
        for option in ('-sm0', '-sm1s', '-rm-1', '-sm1 ', '--mainline=++1', '--mainline=2147483648',
                       '--no-commit=false', '--commit=1', '--signoff=0', '--no-edit=false', '--no-mainline=1',
                       '--no-gpg-sign=x', '--no-rerere-autoupdate=1', '--no-ff=1' if pick else '--no-reference=1'):
            yield step(command, option, target)
        assert r.setup('rev-parse', 'HEAD') == original and not r.setup('status', '--porcelain')
        yield step(command, '-r', target)
        assert r.setup('rev-parse', 'HEAD^') == original
    return run


def pick_switch_forward(r):
    divergence(r, False)
    r.setup('reset', '--hard', 'topic^')
    old = r.setup('rev-parse', 'HEAD')
    for flags in ('-rx', '-rn', '-rs', '-re'):
        yield step('cherry-pick', '--ff', flags, 'topic')
        assert r.setup('rev-parse', 'HEAD') == old and not (r.root/'topic').exists()
    yield step('cherry-pick', '--ff', '-rnes', '--commit', '--no-edit', '--no-signoff', 'topic')
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'topic')


def replay_signoff(r):
    divergence(r, True)
    interrupted(r, 'cherry-pick', '-s', 'topic')
    yield step('commit', '-a', '-s', '--no-status')
    draft = (r.root / '.git/COMMIT_EDITMSG').read_bytes()
    assert draft.count(b'Signed-off-by:') == 1
    assert draft.index(b'Signed-off-by:') < draft.index(b'# Conflicts:')


def replay_empty_message(r):
    divergence(r, False)
    r.setup('switch', '-q', 'topic')
    r.setup('commit', '--amend', '--allow-empty-message', '-m', '')
    r.setup('switch', '-q', 'main')
    yield step('cherry-pick', 'topic')


def resolution_draft(command, mode):
    def run(r):
        divergence(r, True)
        interrupted(r, command, 'topic')
        git = r.root/'.git'
        head = r.setup('rev-parse', 'HEAD')
        marker = 'CHERRY_PICK_HEAD' if command == 'cherry-pick' else 'REVERT_HEAD'
        pending = r.setup('rev-parse', marker)
        empty = mode in ('empty', 'empty-veto', 'empty-squash')
        r.write('file', b'main\n' if empty else b'resolution\n')
        r.setup('add', 'file')
        if mode in ('both', 'whitespace'):
            r.write('.git/MERGE_MSG', b'\nresolution   \n\n\n# note   \n\nbody  ')
        else:
            (git/'MERGE_MSG').unlink()
        if mode in ('both', 'squash', 'empty-squash'):
            r.write('.git/SQUASH_MSG', b'squash title  \n\n')
        if mode == 'whitespace':
            r.setup('config', 'commit.cleanup', 'verbatim')
        if mode in ('template', 'template-edit'):
            r.write('.git/template', b'template title\n# instructions\n')
            r.setup('config', 'commit.template', '.git/template')
        previous = (git/'COMMIT_EDITMSG').read_bytes()
        for hook in ('pre-commit', 'prepare-commit-msg', 'commit-msg', 'post-commit'):
            script = b'#!/bin/sh\necho "${0##*/} $*" >>.git/events\n'
            if hook == 'pre-commit' and mode == 'empty-veto':
                script += b'exit 1\n'
            if hook == 'prepare-commit-msg':
                script += b'cp "$1" .git/before\n'
                if mode in ('fill', 'template-edit'):
                    script += b'echo supplied >>"$1"\n'
            r.write('.git/hooks/'+hook, script).chmod(0o755)
        yield step(command, '--continue')
        events = (git/'events').read_bytes().splitlines()
        expected = [b'pre-commit ']
        if not empty:
            origin = b' commit CHERRY_PICK_HEAD' if command == 'cherry-pick' else b''
            if mode in ('both', 'squash'):
                origin = b' squash'
            elif mode.startswith('template'):
                origin = b' template'
            elif mode == 'whitespace':
                origin = b' merge'
            expected += [b'prepare-commit-msg .git/COMMIT_EDITMSG'+origin, b'commit-msg .git/COMMIT_EDITMSG']
            if mode in ('missing', 'fill'):
                assert (git/'before').read_bytes() == b''
            if mode in ('both', 'whitespace'):
                prefix = b'squash title\n\n' if mode == 'both' else b''
                assert (git/'before').read_bytes() == prefix + b'resolution\n\n# note\n\nbody\n'
        if empty or mode in ('missing', 'template'):
            assert r.setup('rev-parse', 'HEAD') == head and r.setup('rev-parse', marker) == pending
            if empty:
                draft = {'empty': b'', 'empty-veto': previous, 'empty-squash': b'squash title\n'}[mode]
                assert (git/'COMMIT_EDITMSG').read_bytes() == draft
        else:
            expected.append(b'post-commit ')
            assert r.setup('rev-parse', 'HEAD^') == head and not r.setup('status', '--porcelain')
            assert not (git/'MERGE_MSG').exists() and not (git/'SQUASH_MSG').exists()
            assert r.call(r.git, ('rev-parse', '-q', '--verify', marker))[0] == 1
        assert events == expected, events
    return run


def replay_hook_state(command, edit):
    def run(r):
        divergence(r, False)
        r.env['GIT_EDITOR'] = ':'
        for phase in ('prepare-commit-msg', 'post-commit'):
            r.write('.git/hooks/'+phase, b'''#!/bin/sh
{
    echo "${0##*/}"
    test ! -f .git/MERGE_MSG || echo message
    for ref in CHERRY_PICK_HEAD REVERT_HEAD AUTO_MERGE; do
        git rev-parse -q --verify "$ref" >/dev/null && echo "$ref"
    done
} >>seen
exit 0
''').chmod(0o755)
        pick = command == 'cherry-pick'
        yield step(command, '--edit' if edit else '--no-edit', 'topic' if pick else 'HEAD')
        state = b'message\n' + (b'CHERRY_PICK_HEAD\n' if pick else b'') + b'AUTO_MERGE\n'
        expected = b'prepare-commit-msg\n' + state + b'post-commit\n' + (b'' if edit else state)
        assert (r.root/'seen').read_bytes() == expected
        assert not (r.root/'.git/MERGE_MSG').exists()
    return run


def replay_hook_veto(r):
    divergence(r, False)
    hook = '.git/hooks/prepare-commit-msg'
    r.write(hook, b'#!/bin/sh\nexit 1\n')
    (r.root / hook).chmod(0o755)
    yield step('cherry-pick', 'topic')


def rebase_smudge(r):
    divergence(r, False)
    r.setup('switch', '-q', 'topic')
    r.setup('config', 'filter.test.clean', 'sed s/smudged/clean/g')
    r.setup('config', 'filter.test.smudge', 'sed s/clean/smudged/g')
    r.write('.gitattributes', b'*.txt filter=test\n')
    r.setup('add', '.gitattributes')
    r.setup('commit', '-qm', 'attributes')
    r.write('a.txt', b'clean\n')
    r.setup('add', 'a.txt')
    r.setup('commit', '-qm', 'filtered')
    yield step('rebase', 'main')
    assert (r.root / 'a.txt').read_bytes() == b'smudged\n'


def rebase_no_ident(r):
    divergence(r, False)
    r.setup('config', 'user.useConfigOnly', 'true')
    for role in ('AUTHOR', 'COMMITTER'):
        del r.env['GIT_' + role + '_EMAIL']
    yield step('rebase', '-i', 'HEAD^')


def recursive_tree_base(r):
    divergence(r, False)
    yield step('merge-recursive', 'HEAD^^{tree}', '--', 'HEAD', 'topic')


def rebase_from_git(control):
    def run(r):
        divergence(r, True)
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        interrupted(r, 'rebase', 'topic')
        if control == '--quit':
            yield step('rebase', '--show-current-patch')
        if control == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        yield step('rebase', control)
    return run


def rebase_onto(r):
    divergence(r, False)
    yield step('rebase', '--onto', 'topic', '--committer-date-is-author-date', '--signoff', 'main~')


def rerere(r):
    divergence(r, True)
    interrupted(r, 'merge', 'topic')
    r.setup('config', 'rerere.enabled', 'true')
    yield step('rerere')
    yield step('rerere', 'status')
    yield step('rerere', 'remaining')
    r.write('file', b'fixed\n')
    yield step('rerere')
    r.setup('merge', '--abort')
    yield step('merge', 'topic')
    assert (r.root / 'file').read_bytes() == b'fixed\n'
    yield step('rerere', 'gc')
    yield step('rerere', 'forget', 'file')
    yield step('rerere', 'status')
    yield step('rerere', 'clear')


def rerere_stash(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    r.write('file', b'from stash\n')
    r.setup('stash', 'push', '-q')
    r.setup('checkout', '-q', '--detach', 'topic')
    yield step('stash', 'apply')
    yield step('rerere', 'remaining')
    assert r.setup('rerere', 'remaining') == b'file\n'
    r.write('file', b'resolved\n')
    r.setup('commit', '-qam', 'resolve')
    r.setup('reset', '--hard', 'topic')
    yield step('stash', 'apply')
    yield step('rerere', 'remaining')
    assert not r.setup('rerere', 'remaining')
    assert (r.root / 'file').read_bytes() == b'resolved\n'


def rerere_auto(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    r.setup('config', 'rerere.autoupdate', 'true')
    interrupted(r, 'merge', 'topic')
    r.write('file', b'fixed\n')
    r.setup('rerere')
    r.setup('merge', '--abort')
    yield step('merge', 'topic')
    assert r.setup('ls-files', '-u') == b''
    assert r.setup('show', ':file') == b'fixed\n'
    yield step('merge', '--continue')


def rerere_continue(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    yield step('merge', 'topic')
    r.write('file', b'fixed\n')
    r.setup('add', 'file')
    yield step('merge', '--continue')
    r.setup('reset', '--hard', 'HEAD~')
    interrupted(r, 'merge', 'topic')
    assert (r.root / 'file').read_bytes() == b'fixed\n'
    yield step('rerere', 'remaining')


def replay_refresh(command, touch):
    def run(r):
        import os
        r.write('a', b'base\n')
        r.write('b', b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'topic')
        r.write('a', b'changed\n')
        r.setup('commit', '-qam', 'topic edit')
        if command == 'cherry-pick':
            r.setup('switch', '-q', 'main')
        r.write('b', b'local\n')
        r.setup('commit', '-qam', 'local edit')
        if touch in ('racy', 'older'):
            stamp = max((r.root / f).stat().st_mtime_ns for f in ('a', 'b'))
            if touch == 'older':
                stamp += 3_000_000_000
            os.utime(r.root / '.git/index', ns=(stamp, stamp))
        elif touch:
            os.utime(r.root / 'b', (1577880000, 1577880000))
        for hook in ('post-index-change', 'reference-transaction'):
            path = '.git/hooks/' + hook
            r.write(path, b'#!/bin/sh\necho "${0##*/} $*" >&2\nif test "$1" = preparing; then cat >&2; fi\n')
            (r.root / path).chmod(0o755)
        yield step(command, '--no-edit', 'topic')
    return run


def am_empty_stop(r):
    divergence(r, False)
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    mail = r.setup('format-patch', '--stdout', '--always', '-1')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('am', data=mail)
    assert (r.root / '.git/rebase-apply/patch').read_bytes() == b''
    yield step('am', '--skip')
    assert not (r.root / '.git/rebase-apply').exists()


def am_separator_only(r):
    divergence(r, False)
    mail = (b'From: Test <test@example.org>\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n'
            b'Subject: missing diff\n\nbody\n---\n')
    yield step('am', data=mail)
    assert (r.root / '.git/rebase-apply/patch').read_bytes() == b'---\n'
    yield step('am', '--abort')


def am_folder_metadata(r):
    divergence(r, False)
    mail = r.setup('format-patch', '--stdout', '-1')
    r.setup('reset', '--hard', 'HEAD^')
    header = (b'From MAILER-DAEMON Tue Nov 14 22:13:20 2023\n'
              b'From: Mail System Internal Data <mail@example.org>\n'
              b'Date: Tue, 14 Nov 2023 22:13:20 +0000\nSubject: metadata\n\nfolder data\n\n')
    yield step('am', data=header + mail)
    assert r.setup('log', '-1', '--format=%s') == b'main\n'


def am_quit_incomplete(r):
    divergence(r, False)
    for name in ('next', 'last'):
        r.write('.git/rebase-apply/' + name, b'')
    yield step('am', '--quit')
    assert not (r.root / '.git/rebase-apply').exists()


def apply_add_add(r):
    divergence(r, False)
    patch = r.setup('diff', 'topic^', 'topic')
    r.write('topic', b'local\n')
    r.setup('add', 'topic')
    yield step('apply', '--3way', data=patch)
    assert len(r.setup('ls-files', '-u', '--', 'topic').splitlines()) == 2


def apply_recreate(r):
    divergence(r, False)
    r.write('new', b'replacement\n')
    r.setup('add', 'new')
    add = r.setup('diff', '--cached')
    r.write('new', b'old\n')
    r.setup('add', 'new')
    (r.root / 'new').unlink()
    delete = r.setup('diff')
    r.setup('checkout', '--', 'new')
    yield step('apply', '--3way', data=delete + add)
    assert (r.root / 'new').read_bytes() == b'replacement\n'


def am_apply_rerere(r):
    divergence(r, True)
    r.setup('config', 'rerere.enabled', 'true')
    mail = r.setup('format-patch', '--stdout', '-1', 'topic')
    patch = r.setup('diff', 'topic^', 'topic')
    assert r.call(r.git, ('am', '-3'), mail)[0] == 128
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('am', '--continue')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('apply', '--3way', data=patch)
    assert (r.root / 'file').read_bytes() == b'resolved\n'


def am_keep_abort(r):
    divergence(r, True)
    mail = r.setup('format-patch', '--stdout', '-1', 'topic')
    assert r.call(r.git, ('am', '-k', '-3'), mail)[0] == 128
    yield step('am', '--abort')
    assert not (r.root / '.git/rebase-apply').exists()


def replay_nil(r):
    divergence(r, True)
    interrupted(r, 'cherry-pick', 'topic')
    r.setup('checkout', 'HEAD', '--', 'file')
    yield step('cherry-pick', '--continue')
    assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == r.setup('rev-parse', 'topic')


def continue_revert(r):
    divergence(r, True)
    interrupted(r, 'revert', 'topic')
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('cherry-pick', '--continue')
    assert r.setup('log', '-1', '--format=%s') == b'Revert "topic"\n'


def replay_empty(r):
    divergence(r, False)
    yield step('cherry-pick', 'HEAD')
    yield step('cherry-pick', '--skip')
    yield step('cherry-pick', '--empty=drop', 'HEAD')
    yield step('cherry-pick', '--empty=keep', 'HEAD')
    yield step('cherry-pick', '--allow-empty', 'HEAD')


def pick_empty_option(r):
    divergence(r, False)
    original = r.setup('rev-parse', 'HEAD')
    for args in [('--empty',), ('--empty=', 'HEAD'), ('--empty', 'KEEP', 'HEAD'), ('--empty=unknown', 'HEAD')]:
        yield step('cherry-pick', *args)
    yield step('cherry-pick', '--empty', 'drop', 'HEAD')
    assert r.setup('rev-parse', 'HEAD') == original
    yield step('cherry-pick', '--empty', 'stop', 'HEAD')
    assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == original
    yield step('cherry-pick', '--skip')
    yield step('cherry-pick', '--empty=drop', '--empty', 'keep', 'HEAD')
    assert r.setup('rev-parse', 'HEAD^') == original


def pick_legacy_empty(r):
    divergence(r, False)
    r.setup('tag', 'original')
    original = r.setup('rev-parse', 'HEAD')
    legacy = '--keep-redundant-commits'
    cancel = '--no-keep-redundant-commits'
    for depth, args in enumerate([(legacy, '--empty=drop'), ('--empty=drop', legacy),
                                  (legacy, '--empty', 'stop'), ('--empty=keep', cancel),
                                  (legacy, '--no-allow-empty')], 1):
        yield step('cherry-pick', *args, 'original')
        assert r.setup('rev-parse', f'HEAD~{depth}') == original
        assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'original^{tree}')
    before = r.setup('rev-parse', 'HEAD')
    yield step('cherry-pick', '--empty=drop', legacy, cancel, 'original')
    assert r.setup('rev-parse', 'HEAD') == before
    yield step('cherry-pick', legacy, cancel, 'original')
    assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == original
    yield step('cherry-pick', '--skip')


def pick_initial_empty(r):
    divergence(r, False)
    r.setup('commit', '--allow-empty', '-qm', 'initially empty')
    original = r.setup('rev-parse', 'HEAD')
    yield step('cherry-pick', '--allow-empty', '--no-allow-empty', '--empty=drop', 'HEAD')
    assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == original
    yield step('cherry-pick', '--skip')
    yield step('cherry-pick', '--empty=keep', '--no-allow-empty', 'HEAD')
    assert r.setup('rev-parse', 'HEAD^') == original
    yield step('cherry-pick', '--no-allow-empty', '--allow-empty', '--empty=drop', 'HEAD')
    assert r.setup('rev-parse', 'HEAD~2') == original


def pick_saved_empty(mode):
    def run(r):
        divergence(r, True)
        original = r.setup('rev-parse', 'HEAD')
        tree = r.setup('rev-parse', 'HEAD^{tree}')
        args = ['--keep-redundant-commits', '--empty=drop']
        if mode == 'reverse':
            args.reverse()
        if mode == 'cancel':
            args.append('--no-keep-redundant-commits')
        if mode == 'message':
            args.append('--allow-empty-message')
        if mode == 'git':
            interrupted(r, 'cherry-pick', *args, 'topic', 'main')
        else:
            yield step('cherry-pick', *args, 'topic', 'main')
        seq = r.root/'.git/sequencer'
        keys = (seq/'opts').read_bytes().splitlines()
        assert b'\tdrop-redundant-commits = true' in keys
        for key in (b'allow-empty', b'keep-redundant-commits'):
            assert (b'\t'+key+b' = true' in keys) == (mode != 'cancel')
        assert (b'\tallow-empty-message = true' in keys) == (mode == 'message')
        yield step('cherry-pick', '--skip')
        assert not seq.exists()
        assert r.setup('rev-parse', 'HEAD' if mode == 'cancel' else 'HEAD^') == original
        assert r.setup('rev-parse', 'HEAD^{tree}') == tree
    return run


RAW_PICK = b'topic  \n\n# comment\n\n\nbody  \n\n'


def cleanup_source(r, conflict=False):
    divergence(r, conflict)
    r.setup('switch', '-q', 'topic')
    if conflict:
        r.write('tail', b'tail\n')
        r.setup('add', 'tail')
    r.setup('commit', *([] if conflict else ['--amend']), '-q', '--cleanup=verbatim', '-m', RAW_PICK.decode())
    r.setup('switch', '-q', 'main')


def check_cleanup(r, mode):
    actual = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
    if mode == 'verbatim':
        assert actual == RAW_PICK, actual
    elif mode in ('strip', 'default'):
        assert actual == b'topic\n\nbody\n', actual
    else:
        assert actual == b'topic\n\n# comment\n\nbody\n', actual


def pick_cleanup(mode, source):
    def run(r):
        cleanup_source(r)
        args = ['--cleanup='+mode]
        if source == 'config':
            r.setup('config', 'commit.cleanup', mode)
            args = []
        elif source == 'cancel':
            r.setup('config', 'commit.cleanup', mode)
            args = ['--cleanup=strip', '--no-cleanup']
        elif source == 'override':
            r.setup('config', 'commit.cleanup', 'verbatim')
            args = ['--cleanup=invalid', '--cleanup', mode]
        yield step('cherry-pick', *args, 'topic')
        check_cleanup(r, mode)
    return run


def saved_cleanup(mode, git):
    def run(r):
        cleanup_source(r, True)
        args = ['cherry-pick', '--cleanup', mode, 'topic^', 'topic']
        if git:
            interrupted(r, *args)
        else:
            yield step(*args)
        seq = r.root/'.git/sequencer'
        saved = 'strip' if mode == 'default' else mode
        assert (seq/'opts').read_text() == '[options]\n\tdefault-msg-cleanup = '+saved+'\n'
        assert (b'>8' in (r.root/'.git/MERGE_MSG').read_bytes()) == (mode == 'scissors')
        r.setup('config', 'commit.cleanup', 'whitespace' if mode == 'verbatim' else 'verbatim')
        yield step('cherry-pick', '--skip')
        assert not seq.exists() and (r.root/'tail').read_bytes() == b'tail\n'
        check_cleanup(r, mode)
    return run


def edited_cleanup(command, mode):
    def run(r):
        cleanup_source(r)
        r.setup('config', 'commit.cleanup', mode)
        r.env['GIT_EDITOR'] = ':'
        pick = command == 'cherry-pick'
        yield step(command, '-e', '--cleanup=strip', 'topic' if pick else 'HEAD')
        draft = (r.root/'.git/COMMIT_EDITMSG').read_bytes()
        actual = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
        if mode in ('whitespace', 'verbatim'):
            assert b'will be kept;' in draft and b'will be kept;' in actual
        else:
            assert (b'>8' in draft) == (mode == 'scissors')
            if pick:
                check_cleanup(r, mode)
            assert b'>8' not in actual
    return run


def cleanup_hook(r):
    cleanup_source(r)
    r.setup('switch', '-q', 'topic')
    r.setup('commit', '--amend', '-q', '--cleanup=verbatim', '-m', '\n \n  '+RAW_PICK.decode())
    r.setup('switch', '-q', 'main')
    r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
printf '# hook  \\n\\n' >>"$1"
''').chmod(0o755)
    yield step('cherry-pick', '--cleanup=verbatim', 'topic')
    actual = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[1]
    assert actual == b'  '+RAW_PICK+b'# hook  \n\n', actual


def cleanup_errors(r):
    cleanup_source(r)
    before = r.setup('rev-parse', 'HEAD')
    for command, rev in [('cherry-pick', 'topic'), ('revert', 'HEAD')]:
        yield step(command, '--cleanup')
        yield step(command, '--cleanup=', rev)
        yield step(command, '--cleanup', 'STRIP', rev)
        assert r.setup('rev-parse', 'HEAD') == before and not r.setup('status', '--porcelain')
        assert not (r.root/'.git/sequencer').exists()


def pick_empty_errors(r):
    divergence(r, False)
    before = r.setup('rev-parse', 'HEAD')
    for flag in ('allow-empty', 'allow-empty-message', 'keep-redundant-commits'):
        for prefix in ('--', '--no-'):
            yield step('cherry-pick', prefix+flag+'=false', 'topic')
    for invalid in ('--no-empty', '--no-empty=drop'):
        yield step('cherry-pick', invalid, 'topic')
    assert r.setup('rev-parse', 'HEAD') == before and not r.setup('status', '--porcelain')
    yield step('cherry-pick', '--allow-empty-message', '--no-allow-empty-message', 'topic')
    assert r.setup('rev-parse', 'HEAD^') == before


SIGNOFF_ONLY = b'Signed-off-by: A <a@example.org>\n\nSigned-off-by: B <b@example.org>\n'


def pick_unedited_message(mode):
    def run(r):
        divergence(r, False)
        r.setup('switch', '-q', 'topic')
        text = SIGNOFF_ONLY.decode() if mode == 'signoff' else ''
        r.setup('commit', '--amend', '--allow-empty-message', '-m', text)
        r.setup('switch', '-q', 'main')
        original = r.setup('rev-parse', 'HEAD')
        flag = '--allow-empty-message' if mode == 'allow' else '--no-allow-empty-message'
        yield step('cherry-pick', '--no-edit', flag, 'topic')
        assert r.setup('rev-parse', 'HEAD^') == original
        assert r.setup('log', '-1', '--format=%B').strip() == text.encode().strip()
    return run


def replay_blank_editor(command, mode):
    def run(r):
        divergence(r, False)
        original = r.setup('rev-parse', 'HEAD')
        args = ['--edit']
        if mode == 'allow':
            args.append('--allow-empty-message')
        elif mode == 'negate':
            args.extend(['--allow-empty-message', '--no-allow-empty-message'])
        text = SIGNOFF_ONLY if mode == 'signoff' else b'  \n# discarded\n'
        if mode == 'subject':
            text = b'subject\n\n'+SIGNOFF_ONLY
        r.env['GIT_EDITOR'] = "printf '"+text.decode()+"' >"
        yield step(command, *args, 'topic' if command == 'cherry-pick' else 'HEAD')
        if mode == 'subject':
            assert r.setup('rev-parse', 'HEAD^') == original
            assert r.setup('log', '-1', '--format=%B').strip() == text.strip()
        else:
            assert r.setup('rev-parse', 'HEAD') == original
            assert r.setup('diff', '--cached', '--name-only') == (b'topic\n' if command == 'cherry-pick' else b'file\n')
    return run


def resolution_signoff_only(command):
    def run(r):
        divergence(r, True)
        original = r.setup('rev-parse', 'HEAD')
        interrupted(r, command, 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        r.write('.git/MERGE_MSG', SIGNOFF_ONLY)
        r.env['GIT_EDITOR'] = ':'
        yield step(command, '--continue')
        assert r.setup('rev-parse', 'HEAD') == original and r.setup('show', ':file') == b'resolved\n'
        r.write('.git/MERGE_MSG', b'resolution\n\n'+SIGNOFF_ONLY)
        yield step(command, '--continue')
        assert r.setup('rev-parse', 'HEAD^1') == original
        assert r.setup('log', '-1', '--format=%s') == b'resolution\n'
    return run


def commit_signoff_only(r):
    divergence(r, False)
    original = r.setup('rev-parse', 'HEAD')
    text = SIGNOFF_ONLY.decode()
    yield step('commit', '--allow-empty', '-m', text)
    assert r.setup('rev-parse', 'HEAD') == original
    yield step('commit', '--allow-empty', '--allow-empty-message', '-m', text)
    yield step('commit', '--allow-empty', '--cleanup=verbatim', '-m', text)
    assert r.setup('rev-parse', 'HEAD~2') == original


def replay_abort(r):
    divergence(r, True)
    interrupted(r, 'cherry-pick', 'topic')
    yield step('cherry-pick', '--abort')
    interrupted(r, 'revert', 'topic')
    yield step('revert', '--skip')


def range_abort(r):
    divergence(r, False)
    r.setup('switch', '-q', 'topic')
    r.write('file', b'conflict\n')
    r.setup('commit', '-qam', 'second')
    r.setup('switch', '-q', 'main')
    interrupted(r, 'cherry-pick', '-x', 'main..topic')
    yield step('cherry-pick', '--abort')


def replay_middle(control, touch=False):
    def run(r):
        import os
        r.write('a', b'a\n')
        r.write('b', b'b\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'topic')
        r.write('b', b'topic b\n')
        r.setup('commit', '-qam', 'first')
        r.write('a', b'topic a\n')
        r.setup('commit', '-qam', 'second')
        r.write('c', b'third\n')
        r.setup('add', 'c')
        r.setup('commit', '-qm', 'third')
        r.setup('switch', '-q', 'main')
        r.write('a', b'main a\n')
        r.setup('commit', '-qam', 'main edit')
        interrupted(r, 'cherry-pick', 'topic~2', 'topic~', 'topic')
        if touch:
            os.utime(r.root / 'b', (1577880000, 1577880000))
        for hook in ('post-index-change', 'reference-transaction'):
            path = '.git/hooks/' + hook
            r.write(path, b'#!/bin/sh\necho "${0##*/} $*" >>.git/events\nif test "$1" = preparing; then cat >>.git/events; fi\n')
            (r.root / path).chmod(0o755)
        yield step('cherry-pick', control)
    return run


def range_stop(r):
    divergence(r, True)
    r.setup('switch', '-q', 'topic')
    r.write('extra', b'next\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'second')
    r.setup('switch', '-q', 'main')
    interrupted(r, 'cherry-pick', '-x', 'main..topic')


def replay_draft_series(command, resume):
    def run(r):
        pick = command == 'cherry-pick'
        if resume:
            range_stop(r)
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            args = [command, '--continue']
        else:
            divergence(r, False)
            r.setup('switch', '-q', 'topic')
            r.write('extra', b'next\n')
            r.setup('add', 'extra')
            r.setup('commit', '-qm', 'second')
            if pick:
                r.setup('switch', '-q', 'main')
            args = [command, 'topic~2..topic']
        head = r.setup('rev-parse', 'HEAD')
        # Each atomic hook save becomes the next pick's starting draft, not a peer takeover.
        r.write('.git/hooks/prepare-commit-msg', b'''#!/bin/sh
set -e
echo prepared >>.git/events
cp "$1" "$1.new"
echo added >>"$1.new"
mv "$1.new" "$1"
''').chmod(0o755)
        yield step(*args)
        assert r.setup('rev-parse', 'HEAD~2') == head
        assert (r.root/'.git/events').read_bytes() == b'prepared\nprepared\n'
        for rev in ('HEAD', 'HEAD~'):
            assert r.setup('log', '-1', '--format=%B', rev).endswith(b'added\n\n')
        assert not (r.root/'.git/sequencer').exists()
    return run


def range_skip(r):
    range_stop(r)
    yield step('cherry-pick', '--skip')


def unverified_progress(name, step_number, repos, args, a, b, before, candidate):
    """Prove a specific refusal, never equality. Run all recovery commands on copies."""
    import copy
    import shutil
    from pathlib import Path
    from tempfile import TemporaryDirectory

    if (name, step_number) not in (('sequence.todo-lock', 2), ('sequence.range-nil-reset', 1)):
        return False
    left, right = repos
    if args != ('cherry-pick', '--continue') or a[0] != 0 or b[:2] != (128, b'') or right.state(raw=True) != before:
        return False
    origin = name == 'sequence.range-nil-reset'
    source = right.setup('rev-parse', 'topic^').strip()
    manual = (b'-x ' if origin else b'') + source
    expected_error = (b'fatal: cannot verify the pending pick was committed: pick ' + source +
                      b". Save edits and inspect 'git status'.\nUse 'git cherry-pick --skip' to omit this row, "
                      b"run 'git cherry-pick " + manual + b"' by hand then 'git cherry-pick --continue', "
                      b"or use 'git cherry-pick --abort'\n")
    if b[2] != expected_error:
        return False
    # Neither the reset nor a failed skip advanced the current row at the starting tip.
    start = right.setup('rev-parse', 'HEAD')
    todo = (b'pick ' + right.setup('rev-parse', '--short', 'topic^').strip() + b' topic\n' +
            b'pick ' + right.setup('rev-parse', '--short', 'topic').strip() + b' second\n')
    journal = {'head': start, 'abort-safety': start, 'todo': todo}
    if origin:
        journal['opts'] = b'[options]\n\trecord-origin = true\n'
    if {p.name: p.read_bytes() for p in (right.root/'.git/sequencer').iterdir()} != journal:
        return False
    if right.call(right.git, ('rev-parse', '--verify', '--quiet', 'CHERRY_PICK_HEAD')) != (1, b'', b''):
        return False

    def clone(base):
        repo = copy.copy(right)
        repo.base = base
        repo.env = dict(right.env, HOME=str(base))
        repo.root = repo.cwd = shutil.copytree(right.root, base/'repo', symlinks=True)
        return repo

    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        # Build the expected Git result without --continue or any progress inference.
        tail = clone(base/'tail')
        tail.setup('cherry-pick', '--quit')
        pick = ('cherry-pick', '-x', 'topic') if origin else ('cherry-pick', 'topic')
        if tail.call(tail.git, pick) != a or tail.state() != left.state():
            return False
        end = tail.setup('rev-parse', 'HEAD')
        if end == start or tail.setup('rev-parse', 'HEAD^') != start:
            return False
        for action, target in (('--abort', start), ('--skip', end)):
            git, native = clone(base/('git'+action)), clone(base/('native'+action))
            command = ('cherry-pick', action)
            expected = git.call(git.git, command)
            if expected[0] != 0 or native.call(candidate, command) != expected or native.state() != git.state():
                return False
            if native.setup('rev-parse', 'HEAD', 'main') != target*2 or (native.root/'.git/sequencer').exists():
                return False
            native.setup('fsck', '--strict')
    return right.state(raw=True) == before


def range_nil_reset(r):
    range_stop(r)
    r.setup('checkout', 'HEAD', '--', 'file')
    interrupted(r, 'cherry-pick', '--continue')
    r.setup('reset')
    yield step('cherry-pick', '--continue')
    assert (r.root/'extra').read_bytes() == b'next\n' and not (r.root/'.git/sequencer').exists()



def fixup_of_fixup(r):
    """A fixup that names a moved fixup follows it, ahead of later ones of the same target."""
    seed(r)
    r.write('a', b'to fixup\n')
    r.setup('commit', '-qam', 'to-fixup')
    r.setup('commit', '-q', '--allow-empty', '--squash', 'HEAD', '-m', 'X')
    r.setup('commit', '-q', '--allow-empty', '--squash', 'HEAD^', '-m', 'Y')
    for back, body in (('HEAD^', 'Z'), ('HEAD^^', 'W')):
        target = r.setup('rev-parse', back).strip().decode()
        r.setup('commit', '-q', '--allow-empty', '-m', 'squash! '+target, '-m', body)
    yield step('rebase', '-ki', '--autosquash', 'HEAD~5')
    yield cat



def unborn_pick(r):
    """A pick onto a branch without commits makes its first commit."""
    seed(r)
    r.setup('switch', '-q', '--orphan', 'unborn')
    yield step('cherry-pick', 'main')
    yield cat


def signed_replacement(r):
    """--signoff also signs the message that fixup -C puts in place."""
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('a', b'third\n')
    r.setup('commit', '-qam', 'amend! second', '-m', 'reworded')
    r.write('a', b'fourth\n')
    r.setup('commit', '-qam', 'squash! second', '-m', 'and more')
    r.env['GIT_EDITOR'] = 'cp "$1" seen; :'
    yield step('rebase', '-ki', '--autosquash', '--signoff', 'HEAD~3')
    yield step('log', '--format=%B')



def octopus_autostash(r):
    """An octopus merge saves local edits of a path it has to move."""
    lines = [b'%d\n' % i for i in range(1, 10)]
    r.write('file', b''.join(lines))
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'base')
    for number, at in enumerate((0, 4, 8), 1):
        r.setup('switch', '-qc', 'c%d' % number, 'main')
        r.write('file', b''.join(lines[:at] + [b'c%d\n' % number] + lines[at + 1:]))
        r.setup('commit', '-qam', 'c%d' % number)
    r.setup('switch', '-q', 'c1')
    r.write('file', b''.join([b'c1\n'] + lines[1:8] + [b'local\n']))
    yield step('merge', '--autostash', '-q', 'c2', 'c3')
    yield diff


cases = {**{'sequence.ignored-' + mode: ignored(mode) for mode in
            ('ff', 'ffstash', 'ffkeep', 'div', 'divstash', 'divkeep', 'pick', 'revert', 'rebase', 'rebasestash')},
         **{'merge.squash-autostash-' + mode: squash_autostash(mode) for mode in ('ff', 'div', 'conflict')},
         'merge.divblocked': autostash_blocked(True), 'merge.ffblocked': autostash_blocked(False),
         **{'merge.autostash-' + mode: autostash(mode) for mode in ('ff', 'clean', 'abort', 'quit')},
         'sequence.rebase-edit-branch': rebase_edit(False), 'sequence.rebase-edit-detached': rebase_edit(True),
         **{'sequence.rules-' + mode: replay_rules(mode) for mode in ('removed', 'add', 'drop', 'diradd', 'dirdrop')},
         'merge-tree.bad-inputs': tree_bad_inputs,
         'merge.backup-staged': strategy_backup(True), 'merge.backup-dirty': strategy_backup(False),
         'merge.backup-both': staged_and_dirty_backup,
         'merge.stat-config': merge_stat_config, 'sequence.rebase-fork-tag': rebase_fork_tag,
         **{'sequence.rebase-empty-' + mode: rebase_empty(mode) for mode in ('drop', 'keep', 'stop', 'ask', 'skip', 'interactive', 'exec', 'reapply', 'discard')},
         'sequence.rebase-editor-failure': rebase_editor_failure,
         'sequence.rebase-hook-edits': rebase_hook_edits,
         'sequence.rebase-under-am': rebase_under_am,
         **{'sequence.reflog-' + b + '-' + c: rebase_custom_reflog(b, c)
            for b in ('merge', 'apply') for c in ('continue', 'skip', 'abort')},
         'sequence.apply-saved-author': apply_saved_author,
         'sequence.apply-redundant-quiet': apply_redundant('quiet'),
         'sequence.apply-redundant-start': apply_redundant('start'),
         'sequence.apply-redundant-skip': apply_redundant('skip'),
         'sequence.apply-redundant-add': apply_redundant('add'),
         'sequence.apply-redundant-modify': apply_redundant('modify'),
         'sequence.apply-redundant-delete': apply_redundant('delete'),
         'sequence.apply-add-conflict': apply_add_conflict,
         'sequence.apply-stale-head': apply_stale_head,
         **{'sequence.apply-next-' + c: apply_second_conflict('--' + c) for c in ('skip', 'continue')},
         **{'sequence.apply-stop-' + c: rebase_apply_recover('--' + c, True)
            for c in ('abort', 'quit', 'skip', 'continue')},
         'sequence.backend-default': configured_backend('apply'),
         'sequence.backend-negative': configured_backend('apply', '--no-update-refs'),
         'sequence.backend-explicit': configured_backend('apply', '--apply'),
         'sequence.backend-merge': configured_backend('merge', '--merge'),
         'sequence.backend-strategy': configured_backend('merge', '--strategy=ort'),
         'sequence.backend-strategy-short': configured_backend('merge', '-s', 'ort'),
         'sequence.backend-theirs': configured_backend('theirs', '-Xtheirs'),
         'sequence.backend-ours': configured_backend('ours', '-X', 'ours'),
         'sequence.backend-option': configured_backend('theirs', '--strategy-option=theirs'),
         'sequence.backend-invalid': configured_backend('invalid', '--apply', '-Xtheirs'),
         'sequence.backend-invalid-reverse': configured_backend('invalid', '--strategy=ort', '--apply'),
         'sequence.backend-ignore': configured_backend('merge', '--ignore-whitespace'),
         'sequence.backend-update': configured_backend('merge', '--update-refs'),
         'sequence.backend-graph': configured_backend('merge', '--rebase-merges'),
         'sequence.backend-empty': configured_backend('merge', '--empty=keep'),
         'sequence.rebase-apply-companion': rebase_apply_companion,
         'sequence.rebase-apply-obstructed-skip': rebase_apply_obstructed('--skip'),
         'sequence.rebase-apply-obstructed-continue': rebase_apply_obstructed('--continue'),
         'sequence.rebase-apply-abort': rebase_apply_recover('--abort'),
         'sequence.rebase-apply-quit': rebase_apply_recover('--quit'),
         'sequence.rebase-apply-skip': rebase_apply_recover('--skip'),
         'sequence.rebase-apply-continue': rebase_apply_recover('--continue'),
         'sequence.rebase-dots': rebase_dots, 'sequence.deferred': deferred,
         **{'sequence.rebase-resumed-labels-'+k: resumed_labels(k) for k in (
             'initial', 'short', 'pick', 'reword', 'exec', 'reset', 'abort', 'quit')},
         **{'sequence.rebase-labels-' + op: rebase_labels(op) for op in ('start', 'abort', 'quit', 'continue', 'skip', 'detached')},
         'sequence.rebase-graph': rebase_graph, 'sequence.rebase-graph-edit': lambda r: rebase_graph(r, True),
         **{'sequence.rebase-fork-resolve-' + pos: rebase_fork_resolve(pos) for pos in ('common', 'side', 'main')},
         'sequence.rebase-graph-pause': lambda r: rebase_graph(r, edit='pause'),
         'sequence.rebase-graph-tail': lambda r: rebase_graph(r, tail=True),
         'sequence.rebase-graph-amend': lambda r: rebase_graph(r, edit=True, tail=True),
         **{'sequence.rebase-clean-reword-'+k: rebase_cleanup('reword', k) for k in ('strip', 'whitespace', 'scissors', 'verbatim', 'default')},
         **{'sequence.rebase-clean-plain-'+k: rebase_cleanup('reword', k, False) for k in ('strip', 'whitespace', 'scissors', 'verbatim')},
         **{'sequence.rebase-clean-resume-'+k: rebase_cleanup('continue', k) for k in ('strip', 'whitespace', 'scissors', 'verbatim')},
         **{'sequence.rebase-clean-squash-'+k: rebase_cleanup('squash', k) for k in ('strip', 'whitespace', 'scissors', 'verbatim')},
         **{'sequence.rebase-clean-pick-'+k: rebase_direct_cleanup(k) for k in ('strip', 'whitespace', 'scissors', 'verbatim', 'default')},
         **{'sequence.rebase-clean-replace-'+k: rebase_direct_cleanup(k, 'fixup -C') for k in ('strip', 'whitespace', 'scissors', 'verbatim')},
         **{'sequence.rebase-clean-hook-'+k: rebase_cleanup_hook(k) for k in ('strip', 'whitespace', 'verbatim')},
         **{'sequence.rebase-clean-conflict-'+k: rebase_cleanup_conflict(k) for k in ('strip', 'scissors')},
         **{'sequence.rebase-clean-edit-'+k: rebase_cleanup_edit(k) for k in ('strip', 'whitespace', 'scissors', 'verbatim')},
         'sequence.rebase-clean-empty-pick': rebase_cleanup_empty('pick'),
         'sequence.rebase-clean-empty-fixup': rebase_cleanup_empty('fixup -C'),
         'sequence.rebase-clean-empty-reword': rebase_cleanup_empty('reword'),
         'sequence.rebase-clean-signoff': rebase_cleanup_signoff,
         'sequence.rebase-auto-body': rebase_auto('reword'),
         'sequence.rebase-auto-first': rebase_auto('reword', 'first'),
         'sequence.rebase-auto-tail': rebase_auto('reword', 'tail'),
         'sequence.rebase-auto-last': rebase_auto('reword', 'last'),
         'sequence.rebase-auto-spaces': rebase_auto('reword', 'spaces'),
         'sequence.rebase-auto-status': rebase_auto('reword', 'status'),
         'sequence.rebase-auto-alias': rebase_auto('reword', 'alias'),
         'sequence.rebase-auto-editor': rebase_auto('reword', 'editor'),
         'sequence.rebase-auto-hook': rebase_auto('reword', 'hook'),
         'sequence.rebase-auto-squash': rebase_auto('squash'),
         'sequence.rebase-auto-fixup': rebase_auto('fixup -c'),
         'sequence.rebase-auto-resolve': rebase_auto('continue'),
         'sequence.rebase-auto-resolve-editor': rebase_auto('continue', 'editor'),
         'sequence.rebase-auto-resolve-hook': rebase_auto('continue', 'hook'),
         'sequence.rebase-auto-full': rebase_message_failure('reword', True),
         'sequence.rebase-auto-full-squash': rebase_message_failure('squash', True),
         'sequence.rebase-auto-full-fixup': rebase_message_failure('fixup -c', True),
         'sequence.rebase-auto-full-replay': rebase_message_failure('reword', True, replay=True),
         'sequence.rebase-auto-full-resolve': rebase_message_failure('continue', True),
         'sequence.rebase-auto-signoff': rebase_message_failure('reword', False),
         'sequence.rebase-auto-signoff-squash': rebase_message_failure('squash', False),
         'sequence.rebase-auto-signoff-resolve': rebase_message_failure('continue', False),
         'sequence.rebase-reword': rebase_message(None), 'sequence.rebase-squash': rebase_message('squash'),
         'sequence.rebase-reword-reload': rebase_reword_reload,
         'sequence.rebase-reword-fold-reload': rebase_reword_fold_reload,
         'sequence.rebase-reschedule-merge': reschedule_merge,
         'sequence.rebase-fixup-edit': rebase_message('fixup -c'),
         'sequence.rebase-fixup': rebase_fixup(False), 'sequence.rebase-autosquash': rebase_fixup(True),
         'sequence.rebase-autosquash-subject': autosquash_subject,
         'sequence.rebase-invalid-instruction': invalid_instruction_format,
         **{'sequence.rebase-instruction-'+k: instruction_format(k) for k in INSTRUCTIONS},
         'sequence.rebase-skip-mapping': rebase_skip_mapping,
         'sequence.rebase-squash-resolution': rebase_squash_resolution,
         **{'sequence.rebase-fold-' + k: rebase_multi_fold(k) for k in ('sss', 'fsf', 'sff', 'fff')},
         **{'sequence.rebase-fold-conflict-' + k: rebase_fold_conflict(k) for k in ('ff', 'fs', 'f', 's')},
         'sequence.rebase-interrupted-squash': interrupted_squash(False),
         'sequence.rebase-interrupted-reorder': interrupted_squash(True),
         'sequence.rebase-amend-staged': rebase_amend_staged('topic'),
         'sequence.rebase-amend-fast': rebase_amend_staged('HEAD~'),
         'sequence.rebase-rr-abort': rebase_rerere_lock('abort'),
         'sequence.rebase-rr-skip': rebase_rerere_lock('skip'),
         'sequence.rebase-resolve-undo': rebase_resolve_undo,
         **{'sequence.graph-updates-' + m: graph_updates(m) for m in (
             'linear', 'linear-amend', 'linear-fail', 'linear-end', 'simple', 'one', 'spine', 'root', 'empty',
             'short', 'amend', 'multi', 'hook', 'pause', 'mid', 'abort', 'delete', 'non', 'rename', 'custom',
             'config', 'fail', 'non-fail', 'non-short')},
         'sequence.update-editor-pre': update_editor('pre'),
         'sequence.update-editor-move': update_editor('move'),
         'sequence.update-editor-delete': update_editor('delete'),
         'sequence.update-editor-drop': update_editor('drop'),
         'sequence.update-editor-break': update_editor('break'),
         'sequence.rebase-updates': rebase_updates(False), 'sequence.rebase-updates-stop': rebase_updates(True),
         'sequence.rebase-autostash': rebase_autostash(False),
         'sequence.rebase-return-merge': rebase_return_observer(False),
         'sequence.rebase-return-apply': rebase_return_observer(True),
         **{'sequence.rebase-autostash-other-' + k: rebase_other_stash(k)
            for k in ('noop', 'checkout', 'ff', 'exec', 'normal', 'abort')},
         'sequence.rebase-autostash-abort': rebase_autostash(True),
         'sequence.rebase-attached-abort': attached_abort, 'sequence.rebase-noop': noop_range,
         **{'sequence.rebase-track-' + kind: tracked_rebase(kind) for kind in ('missing', 'remote', 'local', 'deleted', 'keep', 'explicit')},
         'sequence.rebase-upstream-advanced': upstream_advanced,
         'sequence.rebase-local-tag': local_upstream('tag'),
         'sequence.rebase-local-metadata': local_upstream('metadata'),
         'sequence.rebase-local-remote': local_upstream('remote'),
         'sequence.rebase-local-ambiguous': local_upstream('ambiguous'),
         'sequence.rebase-local-same': local_upstream('same'),
         'sequence.rebase-local-no-fork': local_upstream('no-fork'),
         'sequence.rebase-local-missing': local_upstream('missing'),
         'sequence.rebase-local-qualified': local_upstream('qualified'),
         'sequence.rebase-local-explicit': local_upstream('explicit'),
         'sequence.rebase-local-quiet-same': local_upstream('quiet-same'),
         'sequence.rebase-local-quiet-distinct': local_upstream('quiet-distinct'),
         'sequence.rebase-local-quiet-explicit': local_upstream('quiet-explicit'),
         **{'sequence.rebase-other-' + key: other_branch(key) for key in ('same', 'ff', 'clean', 'conflict', 'detached', 'current')},
         **{'sequence.rebase-future-' + kind: future_graph(kind) for kind in ('merge', 'reset', 'update')},
         'sequence.rebase-detached-abort': detached_abort, 'sequence.rebase-exec': rebase_exec, 'sequence.rebase-exec-dirty': rebase_exec_dirty,
         'sequence.rebase-interactive': rebase_interactive,
         'sequence.rebase-edit-todo': rebase_edit_todo, 'sequence.rebase-hooks': rebase_hooks, 'merge.fetched': fetched_merge, 'sequence.rebase-bases': rebase_bases, 'sequence.rebase-root-onto': rebase_root_onto,
         'sequence.random-rebase': random_history('rebase'), 'sequence.random-merge': random_history('merge'),
         'sequence.rerere-commit': rerere_commit, 'sequence.staged': staged_replay,
         'sequence.linked': linked_replay, 'sequence.dirty': dirty_replay, 'sequence.blocked': blocked_replay, 'sequence.lock': locked_replay,
         **{'sequence.apply-series-' + m: apply_series(m) for m in ('diverged', 'upstream', 'quiet', 'onto')},
         'sequence.apply-forward': apply_forward(['forward']),
         'sequence.apply-forced': apply_forward(['--no-ff', 'main']),
         'sequence.apply-forced-keep': apply_forward(['--no-ff', '--keep-base', 'main']),
         'sequence.apply-forward-quiet': apply_forward(['-q', 'forward']),
         'sequence.rebase-read-tree': rebase_read_tree,
         **{'sequence.missing-' + key: missing_todo(key) for key in ('warn', 'error', 'invalid')},
         'sequence.flatten': flatten_merges(False), 'sequence.flatten-advanced': flatten_merges(True),
         'sequence.rebase-notes': rebase_notes(False), 'sequence.rebase-notes-fold': rebase_notes(True),
         **{'sequence.sign-' + cmd + '-' + str(on): replay_sign(cmd, on)
            for cmd in ('cherry-pick', 'revert') for on in (True, False)},
         **{'sequence.sign-series-' + cmd + '-' + mode: signed_series(cmd, mode)
            for cmd in ('cherry-pick', 'revert')
            for mode in ('option', 'long', 'default', 'config', 'both', 'off', 'late', 'late-off', 'saved', 'quoted',
                         'ssh', 'x509', 'skip', 'abort', 'both-from-git', 'both-to-git', 'quoted-from-git',
                         'quoted-to-git')},
         **{'sequence.sign-failure-' + cmd + '-' + mode: replay_sign_failure(cmd, mode)
            for cmd in ('cherry-pick', 'revert')
            for mode in ('single', 'series', 'missing', 'edit', 'format', 'resolution', 'trust-edit',
                         'trust-resolution')},
         'sequence.pick-options': pick_options, 'sequence.pick-in-exec': pick_in_exec,
         'sequence.loose-range': loose_range, 'sequence.packed-replay': packed_replay,
         **{'sequence.pick-forward-' + k: pick_forward(k) for k in ('unborn', 'merge', 'direct', 'diverged')},
         'sequence.pick-forward-range': pick_forward_series('range'),
         'sequence.pick-forward-unborn-series': pick_forward_series('unborn'),
         'sequence.pick-forward-drop': pick_forward_series('drop'),
         'sequence.pick-forward-mainline': pick_forward_series('mainline'),
         'sequence.pick-forward-one': pick_forward_series('one'),
         'sequence.pick-forward-mixed': pick_forward_series('mixed'),
         'sequence.pick-forward-empty': pick_forward_series('empty'),
         'sequence.pick-forward-staged': pick_forward_series('staged'),
         'sequence.pick-forward-blocked': pick_forward_series('blocked'),
         'sequence.pick-forward-single-blocked': pick_forward_series('single-blocked'),
         'sequence.pick-forward-skip': pick_forward_series('skip'),
         'sequence.pick-forward-continue': pick_forward_series('continue'),
         'sequence.pick-forward-abort': pick_forward_series('abort'),
         'sequence.walk-limit': replay_walk('limit'),
         'sequence.walk-reverse': replay_walk('reverse'),
         'sequence.walk-overlap': replay_walk('overlap'),
         'sequence.walk-first': replay_walk('first'),
         'sequence.walk-only': replay_walk('only'),
         'sequence.walk-parents': replay_walk('parents'),
         'sequence.walk-linear': replay_walk('linear'),
         'sequence.walk-date': replay_walk('date'),
         'sequence.walk-topo': replay_walk('topo'),
         'sequence.walk-since': replay_walk('since'),
         'sequence.walk-until': replay_walk('until'),
         'sequence.walk-filter': replay_walk('filter'),
         'sequence.walk-sorted': replay_walk('sorted'),
         'sequence.walk-unsorted': replay_walk('unsorted'),
         'sequence.walk-late': replay_walk('late'),
         'sequence.walk-resume-walk': replay_walk('resume-walk'),
         'sequence.walk-count-walk': replay_walk('count-walk'),
         'sequence.walk-reset-parents': replay_walk('reset-parents'),
         'sequence.walk-exclude-first': replay_walk('exclude-first'),
         'sequence.walk-resume': replay_walk('resume'),
         'sequence.walk-skip': replay_walk('skip'),
         'sequence.walk-stdin': replay_walk('stdin'),
         'sequence.walk-tags': replay_walk('tags'),
         'sequence.walk-branches': replay_walk('branches'),
         'sequence.walk-stdin-group': replay_walk('stdin-group'),
         'sequence.walk-group-invalid': replay_walk('group-invalid'),
         'sequence.walk-glob': replay_walk('glob'),
         'sequence.walk-single': replay_walk('single'),
         'sequence.walk-empty-group': replay_walk('empty-group'),
         'sequence.walk-one-group': replay_walk('one-group'),
         'sequence.walk-many': replay_walk('many'),
         'sequence.walk-empty': replay_walk('empty'),
         'sequence.walk-revert-limit': replay_walk('revert-limit'),
         'sequence.walk-revert-first': replay_walk('revert-first'),
         'sequence.input-bounds': replay_input('bounds'),
         'sequence.input-resume': replay_input('resume'),
         'sequence.input-resume-count': replay_input('resume-count'),
         'sequence.input-isolated': replay_input('isolated'),
         'sequence.input-cancel': replay_input('cancel'),
         'sequence.input-parents': replay_input('parents'),
         'sequence.input-parent-range': replay_input('parent-range'),
         'sequence.input-exclude-parents': replay_input('exclude-parents'),
         'sequence.input-count': replay_input('count'),
         'sequence.input-limit': replay_input('limit'),
         'sequence.input-signed': replay_input('signed'),
         'sequence.input-reverse': replay_input('reverse'),
         'sequence.input-stdin': replay_input('stdin'),
         'sequence.input-splice': replay_input('splice'),
         'sequence.input-duplicate': replay_input('duplicate'),
         'sequence.input-blank': replay_input('blank'),
         'sequence.input-exclude': replay_input('exclude'),
         'sequence.input-explicit': replay_input('explicit'),
         'sequence.input-invalid': replay_input('invalid'),
         'sequence.input-one': replay_input('one'),
         'sequence.input-alias': replay_input('alias'),
         'sequence.input-stdin-one': replay_input('stdin-one'),
         'sequence.input-revert-count': replay_input('revert-count'),
         'sequence.input-revert-stdin': replay_input('revert-stdin'),
         **{'sequence.advice-' + c + '-' + m: replay_advice(c, m)
            for c in ('cherry-pick', 'revert') for m in ('help', 'config', 'cli')},
         'sequence.todo-lock': locked_todo('cherry-pick'), 'sequence.rebase-todo-lock': locked_todo('rebase'),
         **{'sequence.rebase-root-' + k: rebase_root_order(k) for k in ('reword', 'new', 'newword', 'reorder', 'move')},
         **{'sequence.rebase-root-graph-'+k: root_graph(k) for k in (
             'one', 'linear', 'same', 'exec', 'amend', 'amend-linear', 'empty-linear', 'unnamed', 'join', 'force',
             'short', 'format', 'point', 'tail', 'onto', 'move', 'other', 'break', 'after', 'before', 'abort', 'side',
             'side-abort', 'cousins', 'empty', 'empty-root', 'drop-root', 'unrelated', 'second-root', 'skip', 'non', 'nonjoin')},
         **{'sequence.root-equivalent-' + str(b) + '-' + str(i): root_equivalent(b, i)
            for b in (False, True) for i in (False, True)},
         **{'sequence.rebase-root-blocked-' + k: rebase_root_blocked(k) for k in ('pick', 'reword')},
         'sequence.todo-next-lock': lock_next_todo('cherry-pick'),
         'sequence.rebase-todo-next-lock': lock_next_todo('rebase'),
         'sequence.rebase-invalid-exec': invalid_exec, 'sequence.rebase-usage': rebase_usage,
         **{'sequence.rebase-switch-'+k: rebase_switches(k) for k in REBASE_SWITCHES},
         'sequence.rebase-switch-errors': rebase_switch_errors,
         **{'sequence.rebase-launch-'+k: rebase_exec_launch(k) for k in ('builtin', 'missing', 'option', 'retry', 'denied')},
         'sequence.short-exec': short_exec(False), 'sequence.attached-exec': short_exec(True),
         'sequence.rebase-exec-fast-forward': rebase_exec_fast_forward,
         **{'sequence.checkpoints-' + m: update_checkpoints(m) for m in ('fold', 'edit', 'edit-continue')},
         'sequence.checkout-blocked-removal': checkout_blocked_removal,
         'sequence.reset-missing-case-alias': reset_missing_case_alias,
         'sequence.recursive-space-option': recursive_space_option,
         **{'sequence.resume-checkpoint-'+m: resume_checkpoint(m) for m in (
             'initial', 'pick', 'reword', 'siblings', 'before', 'after', 'reset', 'fork', 'repeat', 'pending',
             'exec', 'exec-pair', 'before-exec', 'new')},
         **{'sequence.invalid-todo-' + m: invalid_todo(m) for m in ('merge', 'names', 'fixup', 'oid')},
         'sequence.todo-comment': todo_comments('!'), 'sequence.todo-comment-auto': todo_comments('auto'),
         'sequence.rebase-exec-staged': rebase_exec_staged,
         'sequence.rebase-verbose': rebase_verbose(False), 'sequence.rebase-verbose-continue': rebase_verbose(True),
         **{'sequence.strategy-' + k: replay_strategy(k) for k in ('cherry-pick', 'revert', 'rebase', 'range')},
         'sequence.rebase-retry-linear': retry_linear(False),
         'sequence.rebase-retry-repeated': retry_linear(True),
         **{'sequence.rebase-reschedule-' + k: reschedule_pick(k) for k in ('exec', 'edit', 'squash', 'divergent')},
         'merge.described': described_merge, 'merge.ours': ours_merge,
         'merge.conflict-cache': conflict_cache,
         'merge.unrelated': unrelated_merge, 'merge.favor': merge_favor, 'sequence.mainline': replay_mainline, 'sequence.editor': replay_editor,
         'sequence.range-nil-reset': range_nil_reset,
         'sequence.middle-skip': replay_middle('--skip'),
         'sequence.middle-abort': replay_middle('--abort'),
         'sequence.middle-touched': replay_middle('--abort', True),
         'sequence.rebase-from-git-continue': rebase_from_git('--continue'),
         'sequence.rebase-from-git-skip': rebase_from_git('--skip'),
         'sequence.rebase-shared-branch': rebase_shared_branch,
         **{'sequence.guard-' + cmd + '-' + op + '-' + k: recovery_obstruction(cmd, op, k)
            for cmd in ('rebase', 'apply', 'cherry-pick', 'revert', 'merge', 'am')
            for op in ('abort', 'skip', 'quit') if (cmd, op) != ('merge', 'skip')
            for k in ('untracked', 'ignored', 'directory')},
         **{'sequence.guard-' + mode + '-' + k: reset_obstruction(mode, k)
            for mode in ('merge-auto', 'rebase-auto', 'checkout-auto', 'stash-push', 'hard', 'merge', 'keep',
                         'read-tree', 'switch', 'discard', 'preserve', 'stash-apply', 'stash-pop', 'extra-apply', 'extra-pop')
            for k in ('untracked', 'ignored', 'directory')},
         'sequence.stash-pop-dirty-child': stash_pop_dirty_child,
         **{'sequence.guard-' + mode + '-' + k: nested_obstruction(mode, k)
            for mode in ('nested', 'submodule', 'worktree') for k in ('untracked', 'ignored', 'directory')},
         'sequence.rebase-abort-untracked': rebase_abort_untracked,
         'sequence.rebase-broken-author': rebase_broken_author,
         'sequence.rebase-edited-author': rebase_edited_author, 'sequence.recursive-tree-base': recursive_tree_base,
         **{'sequence.apply-saved-' + mode + '-' + cmd: apply_saved(mode, cmd)
            for mode in ('auto', 'rerere') for cmd in ('continue', 'skip')},
         'sequence.rebase-observed-noop': rebase_observed_noop,
         'sequence.rebase-observed-clean': lambda r: rebase_observed_noop(r, False),
         'sequence.rebase-observed-steps': rebase_observed_steps(False),
         'sequence.rebase-observed-forward': rebase_observed_steps(True),
         'sequence.rebase-transaction-pick': rebase_transaction_pick,
         'sequence.rebase-observed-commit': rebase_observed_commit(False),
         'sequence.rebase-observed-veto': rebase_observed_commit(True),
         'sequence.rebase-observed-stash': rebase_observed_stash,
         'sequence.rebase-backend-options': rebase_backend_options,
         'sequence.rebase-manual-commit': rebase_manual_commit,
         'sequence.replay-previous': replay_previous,
         'sequence.replay-rerere-override': replay_rerere_override,
         'sequence.rebase-fork-ambiguous': rebase_fork_ambiguous,
         'sequence.rebase-rerere-override': rebase_rerere_override,
         'sequence.rebase-cousin': rebase_cousin,
         'sequence.rebase-shared-fork': lambda r: rebase_cousin(r, True),
         'sequence.merge-octopus-progress': merge_octopus_progress,
         **{f'sequence.merge-octopus-crisscross-{mode}': octopus_crisscross(mode)
            for mode in ('merge', 'stop', 'squash', 'only', 'pull')},
         'sequence.revert-to-empty': revert_to_empty,
         'sequence.am-stale-next': am_stale_next,
         'sequence.octopus-continue': octopus_pending('continue'),
         'sequence.octopus-commit': octopus_pending('commit'),
         'sequence.octopus-later': octopus_pending('later'),
         'sequence.octopus-no-ff': octopus_pending('no-ff'),
         'sequence.octopus-auto': octopus_content('auto'),
         'sequence.octopus-add-add': octopus_add_add,
         'sequence.octopus-later-change': octopus_later_change,
         'sequence.octopus-many-bases': octopus_many_bases,
         'sequence.octopus-signed-tags': octopus_signed_tags(()),
         'sequence.octopus-signed-message': octopus_signed_tags(('-m', 'joined')),
         'sequence.octopus-signed-squash': octopus_signed_tags(('--squash',)),
         'sequence.octopus-list': octopus_strategies(None, ('-s', 'octopus', '-s', 'resolve')),
         'sequence.octopus-configured-list': octopus_strategies('octopus resolve', ()),
         **{'sequence.octopus-paths-'+name: octopus_paths(spec) for name, spec in {
             'modify-delete': ([('f', b'f\n')], [], [('f', b'g\n')], [('f', None)]),
             'delete-modify': ([('f', b'f\n')], [('f', None)], [('x', b'x\n')], [('f', b'g\n')]),
             'early-delete': ([('f', b'f\n')], [('f', None)], [('f', b'g\n')], [('x', b'x\n')]),
             'add-modes': ([], [('f', b'f\n')], [('x', b'x\n')], [('f', b'f\n'), ('f', b'mode +x')]),
             'mode-content': ([('f', b'f\n')], [('f', b'mode +x')], [('x', b'x\n')], [('f', b'g\n')]),
             'dir-file': ([], [], [('d/x', b'x\n')], [('d', b'd\n')]),
             'file-dir': ([], [], [('d', b'd\n')], [('d/x', b'x\n')]),
             'removed-dir-file': ([('d/x', b'x\n')], [], [('d/x', None)], [('d', b'd\n')]),
             'file-modified-dir': ([('d/x', b'x\n')], [], [('d', b'd\n')], [('d/x', b'y\n')]),
             'modified-dir-file': ([('d/x', b'x\n')], [], [('d/x', b'y\n')], [('d', b'd\n')]),
             'dir-modified-file': ([('d', b'd\n')], [], [('d/x', b'x\n')], [('d', b'e\n')]),
             'modified-file-dir': ([('d', b'd\n')], [], [('d', b'e\n')], [('d/x', b'x\n')]),
             'symlink': ([('f', b'f\n')], [('f', b'o\n')], [('x', b'x\n')], [('f', b'-> target')]),
             'symlinks': ([], [('f', b'-> one')], [('x', b'x\n')], [('f', b'-> two')]),
         }.items()},
         'sequence.octopus-resolve': octopus_content('resolve'),
         'sequence.octopus-early': octopus_content('early'),
         'sequence.rebase-editor-reword': rebase_failed_editor('reword'),
         'sequence.rebase-editor-squash': rebase_failed_editor('squash'),
         'sequence.rebase-merge-status': rebase_merge_status,
         'sequence.rebase-force-root': rebase_force_base(True),
         'sequence.rebase-root-apply': rebase_root_apply,
         'sequence.rebase-force-base': rebase_force_base(False),
         'sequence.merge-reduced-heads': merge_reduced_heads,
         **{'sequence.verify-config-'+k: verification_config(k) for k in (
             'unsigned', 'mixed', 'pull', 'valid', 'file', 'trust', 'format', 'path', 'gpg.format',
             'gpg.mintrustlevel', 'user.signingkey', 'gpg.ssh.defaultkeycommand', 'gpg.program',
             'gpg.openpgp.program', 'gpg.x509.program', 'gpg.ssh.program', 'gpg.ssh.allowedsignersfile',
             'gpg.ssh.revocationfile')},
         **{'sequence.verify-unavailable-'+k: unavailable_verifier(k) for k in ('empty', 'missing', 'denied')},
         **{'sequence.verify-ssh-'+k: ssh_verification(k) for k in (
             'default', 'zero', 'crlf', 'multi', 'usage', 'empty', 'revocation')},
         **{'sequence.verify-armor-'+k: verify_armor(k) for k in (
             'unknown', 'empty', 'late', 'indented', 'ssh', 'message', 'x509', 'suffix')},
         **{'merge.verify-replace-'+k: verify_replacement(k) for k in (
             'bad', 'good', 'unsigned', 'disabled', 'group', 'chain', 'unborn', 'pull')},
         **{'merge.verify-heads-'+k: verify_merge_heads(k) for k in (
             'default', 'quiet', 'ours', 'ort', 'pending', 'ff', 'ff-bad', 'first', 'second', 'last',
             'unknown', 'later', 'reverse', 'duplicate', 'reduced')},
         'sequence.merge-tags': merge_tags,
         'sequence.merge-fetch-group': merge_fetch_group,
         'sequence.merge-fetch-octopus': merge_fetch_octopus,
         'sequence.merge-fetch-remotes': merge_fetch_remotes,
         'sequence.merge-remote-tracking': merge_remote_tracking,
         'sequence.merge-detached-continue': merge_detached('continue'),
         'sequence.merge-detached-abort': merge_detached('abort'),
         'sequence.merge-resolve': merge_builtin('resolve'),
         'sequence.merge-subtree': merge_builtin('subtree'),
         'sequence.merge-ours-group': merge_builtin('ours'),
         'sequence.merge-verbatim': merge_verbatim,
         'sequence.am-original-before-counters': am_original_before_counters,
         'sequence.interrupted-setup': interrupted_setup,
         'sequence.interrupted-head-skip': interrupted_header(False, '--skip'),
         'sequence.interrupted-head-continue': interrupted_header(False, '--continue'),
         'sequence.interrupted-onto-skip': interrupted_header(True, '--skip'),
         'sequence.interrupted-onto-continue': interrupted_header(True, '--continue'),
         'sequence.interrupted-todo': interrupted_todo,
         'sequence.rebase-unmerged': rebase_unmerged,
         'sequence.interrupted-author': interrupted_author,
         'sequence.rebase-patch-threeway': rebase_patch_threeway,
         'sequence.rebase-patch-fix': rebase_patch_fix,
         'sequence.rebase-patch-context': rebase_patch_context,
         **{'sequence.rebase-dated-'+m: dated_rebase(m) for m in (
             'date', 'sign', 'both', 'root', 'update', 'non', 'short', 'hook', 'last', 'strategy', 'fail',
             'pause', 'stop', 'before', 'after', 'trailer', 'cancel', 'again', 'reset', 'ignore', 'linear',
             'linear-no', 'linear-reset', 'break', 'break-sign', 'break-both', 'fold', 'fold-pause',
             'fold-edit', 'fold-replace', 'fold-reword', 'linear-env', 'sign-env')},
         'sequence.rebase-reset-dates': rebase_reset_dates,
         'sequence.rebase-empty-graph': rebase_empty_graph,
         **{'sequence.rebase-empty-graph-'+k: empty_graph_editor(k) for k in (
             'same', 'other', 'move', 'config', 'short', 'cancel', 'invalid', 'fail', 'noop', 'drop', 'exec',
             'pick', 'join', 'edit', 'after', 'abort', 'before', 'middle', 'last', 'labels', 'filtered', 'equivalent')},
         **{'sequence.rebase-graph-exec-'+k: graph_exec(k) for k in (
             'none', 'linear', 'filtered', 'shared', 'short', 'spine', 'cousins', 'noninteractive', 'double',
             'fail', 'reschedule', 'abort', 'delete', 'amend', 'stop')},
         'sequence.rebase-move-cousin': rebase_move_cousin,
         'sequence.rebase-move-root': rebase_move_root,
         'sequence.merge-sparse-template': merge_sparse_template,
         'sequence.rebase-saved-veto': rebase_saved_veto,
         'sequence.rebase-saved-other-veto': rebase_saved_other_veto,
         'sequence.rebase-saved-forward': rebase_saved_forward,
         'sequence.replay-unborn': replay_unborn,
         'sequence.rebase-external-reset': rebase_external_reset,
         **{'sequence.rebase-final-reset-'+k: final_reset(k) for k in RESET_ROWS},
         **{'sequence.rebase-resolution-reset-'+k: resolution_reset(k)
            for k in ('onto', 'external', 'original', 'alias', 'second', 'linear')},
         'sequence.rebase-merge-spine': rebase_merge_spine,
         **{'sequence.graph-reword-'+m: graph_reword(m) for m in (
             'first', 'both', 'pause', 'abort', 'noop', 'same', 'side-same', 'force', 'signed', 'update', 'exec',
             'side', 'one-side', 'force-side', 'side-update', 'side-pause', 'side-abort', 'tail', 'forced-tail',
             'root', 'root-side', 'branch-point', 'short', 'custom', 'stage', 'hook')},
         **{'sequence.rebase-generated-'+k: generated_labels(k) for k in (
             'point', 'point-limit', 'path', 'dash', 'reserved', 'hash', 'punct', 'limit', 'long', 'invalid',
             'exact', 'split', 'zero', 'negative', 'quote', 'pull', 'title', 'empty', 'collision', 'prefix',
             'fork', 'fork-late', 'resume', 'abort')},
         **{'sequence.rebase-spine-'+k: rebase_spine(k) for k in (
             'root', 'same', 'noninteractive', 'cousins', 'onto', 'parent', 'one', 'more', 'range', 'divergent',
             'tail', 'third', 'unrelated', 'early', 'late', 'between', 'selected', 'both', 'empty', 'filtered',
             'filtered-side', 'filtered-main', 'onto-fork', 'upstream-fork',
             'short', 'collision', 'limit', 'custom', 'hook', 'exec', 'amend', 'break-2', 'break-4', 'break-7',
             'break-10', 'break-12', 'abort-7', 'abort-12')},
         **{'sequence.rebase-branches-'+k: rebase_branches(k) for k in (
             'default', 'same', 'noninteractive', 'manual', 'main', 'onto', 'cousins', 'middle', 'tail', 'third',
             'long', 'unnamed', 'hook', 'break-2', 'break-4', 'break-5', 'break-8', 'break-9', 'cousins-5',
             'cousins-8', 'abort-5', 'abort-9')},
         'sequence.rebase-private-amend': amend_before_join,
         **{'sequence.rebase-private-'+k: private_joins(k) for k in (
             'date', 'swap', 'descendant', 'delete', 'modify', 'third', 'pick', 'tail', 'edit', 'hook-stored',
             'hook-date', 'hook-pick', 'hook-tail', 'hook-edit', 'hook-both', 'break', 'abort', 'resolve', 'skip')},
         'sequence.am-nul-subject': am_nul_subject,
         'sequence.am-nul-body': am_nul_body,
         'sequence.apply-auto-obstruction': apply_auto_obstruction,
         'sequence.am-fallback': am_fallback,
         **{'sequence.rebase-atomic-'+k: rebase_atomic_draft(k) for k in (
             'pick', 'interactive', 'merge', 'merge-hook', 'series', 'exec', 'reword', 'unused', 'resume', 'merge-series')},
         'merge.fetched-forward': fetched_forward(False), 'merge.fetched-action': fetched_forward(True),
         'sequence.rebase-prepare-change': rebase_prepare_hook(False),
         'sequence.rebase-prepare-veto': rebase_prepare_hook(True),
         'sequence.rebase-post-replace': rebase_post_replace,
         'sequence.rebase-reword-staged': rebase_reword_staged,
         'sequence.rebase-reword-hooks': rebase_reword_hooks,
         'sequence.rebase-empty-rr': rebase_empty_rr,
         'sequence.rebase-repaired-name': rebase_repaired_name,
         'sequence.rebase-squash-obstruction': rebase_squash_obstruction,
         'sequence.revert-cancel': revert_cancel,
         'sequence.fixup-reword': fixup_reword,
         'sequence.amend-saved-author': amend_saved_author,
         'sequence.rebase-resolution-hook': rebase_resolution_hook,
         **{'sequence.rebase-chain-' + k: rebase_chain(k, skips) for k, skips in
            [('f1s3', 1), ('c1f3', 1), ('c1f3f2', 1), ('s1s0s2s0s3s0', 3), ('C1c2c3', 0), ('s1f2c3', 0)]},
         **{'sequence.rebase-retry-' + k: rebase_retry(k) for k in ('switch', 'negative', 'config')},
         'sequence.replay-status': replay_status, 'sequence.revert-reference': revert_reference,
         'sequence.rebase-trailer-start': rebase_trailer_start, 'sequence.rebase-retry-dirty': rebase_retry_dirty,
         'sequence.pick-switch-origin': replay_switches('cherry-pick', 'origin'),
         'sequence.pick-switch-stage': replay_switches('cherry-pick', 'stage'),
         'sequence.pick-switch-cancel': replay_switches('cherry-pick', 'cancel'),
         'sequence.pick-switch-reset': replay_switches('cherry-pick', 'reset'),
         'sequence.pick-switch-strategy': replay_switches('cherry-pick', 'strategy'),
         'sequence.pick-switch-signing': replay_switches('cherry-pick', 'signing'),
         'sequence.pick-switch-optional': replay_switches('cherry-pick', 'optional'),
         'sequence.revert-switch-origin': replay_switches('revert', 'origin'),
         'sequence.revert-switch-stage': replay_switches('revert', 'stage'),
         'sequence.revert-switch-cancel': replay_switches('revert', 'cancel'),
         'sequence.revert-switch-reset': replay_switches('revert', 'reset'),
         'sequence.revert-switch-strategy': replay_switches('revert', 'strategy'),
         'sequence.revert-switch-signing': replay_switches('revert', 'signing'),
         'sequence.revert-switch-optional': replay_switches('revert', 'optional'),
         'sequence.pick-mainline-joined': replay_second_parent('cherry-pick', 'joined'),
         'sequence.pick-mainline-separate': replay_second_parent('cherry-pick', 'separate'),
         'sequence.pick-mainline-plus': replay_second_parent('cherry-pick', 'plus'),
         'sequence.pick-mainline-override': replay_second_parent('cherry-pick', 'override'),
         'sequence.revert-mainline-joined': replay_second_parent('revert', 'joined'),
         'sequence.revert-mainline-separate': replay_second_parent('revert', 'separate'),
         'sequence.revert-mainline-plus': replay_second_parent('revert', 'plus'),
         'sequence.revert-mainline-override': replay_second_parent('revert', 'override'),
         'sequence.pick-switch-errors': replay_switch_errors('cherry-pick'),
         'sequence.revert-switch-errors': replay_switch_errors('revert'),
         'sequence.pick-switch-forward': pick_switch_forward,
         'sequence.replay-signoff': replay_signoff, 'sequence.replay-empty-message': replay_empty_message,
         'sequence.revert-draft': revert_draft,
         'sequence.draft-pick-missing': resolution_draft('cherry-pick', 'missing'),
         'sequence.draft-revert-missing': resolution_draft('revert', 'missing'),
         'sequence.draft-pick-empty': resolution_draft('cherry-pick', 'empty'),
         'sequence.draft-revert-empty': resolution_draft('revert', 'empty'),
         'sequence.draft-pick-empty-veto': resolution_draft('cherry-pick', 'empty-veto'),
         'sequence.draft-revert-empty-veto': resolution_draft('revert', 'empty-veto'),
         'sequence.draft-pick-empty-squash': resolution_draft('cherry-pick', 'empty-squash'),
         'sequence.draft-revert-empty-squash': resolution_draft('revert', 'empty-squash'),
         'sequence.draft-pick-fill': resolution_draft('cherry-pick', 'fill'),
         'sequence.draft-revert-fill': resolution_draft('revert', 'fill'),
         'sequence.draft-pick-squash': resolution_draft('cherry-pick', 'squash'),
         'sequence.draft-revert-squash': resolution_draft('revert', 'squash'),
         'sequence.draft-pick-both': resolution_draft('cherry-pick', 'both'),
         'sequence.draft-revert-both': resolution_draft('revert', 'both'),
         'sequence.draft-pick-template': resolution_draft('cherry-pick', 'template'),
         'sequence.draft-revert-template': resolution_draft('revert', 'template'),
         'sequence.draft-pick-template-edit': resolution_draft('cherry-pick', 'template-edit'),
         'sequence.draft-revert-template-edit': resolution_draft('revert', 'template-edit'),
         'sequence.draft-pick-whitespace': resolution_draft('cherry-pick', 'whitespace'),
         'sequence.draft-revert-whitespace': resolution_draft('revert', 'whitespace'),
         'sequence.replay-hooks-pick': replay_hook_state('cherry-pick', False),
         'sequence.replay-hooks-pick-edit': replay_hook_state('cherry-pick', True),
         'sequence.replay-hooks-revert': replay_hook_state('revert', False),
         'sequence.replay-hooks-revert-edit': replay_hook_state('revert', True),
         'sequence.replay-hook-veto': replay_hook_veto, 'sequence.rebase-no-ident': rebase_no_ident,
         'sequence.rebase-smudge': rebase_smudge, 'sequence.rebase-saved-trailers': rebase_saved_trailers,
         'sequence.rebase-from-git-abort': rebase_from_git('--abort'),
         'sequence.rebase-from-git-quit': rebase_from_git('--quit'),
         'sequence.rebase-to-git-continue': rebase_conflict('--continue'),
         'sequence.rebase-to-git-skip': rebase_conflict('--skip'),
         'sequence.rebase-to-git-abort': rebase_conflict('--abort'),
         **{'sequence.rebase-exec-' + mode: rebase_exec_reload(mode) for mode in ('amend', 'commit', 'todo')},
         'sequence.rebase-post-commit': rebase_post_commit, 'sequence.rebase-obstruction': rebase_obstruction,
         'sequence.rebase-blocked-stash': rebase_blocked_stash,
         'sequence.rebase-series': rebase_series, 'sequence.rebase-onto': rebase_onto,
         'sequence.pick-older': replay_refresh('cherry-pick', 'older'),
         'sequence.revert-older': replay_refresh('revert', 'older'),
         'sequence.pick-racy': replay_refresh('cherry-pick', 'racy'),
         'sequence.revert-racy': replay_refresh('revert', 'racy'),
         'sequence.pick-refresh': replay_refresh('cherry-pick', True),
         'sequence.pick-untouched': replay_refresh('cherry-pick', False),
         'sequence.revert-refresh': replay_refresh('revert', True),
         'sequence.revert-untouched': replay_refresh('revert', False),
         'sequence.rerere': rerere, 'sequence.rerere-continue': rerere_continue,
         'sequence.rerere-auto': rerere_auto, 'sequence.rerere-stash': rerere_stash,
         'sequence.pick-empty-option': pick_empty_option,
         'sequence.draft-series-pick': replay_draft_series('cherry-pick', False),
         'sequence.draft-series-revert': replay_draft_series('revert', False),
         'sequence.draft-series-resume': replay_draft_series('cherry-pick', True),
         'sequence.pick-empty-legacy': pick_legacy_empty,
         'sequence.pick-empty-initial': pick_initial_empty,
         'sequence.pick-empty-errors': pick_empty_errors,
         'sequence.cleanup-errors': cleanup_errors,
         'sequence.cleanup-hook': cleanup_hook,
         **{'sequence.cleanup-flag-'+k: pick_cleanup(k, 'flag') for k in ('strip', 'default', 'verbatim', 'whitespace', 'scissors')},
         **{'sequence.cleanup-config-'+k: pick_cleanup(k, 'config') for k in ('strip', 'verbatim', 'whitespace', 'scissors')},
         'sequence.cleanup-cancel': pick_cleanup('whitespace', 'cancel'),
         'sequence.cleanup-override': pick_cleanup('strip', 'override'),
         **{'sequence.cleanup-save-'+k: saved_cleanup(k, False) for k in ('default', 'whitespace', 'verbatim', 'scissors')},
         'sequence.cleanup-git': saved_cleanup('strip', True),
         **{'sequence.cleanup-edit-'+k: edited_cleanup('cherry-pick', k) for k in ('strip', 'verbatim', 'whitespace', 'scissors')},
         **{'sequence.cleanup-revert-'+k: edited_cleanup('revert', k) for k in ('verbatim', 'whitespace', 'scissors')},
         'sequence.pick-empty-saved-keep': pick_saved_empty('keep'),
         'sequence.pick-empty-saved-reverse': pick_saved_empty('reverse'),
         'sequence.pick-empty-saved-cancel': pick_saved_empty('cancel'),
         'sequence.pick-empty-saved-message': pick_saved_empty('message'),
         'sequence.pick-empty-saved-git': pick_saved_empty('git'),
         'sequence.pick-unedited-allow': pick_unedited_message('allow'),
         'sequence.pick-unedited-negate': pick_unedited_message('negate'),
         'sequence.pick-unedited-signoff': pick_unedited_message('signoff'),
         'sequence.pick-blank-allow': replay_blank_editor('cherry-pick', 'allow'),
         'sequence.pick-blank-negate': replay_blank_editor('cherry-pick', 'negate'),
         'sequence.pick-blank-signoff': replay_blank_editor('cherry-pick', 'signoff'),
         'sequence.pick-blank-subject': replay_blank_editor('cherry-pick', 'subject'),
         'sequence.revert-blank-signoff': replay_blank_editor('revert', 'signoff'),
         'sequence.revert-blank-subject': replay_blank_editor('revert', 'subject'),
         'sequence.pick-signoff-only': resolution_signoff_only('cherry-pick'),
         'sequence.revert-signoff-only': resolution_signoff_only('revert'),
         'sequence.merge-signoff-only': resolution_signoff_only('merge'),
         'sequence.commit-signoff-only': commit_signoff_only,
         'sequence.empty': replay_empty, 'merge.squash-ff': squash('forward'), 'merge.squash': squash('clean'),
         'merge.squash-conflict': squash('conflict'), 'merge.rename': rename_merge, 'merge.editor': edit_merge,
         'sequence.continue': resolved('cherry-pick'), 'sequence.range-continue': range_continue,
         'sequence.last-pick': last_pick,
         'sequence.revert-continue': resolved('revert'), 'merge.continue': resolved('merge'),
         **{'merge.continue-scissors-' + k: scissors_continue(k) for k in ('clean', 'conflict', 'late')},
         **{'merge.cleanup-status-'+k: merge_cleanup(k, True) for k in ('unset', 'default', 'strip', 'whitespace', 'verbatim', 'scissors')},
         **{'merge.cleanup-plain-'+k: merge_cleanup(k, False) for k in ('unset', 'default', 'strip', 'whitespace', 'verbatim', 'scissors')},
         **{'merge.cleanup-hook-'+k: merge_cleanup_hook(k) for k in ('strip', 'whitespace', 'verbatim', 'scissors')},
         **{'merge.cleanup-retry-'+k: merge_cleanup_retry(k) for k in ('strip', 'invalid', 'verbatim')},
         'merge.cleanup-cut': merge_cleanup_cut,
         **{'sequence.auto-pick-'+k: auto_pick(k) for k in ('trailing', 'first', 'cut', 'last', 'scissors', 'nostatus', 'editor', 'direct')},
         **{'sequence.auto-commit-'+k: auto_commit(k) for k in ('old', 'tail', 'body', 'cut')},
         **{'sequence.auto-continue-'+k: auto_continue(k, 'body') for k in ('merge', 'cherry-pick', 'revert')},
         **{'sequence.auto-tail-'+k: auto_continue(k, 'tail') for k in ('merge', 'cherry-pick', 'revert')},
         **{'sequence.auto-exhausted-'+k: auto_exhausted(k) for k in ('pick', 'merge', 'cherry-pick', 'revert')},
         'sequence.auto-merge-edit': auto_continue('merge', 'edit'),
         'sequence.auto-reference': auto_reference,
         **{'sequence.auto-draft-'+k: auto_commit_draft(k) for k in ('verbose', 'trailer', 'strip')},
         'sequence.auto-full-edit': auto_commit_exhausted(True),
         'sequence.auto-full-noedit': auto_commit_exhausted(False),
         'sequence.auto-alias-edit': comment_aliases(True, False),
         'sequence.auto-alias-conflict': comment_aliases(True, True),
         'sequence.auto-fixed-edit': comment_aliases(False, False),
         'sequence.auto-fixed-conflict': comment_aliases(False, True),
         'sequence.cleanup-log-pick': edited_verbatim_log('cherry-pick'),
         'sequence.cleanup-log-revert': edited_verbatim_log('revert'),
         **{'sequence.comment-pick-'+k: comment_resolution('cherry-pick', k) for k in ('plain', 'scissors', 'git')},
         **{'sequence.comment-revert-'+k: comment_resolution('revert', k) for k in ('plain', 'scissors', 'git')},
         **{'merge.comment-resolve-'+k: comment_resolution('merge', k) for k in ('plain', 'scissors', 'git', 'flag', 'override')},
         **{'sequence.comment-multiline-'+k: multiline_conflict(k) for k in ('cherry-pick', 'revert', 'merge')},
         **{'sequence.comment-edit-'+k: comment_editor(k, 'plain') for k in ('cherry-pick', 'revert', 'merge')},
         **{'sequence.comment-scissors-'+k: comment_editor(k, 'scissors') for k in ('cherry-pick', 'revert', 'merge')},
         **{'sequence.comment-cut-'+k: comment_cut(k) for k in ('commit', 'cherry-pick', 'merge')},
         'sequence.am-empty-stop': am_empty_stop, 'sequence.am-folder-metadata': am_folder_metadata,
         'sequence.am-quit-incomplete': am_quit_incomplete, 'sequence.am-separator-only': am_separator_only,
         'sequence.am-apply-rerere': am_apply_rerere,
         'sequence.apply-add-add': apply_add_add, 'sequence.apply-recreate': apply_recreate,
         'sequence.am-keep-abort': am_keep_abort, 'sequence.continue-revert': continue_revert,
         'sequence.continue-nil': replay_nil,
         'sequence.abort': replay_abort, 'sequence.range-abort': range_abort, 'sequence.range-skip': range_skip,
         'merge.abort': abort_merge, 'sequence.replay': replay, 'sequence.conflict': replay_conflict, 'sequence.range': replay_range,
         'merge.pending-hooks': pending_hooks, 'merge.refused': ff_refused, 'merge.forced': forced_merge,
         'merge.auto': auto_merge, 'merge.hook': merge_hook, 'merge.veto': veto,
         'merge.hook-changes': merge_hook_changes, 'merge.branch-options': branch_options,
         **{'merge.upstream-'+k: upstream_merge(k) for k in ('local', 'short', 'remote', 'exact', 'order', 'dot-fetch',
             'shorthand', 'dotted', 'tag', 'ff', 'no-ff', 'unborn', 'end', 'squash', 'options', 'override', 'pending', 'conflict')},
         **{'merge.upstream-group-'+k: upstream_group(k) for k in ('local', 'remote', 'reverse', 'repeated', 'reduced', 'duplicate', 'pending')},
         **{'merge.upstream-error-'+k: upstream_error(k) for k in ('none', 'no-remote', 'no-merge', 'detached', 'disabled',
             'unmapped', 'partial', 'short', 'missing', 'first', 'last', 'invalid', 'explicit-invalid')},
         **{'sequence.tracking-draft-'+k: tracking_draft(k) for k in ('ahead', 'behind', 'gone', 'quiet', 'custom', 'revert')},
         **{'merge.previous-'+k: previous_merge(k) for k in ('dash', 'end', 'none', 'multi', 'explicit')},
         'merge.detached': detached_merge, 'merge.suppress-destination': suppress_destination,
         'sequence.merge-ancestor-commit': merge_ancestor_commit,
         'sequence.author-boundaries': author_boundaries,
         'sequence.rebase-gitlink': replay_gitlink('rebase', True),
         'sequence.rebase-gitlink-quiet-advice': replay_gitlink('rebase', False),
         'sequence.pick-gitlink': replay_gitlink('cherry-pick', True),
         'sequence.commit-pathspec-errors': commit_pathspec_errors,
         **{'sequence.commit-source-'+k: commit_source(k) for k in ('missing', 'clear', 'clear-missing', 'empty',
             'negated', 'present', 'separate', 'retain', 'retain-negated', 'replace', 'nul', 'cancel-nul', 'explicit',
             'include', 'cancel-include', 'cancel-only', 'all', 'cancel-all', 'amend', 'allow-empty', 'stdin', 'optional-stdin')},
         'sequence.commit-source-errors': commit_source_errors,
         **{'sequence.commit-filename-'+k: commit_filename(k) for k in ('missing', 'attached', 'long', 'repeat',
             'negate', 'clear', 'clear-text', 'reset', 'reset-text', 'reset-file', 'optional-text', 'edited-file',
             'template-config', 'template-repeat', 'template-negate', 'template-clear', 'template-override',
             'template-literal', 'template-ignored', 'stdin-present', 'stdin-absent', 'literal-dash', 'sub-config',
             'sub-dash', 'sub-file', 'sub-template', 'sub-fallback')},
         **{'sequence.commit-noedit-'+k: commit_unedited_template(k) for k in ('unchanged', 'allow', 'verbatim',
             'strip', 'hook', 'signoff', 'signoff-only')},
         'sequence.commit-filename-errors': commit_filename_errors,
         **{'sequence.commit-cut-'+k: commit_verbose_cut(k) for k in ('configured', 'disabled', 'plain', 'strip',
             'whitespace', 'scissors', 'verbatim', 'first', 'wrong', 'indented', 'hook', 'auto', 'auto-hook')},
         **{'sequence.commit-verbose-'+k: commit_verbose_draft(k) for k in ('auto', 'staged', 'unstaged', 'empty', 'both', 'scissors')},
         **{'sequence.commit-instructions-'+k: commit_instruction(k, False) for k in ('whitespace', 'verbatim')},
         **{'sequence.commit-instructions-allow-'+k: commit_instruction(k, True) for k in ('whitespace', 'verbatim')},
         **{'sequence.commit-pick-cut-'+k: commit_pick_cut(k) for k in ('new', 'existing', 'verbose')},
         'sequence.commit-cleanup-reset': commit_cleanup_reset,
         **{'sequence.template-'+cmd+'-'+k: template_hook(cmd, k) for cmd in ('commit', 'cherry-pick', 'revert')
            for k in ('create', 'replace', 'remove', 'veto', 'prepare', 'match', 'empty', 'delete', 'merge', 'auto')},
         'sequence.template-merge-match': merge_template_match,
         **{'sequence.template-commit-'+k: template_hook('commit', k) for k in ('cli', 'link', 'editor', 'fill', 'optional', 'comments',
                                                                              'allow', 'verbatim', 'squash')},
         **{'sequence.commit-source-preview-'+k: commit_source_preview(k) for k in ('only', 'staged', 'selected', 'cleared')},
         'sequence.commit-partial-merge': commit_partial_pending('merge'),
         'sequence.commit-partial-pick': commit_partial_pending('cherry-pick'),
         'sequence.replay-missing-mode': replay_missing_mode,
         'sequence.promised-series-pick': promised_series('cherry-pick', 'clean'),
         'sequence.promised-series-revert': promised_series('revert', 'clean'),
         'sequence.promised-repeat-pick': promised_series('cherry-pick', 'repeat'),
         'sequence.promised-repeat-revert': promised_series('revert', 'repeat'),
         'sequence.promised-index-pick': promised_series('cherry-pick', 'index'),
         'sequence.promised-index-revert': promised_series('revert', 'index'),
         'sequence.promised-continue-pick': promised_series('cherry-pick', 'continue'),
         'sequence.promised-continue-revert': promised_series('revert', 'continue'),
         'sequence.promised-skip-pick': promised_series('cherry-pick', 'skip'),
         'sequence.promised-skip-revert': promised_series('revert', 'skip'),
         'sequence.promised-abort-pick': promised_series('cherry-pick', 'abort'),
         'sequence.promised-abort-revert': promised_series('revert', 'abort'),
         'sequence.promised-rebase': promised_replay('rebase'),
         'sequence.promised-pick': promised_replay('cherry-pick'),
         'sequence.promised-revert': promised_replay('revert'),
         'merge.blocked-cache': merge_blocked_cache,
         'merge.unborn': unborn_merge, 'sequence.fixup-of-fixup': fixup_of_fixup, 'sequence.unborn-pick': unborn_pick, 'sequence.octopus-autostash': octopus_autostash,
         'sequence.signed-replacement': signed_replacement,
         **{'sequence.restore-conflict-' + action: restore_conflict(action) for action in ('ff', 'merge', 'rebase')},
         'merge.pending': pending, 'merge.conflict': conflict, 'merge.quit': quit_merge,
         'merge.driver-failure': driver_failure, 'merge-tree.rename-collision': rename_collision,
         'merge.forward': forward, 'merge-file.text': merge_file, 'merge-tree.conflicts': merge_tree,
         'merge-tree.attributes': tree_attributes, 'merge-tree.dir-rename': tree_dir_rename,
         'merge-tree.submodule': submodule}
