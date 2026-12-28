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


def rebase_series(r):
    divergence(r, False)
    r.write('more', b'addition\n')
    r.setup('add', 'more')
    r.setup('commit', '-qm', 'more')
    yield step('rebase', 'topic')
    yield step('rebase', 'topic')
    r.setup('switch', '-q', 'topic')
    yield step('rebase', 'main')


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


def range_skip(r):
    divergence(r, True)
    r.setup('switch', '-q', 'topic')
    r.write('extra', b'next\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'second')
    r.setup('switch', '-q', 'main')
    interrupted(r, 'cherry-pick', '-x', 'main..topic')
    yield step('cherry-pick', '--skip')


cases = {'sequence.rebase-series': rebase_series, 'sequence.rebase-onto': rebase_onto,
         'sequence.pick-older': replay_refresh('cherry-pick', 'older'),
         'sequence.revert-older': replay_refresh('revert', 'older'),
         'sequence.pick-racy': replay_refresh('cherry-pick', 'racy'),
         'sequence.revert-racy': replay_refresh('revert', 'racy'),
         'sequence.pick-refresh': replay_refresh('cherry-pick', True),
         'sequence.pick-untouched': replay_refresh('cherry-pick', False),
         'sequence.revert-refresh': replay_refresh('revert', True),
         'sequence.revert-untouched': replay_refresh('revert', False),
         'sequence.rerere': rerere, 'sequence.rerere-continue': rerere_continue,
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
         'merge-tree.submodule': submodule}
