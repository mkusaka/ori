from . import step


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
    yield step('merge', '--no-commit', '--log', 'rel')
    r.setup('merge', '--abort')
    yield step('merge', '--no-edit', '--log=1', '--into-name', 'destination', 'topic')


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
        yield step('rebase', '--merge', '--empty=' + policy, 'upstream')
        if policy == 'stop':
            r.setup('rebase', '--skip')
        assert r.setup('rev-list', '--count', 'upstream..HEAD').strip() == (b'2' if policy == 'keep' else b'1')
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


def resolved(command):
    def run(r):
        divergence(r, True)
        interrupted(r, command, 'topic')
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        yield step(command, '--continue')
    return run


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


def locked_replay(r):
    divergence(r, False)
    lock = r.write('.git/index.lock', b'held')
    yield step('cherry-pick', 'topic')
    assert lock.read_bytes() == b'held'
    yield step('cherry-pick', 'main..topic')
    assert lock.read_bytes() == b'held'


def rebase_bases(r):
    divergence(r, False)
    yield step('rebase', '--keep-base', 'topic')
    yield step('rebase', '--fork-point', 'topic')
    yield step('rebase', '--root')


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


def rebase_autostash(conflict):
    def run(r):
        divergence(r, conflict)
        r.write('file', b'dirty\n')
        yield step('rebase', '--autostash', 'topic')
        if conflict:
            yield step('rebase', '--abort')
        assert (r.root / 'file').read_bytes() == b'dirty\n'
    return run


def rebase_apply_recover(control):
    def run(r):
        divergence(r, True)
        if control == '--skip':
            r.write('cow', b'moo\n')
            r.setup('add', 'cow')
            r.setup('commit', '-qm', 'this should not be skipped')
        interrupted(r, 'rebase', '--apply', 'topic')
        if control == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        yield step('rebase', control)
        assert not (r.root / '.git/rebase-apply').exists()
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


def rebase_graph(r):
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
    yield step('rebase', '--rebase-merges', 'topic')
    assert r.setup('rev-parse', 'HEAD^1~') == r.setup('rev-parse', 'HEAD^2~')
    assert r.setup('rev-parse', 'HEAD^1~2') == r.setup('rev-parse', 'topic')


def rebase_message(squash):
    def run(r):
        divergence(r, False)
        r.write('more', b'more\n')
        r.setup('add', 'more')
        r.setup('commit', '-qm', 'more')
        if squash:
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "%s\\nsquash %s\\n" "$a" "${b#pick }" > "$1"; :')
        else:
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "reword %s\\n%s\\n" "${a#pick }" "$b" > "$1"; :')
            r.env['GIT_EDITOR'] = 'echo edited > "$1"; :'
        yield step('rebase', '-i', 'topic')
    return run


def rebase_fixup(autosquash):
    def run(r):
        divergence(r, False)
        if autosquash:
            r.write('more', b'more\n')
            r.setup('add', 'more')
            r.setup('commit', '-qm', 'more')
        r.write('file', b'fixed main\n')
        r.setup('commit', '-qam', 'fixup! main')
        if autosquash:
            yield step('rebase', '--autosquash', 'topic')
        else:
            r.env['GIT_SEQUENCE_EDITOR'] = ('{ read -r a; read -r b; } < "$1"; '
                                            'printf "%s\\nfixup %s\\n" "$a" "${b#pick }" > "$1"; :')
            yield step('rebase', '-i', 'HEAD~2')
        assert r.setup('log', '-1', '--format=%s', '--', 'file') == b'main\n'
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
    for hook in ('pre-rebase', 'post-rewrite'):
        (r.root / '.git/hooks' / hook).chmod(0o755)
    yield step('rebase', 'topic')
    yield step('rebase', '--no-verify', 'topic')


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


def replay_empty(r):
    divergence(r, False)
    yield step('cherry-pick', 'HEAD')
    yield step('cherry-pick', '--skip')
    yield step('cherry-pick', '--empty=drop', 'HEAD')
    yield step('cherry-pick', '--empty=keep', 'HEAD')
    yield step('cherry-pick', '--allow-empty', 'HEAD')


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


def range_skip(r):
    divergence(r, True)
    r.setup('switch', '-q', 'topic')
    r.write('extra', b'next\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'second')
    r.setup('switch', '-q', 'main')
    interrupted(r, 'cherry-pick', '-x', 'main..topic')
    yield step('cherry-pick', '--skip')


cases = {**{'sequence.ignored-' + mode: ignored(mode) for mode in
            ('ff', 'ffstash', 'ffkeep', 'div', 'divstash', 'divkeep', 'pick', 'revert', 'rebase', 'rebasestash')},
         **{'merge.squash-autostash-' + mode: squash_autostash(mode) for mode in ('ff', 'div', 'conflict')},
         'merge.divblocked': autostash_blocked(True), 'merge.ffblocked': autostash_blocked(False),
         **{'merge.autostash-' + mode: autostash(mode) for mode in ('ff', 'clean', 'abort', 'quit')},
         'sequence.rebase-edit-branch': rebase_edit(False), 'sequence.rebase-edit-detached': rebase_edit(True),
         **{'sequence.rules-' + mode: replay_rules(mode) for mode in ('removed', 'add', 'drop', 'diradd', 'dirdrop')},
         'merge-tree.bad-inputs': tree_bad_inputs,
         'merge.backup-staged': strategy_backup(True), 'merge.backup-dirty': strategy_backup(False),
         'merge.stat-config': merge_stat_config, 'sequence.rebase-fork-tag': rebase_fork_tag,
         **{'sequence.rebase-empty-' + mode: rebase_empty(mode) for mode in ('drop', 'keep', 'stop')},
         'sequence.rebase-editor-failure': rebase_editor_failure,
         'sequence.rebase-apply-abort': rebase_apply_recover('--abort'),
         'sequence.rebase-apply-quit': rebase_apply_recover('--quit'),
         'sequence.rebase-apply-skip': rebase_apply_recover('--skip'),
         'sequence.rebase-apply-continue': rebase_apply_recover('--continue'),
         'sequence.rebase-dots': rebase_dots, 'sequence.deferred': deferred,
         **{'sequence.rebase-labels-' + op: rebase_labels(op) for op in ('start', 'abort', 'quit', 'continue', 'skip', 'detached')},
         'sequence.rebase-graph': rebase_graph,
         'sequence.rebase-reword': rebase_message(False), 'sequence.rebase-squash': rebase_message(True),
         'sequence.rebase-fixup': rebase_fixup(False), 'sequence.rebase-autosquash': rebase_fixup(True),
         'sequence.rebase-resolve-undo': rebase_resolve_undo,
         'sequence.rebase-updates': rebase_updates(False), 'sequence.rebase-updates-stop': rebase_updates(True),
         'sequence.rebase-autostash': rebase_autostash(False),
         'sequence.rebase-autostash-abort': rebase_autostash(True),
         'sequence.rebase-detached-abort': detached_abort, 'sequence.rebase-exec': rebase_exec,
         'sequence.rebase-interactive': rebase_interactive,
         'sequence.rebase-edit-todo': rebase_edit_todo, 'sequence.rebase-hooks': rebase_hooks, 'merge.fetched': fetched_merge, 'sequence.rebase-bases': rebase_bases, 'sequence.rebase-root-onto': rebase_root_onto,
         'sequence.random-rebase': random_history('rebase'), 'sequence.random-merge': random_history('merge'),
         'sequence.rerere-commit': rerere_commit, 'sequence.staged': staged_replay,
         'sequence.linked': linked_replay, 'sequence.dirty': dirty_replay, 'sequence.lock': locked_replay,
         'merge.described': described_merge, 'merge.ours': ours_merge,
         'sequence.middle-skip': replay_middle('--skip'),
         'sequence.middle-abort': replay_middle('--abort'),
         'sequence.middle-touched': replay_middle('--abort', True),
         'sequence.rebase-from-git-continue': rebase_from_git('--continue'),
         'sequence.rebase-from-git-skip': rebase_from_git('--skip'),
         'sequence.rebase-from-git-abort': rebase_from_git('--abort'),
         'sequence.rebase-from-git-quit': rebase_from_git('--quit'),
         'sequence.rebase-to-git-continue': rebase_conflict('--continue'),
         'sequence.rebase-to-git-skip': rebase_conflict('--skip'),
         'sequence.rebase-to-git-abort': rebase_conflict('--abort'),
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
         'sequence.rerere-auto': rerere_auto,
         'sequence.empty': replay_empty, 'merge.squash-ff': squash('forward'), 'merge.squash': squash('clean'),
         'merge.squash-conflict': squash('conflict'), 'merge.rename': rename_merge, 'merge.editor': edit_merge,
         'sequence.continue': resolved('cherry-pick'), 'sequence.range-continue': range_continue,
         'sequence.revert-continue': resolved('revert'), 'merge.continue': resolved('merge'),
         'sequence.abort': replay_abort, 'sequence.range-abort': range_abort, 'sequence.range-skip': range_skip,
         'merge.abort': abort_merge, 'sequence.replay': replay, 'sequence.conflict': replay_conflict, 'sequence.range': replay_range,
         'merge.pending-hooks': pending_hooks, 'merge.refused': ff_refused, 'merge.forced': forced_merge,
         'merge.auto': auto_merge, 'merge.hook': merge_hook, 'merge.veto': veto,
         'merge.pending': pending, 'merge.conflict': conflict, 'merge.quit': quit_merge,
         'merge.forward': forward, 'merge-file.text': merge_file, 'merge-tree.conflicts': merge_tree,
         'merge-tree.attributes': tree_attributes, 'merge-tree.dir-rename': tree_dir_rename,
         'merge-tree.submodule': submodule}
