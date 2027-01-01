import os
from contextlib import ExitStack
from functools import partial, wraps

from . import seed, step


def write_conflicts(r):
    import hashlib
    import struct
    seed(r)
    head = bytes.fromhex(r.setup('rev-parse', 'HEAD').strip().decode())
    blob = bytes.fromhex(r.setup('rev-parse', 'HEAD:a').strip().decode())
    for intervening in ([], [(0o100644, blob, b'docs-1')]):
        entries = [(0o160000, head, b'docs'), *intervening, (0o100644, blob, b'docs/file')]
        body = b'DIRC' + struct.pack('>II', 2, len(entries))
        for mode, oid, name in entries:
            row = struct.pack('>24xI12x', mode)
            row += oid + struct.pack('>H', len(name)) + name + b'\0'
            body += row + bytes(-len(row) % 8)
        checksum = (hashlib.sha1 if len(head) == 20 else hashlib.sha256)(body).digest()
        r.write('.git/index', body + checksum)
        yield step('write-tree')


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


def linked_transaction(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked')
    def inspect(private, shared):
        yield step('-C', '../linked', 'rev-parse', '--verify', '--quiet', 'refs/bisect/' + private)
        yield step('-C', '../linked', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/bisect', 'refs/branches')
        yield step('rev-parse', '--verify', 'refs/branches/' + shared)
        yield step('for-each-ref', '--format=%(refname) %(objectname)', 'refs/bisect', 'refs/branches')

    # Compare reads even on backends where the candidate refuses the subsequent write.
    r.setup('update-ref', '--stdin', data=(
        b'create worktrees/linked/refs/bisect/seed HEAD\ncreate refs/branches/seed HEAD\n'))
    yield from inspect('seed', 'seed')
    name = 'worktrees/linked/refs/bisect/first'
    yield step('update-ref', name, 'HEAD')
    yield step('update-ref', '--stdin', data=(
        b'start\ncreate worktrees/linked/refs/bisect/second HEAD\n'
        b'create refs/branches/shared HEAD\nprepare\ncommit\n'))
    yield from inspect('second', 'shared')
    yield step('update-ref', '-d', name)
    if r.setup('rev-parse', '--show-ref-format').strip() != b'files':
        return
    # Diagnostics, symbolic targets and HEAD logs belong to the caller's worktree.
    stale = '1' * len(r.setup('rev-parse', 'HEAD').strip())
    update = f'update {name} HEAD {stale}\n'.encode()
    yield step('update-ref', name, 'HEAD', stale)
    yield step('update-ref', '-d', name, stale)
    yield step('update-ref', '--stdin', data=update)
    yield step('update-ref', '--stdin', data=f'create {name}/child HEAD\n'.encode())
    yield step('update-ref', '--stdin', '--batch-updates', data=update + f'create {name}-new HEAD\n'.encode())
    r.setup('commit', '-q', '--allow-empty', '-m', 'next')
    for target in ('refs/bisect/target', 'refs/heads/main'):
        r.setup('-C', '../linked', 'symbolic-ref', 'refs/bisect/link', target)
        yield step('update-ref', '-m', 'outside', 'worktrees/linked/refs/bisect/link', 'HEAD~1')
        r.setup('reset', '-q', '--hard', 'HEAD@{1}' if target.endswith('main') else 'HEAD')
    yield step('update-ref', '-m', 'outside', 'worktrees/linked/HEAD', 'HEAD')
    yield step('update-ref', 'worktrees/linked/HEAD', 'HEAD', stale)
    r.setup('-C', '../linked', 'checkout', '-q', '--detach')
    yield step('update-ref', '-m', 'detached', 'worktrees/linked/HEAD', 'HEAD~1')
    yield step('update-ref', 'worktrees/linked/ORIG_HEAD', 'HEAD')


def ref_batch(r):
    seed(r)
    yield step('update-ref', '--stdin', data=b'create refs/heads/one HEAD\ncreate refs/heads/two HEAD\n')
    yield step('update-ref', '--stdin', data=b'verify refs/heads/one HEAD\ndelete refs/heads/two HEAD\n')
    yield step('update-ref', '--stdin', data=b'create refs/heads/new HEAD\ncreate refs/heads/one HEAD\n')
    yield step('update-ref', '--stdin', data=b'symref-create refs/heads/alias refs/heads/one\n')


def partial_transaction(r):
    seed(r)
    r.setup('branch', 'taken')
    r.setup('branch', 'dir/child')
    args = ('update-ref', '--stdin', '--batch-updates')
    yield step(*args, data=(b'start\ncreate refs/heads/kept HEAD\ncreate refs/heads/taken HEAD\n'
                            b'delete refs/heads/missing HEAD\nprepare\ncommit\n'))
    yield step(*args, '-z', data=(b'create refs/heads/bad\0HEAD^{tree}\0create refs/heads/valid\0HEAD\0'
                                  b'create refs/heads/dir\0HEAD\0'))
    yield step(*args, data=b'start\ndelete refs/heads/taken HEAD\nprepare\nabort\n')
    yield step('for-each-ref', '--format=%(refname) %(objectname)')


def quoted_transaction(r):
    seed(r)
    yield step('update-ref', '--stdin', data=b'create "refs/heads/one" "ma\\151n"\n')
    yield step('update-ref', '--stdin', data=b'update refs/heads/two "main" ""\n')
    yield step('update-ref', '--stdin', data=b'delete refs/heads/one\ncreate "refs/heads/bad"junk HEAD\n')
    yield step('update-ref', '--stdin', data=b'symref-delete refs/heads/two\n')


def explicit_transaction(r):
    seed(r)
    hook = r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    hook.chmod(0o755)
    yield step('update-ref', '--stdin', data=b'start\ncreate refs/heads/one HEAD\nprepare\nabort\n')
    yield step('update-ref', '--stdin', data=b'start\ncreate refs/heads/one HEAD\nprepare\ncommit\nstart\ndelete refs/heads/one\nabort\n')
    yield step('update-ref', '--stdin', '-z', data=b'start\0delete refs/heads/one\0\0prepare\0')
    yield step('update-ref', '--stdin', data=b'start\ndelete refs/heads/one\ncommit\n')


def empty_transaction(r):
    seed(r)
    hook = r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n')
    hook.chmod(0o755)
    for data in (b'', b'option no-deref\n'):
        yield step('update-ref', '--stdin', data=data)
    assert (r.root / 'trace').read_bytes() == b'preparing\nprepared\ncommitted\n' * 2
    hook.write_bytes(b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\ntest "$1" != prepared\n')
    yield step('update-ref', '--stdin', data=b'')
    assert (r.root / 'trace').read_bytes().endswith(b'preparing\nprepared\naborted\n')


def ref_nul(r):
    seed(r)
    yield step('update-ref', '--stdin', '-z', data=b'create refs/heads/one\0HEAD\0update refs/heads/two\0HEAD\0\0')
    yield step('update-ref', '-z', '--stdin', data=b'verify refs/heads/one\0HEAD\0delete refs/heads/two\0\0')
    yield step('update-ref', '--stdin', '-z', data=b'create refs/heads/late\0HEAD\0create refs/heads/one\0HEAD\0')
    yield step('update-ref', '--stdin', '-z', data=b'delete refs/heads/one\0')


def ref_eof(r):
    seed(r)
    for record in (b'symref-update refs/heads/alias\0refs/heads/main\0',
                   b'symref-delete refs/heads/alias\0',
                   b'create refs/heads/one\0HEAD\0update refs/heads/two\0HEAD\0',
                   b'create refs/heads/one\0\0', b'create refs/heads/one\0unknown\0',
                   b'update refs/heads/one\0HEAD\0unknown\0'):
        yield step('update-ref', '--stdin', '--no-deref', '-z', data=record)
    assert r.call(r.git, ['rev-parse', '--verify', 'refs/heads/one'])[0] != 0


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


def pin_replaced(fn, *, name='a'):
    # A stale index entry must not accidentally match the new inode after
    # unlink/recreate. Keep the old inodes alive on both sides until the
    # scenario ends; still compare every index stat field in state.py.
    @wraps(fn)
    def run(r):
        with ExitStack() as held:
            for instruction in fn(r):
                path = r.root / name
                if path.is_file():
                    held.enter_context(path.open('rb'))
                yield instruction
    return run


def patch_names(command, case):
    def scenario(r):
        names = {
            'space': (' trailing ', 'a b'),
            'quoted': ('a\t b', 'b" c', 'c\\d'),
            'controls': ('a\nb', 'b\r\n', 'c\x1b[0m\x7f'),
            'high': ('dir/é', 'dir/☀ a'),
            'raw': ('dir/é', 'dir/☀ a', 'dir/é\t'),
            'prefix': ('dir/a b', 'dir/b\tc'),
            'delete': ('gone\n name',),
            'source': ('from\t tree',),
            'manual': ('a\nb', 'a\\nb'),
        }[case]
        if case == 'raw':
            r.setup('config', 'core.quotePath', 'false')
        if case == 'prefix':
            # The interactive diff plumbing keeps a/ and b/.
            r.setup('config', 'diff.noPrefix', 'true')
            r.setup('config', 'diff.srcPrefix', 'other/')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        for name in names:
            if case == 'delete':
                (r.root / name).unlink()
            else:
                os.utime(r.write(name, b'edited text\n'), (1577880010,) * 2)
        if command == 'reset' or case == 'source':
            r.setup('add', '-A')
        original = {n: (r.root / n).stat() for n in names if (r.root / n).exists()}
        flags = ()
        answers = b'y\n' + b'n\n' * (len(names) - 1)
        selected = names[0]
        if case == 'manual':
            flags = ('--no-auto-advance',)
            answers = b'y\n>\ny\n<\nn\nq\n'
            selected = names[1]
        if case == 'source':
            r.setup('commit', '-qm', 'edits')
            flags = ('--source=HEAD^',) if command == 'restore' else ('HEAD^',)
        yield step(command, '-p', *flags, '--', *names, data=answers)
        for name in names:
            path = r.root / name
            if command == 'reset' and case == 'delete':
                assert not path.exists()
            elif command != 'reset' and name == selected:
                assert path.read_bytes() == b'base\n'
            else:
                assert os.path.samestat(original[name], path.stat()) and path.read_bytes() == b'edited text\n'
            staged = command == 'reset' and name != selected or command == 'restore' and case == 'source'
            assert r.setup('show', ':' + name) == (b'edited text\n' if staged else b'base\n')
    return scenario


def painted_patch(command, case):
    def scenario(r):
        r.setup('config', 'color.ui', 'always')
        if case == 'prompt':
            r.setup('config', 'color.diff', 'never')
            r.setup('config', 'color.interactive.prompt', 'magenta')
        if case == 'diff':
            r.setup('config', 'color.interactive', 'never')
            r.setup('config', 'color.diff.meta', 'red')
            r.setup('config', 'color.diff.new', 'cyan')
        if case == 'whitespace':
            r.setup('config', 'diff.wsErrorHighlight', 'all')
        if case in ('prompt', 'diff', 'whitespace'):
            name = 'a space\ttab'
            os.utime(r.write(name, b'before \n'), (1577880000,) * 2)
            r.setup('add', '.')
            r.setup('commit', '-qm', 'original')
            os.utime(r.write(name, b'after \n'), (1577880010,) * 2)
            if command == 'reset':
                r.setup('add', '.')
            yield step(command, '-p', '--', name, data=b'y\n')
            assert r.setup('show', ':' + name) == b'before \n'
            assert (r.root / name).read_bytes() == (b'after \n' if command == 'reset' else b'before \n')
        else:
            yield from patch_names(command, case)(r)
    return scenario


PATCH_DESTINATIONS = {
    'work': ('checkout', '-p'), 'restore': ('restore', '-p'),
    'reset': ('reset', '-p'), 'staged': ('restore', '-Sp'),
    'both': ('checkout', '-p', 'HEAD'), 'combined': ('restore', '-SWp'),
    'source': ('restore', '-p', '--source=HEAD^'), 'index': ('reset', '-p', 'HEAD^'),
    'tree': ('checkout', '-p', 'HEAD^'),
}


def patch_editor(destination, case):
    @pin_replaced
    def scenario(r):
        args = PATCH_DESTINATIONS[destination]
        work = destination not in ('reset', 'staged', 'index')
        staged = destination not in ('work', 'restore', 'source')
        prefix = b''
        if case in ('second', 'rollback'):
            prefix = b'first\n' + b'context\n' * 20
        original, local = prefix + b'base\n', prefix.replace(b'first', b'modified') + b'local edits\n'
        a = r.write('a', original)
        os.utime(a, (1577880000,) * 2)
        r.setup('add', 'a')
        r.setup('commit', '-qm', 'original')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        os.utime(r.write('a', local), (1577880010,) * 2)
        if staged:
            r.setup('add', 'a')
        edit = 's/base/edited/'
        answers = b'e\n'
        if case in ('second', 'rollback'):
            answers = b'y\ne\n'
        if case in ('invalid', 'rollback', 'retry'):
            edit = 's/local edits/wrong preimage/'
            answers += b'y\n' if case == 'retry' else b'n\nn\n'
        if case == 'body':
            edit = '/^@@/d;s/base/edited/'
        if case == 'same':
            edit = 's/base/local edits/'
        if case == 'tail':
            edit = 's/base/edited/; $a\\\n# note\n'
        if case == 'empty':
            edit = 'd'
            answers += b'n\n'
        if case == 'manual':
            args += ('--no-auto-advance',)
            answers += b'q\n'
        if case in ('fix', 'error', 'warn'):
            args = ('-c', 'apply.whitespace=' + case, *args)
            edit = 's/base/edited /'
            if case == 'error':
                answers += b'n\nn\n'
        # A retry must start with the original hunk, never the rejected edit or colored display.
        r.write('editor', b'''set -e
if test -f visited; then
    grep -q 'local edits' "$1"
    sed 's/base/edited/' "$1" >out
else
    sed '%s' "$1" >out
fi
echo call >>visited
cat out >"$1"
rm out
''' % edit.encode())
        r.env['GIT_EDITOR'] = 'sh editor'
        before = a.stat()
        index = (r.root/'.git/index').read_bytes()
        yield step(*args, '--', 'a', data=answers)
        assert (r.root/'visited').read_bytes() == b'call\n' * (2 if case == 'retry' else 1)
        if case in ('invalid', 'empty', 'error'):
            assert os.path.samestat(before, a.stat()) and a.read_bytes() == local
            assert (r.root/'.git/index').read_bytes() == index
        else:
            result = prefix + {'rollback': b'local edits\n', 'same': b'local edits\n',
                               'warn': b'edited \n'}.get(case, b'edited\n')
            if case == 'same':
                assert os.path.samestat(before, a.stat()) == (not work)
            assert a.read_bytes() == (result if work else local)
            assert r.setup('show', ':a') == (result if staged else original)
        assert not (r.root/'.git/index.lock').exists()
    return scenario


def patch_policy(destination, case):
    @pin_replaced
    def scenario(r):
        args = PATCH_DESTINATIONS[destination]
        work = destination not in ('reset', 'staged', 'index')
        staged = destination not in ('work', 'restore', 'source')
        policy = {'same': 'fix', 'crlf': 'fix', 'crlf-error': 'error', 'many': 'error-all', 'limited': 'error', 'blank': 'fix', 'blank-error': 'error',
                  'decline': 'error', 'attribute': 'error', 'mixed': 'error', 'manual': 'error',
                  'partial': 'fix', 'display': 'fix'}.get(case, case)
        source, local, fixed = b'base \n', b'local edits\n', b'base\n'
        if case == 'same':
            local = fixed
        if case in ('crlf', 'crlf-error'):
            source = fixed = b'base\r\n'
            local = b'local edits\r\n'
        if case in ('many', 'limited'):
            source = source * 7
        if case in ('blank', 'blank-error'):
            source = b'base\n\n'
        if case == 'partial':
            middle = b'middle\n' * 20
            source += middle + b'last \n'
            local += middle + b'edited last\n'
            fixed += middle + b'edited last\n'
        a = r.write('a', source)
        os.utime(a, (1577880000,) * 2)
        b = r.write('b', b'clean\n')
        os.utime(b, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'original')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        os.utime(r.write('a', local), (1577880010,) * 2)
        if case in ('mixed', 'manual'):
            os.utime(r.write('b', b'longer edit\n'), (1577880010,) * 2)
        if staged:
            r.setup('add', '.')
        if case == 'attribute':
            r.write('.git/info/attributes', b'a -whitespace\n')
        if case == 'display':
            r.setup('config', 'color.ui', 'always')
            r.setup('config', 'interactive.diffFilter', 'sed s/base/preview/g')
        before = a.stat()
        prior = r.setup('ls-files', '--stage', '--debug', 'a')
        answers = b'y\nn\n' if case in ('decline', 'partial') else b'y\ny\ny\n'
        if case == 'manual':
            args += ('--no-auto-advance',)
            answers = b'y\n>\ny\nq\ny\n'
        yield step('-c', 'apply.whitespace=' + policy, *args, '--', 'a', 'b', data=answers)
        denied = policy in ('error', 'error-all') and case != 'attribute' and not (
            case == 'crlf-error' and destination == 'source')
        result = fixed if policy in ('fix', 'strip') else source
        if denied or not work:
            assert os.path.samestat(before, a.stat()) and a.read_bytes() == local
        else:
            assert a.read_bytes() == result
            if case == 'same':
                assert not os.path.samestat(before, a.stat())
        if denied:
            assert r.setup('ls-files', '--stage', '--debug', 'a') == prior
        else:
            assert r.setup('show', ':a') == (result if staged else source)
            if case == 'same' and not work:
                assert r.setup('ls-files', '--stage', '--debug', 'a') == prior
            if case.startswith('crlf') and work and not staged:
                check_patch_stat(r)
        if case in ('mixed', 'manual'):
            assert b.read_bytes() == (b'clean\n' if work else b'longer edit\n')
            assert r.setup('show', ':b') == b'clean\n'
        assert not (r.root / '.git/index.lock').exists()
    return scenario


def patch_whitespace(r, case):
    base = b''.join(b'line %d \n' % i for i in range(7))
    path = r.write('a', base)
    os.utime(path, (1577880000,) * 2)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    os.utime(r.write('a', b'edited \n'), (1577880010,) * 2)
    if case == 'both':
        r.setup('add', 'a')
    if case == 'attribute':
        r.write('.git/info/attributes', b'a -whitespace\n')
    if case == 'ignore':
        r.setup('config', 'apply.whitespace', 'nowarn')
    args = {'forward': ('restore', '-p', '--source=HEAD^'), 'both': ('checkout', '-p', 'HEAD'),
            'stage': ('add', '-p')}.get(case, ('restore', '-p'))
    yield step('-c', 'color.ui=always', '-c', 'diff.wsErrorHighlight=all', *args, '--', 'a',
               data=b'n\n' if case == 'stage' else b'y\n')
    assert path.read_bytes() == (b'edited \n' if case == 'stage' else base)
    assert r.setup('show', ':a') == base


def patch_style_switch(r, filtered):
    for name in ('a', 'b', 'c'):
        os.utime(r.write(name, b'old \n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('.git/info/attributes', b'b -whitespace\n')
    for name in ('a', 'b', 'c'):
        os.utime(r.write(name, b'new text \n'), (1577880010,) * 2)
    args = ['-c', 'color.ui=always', '-c', 'diff.wsErrorHighlight=all']
    if filtered:
        args.extend(('-c', 'interactive.diffFilter=tee .git/display-input'))
    yield step(*args, 'restore', '-p', '--', 'a', 'b', 'c', data=b'y\ny\ny\n')
    if filtered:
        parts = (r.root / '.git/display-input').read_bytes().split(b'diff --git ')[1:]
        assert [part.count(b'\x1b[41m') for part in parts] == [2, 0, 2]
    for name in ('a', 'b', 'c'):
        assert (r.root / name).read_bytes() == b'old \n'


def patch_display_filter(command, case):
    def scenario(r):
        names = ('a space\ttab', 'b')
        for name in names:
            os.utime(r.write(name, b'original\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'original')
        for name in names:
            os.utime(r.write(name, b'local\n'), (1577880010,) * 2)
        if command == 'reset':
            r.setup('add', '.')
        index = r.root / '.git/index'
        before = index.read_bytes()
        original = [(r.root / name).stat() for name in names]
        # The helper must see one complete diff, not one invocation per file or visit.
        script = "printf 'hit\\n' >>.git/display-runs; tee .git/display-input | "
        script += {'short': 'sed 1d', 'long': "sed '$p'", 'failed': 'cat >/dev/null; exit 1'}.get(
            case, "sed 's/original/display-only/g; s/local/preview/g'")
        args = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + script]
        if case == 'off':
            args += ['-c', 'color.diff=never']
        args += [command, '-p']
        answers = b'y\nn\n'
        if case == 'manual':
            args.append('--no-auto-advance')
            answers = b'n\n>\nn\n<\ny\nq\n'
        if case == 'quit':
            answers = b'q\n'
        yield step(*args, '--', *names, data=answers)
        receipt = r.root / '.git/display-runs'
        payload = r.root / '.git/display-input'
        if case == 'off':
            assert not receipt.exists() and not payload.exists()
        else:
            assert receipt.read_bytes() == b'hit\n'
            data = payload.read_bytes()
            assert data.count(b'diff --git ') == 2 and data.count(b'original') == 2
            assert b'\\ttab"\x1b[m\t\n' in data
        applied = case in ('replace', 'manual', 'off')
        if not applied:
            assert index.read_bytes() == before
        for i, name in enumerate(names):
            selected = applied and i == 0
            path = r.root / name
            if not selected or command == 'reset':
                assert os.path.samestat(path.stat(), original[i]) and path.read_bytes() == b'local\n'
            else:
                assert path.read_bytes() == b'original\n'
            staged = command == 'reset' and not selected
            assert r.setup('show', ':' + name) == (b'local\n' if staged else b'original\n')
        assert not (r.root / '.git/index.lock').exists()
    return scenario


def patch_skipped_display(command, case):
    def scenario(r):
        staged = command == 'reset' or case.startswith('index-')
        conflict = case in ('index-conflict', 'index-only', 'index-mixed')
        binary = case not in ('index-conflict', 'index-only', 'clean')
        name = {'last': 'z', 'quoted': 'a space\ttab'}.get(case, 'a')
        image = r.write(name, b'base\0bytes\n' if binary else b'base\n')
        text = r.write('middle', b'original\n')
        for path in (image, text):
            os.utime(path, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'original')
        r.setup('branch', 'prior')
        if conflict:
            ids = [r.setup('rev-parse', ':' + x).strip() for x in [name, 'middle']]
            r.setup('update-index', '--index-info', data=b'100644 ' + ids[0] + b' 2\tblocked\n100644 ' + ids[1] + b' 3\tblocked\n')
        if binary:
            image.write_bytes(b'pending\0bytes\n')
        text.write_bytes(b'local\n')
        if staged:
            for path in (image, text):
                os.utime(path, (1577880010,) * 2)
            r.setup('add', '--', name, 'middle')
        original = image.stat(), image.read_bytes(), r.setup('show', ':' + name), r.setup('ls-files', '-u')
        script = "printf 'hit\\n' >>.git/runs; tee .git/seen | "
        script += {'short': 'sed 1d', 'long': "sed '$p'"}.get(case, "sed 's/original/display/g;s/local/preview/g'")
        args = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + script]
        if case == 'off':
            args += ['-c', 'color.diff=never']
        if case == 'custom':
            args += ['-c', 'color.diff.meta=green', '-c', 'color.interactive.error=cyan', '-c', 'color.interactive.prompt=red']
        args += [command, '-Sp' if command == 'restore' and staged else '-p']
        if case == 'reverse':
            args += ['-s', 'prior'] if command == 'restore' else ['prior']
        if case in ('custom', 'decline'):
            args += ['HEAD'] if command == 'checkout' else ['-SW']
        if case == 'manual':
            args.append('--no-auto-advance')
        paths = {'only': [name], 'index-only': ['blocked'], 'clean': ['absent']}.get(case, [])
        answers = {'quit': b'q\n', 'decline': b'y\nn\n', 'manual': b'y\nq\n'}.get(case, b'y\ny\n')
        with image.open('rb'), text.open('rb'):
            yield step(*args, '--', *paths, data=answers)
            assert os.path.samestat(original[0], image.stat())
            assert original[1:] == (image.read_bytes(), r.setup('show', ':' + name), r.setup('ls-files', '-u'))
            assert not (r.root/'.git/index.lock').exists()
            applied = case not in ('only', 'index-only', 'clean', 'short', 'long', 'decline', 'quit')
            assert text.read_bytes() == (b'original\n' if applied and not staged else b'local\n')
            assert r.setup('show', ':middle') == (b'local\n' if staged and not applied else b'original\n')
        runs, seen = r.root/'.git/runs', r.root/'.git/seen'
        if case in ('off', 'clean'):
            assert not runs.exists() and not seen.exists()
        else:
            assert runs.read_bytes() == b'hit\n'
            data = seen.read_bytes()
            assert data.count(b'Binary files ') == int(binary) and b'\0' not in data
            assert data.count(b'* Unmerged path blocked\n') == int(conflict)
            assert (b'original' in data) == (not paths)
    return scenario


def patch_named_addition(r, command, empty):
    seed(r)
    name = 'extra\n file'
    body = b'' if empty else b'new content\n'
    r.write(name, body)
    r.setup('add', '--', name)
    r.setup('commit', '-qm', 'addition')
    r.setup('tag', 'addition')
    r.setup('reset', '--hard', 'HEAD^')
    flags = ('--source=addition',) if command == 'restore' else ('addition',)
    yield step(command, '-p', *flags, '--', name, data=b'y\n')
    if command != 'reset':
        assert (r.root / name).read_bytes() == body
    else:
        assert not (r.root / name).exists()
    if command == 'restore':
        assert not r.setup('ls-files', '--', name)
    else:
        assert r.setup('show', ':' + name) == body


PATCH_MODES = {
    'work': ('checkout', '-p'), 'source': ('restore', '-ps', 'prior'),
    'both': ('checkout', '-p', 'HEAD'), 'apply': ('restore', '-SWps', 'prior'),
    'index': ('reset', '-p'), 'stage': ('restore', '-Sps', 'prior'),
}


def patch_mode(route, case):
    def scenario(r):
        args = PATCH_MODES[route]
        work = route not in ('index', 'stage')
        staged = route not in ('work', 'source')
        mixed = case in ('mode', 'text', 'all', 'skip')
        old, new = (0o755, 0o644) if case == 'down' else (0o644, 0o755)
        base = {'binary': b'base\0bytes', 'empty': b''}.get(case, b'base\n')
        r.setup('config', 'core.filemode', 'true')
        path = r.write('a', base)
        sibling = r.write('two', b'sibling\n')
        path.chmod(old)
        for p in (path, sibling):
            os.utime(p, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        path.chmod(new)
        if mixed:
            path.write_bytes(b'edit\n')
        sibling.write_bytes(b'local\n')
        for p in (path, sibling):
            os.utime(p, (1577880010,) * 2)
        if staged:
            r.setup('add', '.')
        take_mode = case not in ('reject', 'text', 'skip')
        take_text = case in ('text', 'all')
        answers = b'y\n' if take_mode else b'n\n'
        if mixed:
            answers += b'y\n' if take_text else b'n\n'
        options = []
        if case == 'filter':
            options = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=tee .git/display']
        with path.open('rb') as original, sibling.open('rb'):
            yield step(*options, *args, '--', 'a', 'two', data=answers + b'y\n')
            assert os.path.samestat(os.fstat(original.fileno()), path.stat()) == (not work or not (take_mode or take_text))
            assert path.stat().st_mode & 0o777 == (old if work and take_mode else new)
            assert path.read_bytes() == (b'edit\n' if mixed and not (work and take_text) else base)
            assert sibling.read_bytes() == (b'sibling\n' if work else b'local\n')
            expected = old if not staged or take_mode else new
            assert r.setup('ls-files', '-s', 'a').startswith(f'100{expected:o} '.encode())
            assert r.setup('show', ':a') == (b'edit\n' if staged and mixed and not take_text else base)
            assert r.setup('show', ':two') == b'sibling\n'
            if case == 'filter':
                display = (r.root/'.git/display').read_bytes()
                assert display.count(b'old mode ') == display.count(b'new mode ') == 1
            assert not (r.root/'.git/index.lock').exists()
            yield step('status', '--porcelain=v2', '-z')
    return scenario


def binary_mode_patch(route, case):
    def scenario(r):
        r.setup('config', 'core.filemode', 'true')
        name = 'a quoted' if case == 'quoted' else 'a'
        old, new = (0o755, 0o644) if case == 'down' else (0o644, 0o755)
        base, edit = b'base\0bytes\n', b'local\0edit\n'
        if case == 'attribute':
            r.write('.git/info/attributes', b'a -diff\n')
            base, edit = b'base\n', b'local\n'
        path = r.write(name, base)
        sibling = r.write('two', b'original\n')
        path.chmod(old)
        for p in (path, sibling):
            os.utime(p, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        work = route not in ('index', 'stage')
        staged = route not in ('work', 'source')
        path.write_bytes(edit)
        path.chmod(new)
        sibling.write_bytes(b'unsaved\n')
        for p in (path, sibling):
            os.utime(p, (1577880010,) * 2)
        if staged:
            r.setup('add', '.')
        if case in ('mode', 'mismatch'):
            r.setup('update-index', '--chmod=-x', name)
        divergent = case in ('fallback', 'decline', 'mismatch')
        if divergent:
            path.write_bytes(b'pending\0resolution\n')
            os.utime(path, (1577880020,) * 2)
            assert r.setup('show', ':' + name) == edit
        disk = path.read_bytes()
        short = case in ('short', 'quoted', 'short-filter')
        args = ['-c', 'core.abbrev=' + ('7' if short else 'no')]
        if case in ('filter', 'short-filter', 'broken'):
            body = 'grep -v "Binary files "' if case == 'broken' else 'sed "s/100644/100755/g"'
            args += ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=echo hit >>.git/calls; tee .git/seen | ' + body]
        answers = b'n\ny\n' if case == 'skip' else b'y\ny\ny\n'
        if case == 'decline':
            answers = b'y\nn\ny\n'
        before = (r.root/'.git/index').read_bytes()
        with path.open('rb') as original, sibling.open('rb'):
            yield step(*args, *PATCH_MODES[route], '--', name, 'two', data=answers)
            applied = not short and case not in ('skip', 'decline', 'broken')
            assert os.path.samestat(os.fstat(original.fileno()), path.stat()) == (not work or not applied)
            assert path.read_bytes() == (base if work and applied else disk)
            assert (path.stat().st_mode & 0o100) == ((old if work and applied else new) & 0o100)
            changed = not staged or applied and not divergent
            assert r.setup('show', ':' + name) == (base if changed else edit)
            expected = old if changed or case == 'mismatch' else new
            assert r.setup('ls-files', '-s', name).startswith(f'100{expected:o} '.encode())
            assert sibling.read_bytes() == (b'original\n' if work and case != 'broken' else b'unsaved\n')
            assert r.setup('show', ':two') == (b'unsaved\n' if staged and case == 'broken' else b'original\n')
            if case in ('filter', 'short-filter', 'broken'):
                assert (r.root/'.git/calls').read_bytes() == b'hit\n'
                payload = (r.root/'.git/seen').read_bytes()
                assert payload.index(b'old mode ') < payload.index(b'index ') < payload.index(b'Binary files ')
                assert payload.count(b'diff --git ') == 2 and b'\0' not in payload
            if case == 'broken':
                assert (r.root/'.git/index').read_bytes() == before
            assert not (r.root/'.git/index.lock').exists()
            yield step('status', '--porcelain=v2', '-z')
    return scenario


def filtered_patch_mode(route, case):
    def scenario(r):
        r.setup('config', 'core.filemode', 'true')
        name = 'a space' if case == 'spoof' else 'a'
        path = r.write(name, b'original\n')
        sibling = r.write('two', b'sibling\n')
        for p in (path, sibling):
            os.utime(p, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        path.chmod(0o755)
        if case == 'twice':
            sibling.chmod(0o755)
        path.write_bytes(b'local\n')
        sibling.write_bytes(b'other\n')
        for p in (path, sibling):
            os.utime(p, (1577880010,) * 2)
        work = route not in ('index', 'stage')
        staged = route not in ('work', 'source')
        if staged:
            r.setup('add', '.')
        before = (r.root/'.git/index').read_bytes()
        script = {
            'short': 'grep -v "old mode "', 'long': "sed '2p'",
            'spoof': "sed 's/100755/100644/g; s/original/not-applied/g; s/local/preview/g'",
            'range': "sed 's/@@ -[^@]*@@/@@ -92 +87 @@ changed/'",
            'replace': "sed 's/.*@@.*/custom header/'",
        }.get(case, "awk '{print NR \":\" $0}'")
        helper = 'echo hit >>.git/calls; tee .git/seen | ' + script
        args = ['-c', 'color.ui=always', '-c', 'color.diff.frag=bold green', '-c', 'interactive.diffFilter=' + helper]
        if case == 'off':
            args += ['-c', 'color.diff=never']
        args.extend(PATCH_MODES[route])
        if case == 'manual':
            args.append('--no-auto-advance')
        answers = {'text': b'n\ny\ny\n', 'twice': b'y\nn\nn\ny\n', 'quit': b'q\n',
                   'manual': b'y\nn\n>\ny\nq\n'}.get(case, b'y\nn\ny\n')
        with path.open('rb') as original, sibling.open('rb') as second:
            yield step(*args, '--', name, 'two', data=answers)
            calls, seen = r.root/'.git/calls', r.root/'.git/seen'
            if case == 'off':
                assert not calls.exists() and not seen.exists()
            else:
                assert calls.read_bytes() == b'hit\n'
                payload = seen.read_bytes()
                assert payload.count(b'diff --git ') == 2 and payload.count(b'old mode ') == 1 + (case == 'twice')
                labels = (b'diff --git ', b'old mode ', b'new mode ', b'index ', b'--- ', b'+++ ', b'@@ -')
                assert all(label in line for label, line in zip(labels, payload.splitlines()[:7], strict=True))
            applied = case not in ('short', 'long', 'quit')
            mode = applied and case != 'text'
            text = case == 'text'
            if not applied:
                assert before == (r.root/'.git/index').read_bytes()
            assert os.path.samestat(os.fstat(original.fileno()), path.stat()) == (not work or not applied)
            assert os.path.samestat(os.fstat(second.fileno()), sibling.stat()) == (not work or not applied)
            assert bool(path.stat().st_mode & 0o100) == (not work or not mode)
            assert bool(sibling.stat().st_mode & 0o100) == (case == 'twice')
            assert path.read_bytes() == (b'original\n' if work and text else b'local\n')
            assert sibling.read_bytes() == (b'sibling\n' if work and applied else b'other\n')
            expected = b'100755 ' if staged and not mode else b'100644 '
            assert r.setup('ls-files', '-s', name).startswith(expected)
            assert r.setup('show', ':' + name) == (b'local\n' if staged and not text else b'original\n')
            assert r.setup('show', ':two') == (b'other\n' if staged and not applied else b'sibling\n')
            assert not (r.root/'.git/index.lock').exists()
    return scenario


def filtered_patch_range(command, case):
    def scenario(r):
        base = b'original\n' + b'context\n' * 18 + b'tail\n'
        path = r.write('a', base)
        os.utime(path, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        with path.open('rb'):
            if case == 'delete':
                path.unlink()
            else:
                path.write_bytes(base.replace(b'original', b'changed').replace(b'tail', b'longer\nlast'))
                os.utime(path, (1577880010,) * 2)
            if command == 'reset':
                r.setup('add', '-A')
            script = "sed 's/@@ -[^@]*@@/@@ -92 +87 @@ changed/'"
            if case == 'opaque':
                script = "sed 's/.*@@.*/custom header/'"
            helper = 'echo hit >>.git/calls; tee .git/seen | ' + script
            yield step('-c', 'color.ui=always', '-c', 'color.diff.frag=bold green', '-c',
                       'interactive.diffFilter=' + helper, command, '-p', '--', 'a', data=b'y\nn\n')
            assert (r.root/'.git/calls').read_bytes() == b'hit\n'
            assert (r.root/'.git/seen').read_bytes().count(b'@@ -') == (1 if case == 'delete' else 2)
            result = base if case == 'delete' else base.replace(b'tail', b'longer\nlast')
            if command == 'reset':
                assert r.setup('show', ':a') == result
                assert not path.exists() if case == 'delete' else path.read_bytes().startswith(b'changed\n')
            else:
                assert path.read_bytes() == result and r.setup('show', ':a') == base
            assert not (r.root/'.git/index.lock').exists()
    return scenario


def split_patch_mode(command, down, case):
    def scenario(r):
        r.setup('config', 'core.filemode', 'true')
        old, new = (0o755, 0o644) if down else (0o644, 0o755)
        name = 'a quoted' if case == 'quoted' else 'a'
        base = b'base\0bytes' if case == 'binary' else b'base\n'
        path = r.write(name, base)
        sibling = r.write('two', b'original\n')
        path.chmod(old)
        for p in (path, sibling):
            os.utime(p, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        mixed = case in ('mode', 'text', 'all', 'fallback', 'decline', 'retry-text', 'retry-mode')
        mismatch = case in ('fallback', 'decline', 'retry-text', 'retry-mode')
        staged_mode = new if case in ('pending', 'binary', 'retry-mode') else old
        pending = case in ('pending', 'binary', 'both', 'skip') or mismatch
        disk = b'edited\n' if mixed else base
        staged = b'pending\n' if pending else disk
        path.write_bytes(staged)
        path.chmod(staged_mode)
        sibling.write_bytes(b'local\n')
        for p in (path, sibling):
            os.utime(p, (1577880010,) * 2)
        r.setup('add', '.')
        path.write_bytes(disk)
        path.chmod(new)
        os.utime(path, (1577880020,) * 2)
        mode = case not in ('skip', 'text', 'retry-text')
        text = mixed and case != 'mode'
        answers = b'y\n' if mode else b'n\n'
        if mixed:
            answers += b'y\n' if text else b'n\n'
        if mismatch:
            answers += b'n\n' if case == 'decline' else b'y\n'
        args = ['checkout', '-p', 'HEAD'] if command == 'checkout' else ['restore', '-SWps', 'prior']
        with path.open('rb') as original, sibling.open('rb'):
            yield step(*args, '--', name, 'two', data=answers + b'y\n')
            accepted = case not in ('decline', 'skip')
            assert os.path.samestat(os.fstat(original.fileno()), path.stat()) != accepted
            expected = old if accepted and mode else new
            assert (path.stat().st_mode & 0o100) == (expected & 0o100)
            assert path.read_bytes() == (base if accepted and text else disk)
            expected = old if mode and not mismatch else staged_mode
            assert r.setup('ls-files', '-s', name).startswith(f'100{expected:o} '.encode())
            assert r.setup('show', ':' + name) == (base if text and not mismatch else staged)
            assert sibling.read_bytes() == r.setup('show', ':two') == b'original\n'
            assert not (r.root/'.git/index.lock').exists()
            yield step('status', '--porcelain=v2', '-z')
    return scenario


def patch_text_refresh(route, rule, nested):
    import shutil
    name = 'dir/deep/a' if nested else 'a'

    def scenario(r):
        raw = rule.startswith('raw-')
        original = b'base $Id$' + (b'\r\n' if raw else b'\n')
        os.utime(r.write(name, original), (1577880000,) * 2)
        r.setup('add', name)
        r.setup('commit', '-qm', 'original')
        r.setup('tag', 'prior')
        attr = {'wide': 'working-tree-encoding=UTF-16LE', 'ident': 'ident'}.get(
            rule, 'text eol=' + rule.removeprefix('raw-'))
        r.write('.git/info/attributes', f'{name} {attr}\n'.encode())
        if nested:
            shutil.rmtree(r.root/'dir')
            if route == 'apply':
                r.setup('add', '-u')
        else:
            edit = 'edited $Id$' + ('\r\n' if rule.endswith('crlf') else '\n')
            os.utime(r.write(name, edit.encode('utf-16le' if rule == 'wide' else 'utf-8')), (1577880010,) * 2)
            if route == 'apply':
                r.setup('add', name)
        yield step(*PATCH_MODES[route], '--', name, data=b'y\n')
        expected = original
        if rule == 'ident':
            expected = b'base $Id: ' + r.setup('rev-parse', ':' + name).strip() + b' $\n'
        elif rule == 'wide':
            expected = original.decode().encode('utf-16le')
        elif rule == 'crlf':
            expected = original.replace(b'\n', b'\r\n')
        assert (r.root/name).read_bytes() == expected and r.setup('show', ':' + name) == original
        if raw:
            if route == 'apply':
                assert b'size: 0\t' in r.setup('ls-files', '--debug', name)
        else:
            check_patch_stat(r, name)
        yield step('diff-files', '--name-only', '-z')
        yield step('status', '--porcelain=v2', '-z')
    return pin_replaced(scenario, name=name)


def inactive_patch_filter(route, driver, case):
    def scenario(r):
        r.setup('config', 'core.filemode', 'true')
        if driver == 'empty':
            r.setup('config', 'filter.view.smudge', '')
        if driver in ('clean', 'smudge'):
            r.setup('config', 'filter.view.clean', '')
        if driver == 'optional':
            r.setup('config', 'filter.view.required', 'false')
        if driver == 'smudge':
            r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; sed "s/^/view:/"')
        rule = 'a filter=view'
        if case in ('binary', 'restore', 'remove'):
            rule += ' -diff'
        if driver == 'wide':
            rule += ' working-tree-encoding=UTF-16LE'
        r.write('.git/info/attributes', (rule + '\n').encode())
        encoding = 'utf-16le' if driver == 'wide' else 'utf8'
        base = 'base\n'.encode(encoding)
        path = r.root/'a'
        if case != 'remove':
            os.utime(r.write('a', base), (1577880000,) * 2)
        sibling = r.write('two', b'original\n')
        os.utime(sibling, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        if case not in ('mode', 'restore'):
            path.write_bytes('edit\n'.encode(encoding))
        if case in ('mode', 'binary', 'mixed'):
            path.chmod(0o755)
        sibling.write_bytes(b'local\n')
        for p in (path, sibling):
            os.utime(p, (1577880010,) * 2)
        if route == 'apply':
            r.setup('add', '.')
        with path.open('rb') as old, sibling.open('rb'):
            if case == 'restore':
                path.unlink()
            yield step('-c', 'core.abbrev=no', *PATCH_MODES[route], '--', 'a', 'two', data=b'y\n' * 4)
            calls = r.root/'.git/calls'
            if case == 'remove':
                assert not path.exists() and not r.setup('ls-files', '--', 'a')
            else:
                assert not os.path.samestat(os.fstat(old.fileno()), path.stat()) and not path.stat().st_mode & 0o111
                assert path.read_bytes() == (b'view:' if driver == 'smudge' else b'') + base
                assert r.setup('show', ':a') == b'base\n' and r.setup('ls-files', '-s', 'a').startswith(b'100644 ')
            if driver == 'smudge' and case != 'remove':
                assert calls.read_bytes() == b'a\n'
            else:
                assert not calls.exists()
            assert sibling.read_bytes() == r.setup('show', ':two') == b'original\n'
            assert not (r.root/'.git/index.lock').exists()
            yield step('diff-files', '--name-only', '-z')
            yield step('status', '--porcelain=v2', '-z')
    return scenario


def converted_mode(route, conversion, case):
    def scenario(r):
        r.setup('config', 'core.filemode', 'true')
        driver = conversion.startswith(('smudge', 'copy'))
        transform = conversion.startswith('smudge')
        encoding = conversion.split('-')[-1]
        rule = {'crlf': 'text eol=crlf', 'lf': 'text eol=lf', 'wide': 'working-tree-encoding=UTF-16LE',
                'latin': 'working-tree-encoding=ISO-8859-1', 'ident': 'ident', 'copy': '', 'smudge': ''}[encoding]
        if driver:
            rule = 'filter=view ' + rule
            body = 'sed "s/^/view:/"' if transform else 'cat'
            r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; tee .git/input | ' + body)
        binary = case in ('binary', 'short')
        r.write('.git/info/attributes', f'a {rule}{" -diff" if binary else ""}\n'.encode())

        def canonical(label):
            return (label + ' café $Id$\n').encode()

        def display(label):
            data = canonical(label)
            if conversion == 'ident':
                oid = r.setup('hash-object', '--stdin', data=data).strip()
                return data.replace(b'$Id$', b'$Id: ' + oid + b' $')
            if encoding == 'crlf':
                return data.replace(b'\n', b'\r\n')
            return data.decode().encode({'wide': 'utf-16le', 'latin': 'latin1'}.get(encoding, 'utf8'))

        path = r.write('a', display('base'))
        sibling = r.write('two', b'original\n')
        for p in (path, sibling):
            os.utime(p, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        path.chmod(0o755)
        if case != 'mode':
            path.write_bytes(display('edit'))
        sibling.write_bytes(b'unsaved\n')
        for p in (path, sibling):
            os.utime(p, (1577880010,) * 2)
        both = route in ('both', 'apply')
        if both:
            r.setup('add', '.')
        fallback = case in ('fallback', 'decline')
        if fallback:
            path.write_bytes(display('pending'))
            os.utime(path, (1577880020,) * 2)
        answers = {'keep': b'y\nn\ny\n', 'text': b'n\ny\ny\n', 'skip': b'n\nn\ny\n',
                   'decline': b'y\ny\nn\ny\n'}.get(case, b'y\n' * 4)
        untouched = case in ('skip', 'short', 'decline')
        abbrev = '7' if case == 'short' else 'no'
        with path.open('rb') as original, sibling.open('rb'):
            yield step('-c', 'core.abbrev=' + abbrev, *PATCH_MODES[route], '--', 'a', 'two', data=answers)
            assert os.path.samestat(os.fstat(original.fileno()), path.stat()) == untouched
            if untouched:
                assert path.read_bytes() == display('pending' if fallback else 'edit')
            else:
                data = display('edit' if case == 'keep' else 'base')
                assert path.read_bytes() == (b'view:' if transform else b'') + data
            if driver:
                calls, received = r.root/'.git/calls', r.root/'.git/input'
                if untouched:
                    assert not calls.exists() and not received.exists()
                else:
                    assert calls.read_bytes() == b'a\n' and received.read_bytes() == data
            assert bool(path.stat().st_mode & 0o100) == (untouched or case == 'text')
            expected_mode = b'100755 ' if both and (untouched or case in ('text', 'fallback')) else b'100644 '
            assert r.setup('ls-files', '-s', 'a').startswith(expected_mode)
            assert r.setup('show', ':a') == canonical('edit' if both and (untouched or case in ('keep', 'fallback')) else 'base')
            assert sibling.read_bytes() == r.setup('show', ':two') == b'original\n'
            assert not (r.root/'.git/index.lock').exists()
            yield step('status', '--porcelain=v2', '-z')
    return scenario


def converted_binary(command, conversion, case):
    def scenario(r):
        rule = {'crlf': 'text eol=crlf', 'ident': 'ident', 'wide': 'working-tree-encoding=UTF-16LE',
                'latin': 'working-tree-encoding=ISO-8859-1', 'smudge': 'filter=view', 'copy': 'filter=view',
                'smudge-crlf': 'filter=view text eol=crlf', 'copy-wide': 'filter=view working-tree-encoding=UTF-16LE'}[conversion]
        driver = conversion.startswith(('smudge', 'copy'))
        if driver:
            body = 'sed "s/^/view:/"' if conversion.startswith('smudge') else 'cat'
            r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; tee .git/input | ' + body)
        r.write('.git/info/attributes', f'a -diff {rule}\n'.encode())

        def canonical(label):
            return label + b' caf\xc3\xa9 $Id$\n'

        def display(label):
            data = canonical(label)
            if conversion in ('smudge', 'copy'):
                return data
            if conversion in ('crlf', 'smudge-crlf'):
                return data.replace(b'\n', b'\r\n')
            if conversion == 'ident':
                oid = r.setup('hash-object', '--stdin', data=data).strip()
                return data.replace(b'$Id$', b'$Id: ' + oid + b' $')
            return data.decode().encode('latin1' if conversion == 'latin' else 'utf-16le')

        forward = case in ('add', 'dirty', 'keep')
        work_only = case in ('work', 'keep')
        path = r.root/'a'
        sibling = r.write('two', b'original\n')
        os.utime(sibling, (1577880000,) * 2)
        if not forward:
            os.utime(r.write('a', display(b'base')), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        if forward or case == 'staged':
            os.utime(r.write('a', display(b'staged')), (1577880010,) * 2)
            r.setup('add', 'a')
        with path.open('rb'), sibling.open('rb'):
            if not forward:
                path.unlink()
                if case == 'missing':
                    r.setup('update-index', '--force-remove', 'a')
            elif case != 'add':
                os.utime(r.write('a', display(b'dirty')), (1577880020,) * 2)
            sibling.write_bytes(b'local edit\n')
            os.utime(sibling, (1577880010,) * 2)
            r.setup('add', 'two')
            source = 'prior' if forward else 'HEAD'
            args = ['checkout', '-p', source] if command == 'checkout' else [
                'restore', '-p' if work_only else '-SWp', '-s', source]
            fallback = not work_only and case not in ('add', 'missing')
            answers = b'y\ny\ny\n' if fallback else b'y\ny\n'
            if case == 'decline':
                answers = b'y\nn\ny\n'
            yield step('-c', 'core.abbrev=' + ('7' if case == 'short' else 'no'), *args, '--', 'a', 'two', data=answers)
            if forward or case in ('short', 'decline'):
                assert not path.exists()
            else:
                prefix = b'view:' if conversion.startswith('smudge') else b''
                assert path.read_bytes() == prefix + display(b'base')
            if driver:
                calls, received = r.root/'.git/calls', r.root/'.git/input'
                if path.exists():
                    assert calls.read_bytes() == b'a\n' and received.read_bytes() == display(b'base')
                else:
                    assert not calls.exists() and not received.exists()
            if case == 'add':
                assert not r.setup('ls-files', '--', 'a')
            else:
                assert r.setup('show', ':a') == canonical(b'staged' if forward or case == 'staged' else b'base')
            assert sibling.read_bytes() == b'original\n'
            assert r.setup('show', ':two') == (b'local edit\n' if work_only else b'original\n')
            assert not (r.root/'.git/index.lock').exists()
            yield step('status', '--porcelain=v2', '-z')
    return scenario


def combined_binary(command, kind, case):
    def scenario(r):
        forward = kind in ('add', 'dirty', 'intent')
        full = case not in ('short', 'short-no')
        name = 'a space\ttab' if case == 'quote' else 'a'
        source, staged, edited = b'base\0bytes\n', b'pending\0bytes\n', b'unsaved\0edit\n'
        path = r.root/name
        sibling = r.write('two', b'original\n')
        os.utime(sibling, (1577880000,) * 2)
        if not forward:
            os.utime(r.write(name, source), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        with ExitStack() as pins:
            if forward or kind == 'staged':
                os.utime(r.write(name, staged), (1577880010,) * 2)
                r.setup('add', *(['-N'] if kind == 'intent' else []), '--', name)
            pins.enter_context(path.open('rb'))
            if not forward:
                path.unlink()
                if kind == 'missing':
                    r.setup('update-index', '--force-remove', name)
            elif kind == 'dirty':
                os.utime(r.write(name, edited), (1577880020,) * 2)
            sibling.write_bytes(b'edit two\n')
            os.utime(sibling, (1577880010,) * 2)
            pins.enter_context(sibling.open('rb'))
            r.setup('add', 'two')
            before = r.setup('ls-files', '-s', '--', name)
            disk = path.stat() if forward else None
            options = ['-c', 'core.abbrev=no'] if full else []
            if case == 'filter':
                options += ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=tee .git/display-input']
            if command == 'checkout':
                options += ['checkout', '-p', 'prior' if forward else 'HEAD']
            else:
                options += ['restore', '-SWp']
                if forward:
                    options += ['-s', 'prior']
            fallback = not full or kind not in ('missing', 'add')
            accept = case not in ('no', 'short-no')
            answers = b'n\ny\n' if case == 'skip' else b'y\n' + ((b'y\n' if accept else b'n\n') if fallback else b'') + b'y\n'
            if case == 'quit':
                answers = b'q\n'
            yield step(*options, '--', name, 'two', data=answers)
            applied = full and case not in ('skip', 'quit') and (accept or not fallback)
            if applied and not fallback:
                if forward:
                    assert not r.setup('ls-files', '--', name)
                else:
                    assert r.setup('show', ':' + name) == source
            else:
                assert r.setup('ls-files', '-s', '--', name) == before
            if forward and not applied:
                assert os.path.samestat(disk, path.stat())
                assert path.read_bytes() == (edited if kind == 'dirty' else staged)
            elif applied and not forward:
                assert path.read_bytes() == source
            else:
                assert not path.exists()
            expected = b'edit two\n' if case == 'quit' else b'original\n'
            assert sibling.read_bytes() == r.setup('show', ':two') == expected
            assert not (r.root/'.git/index.lock').exists() and not list((r.root/'.git').glob('.fori-stage-*'))
            if case == 'filter':
                display = (r.root/'.git/display-input').read_bytes()
                assert display.count(b'Binary files ') == 1 and b'/dev/null' in display and b'\0' not in display
    return scenario


def binary_structure(command, direction, case):
    def scenario(r):
        staged = direction in ('index', 'index-forward')
        forward = direction.endswith('forward')
        addition = case.startswith('add')
        present = addition != forward
        name = 'a space\ttab' if case == 'quote' else 'a'
        data = b'plain bytes\n' if case == 'attr' else b'base\0bytes\n'
        if case == 'attr':
            r.write('.gitattributes', b'a -diff\n')
        sibling = r.write('two', b'original\n')
        os.utime(sibling, (1577880000,) * 2)
        if not present:
            os.utime(r.write(name, data), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'prior')
        path = r.root/name
        with ExitStack() as pins:
            if present:
                os.utime(r.write(name, data), (1577880010,) * 2)
                pins.enter_context(path.open('rb'))
                r.setup('add', *(['-N'] if direction == 'intent' else []), '--', name)
            else:
                pins.enter_context(path.open('rb'))
                path.unlink()
                if staged:
                    r.setup('update-index', '--force-remove', name)
            sibling.write_bytes(b'sibling edit\n')
            os.utime(sibling, (1577880010,) * 2)
            pins.enter_context(sibling.open('rb'))
            if staged:
                r.setup('add', 'two')
            before = r.setup('ls-files', '-s', '--', name)
            original = path.stat() if present else None
            options = []
            if case in ('full', 'manual', 'reject', 'add-full'):
                options += ['-c', 'core.abbrev=no']
            if case in ('filter', 'add-filter'):
                options += ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=tee .git/display-input']
            options += [command, '-Sp' if staged and command == 'restore' else '-p']
            if forward:
                options += ['-s', 'prior'] if command == 'restore' else ['prior']
            if direction == 'work-head':
                options += ['-s', 'HEAD']
            if case == 'manual':
                options.append('--no-auto-advance')
            answers = {'reject': b'n\ny\n', 'manual': b'y\n>\nn\nq\n'}.get(case, b'y\nn\n')
            yield step(*options, '--', name, 'two', data=answers)
            applied = case in ('full', 'manual')
            on_disk = present != (applied and not staged)
            assert path.exists() == on_disk
            if on_disk:
                assert path.read_bytes() == data
                if original:
                    assert os.path.samestat(original, path.stat())
            if applied and staged:
                if forward:
                    assert not r.setup('ls-files', '--', name)
                else:
                    assert r.setup('show', ':' + name) == data
            else:
                assert r.setup('ls-files', '-s', '--', name) == before
            selected = addition or case == 'reject'
            assert sibling.read_bytes() == (b'original\n' if selected and not staged else b'sibling edit\n')
            assert r.setup('show', ':two') == (b'sibling edit\n' if staged and not selected else b'original\n')
            assert not (r.root/'.git/index.lock').exists()
            if case in ('filter', 'add-filter'):
                display = (r.root/'.git/display-input').read_bytes()
                assert display.count(b'Binary files ') == 1 and b'/dev/null' in display and b'\0' not in display
    return scenario


def binary_patch(command, case):
    @pin_replaced
    def scenario(r):
        binary = 'nested/b' if case == 'indexed' else 'b'
        names = ('a', binary, 'c')
        plain = case in ('attribute', 'driver', 'indexed', 'macro')
        before = b'base\n' if plain or case == 'new' else b'base\0bytes\n'
        after = b'unstaged edits\n' if plain or case == 'old' else b'local\0edits\n'
        if case == 'indexed':
            r.write('nested/.gitattributes', b'b -diff\n')
        if case == 'driver':
            r.setup('config', 'diff.Photo.binary', 'true')
        rule = {'attribute': '-diff', 'driver': 'diff=Photo', 'macro': 'binary'}.get(case)
        if rule:
            r.write('.gitattributes', f'b {rule}\n'.encode())
        for name in names:
            os.utime(r.write(name, before if name == binary else b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        for name in names:
            os.utime(r.write(name, after if name == binary else b'local edits\n'), (1577880010,) * 2)
        both = case == 'both'
        if command == 'reset' or both:
            r.setup('add', '.')
        if case == 'indexed':
            (r.root / 'nested/.gitattributes').unlink()
        original = (r.root / binary).stat()
        paths = names
        options = ()
        selected = ('a',)
        answers = b'y\nn\n'
        if both and command != 'reset':
            options = ('HEAD',) if command == 'checkout' else ('-SW',)
        if case == 'only':
            paths, selected = (binary,), ()
        if case.startswith('manual'):
            options = ('--no-auto-advance',)
            if case == 'manual-single':
                paths, answers = names[:2], b'y\n>\nn\nq\n'
            else:
                # Moving back from c lands on b, then skips forward to c again.
                answers = b'n\n>\nn\n<\ny\nq\n'
                selected = ('c',)
        yield step(command, '-p', *options, '--', *paths, data=answers)
        assert os.path.samestat(original, (r.root / binary).stat())
        assert (r.root / binary).read_bytes() == after
        assert r.setup('show', ':' + binary) == (after if command == 'reset' or both else before)
        for name in ('a', 'c'):
            restored = name in selected
            work = b'base\n' if restored and command != 'reset' else b'local edits\n'
            staged = b'local edits\n' if not restored and (command == 'reset' or both) else b'base\n'
            assert (r.root / name).read_bytes() == work and r.setup('show', ':' + name) == staged
    return scenario


def manual_patch(command, case):
    @pin_replaced
    def scenario(r):
        names = ('a', 'b', '--no-auto-advance')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        for name in names:
            os.utime(r.write(name, b'local edits\n'), (1577880010,) * 2)
        if command == 'reset':
            r.setup('add', '.')
        originals = {name: (r.root / name).stat() for name in names}
        manual = ('-p', '--no-auto-advance')
        both = (*manual, '--', 'a', 'b')
        single = (*manual, '--', 'a')
        args, answers, selected = {
            'revisit': (both, 'y>y<nq', ('b',)),
            'wrap': (both, '<y>YQ', ('a', 'b')),
            'retract': (both, 'y>n<nq', ()),
            'eof': (both, 'n>y', ('b',)),
            'quit': (both, 'q', ()),
            'single': (single, 'ynq', ()),
            'help': (single, '?y?q', ('a',)),
            'before': (('--no-auto-advance', '-p', 'a'), 'nyq', ('a',)),
            'late': (('-p', 'a', '--no-auto-advance'), 'ynq', ()),
            'cancel': ((*manual, '--auto-advance', 'a', 'b'), 'ny', ('b',)),
            'enable': (('-p', '--auto-advance', '--no-auto-advance', 'a'), 'ynq', ()),
            'literal': ((*manual, '--', '--no-auto-advance'), 'nyq', ('--no-auto-advance',)),
        }[case]
        yield step(command, *args, data=b''.join(c.encode() + b'\n' for c in answers))
        for name in names:
            path = r.root / name
            if command == 'checkout' and name in selected:
                assert path.read_bytes() == b'base\n'
            else:
                assert os.path.samestat(originals[name], path.stat()) and path.read_bytes() == b'local edits\n'
            expected = b'local edits\n' if command == 'reset' and name not in selected else b'base\n'
            assert r.setup('show', ':' + name) == expected
    return scenario


def manual_hunks(r, command):
    base = b''.join(b'%02d\n' % n for n in range(24))
    os.utime(r.write('a', base), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    dirty = base.replace(b'03', b'first').replace(b'19', b'second')
    path = r.write('a', dirty)
    if command == 'reset':
        r.setup('add', 'a')
    yield step(command, '-p', '--no-auto-advance', '--', 'a', data=b'y\ny\nn\nq\n')
    partial = base.replace(b'03', b'first')
    assert path.read_bytes() == (dirty if command == 'reset' else partial)
    assert r.setup('show', ':a') == (partial if command == 'reset' else base)


def manual_source_help(r, command):
    seed(r)
    os.utime(r.write('a', b'next\n'), (1577880000,) * 2)
    r.setup('commit', '-qam', 'next')
    yield step(command, '-p', '--no-auto-advance', 'HEAD^', '--', 'a', data=b'?\nn\nq\n')
    assert (r.root / 'a').read_bytes() == r.setup('show', ':a') == b'next\n'


def patch_fallback(command, kind, decision):
    def scenario(r):
        seed(r)
        name = 'new file' if kind in ('intent', 'empty') else 'tracked'
        path = r.root / name
        if kind == 'second':
            middle = b''.join(b'line %d\n' % n for n in range(30))
            source = b'first\n' + middle + b'last\n'
            staged = b'expanded\nextra\n' + middle + b'staged\n'
            local = b'expanded\nextra\n' + middle + b'working\n'
        else:
            source, staged, local = b'base\n', b'staged\n', b'working\n'
        if kind in ('tracked', 'second'):
            r.write(name, source)
            r.setup('add', '--', name)
        r.setup('commit', '--allow-empty', '-qm', 'original')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        if kind == 'intent':
            r.write(name, local)
            r.setup('add', '-N', '--', name)
        else:
            os.utime(r.write(name, staged), (1577880000,) * 2)
            r.setup('add', '--', name)
            if kind == 'empty':
                local = b''
            os.utime(r.write(name, local), (1577880010,) * 2)
        before = path.stat()
        index = r.setup('ls-files', '--debug', '--stage', '--', name)
        revision = 'HEAD^' if decision.startswith('forward') else 'HEAD'
        args = ('-p', revision) if command == 'checkout' else ('-SWp', '--source=' + revision)
        if decision == 'split':
            yield step(command, *args, '--', name, data=b'y\nn\n')
            assert path.read_bytes() == b'first\n' + middle + b'working\n'
            assert r.setup('show', ':' + name) == b'first\n' + middle + b'staged\n'
            return
        answers = b'y\ny\n' if kind == 'second' else b'y\n'
        if decision.startswith('manual'):
            args += ('--no-auto-advance',)
            answers += b'q\n'
        if decision != 'eof':
            answers += b'yes\n' if decision.endswith('yes') else b'no\n'
        yield step(command, *args, '--', name, data=answers)
        assert r.setup('ls-files', '--debug', '--stage', '--', name) == index
        if not decision.endswith('yes'):
            assert os.path.samestat(before, path.stat()) and path.read_bytes() == local
        elif kind in ('intent', 'empty'):
            assert not path.exists()
        else:
            assert path.read_bytes() == source
    return scenario


def patch_seed(r):
    # Restoring the staged size must still force a refresh with second-resolution stat checks.
    os.utime(r.write('a', b'first\n'), (1577880000,) * 2)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'first')
    assert b'mtime: 1577880000:0' in r.setup('ls-files', '--debug', 'a')


def check_patch_stat(r, name='a'):
    current = (r.root / name).stat()
    debug = r.setup('ls-files', '--debug', name)
    assert b'ctime: %d:%d' % divmod(current.st_ctime_ns, 10**9) in debug
    assert b'mtime: %d:%d' % divmod(current.st_mtime_ns, 10**9) in debug


def patch_intent(destination, case):
    @pin_replaced
    def scenario(r):
        patch_seed(r)
        command, *options = {
            'work': ('checkout', '-p'), 'restore': ('restore', '-p'),
            'reset': ('reset', '-p'), 'staged': ('restore', '-Sp'),
            'both': ('checkout', '-p', 'HEAD'), 'combined': ('restore', '-SWp'),
        }[destination]
        index_only = destination in ('reset', 'staged')
        work_only = destination in ('work', 'restore')
        data = b'local edits\n' if case == 'text' else b''
        path = r.write('new', data)
        if case == 'exec':
            path.chmod(0o755)
        r.setup('add', '-N', 'new')
        prior = r.setup('ls-files', '--debug', 'new')
        assert b'20004000' in prior
        original = path.stat()
        if case == 'missing':
            path.unlink()
        paths = ('new',)
        answers = b'y\n'
        if case in ('outside', 'mixed'):
            os.utime(r.write('a', b'longer edit\n'), (1577880010,) * 2)
            if not work_only:
                r.setup('add', 'a')
            paths = ('a',) if case == 'outside' else ('a', 'new')
            answers = b'y\ny\n'
        if case == 'decline':
            answers = b'n\n'
        if case == 'manual':
            options.append('--no-auto-advance')
            answers = b'y\nn\nq\ny\n'
        yield step(command, *options, '--', *paths, data=answers)
        selected = case not in ('outside', 'decline', 'manual')
        if work_only or not selected or case == 'missing' and not index_only:
            assert r.setup('ls-files', '--debug', 'new') == prior
        else:
            assert not r.setup('ls-files', 'new')
        if case == 'missing':
            assert path.read_bytes() == b'' if work_only else not path.exists()
        elif not selected or index_only:
            assert os.path.samestat(original, path.stat()) and path.read_bytes() == data
        else:
            assert not path.exists()
        if case in ('outside', 'mixed'):
            assert r.setup('show', ':a') == b'first\n'
            assert (r.root / 'a').read_bytes() == (b'longer edit\n' if index_only else b'first\n')
            if not index_only:
                check_patch_stat(r)
    return scenario


def empty_change(command, case):
    def scenario(r):
        seed(r)
        name = 'empty file'
        path = r.root / name
        staged = command == 'reset'
        manual = case.startswith('manual-')
        kind = case.removeprefix('manual-')
        added = kind in ('add', 'intent', 'keep', 'source-delete')
        source = kind.startswith('source-')
        # A same-second recreation of an empty file must still refresh the index.
        os.utime(r.write(name, b''), (1577880000,) * 2)
        if not added:
            if kind == 'exec':
                path.chmod(0o755)
            r.setup('add', '--', name)
            r.setup('commit', '-qm', 'empty')
            path.unlink()
        if kind == 'intent':
            r.setup('add', '-N', '--', name)
        elif staged or added or source:
            r.setup('add', '-A')
        flags = []
        if manual:
            flags.append('--no-auto-advance')
        if source:
            r.setup('commit', '-qm', 'change')
            flags.append('--source=HEAD^' if command == 'restore' else 'HEAD^')
        elif added and not staged:
            flags.append('-SW' if command == 'restore' else 'HEAD')
        selected = kind not in ('keep', 'skip', 'quit')
        if manual:
            answers = b'n\ny\nq\nn\n' if selected else b'y\nn\nq\ny\n'
        else:
            answers = b'y\n' if selected else b'q\ny\n' if kind == 'quit' else b'n\n'
        original = path.stat() if added else None
        yield step(command, '-p', *flags, '--', name, data=answers)
        if added and (staged or not selected):
            assert os.path.samestat(original, path.stat()) and path.read_bytes() == b''
        elif not added and not staged and selected:
            assert path.read_bytes() == b'' and bool(path.stat().st_mode & 0o111) == (kind == 'exec')
            if not source:
                check_patch_stat(r, name)
        else:
            assert not path.exists()
        in_index = added or not (staged or source)
        if selected and (staged or command == 'checkout' and source or added and not source):
            in_index = not added
        assert bool(r.setup('ls-files', '-z', '--', name)) == in_index
        if in_index:
            assert r.setup('show', ':' + name) == b''
    return scenario


def manual_empty(r, command):
    seed(r)
    r.write('empty', b'')
    r.setup('add', 'empty')
    r.setup('commit', '-qm', 'empty')
    r.setup('tag', 'addition')
    r.setup('reset', '--hard', 'HEAD^')
    args = (command, '-p', '--no-auto-advance', 'addition', '--', 'empty')
    yield step(*args, data=b'y\nn\nq\ny\n')
    assert not r.setup('ls-files', 'empty') and not (r.root / 'empty').exists()
    yield step(*args, data=b'n\ny\nq\nn\n')
    assert r.setup('ls-files', 'empty') == b'empty\n' and r.setup('show', ':empty') == b''
    assert (r.root / 'empty').exists() == (command == 'checkout')


def patch_options(command, case):
    @pin_replaced
    def scenario(r):
        names = ('a', 'b', '-p', '-S', '--', '--overlay', '--unknown', '-U1', '--unified=1')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        if case in ('stage', 'cluster-stage'):
            os.utime(r.write('a', b'staged\n'), (1577880010,) * 2)
            r.setup('add', 'a')
        for name in names:
            r.write(name, b'local edits\n')
        originals = {name: (r.root / name).stat() for name in names}
        index = r.root / '.git/index'
        before = index.read_bytes()
        source = ('HEAD',) if command == 'checkout' else ('-s', 'HEAD')
        args = {
            'late': ('a', 'b', '--patch'),
            'context': ('-p', 'a', '-U1', '--unified=1'),
            'before': ('--inter-hunk-context', '1', 'a', '-p'),
            'cluster': ('-pU1', 'a'),
            'source': (*source, '-U1', '-p', '--', 'a'),
            'source-after': ('-p', *source, '-U1', '--', 'a'),
            'default': ('-U0', 'a', '-p', '--unified=-1', '--inter-hunk-context=-1'),
            'literal': ('-p', '--', '-p', '--overlay', '--'),
            'overlay': ('-p', 'a', '--overlay'),
            'bad-option': ('-p', 'a', '--unknown'),
            'negative': ('-p', 'a', '-U-2'),
            'multiple': ('-p', 'a', 'b', '--', 'a'),
            'mixed': ('a', '-p', '--', 'b'),
            'stage': ('-p', 'a', '-S'),
            'cluster-stage': ('-Sp', 'a'),
            'attached': ('-psHEAD', 'a'),
            'both': ('-SWp', 'a'),
        }[case]
        yield step(command, *args, data=b'y\n' * 12)
        if case in ('overlay', 'bad-option', 'negative', 'multiple'):
            selected = ()
            assert index.read_bytes() == before
        elif case in ('stage', 'cluster-stage'):
            selected = ()
            assert r.setup('show', ':a') == b'base\n'
        elif case == 'literal':
            selected = ('-p', '--overlay', '--')
        elif case in ('late', 'mixed'):
            selected = ('a', 'b')
        else:
            selected = ('a',)
        for name in names:
            path = r.root / name
            if name in selected:
                assert path.read_bytes() == b'base\n'
            else:
                assert os.path.samestat(originals[name], path.stat()) and path.read_bytes() == b'local edits\n'
        assert not (r.root / '.git/index.lock').exists()
    return scenario


@pin_replaced
def patch_previous(r):
    for name in ('a', '-'):
        os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'other')
    r.write('a', b'previous branch\n')
    r.setup('commit', '-qam', 'previous')
    r.setup('checkout', '-q', 'main')
    dash = r.write('-', b'unsaved dash\n')
    original = dash.stat()
    yield step('checkout', '-', '-p', '--', 'a', data=b'y\n')
    assert (r.root / 'a').read_bytes() == r.setup('show', ':a') == b'previous branch\n'
    assert os.path.samestat(original, dash.stat()) and dash.read_bytes() == b'unsaved dash\n'
    yield step('checkout', '-p', '--', '-', data=b'y\n')
    assert dash.read_bytes() == b'base\n' and r.setup('branch', '--show-current') == b'main\n'


def patch_sources(r):
    r.write('dir/file', b'parent\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'parent')
    # Restoring HEAD must not look stat-clean just because it landed in the same second.
    os.utime(r.write('dir/file', b'head\n'), (1577880000,) * 2)
    r.setup('commit', '-qam', 'head')
    assert b'mtime: 1577880000:0' in r.setup('ls-files', '--debug', 'dir/file')
    r.write('dir/file', b'local\n')
    yield step('checkout', '-p', '@', 'dir', data=b'y\nn\n')
    assert (r.root / 'dir/file').read_bytes() == b'local\n'
    yield step('checkout', '-p', 'HEAD', 'dir', data=b'y\ny\n')
    assert (r.root / 'dir/file').read_bytes() == b'head\n'
    yield step('restore', '-p', '--source=HEAD^...', 'dir', data=b'y\n')
    assert (r.root / 'dir/file').read_bytes() == b'parent\n'
    assert r.setup('show', ':dir/file') == b'head\n'
    r.setup('restore', 'dir/file')
    yield step('checkout', '-p', 'HEAD^', '--', 'dir', data=b'y\n')
    assert r.setup('show', ':dir/file') == b'parent\n'


def restore_missing_rules(r, interactive):
    import shutil
    r.write('dir/.gitattributes', b'*.txt text eol=crlf\n')
    r.write('dir/deep/.gitattributes', b'b.txt text eol=lf\n')
    # A same-size recreation within one timestamp tick must still need a refresh.
    for name in ('dir/deep/a.txt', 'dir/deep/b.txt', 'dir/deep/c.txt', 'other/a.txt'):
        os.utime(r.write(name, b'line\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested rules')
    shutil.rmtree(r.root/'dir')
    (r.root/'other/a.txt').unlink()
    args = ('-p',) if interactive else ()
    yield step('restore', *args, '--', 'dir/deep/a.txt', 'dir/deep/b.txt', 'dir/deep/c.txt', 'other/a.txt', data=b'y\n' * 4)
    for name in ('dir/deep/a.txt', 'dir/deep/c.txt'):
        assert (r.root/name).read_bytes() == (b'line\n' if interactive else b'line\r\n')
    assert (r.root/'dir/deep/b.txt').read_bytes() == (r.root/'other/a.txt').read_bytes() == b'line\n'
    if interactive:
        stat = (r.root/'dir/deep/b.txt').stat()
        cached = r.setup('ls-files', '--debug', 'dir/deep/b.txt').splitlines()
        for key, stamp in (('ctime', stat.st_ctime_ns), ('mtime', stat.st_mtime_ns)):
            seconds, nanos = divmod(stamp, 10**9)
            assert f'  {key}: {seconds}:{nanos}'.encode() in cached, cached
    assert not (r.root/'dir/.gitattributes').exists()
    assert not (r.root/'dir/deep/.gitattributes').exists()


def patch_missing_parent(r, command):
    seed(r)
    r.write('nested/sub/file', b'new\n')
    r.setup('add', 'nested')
    r.setup('commit', '-qm', 'nested addition')
    r.setup('tag', 'addition')
    r.setup('reset', '--hard', 'HEAD^')
    r.write('.git/info/attributes', b'nested/** text eol=crlf\n')
    args = ('addition',) if command == 'checkout' else ('-SW', '--source=addition')
    assert not (r.root/'nested').exists()
    yield step(command, '-p', *args, '--', 'nested', data=b'y\n')
    assert (r.root/'nested/sub/file').read_bytes() == b'new\r\n'
    assert r.setup('show', ':nested/sub/file') == b'new\n'
    yield step('status', '--porcelain=v2', '-z')


def patch_empty(r):
    seed(r)
    r.write('empty', b'')
    r.setup('add', 'empty')
    r.setup('commit', '-qm', 'empty')
    r.setup('tag', 'addition')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('checkout', '-p', 'addition', '--', data=b'y\n')
    assert (r.root / 'empty').read_bytes() == b''
    yield step('ls-files', '--stage')


def patch_invalid(r):
    seed(r)
    yield step('-c', 'diff.context=-1', 'add', '-p')
    for command in ('checkout', 'restore', 'reset'):
        yield step(command, '-U', '3')
    yield step('status', '--porcelain=bogus')


def patch_conversion(r, kind):
    original = b'$Id$\n' + b''.join(b'%02d caf\xc3\xa9\n' % i for i in range(20))
    current = original.replace(b'03', b'first').replace(b'18', b'second')
    for body in (original, current):
        r.write('a', body)
        r.setup('add', 'a')
        r.setup('commit', '-qm', 'state')
    rule, cmd = {
        'smudge': ('filter=expand', ('restore', '-p', '--source=HEAD^')),
        'combined': ('text eol=crlf', ('restore', '--staged', '--worktree', '-p', '--source=HEAD^')),
        'index': ('text eol=crlf', ('restore', '-p', '-S', '--source=HEAD^')),
        'ident': ('ident', ('checkout', '-p', 'HEAD^')),
        'latin': ('working-tree-encoding=ISO-8859-1', ('restore', '-s', 'HEAD^', '-p', '-W')),
    }[kind]
    r.write('.git/info/attributes', f'a {rule}\n'.encode())
    if kind == 'smudge':
        r.setup('config', 'filter.expand.required', 'true')
        r.setup('config', 'filter.expand.clean', 'sed "s/^view://"')
        r.setup('config', 'filter.expand.smudge', 'echo %f >>.git/calls; sed "s/^/view:/"')

    def display(body):
        if kind in ('combined', 'index'):
            return body.replace(b'\n', b'\r\n')
        if kind == 'smudge':
            return b''.join(b'view:' + line for line in body.splitlines(True))
        if kind == 'latin':
            return body.decode().encode('latin1')
        oid = r.setup('hash-object', '--stdin', data=body).strip()
        return body.replace(b'$Id$', b'$Id: ' + oid + b' $')

    os.utime(r.write('a', display(current)), (1577880000,) * 2)
    yield step(*cmd, '--', 'a', data=b'y\nn\n')
    partial = current.replace(b'first', b'03')
    assert (r.root/'a').read_bytes() == display(current if kind == 'index' else partial)
    assert r.setup('show', ':a') == (current if kind in ('smudge', 'latin') else partial)
    if kind == 'smudge':
        assert (r.root/'.git/calls').read_bytes() == b'a\n'
    yield step('status', '--porcelain=v2', '-z')


def patch_hunks(r, command):
    before = b''.join(b'%02d\n' % n for n in range(24))
    after = before.replace(b'03', b'first').replace(b'19', b'second')
    r.write('a', before)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('a', after)
    if command == 'reset':
        r.setup('add', 'a')
    with (r.root / 'a').open('rb'):
        yield step(command, '-p', '-U', '4', '--inter-hunk-context', '2', '--', 'a', data=b'y\nn\n')
    yield step('status', '--porcelain=v2', '-z')
    yield step('show', ':a')
    if command == 'stash':
        yield step('show', 'stash:a')
        yield step('show', 'stash^2:a')


def stash_patch_index(r, mode):
    for name in ('a', 'b'):
        r.write(name, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('a', 'b'):
        r.write(name, b'index\n')
    r.setup('add', '.')
    for name in ('a', 'b'):
        r.write(name, b'work\n')
    args = ['push' if mode == 'path' else 'save', '-p']
    if mode != 'keep':
        args.append('--no-keep-index')
    if mode == 'path':
        args.extend(['--', 'a'])
    with (r.root / 'a').open('rb'):
        yield step('stash', *args, data=b'y\nn\n')
    for name in ('a', 'b'):
        for source in ('stash', 'stash^2', ''):
            yield step('show', source + ':' + name)
    yield step('status', '--porcelain=v2', '-z')


def patch_repeated_context(r, command):
    r.write('a', b'line\n' * 7)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('a', b'line\ninsert\n' * 6 + b'line\n')
    if command == 'reset':
        r.setup('add', 'a')
    with (r.root / 'a').open('rb'):
        yield step(command, '-p', data=b's\nn\nn\ny\nq\n')
    if command == 'stash':
        yield step('show', 'stash:a')
    if command == 'reset':
        yield step('show', ':a')


def patch_addition(r):
    seed(r)
    r.write('new', b'added\n')
    r.setup('add', 'new')
    yield step('reset', '-p', '--', 'new', data=b'y\n')
    yield step('status', '--porcelain=v2', '-z')


@pin_replaced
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


def index_diagnostics(r, source, case):
    for name in ('a', 'z', 'skip', 'sub/b'):
        os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked')
    r.setup('update-index', '--skip-worktree', 'skip')
    blob = r.setup('rev-parse', ':a').strip()
    # A never-materialized entry has zero stat data even after a partial checkout.
    r.setup('update-index', '--index-info', data=b'100644 ' + blob + b'\tnew\n100644 ' + blob +
            b' 2\tconflict\n100644 ' + blob + b' 3\tother\n')
    (r.root/'skip').unlink()
    edits = {name: r.write(name, b'unsaved changes\n').stat() for name in ('z', 'a', 'sub/b', 'conflict')}
    flags, names = {
        'reverse': ([], ['z', 'sub/b', 'a', 'z']),
        'mixed': ([], ['z', 'missing', 'conflict', 'skip', 'a', 'missing']),
        'repeat': ([], ['new', 'z', 'missing', './new', 'a', 'new']),
        'refresh': (['-u'], ['new', 'z', 'missing', './new', 'a', 'new']),
        'quiet': (['-qu'], ['z', 'new', 'skip', 'conflict', 'a']),
        'existing': (['-n'], ['z', 'new', 'absent', 'a', 'new']),
        'stage': (['--stage=2'], ['conflict', 'skip', 'other', 'absent', 'z']),
        'ignore': (['--stage=2', '--ignore-skip-worktree-bits'], ['skip', 'conflict', 'z']),
        'subdir': ([], ['b', '../missing', '../z', './b', '../a']),
    }[case]
    args = ['-C', 'sub'] if case == 'subdir' else []
    args.extend(['checkout-index', *flags])
    data = b''
    if source == 'argv':
        args.extend(names)
    else:
        args.append('--stdin')
        if source == 'nul':
            args.append('-z')
        data = (b'\0' if source == 'nul' else b'\n').join(map(os.fsencode, names))
    index = r.root/'.git/index'
    before = index.read_bytes()
    yield step(*args, data=data)
    assert index.read_bytes() == before and not (r.root/'.git/index.lock').exists()
    assert not (r.root/'skip').exists() and not (r.root/'other').exists()
    for name, original in edits.items():
        path = r.root/name
        assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'
    if case in ('repeat', 'refresh', 'quiet'):
        assert (r.root/'new').read_bytes() == b'tracked\n'
    else:
        assert not (r.root/'new').exists()


def index_all_diagnostics(r):
    for name in ('z', 'a'):
        os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('update-index', '--index-info', data=b'100644 ' + r.setup('rev-parse', ':a').strip() + b'\tnew\n')
    index = r.root/'.git/index'
    before = index.read_bytes()
    edits = {name: r.write(name, b'unsaved changes\n').stat() for name in ('a', 'z')}
    for flags in ('-au', '-aqu'):
        (r.root/'new').unlink(missing_ok=True)
        yield step('checkout-index', flags)
        assert (r.root/'new').read_bytes() == b'tracked\n'
        assert index.read_bytes() == before and not (r.root/'.git/index.lock').exists()
        for name, original in edits.items():
            path = r.root/name
            assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'


def index_raw_diagnostics(r):
    seed(r)
    path = r.write('a', b'unsaved changes\n')
    before = path.stat()
    yield step('checkout-index', '--stdin', data=b'a\n"bad\\377"\nmissing\na\n')
    yield step('checkout-index', '--stdin', '-z', data=b'a\0bad\xff\0missing\0a')
    assert os.path.samestat(before, path.stat()) and path.read_bytes() == b'unsaved changes\n'


def index_stdin_quoted(r):
    seed(r)
    files = {'horizontal\ttab': b'tab', 'line\nbreak': b'line', '"start': b'quote',
             'trailing\r': b'cr', 'two words': b'space', '-a': b'option'}
    for name, body in files.items():
        os.utime(r.write(name, body), (1577880000,) * 2)
    r.setup('add', '.')
    for name in files:
        (r.root / name).unlink()
    yield step('checkout-index', '--stdin', data=(
        b'"horizontal\\ttab"\n"line\\012break"\n"\\"start"\ntrailing\r\ntwo words\n-a'))
    assert all((r.root / name).read_bytes() == body for name, body in files.items())


def index_stdin_literal(r):
    seed(r)
    files = ['dir/line\nbreak', '"not quoted"', 'back\\slash', ' leading ', '--stdin']
    for name in files:
        r.write(name, name.encode())
    r.setup('add', '.')
    for name in files:
        r.write(name, b'changed\n')
    yield step('checkout-index', '-zfu', '--stdin', data=b'\0'.join(name.encode() for name in files))
    assert all((r.root / name).read_bytes() == name.encode() for name in files)
    yield step('diff-files', '--name-only', '-z')


@pin_replaced
def index_stdin_partial(r):
    seed(r)
    os.utime(r.root / 'a', (1577880000,) * 2)
    r.setup('update-index', '--refresh')
    r.write('a', b'local edit\n')
    before = (r.root / '.git/index').read_bytes()
    yield step('checkout-index', '-fu', '--stdin', data=b'missing\n"\\141"\n')
    assert (r.root / 'a').read_bytes() == b'first\n'
    assert (r.root / '.git/index').read_bytes() == before
    lock = r.write('.git/index.lock', b'foreign')
    r.write('a', b'another edit\n')
    yield step('checkout-index', '--stdin', '-fz', data=b'a\0')
    assert (r.root / 'a').read_bytes() == b'first\n' and lock.read_bytes() == b'foreign'
    lock.unlink()


@pin_replaced
def index_stdin_records(r):
    seed(r)
    os.utime(r.root / 'a', (1577880000,) * 2)
    r.setup('update-index', '--refresh')
    before = (r.root / '.git/index').read_bytes()
    for flags, data in [((), b'\na\n'), (('-z',), b'\0a\0'), (('-q',), b'missing\na')]:
        r.write('a', b'local\n')
        yield step('checkout-index', '-fu', '--stdin', *flags, data=data)
        assert (r.root / 'a').read_bytes() == b'first\n'
        assert (r.root / '.git/index').read_bytes() == before


@pin_replaced
def index_stdin_options(r):
    seed(r)
    os.utime(r.root / 'a', (1577880000,) * 2)
    r.setup('update-index', '--refresh')
    r.write('a', b'local\n')
    yield step('checkout-index', '-af', '--stdin', data=b'a\n')
    yield step('checkout-index', '-f', '--stdin', '--', 'a', data=b'a\n')
    yield step('checkout-index', '-f', '--stdin', data=b'"unterminated\n')
    yield step('checkout-index', '-f', '--stdin', data=b'')
    assert (r.root / 'a').read_bytes() == b'local\n'
    yield step('checkout-index', '-z', '--stdin', '--no-stdin', '-f', 'a')
    assert (r.root / 'a').read_bytes() == b'first\n'


def index_option_order(r, case):
    seed(r)
    os.utime(r.root / 'a', (1577880000,) * 2)
    r.setup('update-index', '--refresh')
    a = r.write('a', b'unsaved edits\n')
    other = r.write('other', b'second\n')
    r.setup('add', 'other')
    other.unlink()
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>.git/calls\n').chmod(0o755)
    calls = r.root / '.git/calls'
    index = r.root / '.git/index'
    before = index.read_bytes()
    if case == 'force':
        yield step('checkout-index', '-fu', 'a', '--no-force')
        assert a.read_bytes() == b'unsaved edits\n' and index.read_bytes() == before and not calls.exists()
        yield step('checkout-index', '--no-force', 'a', '-f')
    elif case == 'all':
        yield step('checkout-index', '-af', '--no-all', 'a')
        assert not other.exists()
    elif case == 'stdin':
        yield step('checkout-index', '-afz', '--no-all', '--no-stdin', '--stdin', data=b'a\0')
        assert not other.exists()
    elif case == 'quiet':
        yield step('checkout-index', '-q', '--no-quiet', 'missing')
        yield step('checkout-index', '--no-quiet', '-q', 'missing')
        assert a.read_bytes() == b'unsaved edits\n' and index.read_bytes() == before
        return
    elif case == 'create':
        yield step('checkout-index', '--create', '-n', 'other')
        assert not other.exists()
        yield step('checkout-index', '-n', '--create', 'other')
        assert other.read_bytes() == b'second\n'
        other.unlink()
        yield step('checkout-index', '--no-create', '--no-no-create', 'other')
        assert other.read_bytes() == b'second\n'
        return
    elif case == 'index':
        yield step('checkout-index', '-uf', '--no-index', 'a')
        assert index.read_bytes() == before and not calls.exists()
        a.write_bytes(b'another local edit\n')
        yield step('checkout-index', '--no-index', '-fu', 'a')
        assert calls.read_bytes() == b'0 0\n' and index.read_bytes() != before
        assert a.read_bytes() == b'first\n'
        return
    elif case == 'skip':
        r.setup('update-index', '--skip-worktree', 'other')
        yield step('checkout-index', '--ignore-skip-worktree-bits', '--no-ignore-skip-worktree-bits', 'other')
        assert not other.exists()
        yield step('checkout-index', '--no-ign', '--ign', 'other')
        assert other.read_bytes() == b'second\n'
        return
    elif case == 'output':
        yield step('checkout-index', '--prefix', 'unused/', '--no-prefix', '--temp', '--no-temp', '-f', 'a')
        assert not (r.root / 'unused').exists()
        yield step('checkout-index', '--prefix=unused/', '--prefix=', 'other')
        assert other.read_bytes() == b'second\n' and not (r.root / 'unused').exists()
    elif case == 'stage':
        blob = r.setup('rev-parse', ':a').strip()
        r.setup('update-index', '--index-info', data=b'100644 ' + blob + b' 2\tconflict\n')
        yield step('checkout-index', '--stage=all', '--no-temp', '--sta', '2', 'conflict')
        assert (r.root / 'conflict').read_bytes() == b'first\n'
        return
    elif case == 'abbrev':
        yield step('checkout-index', '--a', '--no-a', '--for', '--std', '--no-st', 'a')
    elif case == 'strict':
        r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
        yield step('checkout-index', '--for', 'a')
        assert a.read_bytes() == b'unsaved edits\n' and index.read_bytes() == before
        yield step('checkout-index', '--no-create', '--create', '--force', 'a')
    else:
        raise AssertionError(case)
    assert a.read_bytes() == b'first\n' and index.read_bytes() == before and not calls.exists()


def index_option_paths(r):
    seed(r)
    names = ('-', '-q', '--force', '--stage=all', '--no-prefix', '--')
    for name in names:
        r.write(name, name.encode() + b'\n')
    r.setup('add', '--', *names)
    for name in names:
        (r.root / name).unlink()
    yield step('checkout-index', '-', '--end-of-options', *names[1:])
    for name in names:
        assert (r.root / name).read_bytes() == name.encode() + b'\n'


def index_invalid_option(r, args):
    seed(r)
    path = r.write('a', b'local edits\n')
    original = path.stat()
    index = r.root / '.git/index'
    before = index.read_bytes()
    yield step('checkout-index', '-fu', 'a', *args)
    assert path.read_bytes() == b'local edits\n' and os.path.samestat(original, path.stat())
    assert index.read_bytes() == before and not (r.root / '.git/index.lock').exists()


@pin_replaced
def index_stdin_subdir(r):
    seed(r)
    os.utime(r.write('d/b', b'second\n'), (1577880000,) * 2)
    r.setup('add', 'd')
    (r.root / 'd/b').unlink()
    (r.root / 'a').unlink()
    yield step('-C', 'd', 'checkout-index', '--stdin', '-n', data=b'../a\nb\n')
    assert not (r.root / 'a').exists() and not (r.root / 'd/b').exists()
    yield step('-C', 'd', 'checkout-index', '--stdin', '-u', data=b'../a\n./b\nb\n')
    assert (r.root / 'a').read_bytes() == b'first\n' and (r.root / 'd/b').read_bytes() == b'second\n'


def index_stdin_sparse(collapsed):
    def scenario(r):
        for name in ('inside/a', 'out/a', 'out/b', 'out2/c', 'other/d'):
            os.utime(r.write(name, name.encode()), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        before = (r.root / '.git/index').read_bytes()
        yield step('checkout-index', '--stdin', data=b'out2/c\nout/\nout/a\n')
        assert not (r.root / 'out').exists() and not (r.root / 'out2').exists()
        yield step('checkout-index', '--ignore-skip-worktree-bits', '--stdin', '-z', data=b'out2/c\0out/a\0')
        assert (r.root / 'out2/c').read_bytes() == b'out2/c'
        assert (r.root / 'out/a').read_bytes() == b'out/a'
        assert not (r.root / 'out/b').exists() and not (r.root / 'other').exists()
        assert (r.root / '.git/index').read_bytes() == before
    return scenario


def index_stdin_stage(r):
    seed(r)
    blob = r.setup('rev-parse', ':a').strip()
    r.setup('update-index', '--index-info', data=b'100644 ' + blob + b' 2\tother\n')
    yield step('checkout-index', '--stdin', '--stage=2', data=b'other\n')
    assert (r.root / 'other').read_bytes() == b'first\n'
    yield step('checkout-index', '--stdin', '--stage=3', data=b'other\n')
    yield step('checkout-index', '--stdin', '-q', data=b'other\n')


def index_stage_refresh(r, case):
    seed(r)
    names = ('left', 'right')
    bodies = (b'base\n', b'ours longer\n', b'theirs\n')
    ids = [r.setup('hash-object', '-w', '--stdin', data=body).strip() for body in bodies]
    rows = [b'100644 ' + oid + f' {stage}\t{name}\n'.encode()
            for name in names for stage, oid in enumerate(ids, 1)]
    r.setup('update-index', '--index-info', data=b''.join(rows))
    r.setup('update-index', '--index-version=4')
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>trace\n').chmod(0o755)
    index = r.root / '.git/index'
    before = index.read_bytes()
    trace = r.root / 'trace'
    if case == 'blocked':
        r.write('left', b'local\n')
    args, data, stage, count = {
        'base': (['-u', '--stage=1', 'left'], b'', 1, 1),
        'all': (['-au', '--stage', '2'], b'', 2, 2),
        'stdin': (['-uz', '--stdin', '--stage=3'], b'right\0left\0', 3, 2),
        'repeat': (['-u', '--stage=1', '--stage', '3', 'left'], b'', 3, 1),
        'prefix-digit': (['-u', '--stage=2suffix', 'left'], b'', 2, 1),
        'partial': (['-fu', '--stage=1', 'left', 'missing'], b'', 1, 1),
        'blocked': (['-u', '--stage=2', 'left'], b'', 2, 0),
        'missing': (['-fu', 'left', '--stage'], b'', None, 0),
        'invalid': (['-fu', 'left', '--stage=0'], b'', None, 0),
    }[case]
    yield step('checkout-index', *args, data=data)
    published = count and case != 'partial'
    assert r.setup('ls-files', '-u').splitlines(keepends=True) == rows
    assert r.setup('ls-files', '--resolve-undo') == b''
    if published:
        assert trace.read_bytes() == b'0 0\n'
    else:
        assert not trace.exists() and index.read_bytes() == before
    for i, name in enumerate(names):
        path = r.root / name
        if i < count:
            assert path.read_bytes() == bodies[stage - 1]
        elif case == 'blocked' and not i:
            assert path.read_bytes() == b'local\n'
        else:
            assert not path.exists()
        sizes = [int(line.split()[1]) for line in r.setup('ls-files', '--debug', name).splitlines()
                 if line.startswith(b'  size:')]
        assert sizes == [len(body) if published and i < count and n == stage else 0
                         for n, body in enumerate(bodies, 1)], sizes


# Stages 3 and 1 have equal size. Inode reuse within a clock tick can make Git zero stage 3's cached size.
@partial(pin_replaced, name='conflict')
def index_stage_cycle(r):
    seed(r)
    data = [b'first\n', b'second\n', b'third\n']
    rows = [b'100644 ' + r.setup('hash-object', '-w', '--stdin', data=body).strip()
            + f' {stage}\tconflict\n'.encode() for stage, body in enumerate(data, 1)]
    r.setup('update-index', '--index-info', data=b''.join(rows))
    cached = {}
    for stage in (2, 3, 1):
        yield step('checkout-index', '-fu', '--stage', str(stage), 'conflict')
        assert (r.root / 'conflict').read_bytes() == data[stage - 1]
        assert r.setup('ls-files', '-u') == b''.join(rows)
        debug = r.setup('ls-files', '--debug', 'conflict').split(b'conflict\n')[1:]
        for n, prior in cached.items():
            assert debug[n - 1] == prior, (stage, n, prior, debug[n - 1])
        cached[stage] = debug[stage - 1]
        assert b'  size: %d\t' % len(data[stage - 1]) in cached[stage]


def index_force_links(r):
    seed(r)
    r.write('b', b'second\n')
    r.setup('add', 'b')
    r.write('outside', b'untouched\n')
    a, b = r.root / 'a', r.root / 'b'
    a.unlink()
    b.unlink()
    a.symlink_to('outside')
    os.link(a, b, follow_symlinks=False)
    os.link(a, r.root / 'alias', follow_symlinks=False)
    assert a.lstat().st_nlink == 3
    yield step('checkout-index', '-afu')
    assert a.read_bytes() == b'first\n' and b.read_bytes() == b'second\n'
    assert os.readlink(r.root / 'alias') == 'outside' and (r.root / 'alias').lstat().st_nlink == 1
    assert (r.root / 'outside').read_bytes() == b'untouched\n'


@pin_replaced
def index_force_partial(r):
    seed(r)
    os.utime(r.root / 'a', (1577880000, 1577880000))
    r.setup('update-index', '--refresh')
    r.write('a', b'local edit\n')
    before = (r.root / '.git/index').read_bytes()
    yield step('checkout-index', '-fu', '--', 'a', 'absent')
    assert (r.root / 'a').read_bytes() == b'first\n' and (r.root / '.git/index').read_bytes() == before
    r.write('a', b'another edit\n')
    lock = r.write('.git/index.lock', b'foreign')
    yield step('checkout-index', '-f', '--', 'a')
    assert (r.root / 'a').read_bytes() == b'first\n' and lock.read_bytes() == b'foreign'
    lock.unlink()


def restore_link_aliases(r):
    seed(r)
    r.write('b', b'second\n')
    r.setup('add', 'b')
    a, b = r.root / 'a', r.root / 'b'
    a.unlink()
    b.unlink()
    a.symlink_to('dangling')
    os.link(a, b, follow_symlinks=False)
    assert a.lstat().st_nlink == 2
    yield step('restore', '--', 'a', 'b')
    assert a.read_bytes() == b'first\n' and b.read_bytes() == b'second\n'
    assert not a.is_symlink() and not b.is_symlink()


@pin_replaced
def index_refresh(r):
    seed(r)
    # On coarse clocks a replacement may otherwise have the same mtime
    # as the original even though the failed -u leaves its stat stale.
    os.utime(r.root / 'a', (1577880000, 1577880000))
    r.setup('update-index', '--refresh')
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


def optional_paths(r, command, case):
    names = ('a', 'b', 'sub/c', '--patch')
    for name in names:
        os.utime(r.write(name, b'original\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'original')
    for name in names:
        os.utime(r.write(name, b'staged\n'), (1577880010,) * 2)
    r.setup('add', '.')
    for name in names:
        r.write(name, b'local edits\n')
    r.write('list', b'a\n')
    r.write('second', b'b\n')
    r.write('sub/list', b'c\n')
    r.write('nul', b'--patch\0b\0')
    r.write('-p', b'a\n')
    r.write('--', b'a\n')
    # The literal spelling is a different list and must never supply a path.
    for name in ('list', 'absent', 'second', 'nul'):
        r.write(':(optional)' + name, b'sub/c\n')
    (r.root/'dangling').symlink_to('nowhere')
    option = '--pathspec-from-file'
    missing = option + '=:(optional)absent'
    first = option + '=list'
    args = {
        'present': [option + '=:(optional)list'],
        'detached': [option, ':(optional)list'],
        'explicit': [missing, '--', 'a'],
        'previous': [first, missing],
        'replace': [first, option, ':(optional)second'],
        'negated': [first, '--no-pathspec-from-file'],
        'clear': [first, option + '=', '--', 'a'],
        'nul': ['--pathspec-fr=:(optional)nul', '--pathspec-fi'],
        'cancel-nul': ['--pathspec-fi', '--pathspec-fr', 'list', '--no-pathspec-fi'],
        'subdir': [option + '=:(optional)list'],
        'stdin': [option + '=-', missing],
        'dash': [option + '=:(optional)-'],
        'dangling': [first, option + '=:(optional)dangling'],
        'separator': ['--pathspec-fr', '--'],
        'flag': ['--pathspec-fr', '-p'],
        'ambiguous': ['--pathspec-f=list'],
        'bad-nul': [first, '--pathspec-file-nul=yes'],
        'bad-negative': [first, '--no-pathspec-from-file=no'],
        'missing-value': ['--pathspec-fr'],
        'no-source': [missing, '--pathspec-file-nul'],
        'conflict': [first, '--no-pathspec-fr', '--', 'b'],
    }[case]
    if case == 'dash':
        r.write('-', b'b\n')
    selected = {'replace': {'b'}, 'nul': {'--patch', 'b'}, 'subdir': {'sub/c'}}.get(case, {'a'})
    if case in ('ambiguous', 'bad-nul', 'bad-negative', 'missing-value', 'no-source', 'conflict'):
        selected = set()
    before = r.setup('reflog', '--format=%H', 'HEAD')
    index = (r.root/'.git/index').read_bytes()
    stats = {name: (r.root/name).stat() for name in names}
    prefix = ('-C', 'sub') if case == 'subdir' else ()
    yield step(*prefix, command, *args, data=b'a\n')
    assert r.setup('reflog', '--format=%H', 'HEAD') == before
    assert not (r.root/'.git/ORIG_HEAD').exists() and not (r.root/'.git/index.lock').exists()
    if not selected:
        assert (r.root/'.git/index').read_bytes() == index
    for name in names:
        path = r.root/name
        if command == 'reset' or name not in selected:
            assert os.path.samestat(stats[name], path.stat()) and path.read_bytes() == b'local edits\n'
        else:
            assert path.read_bytes() == b'staged\n'
        expected = b'original\n' if command == 'reset' and name in selected else b'staged\n'
        assert r.setup('show', ':' + name) == expected


LIST_SOURCES = {
    'branch': 'prior', 'annotated': 'marked', 'tree': 'tree', 'merge-base': 'prior...main',
    'unknown': 'absent', 'unknown-base': 'main...absent', 'missing-parent': 'absent^0',
    'blob': 'blob', 'separator': 'absent', 'malformed': 'absent', 'bad-list': 'prior',
}


def list_source(r, command, case):
    patch_seed(r)
    r.setup('branch', 'prior')
    r.setup('tag', '-m', 'marked', 'marked')
    r.setup('tag', 'tree', 'HEAD^{tree}')
    r.setup('tag', 'blob', 'HEAD:a')
    os.utime(r.write('a', b'current version\n'), (1577880010,) * 2)
    r.setup('commit', '-qam', 'current')
    path = r.write('a', b'unsaved version\n')
    decoy = r.write('absent', b'untracked\n')
    original, untouched = path.stat(), decoy.stat()
    before = branch_state(r)
    source = LIST_SOURCES[case]
    args = [source] if command == 'checkout' else ['-SWs', source]
    if case == 'separator':
        args.append('--')
    data = b'a\n"bad\\q"\n' if case in ('malformed', 'bad-list') else b'a\n'
    yield step(command, '--pathspec-from-file=-', *args, data=data)
    assert os.path.samestat(untouched, decoy.stat()) and decoy.read_bytes() == b'untracked\n'
    if case in ('branch', 'annotated', 'tree', 'merge-base'):
        assert path.read_bytes() == r.setup('show', ':a') == b'first\n'
        assert branch_state(r)[1:] == before[1:]
    else:
        assert branch_state(r) == before
        assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved version\n'


LIST_CONFLICTS = {
    'checkout': {
        'tree-side': '--ours prior', 'tree-merge': '-m prior', 'force-side': '-f2', 'merge-side': '-m3',
        'merge-force': '-fm', 'missing': '--ours absent --', 'blob': '-m blob',
        'paths': 'prior a b', 'extra-ref': 'prior a --', 'detach-path': '-d prior a',
        'detach-missing': '-d absent', 'detach-list': '-dp prior', 'detach-explicit': '-dp prior -- a',
        'patch-blob': '-p blob', 'patch-missing': '-mp absent -- a', 'patch-base': '-p prior...absent',
        'late-side': 'prior --co diff3 --no-m --th',
    },
    'restore': {
        'tree-side': '--ours -s prior', 'tree-merge': '-ms prior', 'index-side': '-S2', 'both-merge': '-SWm',
        'merge-side': '-m3', 'ignore-merge': '-m --ignore-u', 'missing': '-ms absent', 'blob': '-2s blob',
        'paths': '-S2 a', 'tree-path': '-ms prior a', 'patch-blob': '-ps blob', 'patch-missing': '-ps absent a',
        'patch-merge': '-pms absent', 'patch-ignore': '-p --ignore-u -s absent',
        'late-side': '-s prior --co diff3 --no-m --th',
    },
}


def list_conflict_order(r, cmd, flags, malformed):
    patch_seed(r)
    r.setup('branch', 'prior')
    r.setup('tag', 'blob', 'HEAD:a')
    path = r.write('a', b'unsaved changes\n')
    original = path.stat()
    before = branch_state(r)
    data = b'a\n"bad\\q"\n' if malformed else b'a\n'
    yield step(cmd, '--pathspec-from-file=-', *flags.split(), data=data)
    assert branch_state(r) == before and not (r.root/'.git/index.lock').exists()
    assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'


IMPLICIT_LISTS = {
    'clear': '--pathspec-fr=- prior a --pathspec-fr=',
    'missing': 'prior --pathspec-from-file=:(optional)missing a',
    'negated': 'prior a --no-pathspec-fr',
    'force': '--pathspec-fr= prior -f a',
    'active': '--pathspec-fr=- prior --no-pathspec-fr a',
    'collision': '--pathspec-fr= prior a',
    'dangling': 'prior a --pathspec-fr=:(optional)missing',
    'explicit': '--pathspec-fr= prior -- a',
}


def implicit_list(r, case):
    patch_seed(r)
    r.setup('branch', 'prior')
    for name in ('a', 'b'):
        os.utime(r.write(name, b'staged content\n'), (1577880010,) * 2)
    r.setup('add', 'a', 'b')
    path = r.write('a', b'unsaved changes\n')
    other = r.write('b', b'unselected changes\n')
    original, untouched = path.stat(), other.stat()
    if case in ('collision', 'explicit'):
        r.write('prior', b'local file\n')
    if case == 'dangling':
        (r.root/'prior').symlink_to('absent')
    before = branch_state(r)
    yield step('checkout', *IMPLICIT_LISTS[case].split(), data=b'b\n')
    assert os.path.samestat(untouched, other.stat()) and other.read_bytes() == b'unselected changes\n'
    assert r.setup('show', ':b') == b'staged content\n' and not (r.root/'.git/index.lock').exists()
    if case in ('collision', 'dangling', 'active'):
        assert branch_state(r) == before
        assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'
    else:
        assert branch_state(r)[1:] == before[1:]
        assert path.read_bytes() == r.setup('show', ':a') == b'first\n'


def path_file(r, command, case):
    seed(r)
    names = ('a', 'd/b', 'd/c', 'line\nbreak', '"quoted"', '--patch', 'topic')
    for name in names:
        os.utime(r.write(name, b'committed\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    r.setup('branch', 'topic', 'HEAD^')
    for name in names:
        os.utime(r.write(name, b'staged\n'), (1577880010,) * 2)
    r.setup('add', '.')
    for name in names:
        r.write(name, b'local edits\n')
    head = r.setup('reflog', '--format=%H', 'HEAD')
    source = ['HEAD'] if command == 'checkout' else ['--source=HEAD']
    stdin = '--pathspec-from-file=-'
    if case == 'quoted':
        selected = {'a', 'line\nbreak', '--patch'}
        yield step(command, stdin, data=b'"\\141"\r\n"line\\nbreak"\r\n--patch')
    elif case == 'nul':
        selected = {'"quoted"', 'line\nbreak', 'topic'}
        yield step(command, '--pathspec-file-nul', stdin, data=b'"quoted"\0line\nbreak\0topic')
    elif case == 'subdir':
        selected = {'a', 'd/b'}
        r.write('d/list', b'b\n../a\n')
        yield step('-C', 'd', command, '--pathspec-from-file', 'list')
    elif case == 'magic':
        selected = {'d/b'}
        yield step(command, stdin, '--pathspec-file-nul', '--no-pathspec-file-nul',
                   data=b':(glob)d/*\n:(exclude)d/c\n')
    elif case == 'file':
        selected = {'d/b', 'd/c'}
        r.write('-p', b'd/b\0d/c\0')
        yield step(command, '--pathspec-from-file', '-p', '--pathspec-file-nul')
    elif case == 'source':
        selected = {'a', 'd/c'}
        yield step(command, *source, stdin, data=b'a\nd/c\n')
    elif case == 'separator':
        selected = {'a', 'topic'}
        yield step(command, stdin, *source, '--', data=b'a\ntopic\n')
    elif case == 'repeat':
        selected = {'topic'}
        yield step(command, '--pathspec-from-file=missing', stdin, data=b'topic\ntopic\n')
    elif case == 'unmatched':
        selected = set()
        yield step(command, stdin, data=b'a\nabsent\n')
    else:
        raise AssertionError(case)
    assert r.setup('symbolic-ref', '--short', 'HEAD').strip() == b'main'
    assert r.setup('reflog', '--format=%H', 'HEAD') == head
    expected = b'committed\n' if case in ('source', 'separator') else b'staged\n'
    for name in names:
        assert (r.root / name).read_bytes() == (expected if name in selected else b'local edits\n'), name
    indexed = expected if 'a' in selected and command == 'checkout' else b'staged\n'
    assert r.setup('show', ':a') == indexed


def list_conflict(r, command):
    conflict(r)
    stages = r.setup('ls-files', '-u')
    for side in ('ours', 'theirs'):
        yield step(command, '--' + side, '--pathspec-from-file=-', data=b'a\n')
        assert (r.root / 'a').read_bytes() == side.encode()
        assert r.setup('ls-files', '-u') == stages


def list_sparse(r, command):
    for path in ('inside/a', 'outside/b', 'outside/c'):
        os.utime(r.write(path, path.encode() + b'\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    inside = r.write('inside/a', b'local edits\n')
    before = r.setup('ls-files', '--sparse', '-st')
    assert b'outside/' in before
    yield step(command, '--pathspec-file-nul', '--pathspec-from-file=-', data=b'inside/a\0')
    assert inside.read_bytes() == b'inside/a\n' and not (r.root / 'outside').exists()
    assert r.setup('ls-files', '--sparse', '-st') == before


def list_literal_option(r, command):
    seed(r)
    path = r.write('--pathspec-from-file=-', b'tracked\n')
    r.setup('add', '--', path.name)
    path.unlink()
    a = r.write('a', b'local edits\n')
    yield step(command, '--', path.name, data=b'a\n')
    assert path.read_bytes() == b'tracked\n' and a.read_bytes() == b'local edits\n'


def restore_list_targets(r):
    seed(r)
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('a', b'local edits\n')
    yield step('restore', '--staged', '--pathspec-from-file=-', data=b'a\n')
    assert r.setup('show', ':a') == b'first\n' and (r.root / 'a').read_bytes() == b'local edits\n'
    r.write('a', b'staged again\n')
    r.setup('add', 'a')
    r.write('a', b'other edits\n')
    yield step('restore', '-SW', '--pathspec-from-file=-', '-s', 'HEAD', data=b'a\n')
    assert r.setup('show', ':a') == (r.root / 'a').read_bytes() == b'first\n'


def invalid_path_file(r, command, args):
    seed(r)
    path = r.write('a', b'local edits\n')
    index = r.root / '.git/index'
    original, before = path.stat(), index.read_bytes()
    yield step(command, *args)
    assert index.read_bytes() == before and not (r.root / '.git/index.lock').exists()
    assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'local edits\n'


def restore_selection(case, patch):
    @pin_replaced
    def scenario(r):
        names = ('a', 'b', '-sHEAD', '--no-source', '--no-staged', '-qW')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        for name in names:
            os.utime(r.write(name, b'staged\n'), (1577880010,) * 2)
        r.setup('add', '.')
        edits = {name: r.write(name, b'unsaved edits\n').stat() for name in names}
        r.write('list', b'a\n')
        args, result = {
            'source': (['-sHEAD'], 'tree'),
            'attached': (['-qWsHEAD'], 'tree'),
            'detached': (['-qSs', 'HEAD'], 'index'),
            'both': (['-WqS'], 'both'),
            'repeat': (['-SSqS'], 'index'),
            'work': (['-SW', '--no-staged'], 'work'),
            'index': (['-SW', '--no-worktree'], 'index'),
            'enable': (['--no-staged', '--no-worktree', '-W'], 'work'),
            'abbrev': (['--st', '--no-w', '--q'], 'index'),
            'abbrev-source': (['--so', 'HEAD', '--w'], 'tree'),
            'abbrev-clear': (['-sHEAD', '--no-so', '-qW'], 'work'),
            'clear': (['--source=HEAD', '--no-source'], 'work'),
            'clear-index': (['-sabsent', '--no-source', '-S'], 'index'),
            'clear-both': (['-sabsent', '--no-source', '-SW'], 'both'),
            'replace': (['-sabsent', '--no-source', '-sHEAD'], 'tree'),
            'quiet': (['-q', '--no-quiet', '--quiet', '-W'], 'work'),
            'disable': (['-SW', '--no-worktree', '--no-staged'], 'error'),
            'disable-work': (['--no-worktree'], 'error'),
            'disable-index': (['--no-staged'], 'error'),
            'negative-value': (['--no-so=HEAD'], 'error'),
            'bad-value': (['--st=yes'], 'error'),
            'empty-source': (['--source='], 'error'),
            'missing-value': (['-s'], 'error'),
            'literal': (['-qW'], 'work'),
            'list': (['-qWsHEAD', '--pathspec-from-file=list'], 'tree'),
            'list-index': (['-SW', '--no-w', '--pathspec-from-file=list'], 'index'),
            'cluster': (['-qSp'], 'index'),
            'cluster-source': (['-WqpsHEAD'], 'tree'),
            'source-before': (['--so', 'HEAD', '-p'], 'tree'),
        }[case]
        if patch and case not in ('cluster', 'cluster-source', 'source-before'):
            args.insert(0, '-p')
        if case not in ('missing-value', 'list', 'list-index'):
            args.extend(['--', '-sHEAD' if case == 'literal' else 'a'])
        before = (r.root/'.git/index').read_bytes()
        head = r.setup('reflog', '--format=%H', 'HEAD')
        yield step('restore', *args, data=b'y\ny\n')
        assert r.setup('reflog', '--format=%H', 'HEAD') == head and not (r.root/'.git/index.lock').exists()
        if result == 'error':
            assert (r.root/'.git/index').read_bytes() == before
        for name, original in edits.items():
            chosen = name == ('-sHEAD' if case == 'literal' else 'a')
            # A divergent combined patch falls back to the worktree only.
            index = chosen and (result == 'index' or result == 'both' and not patch)
            assert r.setup('show', ':' + name) == (b'base\n' if index else b'staged\n')
            path = r.root/name
            if not chosen or result in ('error', 'index'):
                assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved edits\n'
            else:
                assert path.read_bytes() == (b'staged\n' if result == 'work' else b'base\n')
    return scenario


@pin_replaced
def restore(r):
    seed(r)
    r.write('a', b'local')
    yield step('restore', '--', 'a')
    r.write('a', b'staged content')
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


def checkout_detached_messages(r):
    branches(r)
    r.setup('config', 'core.abbrev', '12')
    yield step('switch', '--detach', 'HEAD')
    yield step('checkout', 'main')
    yield step('checkout', 'HEAD^')
    yield step('checkout', 'main')
    yield step('checkout', '--detach', 'topic')
    for n in range(2):
        r.write('lost', f'{n}\n'.encode())
        r.setup('add', 'lost')
        r.setup('commit', '-qm', f'lost {n}')
    yield step('checkout', 'main')
    r.setup('repack', '-adq')
    yield step('switch', '--detach', 'HEAD~1')


def checkout_detach_paths(r):
    branches(r)
    r.setup('tag', 'tag', 'topic')
    yield step('checkout', '@')
    yield step('symbolic-ref', 'HEAD')
    yield step('checkout', '--detach', 'tag', 'one.t')
    yield step('checkout', '--detach', 'tag', '--', 'a')
    yield step('symbolic-ref', 'HEAD')


def checkout_log(r):
    seed(r)
    r.setup('config', 'core.logAllRefUpdates', 'false')
    yield step('checkout', '-b', 'g/h/i', '-l', 'main')
    assert r.setup('reflog', 'show', '--format=%gs', 'refs/heads/g/h/i') == b'branch: Created from main\n'
    yield step('checkout', '-lb', 'gamma')
    assert r.setup('rev-parse', '--verify', 'gamma@{0}') == r.setup('rev-parse', 'HEAD')


def checkout_bisect(r):
    branches(r)
    r.setup('bisect', 'start')
    oid = r.setup('rev-parse', 'topic').strip().decode()
    yield step('checkout', '-q', oid, '--')
    r.setup('bisect', 'reset')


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


def switch_undo(r):
    conflict(r)
    r.write('a', b'resolved')
    r.setup('add', 'a')
    assert r.setup('ls-files', '--resolve-undo')
    r.write('a', b'local')
    original = (r.root / '.git/index').read_bytes()
    yield step('switch', '-c', 'branch')
    r.write('.git/index.lock', b'foreign')
    yield step('switch', '-f', '-c', 'another')
    assert (r.root / 'a').read_bytes() == b'local'
    assert (r.root / '.git/index').read_bytes() == original


def stash_unmerged(r):
    conflict(r)
    r.write('extra', b'local')
    yield step('stash', 'push', '-u')
    yield step('stash', 'create')


def stash_pop_unmerged(r):
    conflict(r)
    index = (r.root / '.git/index').read_bytes()
    r.setup('reset', '--hard', 'HEAD')
    r.write('a', b'stashed\n')
    r.setup('stash', 'push', '-q')
    tip = r.setup('rev-parse', 'stash')
    r.write('.git/index', index)
    for args in [('apply',), ('pop',), ('pop', '-q'), ('pop', '--index'), ('branch', 'next')]:
        yield step('stash', *args)
        assert r.setup('rev-parse', 'stash') == tip
        assert r.setup('ls-files', '-u').count(b'\ta\n') == 3


def stash_recreated(r):
    seed(r)
    r.setup('rm', '-q', 'a')
    r.write('a', b'recreated')
    yield step('stash', 'push', '-u', '-m', 'recreated')
    assert r.setup('show', 'stash:a') == r.setup('show', 'stash^3:a') == b'recreated'


def stash_recreated_directory(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '-b', 'other', '../linked')
    r.cwd = r.base / 'linked'
    (r.cwd / 'a').unlink()
    r.write('a/nested', b'staged')
    r.setup('add', '-A')
    (r.cwd / 'a/nested').unlink()
    (r.cwd / 'a').rmdir()
    r.write('a', b'recreated')
    r.write('.gitattributes', b'a text eol=lf\n')
    yield step('stash', 'push', '-u', '-m', 'blocked')
    assert (r.cwd / 'a').read_bytes() == b'recreated'
    assert (r.cwd / '.gitattributes').read_bytes() == b'a text eol=lf\n'
    assert r.setup('show', ':a/nested') == b'staged'
    assert not r.setup('stash', 'list')
    yield step('stash', 'create')


def stash_missing_add(r):
    seed(r)
    r.write('shape/nested', b'staged')
    r.setup('add', 'shape/nested')
    (r.root / 'shape/nested').unlink()
    (r.root / 'shape').rmdir()
    r.write('shape', b'untracked')
    yield step('stash', 'push', '-u', '-m', 'df')
    assert r.setup('show', 'stash:shape/nested') == b'staged'
    assert r.setup('show', 'stash^3:shape') == b'untracked'


def stash_empty_dirs(r):
    seed(r)
    r.write('.gitignore', b'ignored/\n')
    r.setup('add', '.gitignore')
    r.setup('commit', '-qm', 'ignore')
    for path in ('empty/leaf', 'ignored/leaf'):
        (r.root / path).mkdir(parents=True)
    yield step('stash', 'push', '-u')
    assert (r.root / 'empty/leaf').is_dir()
    r.write('extra', b'file')
    yield step('stash', 'push', '-u')
    assert not (r.root / 'empty').exists() and (r.root / 'ignored/leaf').is_dir()
    r.write('extra', b'other')
    yield step('stash', 'push', '-a')
    assert not (r.root / 'ignored').exists()


def missing_parent(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '-b', 'other', '../linked')
    r.cwd = r.base / 'linked'
    for args in [('stash', 'push', '-u'), ('reset', '--hard'), ('restore', '-SW', '--', 'dir')]:
        (r.cwd / 'dir').mkdir()
        leaf = r.cwd / 'dir/sub'
        leaf.write_bytes(b'staged\n')
        r.setup('add', 'dir/sub')
        leaf.unlink()
        yield step(*args)
        assert not leaf.parent.exists()
    assert r.setup('show', 'stash:dir/sub') == b'staged\n'


def stash_missing(r):
    seed(r)
    for args in [('pop',), ('pop', '-q'), ('apply',), ('drop',), ('show',), ('branch', 'topic'),
                 ('pop', '0'), ('drop', 'stash@{0}'), ('show', 'missing')]:
        yield step('stash', *args)
    r.write('a', b'saved\n')
    r.setup('stash', 'push')
    yield step('stash', 'pop', '2')
    yield step('stash', 'show', 'stash@{2}')
    assert r.setup('show', 'stash:a') == b'saved\n'


def stash_obstructed_extras(r):
    seed(r)
    r.setup('worktree', 'add', '-b', 'other', '../linked')
    r.cwd = r.base / 'linked'
    (r.cwd / '.gitignore').write_bytes(b'*.tmp\n')
    (r.cwd / 'shape').mkdir()
    (r.cwd / 'shape/nested').write_bytes(b'saved\n')
    (r.cwd / 'zzz').write_bytes(b'later\n')
    r.setup('stash', 'push', '-u', '-m', 'extras')
    r.cwd = r.root
    r.write('shape', b'keep\n')
    (r.root / 'outside').mkdir()
    for symlink in (False, True):
        if symlink:
            (r.root / 'shape').symlink_to('outside')
        yield step('stash', 'pop')
        assert (r.root / '.gitignore').read_bytes() == b'*.tmp\n'
        assert not (r.root / 'zzz').exists() and not (r.root / 'outside/nested').exists()
        assert r.setup('show', 'stash^3:shape/nested') == b'saved\n'
        if not symlink:
            assert (r.root / 'shape').read_bytes() == b'keep\n'
        (r.root / 'shape').unlink()
        (r.root / '.gitignore').unlink()
    r.write('shape/nested', b'keep\n')
    yield step('stash', 'pop')
    assert (r.root / 'shape/nested').read_bytes() == b'keep\n'
    assert (r.root / 'zzz').read_bytes() == b'later\n'
    assert r.setup('stash', 'list')


def stash_conflict_extras(r):
    seed(r)
    r.setup('worktree', 'add', '-b', 'other', '../linked')
    r.write('a', b'ours\n')
    r.setup('commit', '-am', 'ours')
    r.cwd = r.base / 'linked'
    (r.cwd / 'a').write_bytes(b'theirs\n')
    (r.cwd / '日本語').write_bytes(b'extra\n')
    yield step('stash', 'push', '-u', '-m', 'extras')
    r.cwd = r.root
    yield step('stash', 'pop')
    assert (r.root / '日本語').read_bytes() == b'extra\n'
    assert r.setup('ls-files', '-u') and r.setup('stash', 'list')


def read_undo(r):
    conflict(r)
    r.write('a', b'resolved')
    r.setup('add', 'a')
    assert r.setup('ls-files', '--resolve-undo')
    yield step('read-tree', 'HEAD')


def restore_empty_intent(r):
    r.write('empty', b'')
    r.setup('add', 'empty')
    r.setup('commit', '-qm', 'empty file')
    r.setup('rm', '--cached', 'empty')
    r.setup('add', '-N', 'empty')
    yield step('restore', '--staged', 'empty')
    yield step('diff', '--cached', '--exit-code')


def ls_invocation_prefix(r):
    r.write('some/deep/file', b'content')
    yield step('-C', 'some', 'ls-files', '--exclude-standard', '--others', '--modified',
               '--directory', '--no-empty-directory', '--', '?*')


def add_parent_worktree(r):
    r.setup('config', 'core.worktree', '..')
    r.write('inside/file', b'inside')
    yield step('add', 'inside/file')
    yield step('ls-files', '--full-name')


def checkout_ignored_directory(r):
    seed(r)
    r.setup('switch', '-qc', 'topic')
    r.setup('rm', 'a')
    r.setup('commit', '-qm', 'remove file')
    r.write('.git/info/exclude', b'generated\n')
    r.write('a/generated', b'ignored')
    other = r.write('a/valuable', b'keep')
    yield step('checkout', '--overwrite-ignore', 'main')
    assert other.read_bytes() == b'keep'
    other.unlink()
    yield step('checkout', '--overwrite-ignore', 'main')


def read_empty_file(r):
    seed(r)
    r.write('new-index', b'')
    r.env['GIT_INDEX_FILE'] = 'new-index'
    yield step('read-tree', 'main')
    yield step('ls-files', '-s')


def index_path_limit(r):
    seed(r)
    r.write('long', b'file')
    yield step('-c', 'index.maxPathLen=3', 'add', 'long')
    yield step('-c', 'index.maxPathLen=-1', 'status')
    yield step('-c', 'index.maxPathLen=2147483648', 'status')


def checkout_null_head(r):
    seed(r)
    if r.setup('rev-parse', '--show-ref-format').strip() == b'files':
        r.write('.git/HEAD', b'0' * len(r.setup('rev-parse', 'HEAD').strip()) + b'\n')
        yield step('checkout', 'main', '--')


def restore_missing_side(r):
    seed(r)
    blob = r.setup('rev-parse', ':a').strip()
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(blob) + b'\ta\n100644 ' + blob + b' 2\ta\n')
    yield step('checkout', '--theirs', '--no-overlay', '--', 'a')
    yield step('ls-files', '-u')


def add_missing_conflict(r):
    conflict(r)
    (r.root / 'a').unlink()
    yield step('add', '--no-all', 'a')
    yield step('ls-files', '-u')


def restore_replaced_blob(r):
    seed(r)
    blob = r.setup('rev-parse', ':a').strip().decode()
    replacement = r.setup('hash-object', '-w', '--stdin', data=b'replacement\n').strip().decode()
    r.setup('update-ref', 'refs/replace/' + blob, replacement)
    (r.root / 'a').unlink()
    yield step('checkout', '--', 'a')
    yield step('ls-files', '-s')


@pin_replaced
def restore_sides(r):
    conflict(r)
    yield step('restore', '--ours', 'a')
    yield step('restore', '--theirs', 'a')
    yield step('restore', 'a')


def checkout_head(r):
    r.setup('commit', '--allow-empty', '-qm', 'one')
    yield step('checkout', '-f', 'HEAD')
    yield step('symbolic-ref', 'HEAD')
    yield step('checkout', '-f', '-q')
    yield step('symbolic-ref', 'HEAD')
    r.setup('branch', '-M', 'second')


def unborn(r):
    yield step('checkout', '-b', 'upstream')
    yield step('symbolic-ref', 'HEAD')


def remote(r):
    seed(r)
    r.setup('remote', 'add', 'origin', 'nowhere')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    yield step('switch', 'topic')
    yield step('checkout', '-q', 'main')
    yield step('switch', '-c', 'second', '--track', 'origin/topic')


REMOTE_SELECTION = {
    'plain': ('file', 'checkout topic', False),
    'force': ('file', 'checkout -f topic', False),
    'late-force': ('file', 'checkout topic -f', False),
    'cluster': ('file', 'checkout -qf topic', False),
    'guess': ('file', 'checkout --guess -f topic', False),
    'resume': ('file', 'checkout --no-guess --guess -f topic', False),
    'config': ('disabled', 'checkout --guess -f topic', False),
    'detach': ('file', 'checkout --detach -f topic', False),
    'detach-absent': ('absent', 'checkout --detach -f topic', False),
    'other-worktrees': ('file', 'checkout --ignore-other-worktrees -f topic', False),
    'directory': ('directory', 'checkout -f topic', False),
    'dangling': ('link', 'checkout -qf topic', False),
    'subdir': ('subdir', '-C sub checkout -f topic', False),
    'outside': ('outside', '-C sub checkout -f topic', True),
    'explicit': ('file', 'checkout -f topic --', True),
    'explicit-guess': ('file', 'checkout --guess -f topic --', True),
    'explicit-disabled': ('file', 'checkout --no-guess -f topic --', False),
    'switch': ('file', 'switch -f topic', True),
    'switch-detach': ('absent', 'switch -df topic', False),
    'switch-disabled': ('disabled', 'switch -f topic', False),
    'switch-guess': ('disabled', 'switch -f --guess topic', True),
    'local': ('local', 'checkout -f topic', True),
    'preferred': ('preferred', 'checkout -f topic', False),
    'preferred-explicit': ('preferred', 'checkout -f topic --', True),
    'preferred-switch': ('preferred', 'switch -f topic', True),
    'multiple': ('multi', 'checkout -f topic', False),
    'multiple-explicit': ('multi', 'checkout -f topic --', False),
    'multiple-switch': ('multi', 'switch -f topic', False),
    'no-advice': ('multi', '-c advice.checkoutAmbiguousRemoteBranchName=false checkout -f topic', False),
    'duplicate': ('duplicate', 'checkout -f topic', True),
    'duplicate-switch': ('duplicate', 'switch -f topic', True),
    'duplicate-collision': ('duplicate-file', 'checkout -f topic', False),
    'first-missing': ('shadow', 'checkout -f topic --', False),
    'first-missing-switch': ('shadow', 'switch -f topic', False),
    'first-present': ('first', 'checkout -f topic', True),
    'first-present-switch': ('first', 'switch -f topic', True),
}


def branch_state(r):
    return ((r.root/'.git/index').read_bytes(), (r.root/'.git/config').read_bytes(),
            r.setup('for-each-ref', '--format=%(refname):%(objectname)'),
            r.setup('symbolic-ref', 'HEAD'), r.setup('reflog', '--format=%H:%gs', 'HEAD'))


def remote_selection(mode, command, move):
    @pin_replaced
    def scenario(r):
        patch_seed(r)
        r.setup('remote', 'add', 'origin', 'nowhere')
        r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
        r.write('a', b'main version\n')
        r.write('b', b'only in main\n')
        r.setup('add', 'a', 'b')
        r.setup('commit', '-qm', 'main changes')
        if mode == 'local':
            r.setup('branch', '--no-track', 'topic', 'HEAD~')
        if mode in ('multi', 'preferred'):
            r.setup('remote', 'add', 'peer', 'nowhere')
            r.setup('update-ref', 'refs/remotes/peer/topic', 'HEAD')
            if mode == 'preferred':
                r.setup('config', 'checkout.defaultRemote', 'origin')
        if mode == 'disabled':
            r.setup('config', 'checkout.guess', 'false')
        if mode.startswith('duplicate'):
            r.setup('config', '--add', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*')
        if mode in ('shadow', 'first'):
            r.setup('config', 'remote.origin.fetch', '+refs/heads/topic:refs/remotes/first/topic')
            r.setup('config', '--add', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*')
            if mode == 'first':
                r.setup('update-ref', 'refs/remotes/first/topic', 'HEAD~')
        if mode in ('subdir', 'outside'):
            (r.root/'sub').mkdir()
        if mode == 'directory':
            (r.root/'topic').mkdir()
        elif mode == 'link':
            (r.root/'topic').symlink_to('absent')
        elif mode not in ('absent', 'duplicate', 'shadow', 'first'):
            r.write('sub/topic' if mode == 'subdir' else 'topic', b'local collision\n')
        edits = {name: r.write(name, b'not in the index\n').stat() for name in ('a', 'b')}
        before = branch_state(r)
        with (r.root/'b').open('rb'):
            yield step(*command.split())
            if move:
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/topic\n'
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'main~')
                assert (r.root/'a').read_bytes() == b'first\n' and not (r.root/'b').exists()
                if mode != 'local':
                    assert r.setup('config', 'branch.topic.remote') == b'origin\n'
                    assert r.setup('config', 'branch.topic.merge') == b'refs/heads/topic\n'
            else:
                assert branch_state(r) == before
                for name, old in edits.items():
                    path = r.root/name
                    assert os.path.samestat(old, path.stat()) and path.read_bytes() == b'not in the index\n'
            assert not (r.root/'.git/index.lock').exists()
    return scenario


def remote_path(r, case):
    patch_seed(r)
    path = r.write('topic', b'indexed\n')
    os.utime(path, (1577880010,) * 2)
    r.setup('add', 'topic')
    r.setup('commit', '-qm', 'local path')
    r.setup('remote', 'add', 'origin', 'nowhere')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD~')
    path.write_bytes(b'unsaved changes\n')
    old = path.stat()
    before = branch_state(r)
    args = {
        'explicit': ['--', 'topic'],
        'disabled': ['--no-guess', 'topic'],
        'cancel': ['--guess', '--no-guess', 'topic'],
        'quiet': ['-q', '--no-guess', 'topic'],
        'resume': ['--no-guess', '--guess', 'topic'],
        'force': ['-f', 'topic'],
    }[case]
    with path.open('rb'):
        yield step('checkout', *args)
        if case in ('resume', 'force'):
            assert os.path.samestat(old, path.stat()) and path.read_bytes() == b'unsaved changes\n'
            assert branch_state(r) == before
        else:
            assert path.read_bytes() == b'indexed\n' and branch_state(r)[1:] == before[1:]
            assert r.setup('show', ':topic') == b'indexed\n'


FORCE_PATHS = {
    'short': ('-f a', 'a'),
    'long': ('--force a', 'a'),
    'late': ('a -f', 'a'),
    'cluster': ('a -qf b', 'ab'),
    'repeated': ('-q a --no-quiet b -f', 'ab'),
    'explicit': ('-f -- a', 'a'),
    'literal': ('-qf -- --force', '--force'),
    'cancel': ('a --force --no-force', 'a'),
    'resume': ('--force --no-force -f -- a', 'a'),
    'detach': ('-fd -- a', ''),
    'detach-late': ('a -d', ''),
    'no-detach': ('-fd --no-detach -- a', 'a'),
    'no-detach-late': ('a --detach --no-detach', 'a'),
    'no-guess': ('a --no-guess -f', 'a'),
    'no-guess-late': ('-f a --guess --no-guess', 'a'),
    'missing': ('-f missing', ''),
    'missing-explicit': ('-f -- missing', ''),
    'missing-mixed': ('-f -- a missing', ''),
    'missing-occupancy': ('--ignore-other-worktrees -f missing', ''),
    'side': ('-2f -- a', ''),
    'merge': ('-f a --merge', ''),
    'style': ('-f a --conflict diff3', ''),
    'tree': ('HEAD -f a', 'tree'),
    'tree-late': ('HEAD a --force', 'tree'),
    'tree-explicit': ('-f HEAD -- a', 'tree'),
    'tree-detach': ('HEAD -df -- a', ''),
    'list': ('-f --pathspec-from-file=list', 'ab'),
    'no-overlay': ('--no-overlay -f -- a', 'a'),
}


def force_paths(r, case):
    patch_seed(r)
    r.write('list', b'a\nb\n')
    for name in ('a', 'b', '--force', '-f', '-qf', 'diff3'):
        os.utime(r.write(name, b'staged\n'), (1577880010,) * 2)
    r.setup('add', '--', 'a', 'b', '--force', '-f', '-qf', 'diff3')
    args, selected = FORCE_PATHS[case]
    if 'guess' in case:
        r.setup('remote', 'add', 'origin', 'nowhere')
        r.setup('update-ref', 'refs/remotes/origin/a', 'HEAD')
    before = branch_state(r)
    with ExitStack() as held:
        original = {}
        for name in ('a', 'b', '--force', '-f', '-qf', 'diff3'):
            path = r.write(name, b'unsaved changes\n')
            held.enter_context(path.open('rb'))
            original[name] = path.stat()
        yield step('checkout', *args.split())
        assert branch_state(r)[1:] == before[1:]
        if not selected:
            assert branch_state(r)[0] == before[0]
        for name, old in original.items():
            path = r.root/name
            if selected == 'tree' and name == 'a':
                assert path.read_bytes() == r.setup('show', ':a') == b'first\n'
            elif name == selected or (selected == 'ab' and name in ('a', 'b')):
                assert path.read_bytes() == b'staged\n'
            else:
                assert os.path.samestat(old, path.stat()) and path.read_bytes() == b'unsaved changes\n'
        assert not (r.root/'.git/index.lock').exists()


FORCE_CONFLICT = {
    'warn': ('-f a', 'keep'),
    'missing': ('-f -- a missing', 'keep'),
    'missing-error': ('--no-force a missing', 'keep'),
    'missing-merge': ('-m -- a missing', 'keep'),
    'quiet': ('-qf -- a', 'keep'),
    'mixed': ('a -f b', 'sibling'),
    'explicit': ('--force -- a b', 'sibling'),
    'list': ('-f --pathspec-from-file=list', 'sibling'),
    'cancel': ('-f --no-force -- a b', 'keep'),
    'resume': ('--force --no-force -f a b', 'sibling'),
    'side': ('-f3 -- a b', 'keep'),
    'merge': ('a -fm b', 'keep'),
    'ours': ('-f --no-force -2 a', 'ours'),
    'theirs': ('a -3', 'theirs'),
    'late-style': ('a --conflict diff3 -f', 'keep'),
    'no-overlay': ('-f --no-overlay -- a b', 'sibling'),
    'no-detach': ('-df --no-detach -- a b', 'sibling'),
}


def force_conflict(r, case):
    conflict(r)
    r.write('list', b'a\nb\n')
    os.utime(r.write('b', b'staged\n'), (1577880010,) * 2)
    r.setup('add', 'b')
    stages = r.setup('ls-files', '-s')
    assert len(r.setup('ls-files', '-u').splitlines()) == 3
    a, b = r.write('a', b'unsaved resolution\n'), r.write('b', b'unsaved sibling\n')
    old_a, old_b = a.stat(), b.stat()
    args, expected = FORCE_CONFLICT[case]
    with a.open('rb'), b.open('rb'):
        yield step('checkout', *args.split())
        assert r.setup('ls-files', '-s') == stages
        if expected in ('ours', 'theirs'):
            assert a.read_bytes() == expected.encode()
        else:
            assert os.path.samestat(old_a, a.stat()) and a.read_bytes() == b'unsaved resolution\n'
        if expected == 'sibling':
            assert b.read_bytes() == b'staged\n'
        else:
            assert os.path.samestat(old_b, b.stat()) and b.read_bytes() == b'unsaved sibling\n'


SWITCH_TARGETS = {
    'tag': '-f topic',
    'tag-full': '-q refs/tags/topic',
    'annotated': 'marked',
    'remote': 'origin/topic',
    'remote-full': '-f refs/remotes/origin/topic',
    'remote-default': 'origin',
    'head': '-f HEAD',
    'at': '@',
    'local-full': 'refs/heads/main',
    'other': 'refs/misc/note',
    'parent': '-f HEAD~',
    'peel': 'marked^{}',
    'base': 'main...topic',
    'id': '-qf <id>',
    'short-id': '<short>',
    'tree': '-f tree',
    'tree-expression': 'HEAD^{tree}',
    'blob': 'blob',
    'path': 'HEAD:a',
    'missing': '-fd missing',
    'missing-config': '--detach -f missing',
    'missing-flag': '--no-guess -fd missing',
    'no-advice': 'topic',
    'remote-no-advice': '-f origin/topic',
}


def switch_target(r, case):
    patch_seed(r)
    r.setup('tag', 'topic')
    r.setup('tag', '-m', 'label', 'marked')
    r.setup('tag', 'tree', 'HEAD^{tree}')
    r.setup('tag', 'blob', 'HEAD:a')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/topic')
    r.setup('update-ref', 'refs/misc/note', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    if case.endswith('no-advice'):
        r.setup('config', 'advice.suggestDetachingHead', 'false')
    if case == 'missing-config':
        r.setup('config', 'checkout.guess', 'false')
    oid = r.setup('rev-parse', 'HEAD~').strip().decode()
    args = SWITCH_TARGETS[case].replace('<id>', oid).replace('<short>', oid[:10])
    path = r.write('a', b'unsaved changes\n')
    old = path.stat()
    before = branch_state(r)
    with path.open('rb'):
        yield step('switch', *args.split())
        assert branch_state(r) == before and os.path.samestat(old, path.stat())
        assert path.read_bytes() == b'unsaved changes\n'


DETACH_TARGETS = {
    'branch': '-df topic',
    'late': 'topic --detach -f',
    'quiet': '-qfd topic',
    'silent': '-df topic',
    'reverse': '-df topic',
    'refuse': '--detach topic',
    'keep': '--detach topic',
    'qualified': '-df refs/tags/topic',
    'at': '-d @',
    'tree': '-df HEAD^{tree}',
    'blob': '-fd HEAD:a',
    'explicit': '-df topic --',
}


def detach_target(r, command, case):
    patch_seed(r)
    path = r.write('b', b'new file\n')
    os.utime(path, (1577880010,) * 2)
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'second')
    reverse = case in ('reverse', 'refuse')
    r.setup('branch', 'topic', 'HEAD~' if reverse else 'HEAD')
    r.setup('tag', 'topic', 'HEAD' if reverse else 'HEAD~')
    if case == 'silent':
        r.setup('config', 'core.warnAmbiguousRefs', 'false')
    path.write_bytes(b'unsaved changes\n')
    old = path.stat()
    before = branch_state(r)
    with path.open('rb'):
        yield step(command, *DETACH_TARGETS[case].split())
        if case in ('tree', 'blob', 'refuse'):
            assert branch_state(r) == before and os.path.samestat(old, path.stat())
            assert path.read_bytes() == b'unsaved changes\n'
        else:
            target = {'qualified': 'refs/tags/topic', 'at': 'main'}.get(case, 'refs/heads/topic')
            assert r.call(r.git, ['symbolic-ref', '-q', 'HEAD'])[0] == 1
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', target)
            assert r.setup('for-each-ref', '--format=%(refname):%(objectname)') == before[2]
            if case in ('qualified', 'reverse'):
                assert not path.exists()
            elif case in ('keep', 'at'):
                assert path.read_bytes() == b'unsaved changes\n'
            else:
                assert path.read_bytes() == b'new file\n'


PREVIOUS = {
    'dash': '-', 'explicit': '@{-1}', 'plus': '@{-+1}', 'space-plus': '@{- +1}',
    'zero': '@{-0}', 'invalid': '@{-1x}', 'missing': '@{-3}', 'second': '@{-2}',
    'incomplete': '-', 'spaces': '-', 'deleted': '-', 'collision': '-', 'peel': '@{-1}^0',
}


def previous_checkout(r, case):
    patch_seed(r)
    r.setup('branch', 'topic')
    os.utime(r.write('a', b'main version\n'), (1577880010,) * 2)
    r.write('-', b'dash\n')
    r.setup('add', '--', 'a', '-')
    r.setup('commit', '-qm', 'main')
    r.setup('switch', '-q', 'topic')
    r.setup('switch', '-q', 'main')
    if case in ('incomplete', 'spaces'):
        r.setup('branch', 'wrong')
        tip = r.setup('rev-parse', 'HEAD').decode().strip()
        message = 'checkout: moving from wrong' + (' suffix to main' if case == 'spaces' else '')
        r.setup('reflog', 'write', 'HEAD', tip, tip, message)
        assert r.setup('reflog', '-1', '--format=%gs').strip() == message.encode()
    elif case == 'deleted':
        r.setup('branch', '-D', 'topic')
    elif case == 'collision':
        r.setup('tag', 'topic')
    return r.write('a', b'unsaved changes\n'), r.write('-', b'unsaved dash\n')


def previous_branch(r, command, case):
    path, dash = previous_checkout(r, case)
    before = branch_state(r)
    original = path.stat()
    yield step(command, '-f', PREVIOUS[case])
    if case in ('deleted', 'spaces') and command == 'checkout':
        assert dash.read_bytes() == b'dash\n' and branch_state(r)[1:] == before[1:]
    elif case in ('zero', 'invalid', 'missing', 'spaces', 'deleted') or case == 'peel' and command == 'switch':
        assert branch_state(r) == before and dash.read_bytes() == b'unsaved dash\n'
    elif case == 'second':
        assert path.read_bytes() == b'main version\n' and r.setup('branch', '--show-current') == b'main\n'
        return
    else:
        assert path.read_bytes() == b'first\n' and not dash.exists()
        assert r.setup('branch', '--show-current') == (b'' if case == 'peel' else b'topic\n')
        return
    assert path.read_bytes() == b'unsaved changes\n' and os.path.samestat(original, path.stat())


PREVIOUS_PATHS = {
    'checkout': ('checkout', '-f', '-', '--', 'a'), 'implicit': ('checkout', '-', '-qf', 'a'),
    'list': ('checkout', '-', '--pathspec-from-file=-'), 'patch': ('checkout', '-p', '-', '--', 'a'),
    'restore': ('restore', '-s', '@{-1}', '--', 'a'), 'restore-patch': ('restore', '-ps@{-1}', '--', 'a'),
    'literal': ('checkout', '-f', '--', '-'), 'plus': ('checkout', '@{- +1}', '--', 'a'),
}


def previous_paths(r, case, mode):
    path, dash = previous_checkout(r, case)
    original = dash.stat()
    before = branch_state(r)
    yield step(*PREVIOUS_PATHS[mode], data=b'a\n' if mode == 'list' else b'y\ny\n')
    assert branch_state(r)[1:] == before[1:]
    if case == 'deleted' and mode == 'implicit':
        # Neither operand resolved as a tree, so both are paths from the index.
        assert dash.read_bytes() == b'dash\n' and path.read_bytes() == b'main version\n'
    elif mode == 'literal':
        assert dash.read_bytes() == b'dash\n' and path.read_bytes() == b'unsaved changes\n'
    else:
        assert os.path.samestat(original, dash.stat()) and dash.read_bytes() == b'unsaved dash\n'
        assert path.read_bytes() == (b'unsaved changes\n' if case == 'deleted' else b'first\n')


SOURCE_NAMES = {
    'branch': 'topic', 'silent': 'topic', 'tag': 'refs/tags/topic', 'marked': 'marked',
    'nested': 'nested', 'tree': 'tree', 'base': 'main...topic', 'blob': 'blob',
}


def named_source(r, command, case):
    patch_seed(r)
    source = SOURCE_NAMES[case]
    if case in ('branch', 'silent', 'tag', 'base'):
        r.setup('tag', 'topic')
    elif case == 'blob':
        r.setup('tag', 'blob', 'HEAD:a')
    elif case == 'tree':
        r.setup('tag', '-m', 'tree', 'tree', 'HEAD^{tree}')
    else:
        r.setup('tag', '-m', 'label', 'marked')
        if case == 'nested':
            r.setup('tag', '-m', 'outer', 'nested', 'marked')
    os.utime(r.write('a', b'branch version\n'), (1577880010,) * 2)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'second')
    r.setup('branch', 'topic')
    if case == 'silent':
        r.setup('config', 'core.warnAmbiguousRefs', 'false')
    path = r.write('a', b'unsaved changes\n')
    old = path.stat()
    args = {
        'checkout': ['checkout', '-f', source],
        'restore': ['restore', '-SW', '-s', source],
        'patch': ['restore', '-p', '-s', source],
        'checkout-patch': ['checkout', '-p', source],
    }[command]
    yield step(*args, '--', 'a', data=b'y\ny\n' if '-p' in args else b'')
    expected = b'branch version\n' if case in ('branch', 'silent') else b'first\n'
    if case == 'blob':
        assert os.path.samestat(old, path.stat()) and path.read_bytes() == b'unsaved changes\n'
    else:
        assert path.read_bytes() == expected
    staged = b'branch version\n' if case == 'blob' or '-p' in args else expected
    assert r.setup('show', ':a') == staged


def single_letter_branch(r, command, name):
    patch_seed(r)
    r.setup('branch', name)
    r.write('a', b'local changes\n')
    yield step(command, name)
    assert r.setup('symbolic-ref', '--short', 'HEAD').strip() == name.encode()
    assert (r.root/'a').read_bytes() == b'local changes\n'


def checkout_locked_tracking(r):
    seed(r)
    r.setup('remote', 'add', 'origin', 'nowhere')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    r.write('.git/config.lock', b'held')
    yield step('-c', 'core.configLockTimeout=0', 'checkout', '-b', 'local', 'origin/topic')
    yield step('symbolic-ref', 'HEAD')
    yield step('config', 'branch.local.remote')


def checkout_names(r):
    seed(r)
    r.setup('checkout', '-qb', 'other')
    r.setup('tag', 'main')
    yield step('checkout', '-b', '@{-1}')
    yield step('checkout', '-b', 'bad', 'a')
    yield step('checkout', 'main')
    yield step('symbolic-ref', 'HEAD')


def checkout_advice(r):
    seed(r)
    for remote in ('one', 'two'):
        r.setup('remote', 'add', remote, 'nowhere')
        r.setup('update-ref', f'refs/remotes/{remote}/topic', 'HEAD')
    yield step('checkout', 'topic')
    yield step('-c', 'advice.checkoutAmbiguousRemoteBranchName=false', 'switch', 'topic')
    yield step('switch', 'main^{commit}')
    yield step('symbolic-ref', 'HEAD')


def restore_smudge(r):
    conflict(r)
    r.write('a', b'resolved\n')
    r.setup('add', 'a')
    r.write('z', b'regular\n')
    r.setup('add', 'z')
    r.write('z', b'dirty\n')
    r.write('.git/info/attributes', b'a filter=expand\nz filter=expand\n')
    r.setup('config', 'filter.expand.required', 'true')
    r.setup('config', 'filter.expand.clean', 'cat')
    r.setup('config', 'filter.expand.smudge', 'echo %f >>.git/receipt; sed "s/^/expanded:/"')
    yield step('restore', '--conflict=diff3', 'a', 'z')
    assert (r.root / '.git/receipt').read_bytes() == b'a\nz\n'
    assert b'expanded:||||||| base' in (r.root / 'a').read_bytes()
    assert (r.root / 'z').read_bytes() == b'expanded:regular\n'
    assert r.setup('show', ':z') == b'regular\n'
    yield step('ls-files', '--stage', '--resolve-undo')


PATCH_CONFLICT = {
    'abbr-side': ('--ou --th -p', True),
    'abbr-style': ('--co diff3 --no-mer -p', True),
    'abbr-clear': ('--c=merge --no-con -p', True),
    'abbr-resume': ('--con=merge --no-m --me -p', False),
    'abbr-patch-value': ('--co -p --no-m -p', False),
    'abbr-dash-value': ('-p --co -- -2', False),
    'abbr-skip': ('--ignore-s -p', True),
    'abbr-merge': ('--m -p', False),
    'ours': ('-2p', True),
    'theirs': ('-p3', True),
    'quiet': ('-q2p', True),
    'sides': ('-23p', True),
    'late': ('a --theirs -p', True),
    'decline': ('--ours -p', False),
    'merge': ('-mp', False),
    'merge-late': ('-pm', False),
    'cancel': ('--merge --no-merge -p', True),
    'style': ('--conflict=diff3 -p', False),
    'style-value': ('--conflict diff3 -p', False),
    'style-clear': ('--conflict diff3 --no-conflict -p', True),
    'style-disable': ('--conflict=diff3 --no-merge -2p', True),
    'style-resume': ('--conflict=diff3 --no-merge -mp', False),
    'style-enable': ('--no-merge --conflict=merge -p', False),
    'style-explicit': ('-p --conflict=merge -m --no-conflict', False),
    'style-operand': ('--conflict -p --no-merge -p', False),
    'style-dash': ('-p --conflict -- -2', False),
    'incompatible': ('-2mp', False),
    'overlay': ('-p --overlay -m', False),
    'list': ('-p --ours --pathspec-from-file=list', False),
    'context': ('-p --ours -U1', True),
}
PATCH_CONFLICT_EXTRA = {
    'restore': {
        'work': ('-Wq3p', True),
        'staged': ('-S2p', False),
        'both': ('-SW3p', False),
        'source': ('-W2psHEAD', False),
        'clear-source': ('--theirs --source=HEAD --no-source -p', True),
        'ignore': ('-p --ignore-unmerged -m', False),
        'cancel-ignore': ('--ignore-unmerged --no-ignore-unmerged -p', True),
        'abbr-ignore': ('--ignore-u --no-ignore-un -p', True),
    },
    'checkout': {
        'quiet-first': ('-qp', True),
        'quiet-last': ('-pq', True),
        'tree': ('HEAD -3p', False),
        'force': ('-fp', False),
        'force-side': ('--force -2p', False),
        'force-merge': ('--merge -fp', False),
        'cancel-force': ('--force --no-force -p', True),
        'detach': ('-dp', False),
        'cancel-detach': ('-dp --no-detach', True),
    },
}


def patch_conflict(cmd, case, flags, accept):
    @pin_replaced
    def scenario(r):
        names = ('a', 'b', '-2p', '--ours')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        edits = {name: r.write(name, b'unsaved changes\n').stat() for name in names}
        r.write('list', b'b\n')
        index = r.root/'.git/index'
        before = index.read_bytes()
        head = r.setup('reflog', '--format=%H', 'HEAD')
        paths = [] if case == 'late' else ['--', 'a']
        yield step(cmd, *flags.split(), *paths, data=b'n\n' if case == 'decline' else b'y\ny\n')
        assert r.setup('reflog', '--format=%H', 'HEAD') == head
        assert not (r.root/'.git/index.lock').exists()
        if not accept and case != 'decline':
            assert index.read_bytes() == before
        for name, original in edits.items():
            path = r.root/name
            assert r.setup('show', ':' + name) == b'base\n'
            if name == 'a' and accept:
                assert path.read_bytes() == b'base\n'
            else:
                assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'
    return scenario


TREE_CONFLICTS = {
    'restore -ps HEAD': 'work-head', 'restore -ps prior': 'work-source',
    'restore -SWp': 'both-head', 'restore -SWps prior': 'both-source',
    'checkout -p HEAD': 'both-head', 'checkout -p prior': 'both-source',
    'restore -Sp': 'index-head', 'restore -Sps prior': 'index-source',
    'reset -p': 'index-head', 'reset -p prior': 'index-source',
}


def patch_resolution_structure(r, command, kind, create, case):
    binary = case in ('binary', 'short')
    original = b'pending\0bytes\n' if binary else b'' if case == 'empty' else b'pending resolution\n'
    a = r.write('a', original)
    a.chmod(0o755 if case == 'exec' else 0o644)
    b = r.write('b', b'second\n')
    os.utime(b, (1577880000,) * 2)
    r.setup('add', 'b')
    if create:
        r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.setup('tag', 'prior')
    ours = r.setup('hash-object', '-w', '--stdin', data=b'ours\n').strip()
    theirs = r.setup('rev-parse', ':b').strip()
    r.setup('update-index', '--force-remove', 'a')
    r.setup('update-index', '--index-info', data=b'100644 ' + ours + b' 2\ta\n100755 ' + theirs + b' 3\ta\n')
    stages = r.setup('ls-files', '-u')
    assert len(stages.splitlines()) == 2
    disk = original
    if case in ('wide', 'crlf'):
        attr = 'working-tree-encoding=UTF-16LE' if case == 'wide' else 'text eol=crlf'
        r.write('.git/info/attributes', f'a {attr}\n'.encode())
        disk = original.decode().encode('utf-16le') if case == 'wide' else original.replace(b'\n', b'\r\n')
        a.write_bytes(disk)
    if create:
        a.unlink()
    b.write_bytes(b'unsaved sibling\n')
    answers = {'skip': b'n\n', 'decline': b'y\nn\n'}.get(case, b'') + b'y\n' * 5
    flags = ['-c', 'core.abbrev=no'] if case == 'binary' else []
    # A binary addition in the displayed direction has no selectable hunk.
    skipped = binary and create == kind.endswith('source')
    accepted = not skipped and case not in ('skip', 'decline', 'short')
    with ExitStack() as held:
        held.enter_context(b.open('rb'))
        if not create:
            old = a.stat()
            held.enter_context(a.open('rb'))
        yield step(*flags, *command.split(), '--', 'a', 'b', data=answers)
        if create == accepted:
            assert a.read_bytes() == disk and bool(a.stat().st_mode & 0o100) == (case == 'exec')
            if not create:
                assert os.path.samestat(old, a.stat())
        else:
            assert not a.exists()
        assert b.read_bytes() == b'second\n' and r.setup('show', ':b') == b'second\n'
        if create and accepted and kind.startswith('both'):
            assert not r.setup('ls-files', '-u') and r.setup('show', ':a') == original
            assert r.setup('ls-files', '--resolve-undo') == stages
        else:
            assert r.setup('ls-files', '-u') == stages and not r.setup('ls-files', '--resolve-undo')
        yield step('ls-files', '--stage', '--resolve-undo', '-z')


def patch_resolution_mode(r, command, case):
    binary = case in ('binary', 'short', 'binary-decline')
    down = case == 'down'
    original = b'first\0binary\n' if binary else b'first\n'
    a = r.write('a', original)
    a.chmod(0o755 if down else 0o644)
    b = r.write('b', b'second\n')
    os.utime(b, (1577880000,) * 2)
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'base')
    r.setup('tag', 'prior')
    ours, theirs = (r.setup('rev-parse', ':' + name).strip() for name in ('a', 'b'))
    r.setup('update-index', '--force-remove', 'a')
    r.setup('update-index', '--index-info', data=b'100644 ' + ours + b' 2\ta\n100755 ' + theirs + b' 3\ta\n')
    stages = r.setup('ls-files', '-u')
    assert len(stages.splitlines()) == 2
    pending = b'pending\0binary\n' if binary else b'pending resolution\n'
    if case == 'mode':
        pending = original
    if case in ('wide', 'crlf', 'smudge'):
        attr = {'wide': 'working-tree-encoding=UTF-16LE', 'crlf': 'text eol=crlf', 'smudge': 'filter=view'}[case]
        r.write('.git/info/attributes', f'a {attr}\n'.encode())
        if case == 'wide':
            pending, original = (s.decode().encode('utf-16le') for s in (pending, original))
        elif case == 'crlf':
            pending, original = (s.replace(b'\n', b'\r\n') for s in (pending, original))
        else:
            r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; sed "s/^/view:/"')
            original = b'view:' + original
    a.write_bytes(pending)
    a.chmod(0o644 if down else 0o755)
    b.write_bytes(b'unsaved sibling\n')
    before = a.stat()
    answers = {'text': b'n\ny\n', 'chmod': b'y\nn\n', 'reject': b'n\nn\n',
               'decline': b'y\ny\nn\n', 'binary-decline': b'y\nn\n'}.get(case, b'')
    flags = ['-c', 'core.abbrev=no'] if binary and case != 'short' else []
    with a.open('rb'), b.open('rb'):
        yield step(*flags, *command.split(), '--', 'a', 'b', data=answers + b'y\n' * 5)
        assert r.setup('ls-files', '-u') == stages and not r.setup('ls-files', '--resolve-undo')
        assert not (r.root/'.git/index.lock').exists()
        keep = case in ('reject', 'short', 'decline', 'binary-decline')
        assert a.read_bytes() == (pending if keep or case == 'chmod' else original)
        executable = not down if keep or case == 'text' else down
        assert bool(a.stat().st_mode & 0o100) == executable
        if keep:
            assert os.path.samestat(before, a.stat())
        if case == 'smudge':
            assert (r.root/'.git/calls').read_bytes() == b'a\n'
        assert b.read_bytes() == b'second\n' and r.setup('show', ':b') == b'second\n'
        yield step('ls-files', '-u', '-z')


def patch_tree_conflict(r, command, kind, case):
    a = r.write('a', b'first\n')
    b = r.write('b', b'second\n')
    os.utime(b, (1577880000,) * 2)
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'prior')
    ours, theirs = (r.setup('rev-parse', ':' + name).strip() for name in ['a', 'b'])
    r.setup('update-index', '--force-remove', 'a')
    r.setup('update-index', '--index-info', data=b'100644 ' + ours + b' 2\ta\n100644 ' + theirs + b' 3\ta\n')
    stages = r.setup('ls-files', '-u')
    assert len(stages.splitlines()) == 2
    pending = b'first\n' if case == 'same' else b'pending resolution\n'
    a.write_bytes(pending)
    original = a.stat()
    index_only = kind.startswith('index')
    if index_only:
        b.write_bytes(b'staged sibling\n')
        os.utime(b, (1577880010,) * 2)
        r.setup('add', 'b')
    b.write_bytes(b'unsaved sibling\n')
    sibling = b.stat()
    paths = {'only': ['a'], 'outside': ['b'], 'missing': ['absent']}.get(case, ['a', 'b'])
    # Combined checkout also asks about a worktree-only fallback for the dirty sibling.
    answers = {'first': b'y\nn\n', 'second': b'n\ny\ny\n', 'quit': b'q\n'}.get(case, b'y\ny\ny\ny\n')
    with a.open('rb'), b.open('rb'):
        yield step(*command.split(), '--', *paths, data=answers)
        assert r.setup('ls-files', '-u') == stages and not r.setup('ls-files', '--resolve-undo')
        assert not (r.root/'.git/index.lock').exists()
        take_a = not index_only and (case in ('only', 'both') or case == 'first' and kind.startswith('work'))
        assert a.read_bytes() == (b'first\n' if take_a else pending)
        if not take_a:
            assert os.path.samestat(original, a.stat())
        take_b = case in ('outside', 'both', 'same') or case == ('first' if index_only else 'second')
        assert r.setup('show', ':b') == (b'staged sibling\n' if index_only and not take_b else b'second\n')
        if index_only or not take_b:
            assert os.path.samestat(sibling, b.stat()) and b.read_bytes() == b'unsaved sibling\n'
        else:
            assert b.read_bytes() == b'second\n'


def patch_unmerged(r, cmd, case):
    conflict(r)
    resolution = r.write('a', b'pending resolution\n')
    original = resolution.stat()
    sibling = r.write('b', b'base\n')
    os.utime(sibling, (1577880000,) * 2)
    r.setup('add', 'b')
    sibling.write_bytes(b'unsaved changes\n')
    stages = r.setup('ls-files', '-u')
    assert len(stages.splitlines()) == 3
    paths = {'only': ['a'], 'outside': ['b'], 'clean': ['missing']}.get(case, ['a', 'b'])
    flags = ['-q3p'] if cmd == 'checkout' else ['-W2p']
    if case == 'manual':
        flags.append('--no-auto-advance')
    answers = b'n\n' if case == 'decline' else b'y\nq\n'
    with resolution.open('rb'), sibling.open('rb'):
        yield step(cmd, *flags, '--', *paths, data=answers)
        assert r.setup('ls-files', '-u') == stages and not (r.root/'.git/index.lock').exists()
        assert os.path.samestat(original, resolution.stat()) and resolution.read_bytes() == b'pending resolution\n'
        restored = case in ('mixed', 'outside', 'manual')
        assert sibling.read_bytes() == (b'base\n' if restored else b'unsaved changes\n')
        assert r.setup('show', ':b') == b'base\n'


def branch_options(cmd):
    create = 'b' if cmd == 'checkout' else 'c'
    replace = create.upper()
    implicit = 'base' if cmd == 'checkout' else 'local'
    cases = {
        'attached': (f'-{create}new', 'new', 'local'),
        'explicit': (f'-{create}new HEAD', 'new', 'local'),
        'quiet': (f'-q{create}new', 'new', 'local'),
        'loud': (f'-q{create}new --no-quiet', 'new', 'local'),
        'force-name': (f'-{create}f', 'f', 'local'),
        'patch-name': (f'-{create}p', 'p', 'local'),
        'cluster-name': (f'-{create}qfd', 'qfd', 'local'),
        'force-implicit': (f'-f{create}new', 'new', implicit),
        'late-force': (f'-{create}new -f', 'new', implicit),
        'force-explicit': (f'-f{create}new HEAD', 'new', 'base'),
        'force-target': (f'-qf{create}new topic', 'new', 'target'),
        'detached-value': (f'-fq{create} new topic', 'new', 'target'),
        'cancel-force': (f'-f{create}new --no-force topic', 'main', 'local'),
        'dirty-target': (f'-{create}new topic', 'main', 'local'),
        'existing': (f'-{create}existing', 'main', 'local'),
        'replace': (f'-{replace}existing', 'existing', 'local'),
        'force-replace': (f'-f{replace}existing', 'existing', implicit),
        'replace-target': (f'-qf{replace}existing topic', 'existing', 'target'),
        'replace-new': (f'-f{replace}new topic', 'new', 'target'),
        'repeat': (f'-{create}first -{create}new', 'new', 'local'),
        'repeat-replace': (f'-{replace}first -{replace}new', 'new', 'local'),
        'mixed': (f'-{create}first -{replace}existing', 'main', 'local'),
        'mixed-reverse': (f'-{replace}existing -{create}new', 'main', 'local'),
        'mixed-orphan': (f'--orphan born -{create}new', 'main', 'local'),
        'detach': (f'-qd{create}new', 'main', 'local'),
        'cancel-detach': (f'-d{create}new --no-detach', 'new', 'local'),
        'merge': (f'-m{create}new', 'new', 'local'),
        'force-merge': (f'-mf{create}new', 'main', 'local'),
        'tracking': (f'-{create}new -tdirect main', 'new', 'local'),
        'track-tail': (f'-t{create}new main', 'main', 'local'),
        'invalid': (f'-{create}-bad', 'main', 'local'),
        'missing': (f'-q{create}', 'main', 'local'),
        'missing-late': (f'-{create}new -{create}', 'main', 'local'),
        'terminator': (f'-{create}new --', 'new', 'local'),
        'detach-force': ('-qdf topic', None, 'target'),
        'force-quiet': ('-qqf topic', 'topic', 'target'),
        'quiet-detach': ('-dq HEAD', None, 'local'),
    }
    if cmd == 'checkout':
        cases.update({'log': ('-qlbnew', 'new', 'local'), 'force-log': ('-flbnew topic', 'new', 'target')})
    else:
        cases.update({'long-repeat': ('--create=first -cnew', 'new', 'local'),
                      'cancel-discard': ('--discard-changes --no-discard-changes topic', 'main', 'local'),
                      'keep-force': ('-fcnew --no-discard-changes topic', 'new', 'target')})
    return cases


def checkout_orphan_edits(flags, branch):
    def scenario(r):
        patch_seed(r)
        path = r.write('a', b'unsaved changes\n')
        original = path.stat()
        refs = r.setup('show-ref')
        yield step('checkout', *flags.split())
        assert r.setup('symbolic-ref', 'HEAD') == f'refs/heads/{branch}\n'.encode()
        assert r.setup('show-ref') == refs and r.setup('show', ':a') == b'first\n'
        assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'
        assert not (r.root/'.git/index.lock').exists()
    return scenario


def creation_options(cmd):
    create = 'b' if cmd == 'checkout' else 'c'
    replace = create.upper()
    cases = {
        'cancel-orphan': ('--orphan born --no-orphan topic', 'main', 'local'),
        'cancel-short': ('--or born --no-or topic', 'main', 'local'),
        'cancel-force': ('--or=born --no-or -f topic', 'topic', 'target'),
        'cancel-detach': ('--or born --no-or -df topic', None, 'target'),
        'cancel-both': ('--or born --no-or -f --no-force topic', 'main', 'local'),
        'cancel-track': ('--or born --no-or --no-track -f topic', 'main', 'local'),
        'mixed-create': (f'--or born -{create}new --no-orphan HEAD', 'new', 'local'),
        'mixed-reverse': (f'-{create}new --orphan born --no-or HEAD', 'new', 'local'),
        'mixed-replace': (f'-{replace}existing --or born --no-orphan HEAD', 'existing', 'local'),
        'mixed-valid': (f'--or born --no-or -{create}new HEAD', 'new', 'local'),
        'mixed-invalid': (f'--or born -{create}new', 'main', 'local'),
        'mixed-again': (f'--or born --no-or -{create}new --or next', 'main', 'local'),
        'repeated': (f'--or born --no-or --no-or -{create}new', 'new', 'local'),
        'orphan-track': ('--or born --track', 'main', 'local'),
        'orphan-detach': ('--or born --detach', 'main', 'local'),
        'orphan-missing': ('--or', 'main', 'local'),
        'orphan-neg-value': ('--no-or=bad -f topic', 'main', 'local'),
    }
    if cmd == 'switch':
        cases.update({
            'attached': ('--cr=new', 'new', 'local'),
            'separate': ('--cre new HEAD', 'new', 'local'),
            'implicit': ('--cr=new -f', 'new', 'local'),
            'explicit': ('--cr=new -f HEAD', 'new', 'base'),
            'blocked': ('--cr new topic', 'main', 'local'),
            'forced': ('--cr new -f topic', 'new', 'target'),
            'replace': ('--force-c=existing', 'existing', 'local'),
            'replace-explicit': ('--force-c existing HEAD', 'existing', 'local'),
            'replace-forced': ('--force-c existing -f topic', 'existing', 'target'),
            'cancel-create': ('-cfirst --no-create -Cexisting HEAD', 'existing', 'local'),
            'cancel-replace': ('-Cexisting --no-force-create -cnew HEAD', 'new', 'local'),
            'keep-create': ('-cnew -Cexisting --no-force-c HEAD', 'new', 'local'),
            'keep-replace': ('-cfirst -Cexisting --no-cr HEAD', 'existing', 'local'),
            'clear-all': ('-cfirst -Cexisting --no-cr --no-force-c topic', 'main', 'local'),
            'late-clear': ('--force-c existing --no-force-c -f topic', 'topic', 'target'),
            'early-clear': ('-fcfirst --no-cr topic', 'topic', 'target'),
            'create-repeat': ('--cr first --cre=new HEAD', 'new', 'local'),
            'create-repeat-short': ('--cr first -cnew HEAD', 'new', 'local'),
            'create-again': ('--cr=first --no-cr --cr=new HEAD', 'new', 'local'),
            'mixed': ('--cr=new --force-c=existing HEAD', 'main', 'local'),
            'mixed-clear': ('--cr=new --force-c=existing --no-cr HEAD', 'existing', 'local'),
            'mixed-clear-force': ('--cr=new --force-c=existing --no-force-c HEAD', 'new', 'local'),
            'no-name': ('--cr new --no-cr', 'main', 'local'),
            'create-missing': ('--cre', 'main', 'local'),
            'replace-missing': ('--force-cr', 'main', 'local'),
            'create-neg-value': ('--no-cr=new -f topic', 'main', 'local'),
            'replace-neg-value': ('--no-force-c=existing -f topic', 'main', 'local'),
            'detach-value': ('--de=bad -f topic', 'main', 'local'),
            'discard-value': ('--no-di=bad -f topic', 'main', 'local'),
            'detach-create': ('--de --cr new', 'main', 'local'),
            'detach-canceled': ('--de -cnew --no-de HEAD', 'new', 'local'),
            'discard': ('--di topic', 'topic', 'target'),
            'discard-detach': ('--dis --de topic', None, 'target'),
            'discard-cancel': ('--dis --no-di topic', 'main', 'local'),
            'discard-not-force': ('--dis --no-force topic', 'topic', 'target'),
            'discard-not-replace': ('--di -Cexisting --no-force-create topic', 'topic', 'target'),
            'discard-create': ('--di --cr=new topic', 'new', 'target'),
            'discard-merge': ('--di -m topic', 'main', 'local'),
            'discard-attach': ('--di --de --no-de topic', 'topic', 'target'),
            'detach-blocked': ('--di --de --no-di topic', 'main', 'local'),
            'orphan-start': ('--or born topic', 'main', 'local'),
            'orphan-blocked': ('--or=born', 'main', 'local'),
        })
    return cases


def branch_cluster(cmd, flags, branch, expected):
    @pin_replaced
    def scenario(r):
        patch_seed(r)
        r.setup('switch', '-qc', 'topic')
        r.write('a', b'target branch\n')
        r.setup('commit', '-qam', 'topic')
        r.setup('branch', 'existing')
        r.setup('switch', '-q', 'main')
        path = r.write('a', b'unsaved edits\n')
        original = path.stat()
        branches = r.setup('for-each-ref', '--format=%(refname):%(objectname)', 'refs/heads')
        log = r.setup('reflog', '--format=%H:%gs', 'HEAD')
        index = r.root/'.git/index'
        before = index.read_bytes()
        yield step(cmd, *flags.split())
        assert not (r.root/'.git/index.lock').exists()
        assert r.setup('branch', '--show-current') == (b'' if branch is None else branch.encode() + b'\n')
        assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'topic' if expected == 'target' else 'main')
        assert r.setup('show', ':a') == (b'target branch\n' if expected == 'target' else b'first\n')
        if expected == 'local':
            assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved edits\n'
        else:
            assert path.read_bytes() == (b'target branch\n' if expected == 'target' else b'first\n')
        if branch == 'main':
            assert r.setup('for-each-ref', '--format=%(refname):%(objectname)', 'refs/heads') == branches
            assert r.setup('reflog', '--format=%H:%gs', 'HEAD') == log and index.read_bytes() == before
        assert not r.setup('for-each-ref', 'refs/heads/first')
    return scenario


BRANCH_TRACKING = {
    'disabled': '-f --no-track topic',
    'inherit': '--track=inherit -f topic',
    'current': '-f --no-track main',
    'qualified': '--track -f refs/heads/topic',
    'qualified-disabled': '--no-track -f refs/heads/topic',
    'cluster': '-ftinherit topic',
    'direct': '-ftdirect topic',
    'missing': '-ft',
    'bad-mode': '-ftq topic',
    'empty-mode': '--track= -f topic',
    'detached': '-dft team/feature',
    'detached-disabled': '--no-track --detach -f team/feature',
    'create': '-ft team/feature',
    'create-disabled': '--no-track -f team/feature',
}


def branch_tracking(cmd, case, flags):
    @pin_replaced
    def scenario(r):
        patch_seed(r)
        r.setup('branch', 'topic')
        r.setup('branch', 'team/feature')
        r.write('a', b'second version\n')
        r.write('b', b'tracked addition\n')
        r.setup('add', 'a', 'b')
        r.setup('commit', '-qm', 'second')
        original = {name: r.write(name, b'private changes\n').stat() for name in ('a', 'b')}
        before = branch_state(r)
        with (r.root/'b').open('rb'):
            yield step(cmd, *flags.split())
            if case.startswith('create'):
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/feature\n'
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'team/feature')
                assert (r.root/'a').read_bytes() == b'first\n' and not (r.root/'b').exists()
                upstream = r.setup('for-each-ref', '--format=%(upstream)', 'refs/heads/feature')
                assert upstream == (b'refs/heads/team/feature\n' if case == 'create' else b'\n')
            else:
                assert branch_state(r) == before
                for name, old in original.items():
                    path = r.root/name
                    assert os.path.samestat(old, path.stat()) and path.read_bytes() == b'private changes\n'
            assert not (r.root/'.git/index.lock').exists()
    return scenario


def branch_toggle(r, cmd, case):
    seed(r)
    r.setup('switch', '-qc', 'other')
    r.write('a', b'other branch\n')
    r.setup('commit', '-qam', 'other')
    r.setup('switch', '-q', 'main')
    path = r.write('a', b'unsaved changes\n')
    original = path.stat()
    flags = {'cancel': ['-qf', '--no-force'], 'resume': ['--force', '--no-force', '-f'],
             'attach': ['-d', '--no-detach', '-f'], 'detach': ['--no-detach', '-d', '-f'],
             'discard': ['--discard-changes', '--force', '--no-force']}[case]
    with path.open('rb'):
        yield step(cmd, *flags, 'other')
        if case == 'cancel':
            assert os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved changes\n'
            assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        else:
            assert path.read_bytes() == b'other branch\n'
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'other')
            assert r.setup('branch', '--show-current') == (b'' if case == 'detach' else b'other\n')


def conflict_options(r, cmd, case):
    conflict(r)
    args, expected = {
        'abbr-side': (['--th', '--ou'], 'ours'),
        'abbr-theirs': (['--our', '--the'], 'theirs'),
        'abbr-merge': (['--m'], 'merge'),
        'abbr-style': (['--c=diff3'], 'diff3'),
        'abbr-resume': (['--co', 'diff3', '--no-m', '--me'], 'diff3'),
        'abbr-cancel': (['--con=diff3', '--no-mer'], 'reject'),
        'abbr-clear': (['--conf', 'diff3', '-m', '--no-co'], 'merge'),
        'abbr-incompatible': (['--ou', '--m'], 'reject'),
        'abbr-style-side': (['--co', 'diff3', '--no-m', '--th'], 'theirs'),
        'abbr-patch-value': (['--con', '-p'], 'reject'),
        'abbr-dash-value': (['--co', '--'], 'reject'),
        'abbr-invalid': (['--co=bad'], 'reject'),
        'abbr-empty': (['--co='], 'reject'),
        'abbr-extra': (['--m=bad'], 'reject'),
        'abbr-neg-value': (['--no-c=x'], 'reject'),
        'abbr-side-value': (['--the=bad'], 'reject'),
        'abbr-ignore-side': (['--ignore-u', '--our'], 'ours'),
        'abbr-cancel-ignore': (['--ignore-un', '--no-ignore-u'], 'reject'),
        'abbr-t': (['--t'], 'theirs'),
        'abbr-late': (['a', '--co', 'diff3', '--no-me', '--th'], 'theirs'),
        'last': (['--theirs', '--ours'], 'ours'),
        'repeat': (['--ours', '--ours'], 'ours'),
        'cluster': (['-23'], 'theirs'),
        'reverse': (['-32'], 'ours'),
        'quiet': (['-q3'], 'theirs'),
        'implicit': (['-2q'], 'ours'),
        'merge': (['-qm'], 'merge'),
        'resume': (['--conflict=diff3', '--no-merge', '-m'], 'diff3'),
        'detached': (['--conflict', 'diff3', '--no-merge', '-mq'], 'diff3'),
        'override': (['--no-merge', '--conflict=diff3'], 'diff3'),
        'cancel': (['--conflict=diff3', '--no-merge'], 'reject'),
        'cancel-style': (['--no-merge', '--conflict=diff3', '--no-conflict'], 'reject'),
        'explicit': (['--conflict=diff3', '-m', '--no-conflict'], 'merge'),
        'side': (['--conflict=diff3', '-2', '--no-merge'], 'ours'),
        'incompatible': (['--merge', '-3'], 'reject'),
        'style-side': (['--ours', '--conflict=diff3'], 'reject'),
        'ignore-side': (['--ignore-unmerged', '--ours'], 'ours'),
        'ignore-quiet': (['--ignore-unmerged', '-q2'], 'ours'),
        'cancel-ignore': (['--ignore-unmerged', '--no-ignore-unmerged'], 'reject'),
        'work': (['--no-staged', '-Wq2'], 'ours'),
        'work-merge': (['-mW'], 'merge'),
        'staged': (['-S2'], 'reject'),
        'staged-merge': (['-SWm'], 'reject'),
        'tree': (['-sHEAD', '--theirs'], 'reject'),
        'tree-merge': (['--source=HEAD', '--merge'], 'reject'),
    }[case]
    a = r.write('a', b'unsaved resolution\n')
    original = a.stat()
    index = r.root/'.git/index'
    before = index.read_bytes()
    stages = r.setup('ls-files', '-u')
    head = r.setup('reflog', '--format=%H', 'HEAD')
    with a.open('rb'):
        suffix = [] if case == 'abbr-late' else ['a'] if case == 'implicit' else ['--', 'a']
        yield step(cmd, *args, *suffix)
        assert r.setup('reflog', '--format=%H', 'HEAD') == head
        assert r.setup('ls-files', '-u') == stages and not (r.root/'.git/index.lock').exists()
        if expected == 'reject':
            assert index.read_bytes() == before
            assert os.path.samestat(original, a.stat()) and a.read_bytes() == b'unsaved resolution\n'
        elif expected in ('ours', 'theirs'):
            assert a.read_bytes() == expected.encode()
        else:
            assert b'<<<<<<<' in a.read_bytes() and b'>>>>>>>' in a.read_bytes()
            assert (b'||||||| base' in a.read_bytes()) == (expected == 'diff3')


def branch_merge_options(r, cmd, case):
    seed(r)
    r.setup('switch', '-qc', 'other')
    r.write('a', b'other branch\n')
    r.setup('commit', '-qam', 'other')
    r.setup('switch', '-q', 'main')
    a = r.write('a', b'unsaved changes\n')
    original = a.stat()
    flags = {
        'abbr-resume': ['--co=diff3', '--no-mer', '--m'],
        'abbr-override': ['--no-m', '--con', 'diff3'],
        'abbr-cancel': ['--conf=diff3', '--no-m'],
        'abbr-clear': ['--co', 'diff3', '--me', '--no-co'],
        'resume': ['--conflict=diff3', '--no-merge', '-m'],
        'override': ['--no-merge', '--conflict=diff3'],
        'cancel': ['--conflict=diff3', '--no-merge'],
        'clear': ['--conflict=diff3', '--no-merge', '-m', '--no-conflict'],
    }[case]
    with a.open('rb'):
        yield step(cmd, *flags, 'other')
        if case in ('cancel', 'abbr-cancel'):
            assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            assert os.path.samestat(original, a.stat()) and a.read_bytes() == b'unsaved changes\n'
            assert not r.setup('ls-files', '-u')
        else:
            assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/other\n'
            assert r.setup('ls-files', '-u') and b'<<<<<<<' in a.read_bytes()
            assert (b'||||||| main' in a.read_bytes()) == (case not in ('clear', 'abbr-clear'))
    yield step('stash', 'list')


def restore_recreate(r):
    conflict(r)
    r.write('a', b'mistake')
    r.setup('add', 'a')
    yield step('restore', '--worktree', '--merge', 'a')
    yield step('ls-files', '--stage', '--resolve-undo')
    yield step('restore', '--conflict=diff3', 'a')
    assert b'||||||| base' in (r.root / 'a').read_bytes()


def restore_resolution_links(r):
    conflict(r)
    r.write('a', b'staged resolution\n')
    r.write('other', b'tracked\n')
    r.setup('add', 'a', 'other')
    assert r.setup('ls-files', '--resolve-undo')
    r.write('a', b'local resolution\n')
    (r.root / 'other').unlink()
    os.link(r.root / 'a', r.root / 'other')
    os.link(r.root / 'a', r.root / 'outside')
    yield step('restore', '--conflict=diff3', '--', 'a', 'other')
    assert b'||||||| base' in (r.root / 'a').read_bytes()
    assert (r.root / 'outside').read_bytes() == b'local resolution\n'
    assert (r.root / 'other').read_bytes() == b'tracked\n'
    yield step('ls-files', '--stage', '--resolve-undo')


def checkout_resolution_driver(r):
    conflict(r)
    r.write('.gitattributes', b'a merge=custom\n')
    r.setup('config', 'merge.custom.driver', 'echo called >>.git/calls; echo resolved >%A')
    (r.root / 'a').unlink()
    (r.root / 'a').symlink_to('outside')
    r.write('outside', b'unrelated\n')
    yield step('checkout', '-m', '--', 'a')
    assert (r.root / 'a').read_bytes() == b'resolved\n' and not (r.root / 'a').is_symlink()
    assert (r.root / 'outside').read_bytes() == b'unrelated\n'
    assert (r.root / '.git/calls').read_bytes() == b'called\n'
    yield step('ls-files', '--stage', '--resolve-undo')


def restore_mixed_links(r):
    seed(r)
    (r.root / 'link').symlink_to('missing-target')
    r.setup('add', 'link')
    (r.root / 'link').unlink()
    r.write('link', b'unsaved replacement\n')
    (r.root / 'a').unlink()
    (r.root / 'a').symlink_to('link')
    yield step('restore', '--', 'a', 'link')
    assert (r.root / 'a').is_file() and not (r.root / 'a').is_symlink()
    assert os.readlink(r.root / 'link') == 'missing-target'


def restore_ignore(r):
    conflict(r)
    r.write('other', b'staged')
    r.setup('add', 'other')
    r.write('other', b'dirty')
    r.write('a', b'local')
    yield step('restore', '--ignore-unmerged', '.')
    assert (r.root / 'other').read_bytes() == b'staged'
    assert (r.root / 'a').read_bytes() == b'local'
    yield step('restore', '--quiet', '--ignore-unmerged', 'a')
    yield step('ls-files', '-u')


def checkout_track_paths(r):
    seed(r)
    r.write('a', b'local')
    yield step('checkout', '--track', '-b', 'topic', 'main', 'a')
    assert (r.root / 'a').read_bytes() == b'local'
    yield step('branch', '-vv')


def checkout_local_upstream(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    r.setup('config', 'branch.topic.remote', '.')
    r.setup('config', 'branch.topic.merge', 'main')
    yield step('checkout', 'topic')
    yield step('status', '-sb')
    yield step('branch', '-vv')


def restore_incompatible(r):
    seed(r)
    r.write('a', b'local\n')
    yield step('restore', '--staged', '--ours', '.')
    yield step('restore', '--source=HEAD', '--merge', '.')
    yield step('restore', '--staged', '--worktree', '--conflict=diff3', '.')
    assert (r.root / 'a').read_bytes() == b'local\n'


def checkout_base(r):
    seed(r)
    yield step('checkout', '-b', 'topic', 'main...')
    yield step('symbolic-ref', 'HEAD')


def orphan(r):
    seed(r)
    yield step('checkout', '--orphan', 'invalid', '-t', 'main')
    yield step('switch', '--orphan', 'clean')
    yield step('symbolic-ref', 'HEAD')
    yield step('switch', '-q', 'main')
    yield step('checkout', '--orphan', 'keep')
    yield step('symbolic-ref', 'HEAD')


def checkout_tag(r):
    seed(r)
    r.setup('tag', '-am', 'tag', 'v')
    yield step('checkout', '-q', 'v')
    yield step('symbolic-ref', '-q', 'HEAD')


def no_create_log(r):
    seed(r)
    yield step('update-ref', '--no-create-reflog', 'refs/foo', 'HEAD')


def monitor(r):
    seed(r)
    # Without a protocol-v2 response Git falls back to a wall-clock token.
    r.write('.git/test-hook', b"#!/bin/sh\nprintf 'fixture-token\\000/\\000'\n").chmod(0o755)
    r.setup('config', 'core.fsmonitor', '.git/test-hook')
    yield step('restore', '-S', 'a')


def restore_monitor_delta(r):
    for name in ('a', 'b', 'c'):
        os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked')
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    hook = r.write('.git/test-hook', b"#!/bin/sh\nprintf 'before\\000'\n")
    hook.chmod(0o755)
    r.setup('config', 'core.fsmonitor', '.git/test-hook')
    r.setup('update-index', '--fsmonitor')
    r.setup('update-index', '--fsmonitor-valid', 'a', 'b', 'c')
    hook.write_bytes(b"#!/bin/sh\nprintf 'after\\000b\\000'\n")
    yield step('restore', '--staged', 'a')
    yield step('ls-files', '-f')
    assert (r.root/'a').read_bytes() == b'staged\n'
    assert r.setup('show', ':a') == b'tracked\n'


def checkout_special(r):
    seed(r)
    r.setup('update-index', '--skip-worktree', 'a')
    yield step('checkout', '-f', 'HEAD')


def checkout_unresolved(r):
    conflict(r)
    r.setup('branch', 'topic')
    r.write('a', b'local')
    yield step('checkout', '-q', 'topic')
    yield step('switch', 'topic')
    yield step('ls-files', '-u')
    assert (r.root / 'a').read_bytes() == b'local'


def switch_merging(r):
    staged_resolution(r)
    r.write('.git/MERGE_HEAD', r.setup('rev-parse', 'HEAD'))
    yield step('switch', 'topic')
    yield step('reset', '--soft', 'HEAD')
    yield step('reset', '--keep', 'HEAD')
    assert (r.root / '.git/MERGE_HEAD').exists()


def reset_copied_stat(r):
    seed(r)
    r.setup('branch', 'topic')
    r.write('a', b'main\n')
    r.write('other', b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'main')
    # A copied worktree has clean bytes under new inodes and stale cached stats.
    for name in ('a', 'other'):
        path = r.root / name
        r.write('copy', path.read_bytes()).replace(path)
        os.utime(path, (1700000000,) * 2)
    yield step('reset', '--hard')
    yield step('diff-files', '--name-only')
    yield step('checkout-index', '--all')
    yield step('reset', '--merge', 'topic')
    assert (r.root / 'a').read_bytes() == b'first\n' and not (r.root / 'other').exists()


def reset_directory_obstruction(r):
    seed(r)
    r.setup('switch', '-qc', 'work')
    r.write('a', b'changed\n')
    r.write('z', b'incoming\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'work')
    r.setup('switch', '-q', 'main')
    child = r.write('z/keep', b'precious\n')
    for mode in ('--merge', '--keep'):
        yield step('reset', mode, 'work')
        assert child.read_bytes() == b'precious\n' and (r.root / 'a').read_bytes() == b'first\n'
    oid = r.setup('rev-parse', 'work:z').strip()
    r.setup('update-index', '--index-info', data=b'100644 ' + oid + b' 3\tz\n')
    yield step('reset', '--merge', 'work')
    assert child.read_bytes() == b'precious\n' and r.setup('ls-files', '-u', 'z')
    assert (r.root / 'a').read_bytes() == b'first\n'


def reset_displaced_aliases(r):
    seed(r)
    r.write('b', b'second\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'second')
    (r.root / 'a').unlink()
    b = r.write('b', b'private\n')
    child = r.root / 'a/sub'
    child.mkdir(parents=True)
    os.link(b, child / 'linked')
    os.link(b, r.root / 'outside')
    (child / 'link').symlink_to('../../outside')
    yield step('reset', '--hard', 'HEAD^')
    assert (r.root / 'a').read_bytes() == b'first\n' and not b.exists()
    outside = r.root / 'outside'
    assert outside.read_bytes() == b'private\n' and outside.stat().st_nlink == 1
    assert not list((r.root / '.git').glob('.fori-stage-*'))


def reset_summary(r):
    seed(r)
    r.setup('-c', 'i18n.commitEncoding=ISO-8859-1', 'commit', '-q', '--allow-empty', '-F', '-',
            data=b'caf\xe9\ncontinued\n\nbody\n')
    yield step('reset', '--hard')
    yield step('-c', 'i18n.logOutputEncoding=ISO-8859-1', 'reset', '--hard')
    r.setup('commit', '--allow-empty', '--allow-empty-message', '-qm', '')
    yield step('reset', '--hard')


def reset_keep_staged(r):
    branches(r)
    r.write('a', b'staged')
    r.setup('add', 'a')
    yield step('reset', '--keep', 'topic')
    assert (r.root / 'a').read_bytes() == b'staged'


def clean_refusals(r):
    seed(r)
    r.write('local', b'keep')
    yield step('clean')
    yield step('clean', '-f', '-x', '-X')
    assert (r.root / 'local').read_bytes() == b'keep'


def checkout_unmerged(r):
    conflict(r)
    yield step('checkout', '-f', 'HEAD')


def stash_locked(r):
    seed(r)
    r.write('a', b'dirty\n')
    r.write('untracked', b'local\n')
    r.write('.git/index.lock', b'held')
    yield step('stash', 'push', '-u')
    yield step('stash', 'create')
    assert not r.setup('stash', 'list')


def stash_refresh(r):
    seed(r)
    os.utime(r.root / 'a', (1577880000, 1577880000))
    r.setup('read-tree', 'HEAD')
    yield step('stash', 'push', '-u', '-m', 'save48')
    assert b'size: 6' in r.setup('ls-files', '--debug', 'a')
    r.write('b', b'second\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'two')
    r.setup('read-tree', 'HEAD')
    yield step('stash', 'push', '--', 'b')
    assert b'size: 6' in r.setup('ls-files', '--debug', 'a')
    r.setup('read-tree', 'HEAD')
    yield step('stash', 'create')


def stash_dirty_refresh(r):
    seed(r)
    r.write('b', b'second\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'two')
    for args in [['--', 'b'], ['-u', '--', 'u'], ['--staged', '-k'], [], ['-k']]:
        r.setup('reset', '--hard', '-q')
        r.setup('read-tree', 'HEAD')
        os.utime(r.root / 'a', (1577880000, 1577880000))
        r.write('b', b'new\n')
        r.setup('add', 'b')
        r.write('u', b'untracked\n')
        yield step('stash', 'push', *args)
        assert b'mtime: 1577880000:0' in r.setup('ls-files', '--debug', 'a')


def stash_empty_index(r):
    seed(r)
    r.setup('rm', '-q', 'a')
    yield step('stash', 'push', '--keep-index')


def post_checkout(r):
    branches(r)
    hook = r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho "$@" >> seen\n')
    hook.chmod(0o755)
    yield step('switch', '-q', 'topic')
    yield step('restore', '--staged', 'a')
    yield step('checkout', '--', 'a')
    hook.write_bytes(b'#!/bin/sh\necho "$@" >> seen\nexit 13\n')
    yield step('checkout', '-q', 'main')


def stash_patch_scope(r):
    seed(r)
    # Keep the original stat outside the one-second racy-index window on both sides.
    os.utime(r.root / 'a', (1577880000, 1577880000))
    r.setup('update-index', '--refresh')
    r.write('outside', b'staged\n')
    r.setup('add', 'outside')
    r.write('a', b'local\n')
    yield step('stash', '--patch', 'a', data=b'y\n')
    assert r.setup('ls-tree', 'refs/stash', 'outside') == b''
    assert r.setup('show', 'refs/stash^2:outside') == b'staged\n'
    assert (r.root / 'outside').read_bytes() == b'staged\n'


def stash_intent(r):
    seed(r)
    r.write('new', b'local\n')
    r.setup('add', '-N', 'new')
    yield step('stash')
    assert (r.root / 'new').read_bytes() == b'local\n'
    yield step('stash', 'list')


def stash_legacy(r):
    seed(r)
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('a', b'local\n')
    r.write('extra', b'untracked\n')
    yield step('stash', 'save', '-u', '--quiet', 'multiple', 'words')
    assert not (r.root / 'extra').exists()
    yield step('stash', 'list')
    yield step('-c', 'stash.index=true', 'stash', 'apply', '--no-index')
    assert (r.root / 'extra').read_bytes() == b'untracked\n'
    yield step('status', '--porcelain=v2')
    yield step('stash', '-q', 'drop')
    oid = r.setup('rev-parse', 'refs/stash').strip().decode()
    r.setup('stash', 'clear')
    yield step('stash', 'store', '--message=stored entry', oid)
    yield step('stash', 'list')


def stash_labels(r):
    seed(r)
    r.write('a', b'stashed\n')
    r.setup('stash', 'push')
    r.write('a', b'upstream\n')
    r.setup('commit', '-qam', 'upstream')
    yield step('-c', 'merge.conflictStyle=diff3', 'stash', 'apply', '--label-ours=UP', '--label-theirs=WORK')
    data = (r.root / 'a').read_bytes()
    assert b'<<<<<<< UP' in data and b'>>>>>>> WORK' in data


def clean_root(r):
    seed(r)
    r.write('dir/a', b'a')
    r.setup('add', 'dir/a')
    r.write('dir/local', b'local')
    r.write('outside', b'outside')
    yield step('-C', 'dir', 'clean', '-fd', ':/')
    assert not (r.root / 'outside').exists() and not (r.root / 'dir/local').exists()


def stash_push(r):
    seed(r)
    r.write('a', b'staged')
    r.setup('add', 'a')
    r.write('a', b'changed')
    yield step('stash', 'push', '-m', 'test')
    yield step('stash', 'list')
    yield step('stash', 'show')
    yield step('stash', 'clear')


def stash_branch(r):
    seed(r)
    r.write('a', b'staged')
    r.setup('add', 'a')
    r.write('a', b'working')
    r.setup('stash', 'push', '-qm', 'saved')
    r.write('b', b'another commit')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'second')
    with (r.root / 'a').open('rb'):
        yield step('stash', 'branch', 'recovered')
    yield step('stash', 'list')


def stash_tracked_batch(r):
    seed(r)
    for phase in ('add', 'commit', 'stash'):
        for i in range(96):
            r.write(f'files/{i}', (f'{phase} {i % 71}\n' * 50).encode())
        if phase == 'add':
            yield step('add', '-A')
            yield step('ls-files', '-s')
        elif phase == 'commit':
            yield step('-c', 'core.looseCompression=6', 'commit', '-qam', 'batch')
            yield step('rev-parse', 'HEAD^{tree}')
        else:
            (r.root / 'files/1').unlink()
            yield step('-c', 'core.fsync=loose-object', '-c', 'core.fsyncmethod=batch', 'stash', 'push', '-q', '-m', 'batch')
            yield step('rev-parse', 'stash^{tree}', 'stash^2^{tree}')
            yield step('status', '--porcelain=v2')


def stash_untracked_batch(r):
    seed(r)
    r.setup('update-index', '--skip-worktree', 'a')
    (r.root / 'a').unlink()
    for name in ('one', 'two', 'dir/three'):
        r.write('files/' + name, name.encode())
    r.write('other', b'keep')
    yield step('-c', 'core.fsync=loose-object', '-c', 'core.fsyncmethod=batch',
               'stash', 'push', '-u', '--', './files/')
    yield step('ls-tree', '-r', 'stash^3')
    yield step('ls-files', '-v')
    assert not (r.root / 'a').exists() and (r.root / 'other').read_bytes() == b'keep'


def stash_during_rebase(r, backend):
    seed(r)
    r.write('b', b'base\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'topic')
    r.write('b', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.write('a', b'stashed\n')
    r.setup('stash', 'push', '-q')
    r.setup('checkout', '-q', 'main')
    r.write('b', b'main\n')
    r.setup('commit', '-qam', 'main')
    code, _, _ = r.call(r.git, ('rebase', backend, 'main', 'topic'), b'')
    assert code == 1 and r.setup('ls-files', '-u')
    r.write('b', b'resolved\n')
    r.setup('add', 'b')
    yield step('stash', 'apply')
    assert (r.root / 'a').read_bytes() == b'stashed\n'


def stash_status(r):
    seed(r)
    r.write('a', b'uncommitted')
    r.setup('stash', 'push', '-qm', 'save')
    with (r.root / 'a').open('rb'):
        yield step('stash', 'pop')


def stash_paths(r):
    seed(r)
    r.write('b', b'original')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'second')
    r.write('a', b'new a')
    r.write('b', b'local b')
    with (r.root / 'a').open('rb'):
        yield step('stash', 'push', '-m', 'one path', '--', 'a')
    yield step('stash', 'list')


def stash_multiple(r):
    seed(r)
    for i in range(3):
        r.write('a', f'stash {i}'.encode())
        r.setup('stash', 'push', '-qm', f'saved {i}')
    yield step('stash', 'drop', 'stash@{1}')
    yield step('stash', 'list')
    yield step('stash', 'pop', '-q')
    yield step('stash', 'list')


def stash_staged_paths(r):
    seed(r)
    r.write('b', b'b\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'both')
    r.write('a', b'changed\n')
    yield step('stash', 'push', '--staged', '--', 'a')
    r.write('b', b'also staged\n')
    r.setup('add', 'a', 'b')
    # b is reversed on disk but retains the staged stat. Keep its old
    # inode live even if creation and replacement share a clock tick.
    with (r.root / 'b').open('rb') as prior:
        yield step('stash', 'push', '--staged', '--', 'a')
        assert (r.root / 'b').read_bytes() == b'b\n'
        assert r.setup('show', ':b') == prior.read() == b'also staged\n'
    yield step('stash', 'show')


def stash_staged(r):
    seed(r)
    r.write('b', b'unchanged')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'two')
    r.write('b', b'unrelated change')
    r.write('a', b'staged')
    r.write('new', b'added')
    r.setup('add', 'a', 'new')
    with (r.root / 'a').open('rb'):
        yield step('stash', 'push', '--staged', '-m', 'staged only')
    yield step('stash', 'list')


def stash_extra_paths(r):
    seed(r)
    # Avoid crossing Git's one-second racy-index boundary on just one side.
    os.utime(r.root / 'a', (1577880000, 1577880000))
    r.setup('update-index', '--refresh')
    r.write('a', b'local\n')
    r.write('dir/one', b'one')
    r.write('dir/two', b'two')
    r.write('outside', b'leave alone')
    yield step('stash', 'push', '-u', '--', 'dir/one')
    yield step('stash', 'push', '-u', '-m', 'some', '--', 'a', 'dir')
    yield step('stash', 'pop', '-q')
    yield step('stash', 'pop', '-q')


def stash_extras(r):
    seed(r)
    r.write('.git/info/exclude', b'ignored\n')
    r.write('ignored', b'ignored')
    r.write('sub/other', b'other')
    yield step('stash', 'push', '-u')
    yield step('stash', 'pop', '-q')
    yield step('stash', 'push', '-a')
    yield step('stash', 'apply', '-q')


def mixed_clients(r):
    import random
    rng = random.Random(0x51a7c4)
    seed(r)
    r.setup('branch', 'side')
    for n in range(8):
        branch = rng.choice(('main', 'side'))
        switcher = rng.choice(('switch', 'checkout'))
        if n % 2:
            r.setup(switcher, '-q', branch)
        else:
            yield step(switcher, '-q', branch)
        path = rng.choice(('a', 'dir/file', 'later'))
        r.write(path, ('round %d ' % n).encode() + rng.randbytes(n + 1))
        if n % 2:
            yield step('add', path)
            yield step('commit', '-qm', f'commit {n}')
        else:
            r.setup('add', path)
            r.setup('commit', '-qm', f'commit {n}')
        r.write(path, b'local edit')
        if rng.randrange(2):
            yield step('restore', '--', path)
        else:
            yield step('reset', '--hard', '-q')


def local_merge(r, conflict=False, style=False):
    r.write('a', b'1\n2\n3\n4\n5\n6\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'other')
    r.write('a', b'x\n2\n3\n4\n5\n6\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('switch', '-q', 'main')
    r.write('a', b'y\n2\n3\n4\n5\n6\n' if conflict else b'1\n2\n3\n4\n5\ny\n')
    with (r.root / 'a').open('rb'):
        if style:
            yield step('checkout', '--merge', '--conflict=diff3', 'other')
            assert b'||||||| main' in (r.root / 'a').read_bytes()
        else:
            yield step('checkout' if conflict else 'switch', '-qm', 'other')
    yield step('stash', 'list')


def checkout_implicit(r):
    seed(r)
    r.write('a', b'dirty')
    with (r.root / 'a').open('rb'):
        yield step('checkout', 'a')
    r.write('a', b'new index')
    r.setup('add', 'a')
    with (r.root / 'a').open('rb'):
        yield step('checkout', 'HEAD', 'a')


def checkout_dirty(r):
    seed(r)
    r.setup('branch', 'side')
    r.write('a', b'local changes\n')
    r.write('staged', b'added')
    r.setup('add', 'staged')
    yield step('checkout', 'side')
    yield step('checkout', 'HEAD')
    (r.root / 'a').unlink()
    yield step('switch', 'main')


def checkout_blocker(r):
    with ExitStack() as held:
        for name in ('x/a', 'x/b', 'symlink/c'):
            path = r.write(name, b'content')
            os.utime(path, (1577880000, 1577880000))
            held.enter_context(path.open('rb'))
        r.setup('add', '.')
        for name in ('x/a', 'x/b', 'symlink/c'):
            (r.root / name).unlink()
        for name in ('x', 'symlink'):
            (r.root / name).rmdir()
        r.write('x', b'obstruction')
        r.write('target/c', b'must not change')
        os.symlink('target', r.root / 'symlink')
        yield step('checkout-index', '-f', '-a')


def index_displaced_tree(r):
    seed(r)
    r.write('nested/deep/child', b'child\n')
    r.setup('add', 'nested')
    (r.root / 'nested/deep/child').unlink()
    (r.root / 'nested/deep').rmdir()
    (r.root / 'nested').rmdir()
    (r.root / 'a').unlink()
    local = r.write('a/sub/local', b'untracked\n')
    (r.root / 'a/empty').mkdir()
    (r.root / 'a/link').symlink_to('../outside')
    r.write('outside', b'untouched\n')
    os.link(local, r.root / 'nested')
    os.link(local, r.root / 'alias')
    yield step('checkout-index', '-fau')
    assert (r.root / 'a').read_bytes() == b'first\n'
    assert (r.root / 'nested/deep/child').read_bytes() == b'child\n'
    assert (r.root / 'outside').read_bytes() == b'untouched\n'
    assert (r.root / 'alias').read_bytes() == b'untracked\n' and (r.root / 'alias').stat().st_nlink == 1


def cwd_replace(r):
    seed(r)
    r.write('d', b'flat\n')
    r.setup('add', 'd')
    r.setup('commit', '-qm', 'flat')
    r.setup('branch', 'topic')
    (r.root / 'd').unlink()
    for name in ('a', 'b'):
        r.write('d/' + name, name.encode())
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'nested')
    r.cwd = r.root / 'd'
    index = (r.root / '.git/index').read_bytes()
    for args in [('switch', '-q', 'topic'), ('switch', '-q', '-f', 'topic'),
                 ('reset', '-q', '--hard', 'topic'), ('read-tree', '--reset', '-u', 'topic')]:
        for prefix in [(), ('-C', '..')]:
            yield step(*prefix, *args)
            assert (r.root / '.git/index').read_bytes() == index
            assert [(r.cwd / name).read_bytes() for name in ('a', 'b')] == [b'a', b'b']


def checkout_cwd(r):
    seed(r)
    r.setup('branch', 'prev')
    r.write('dir/file', b'keep cwd')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'two')
    r.cwd = r.root / 'dir'
    yield step('checkout', 'prev')
    yield step('symbolic-ref', 'HEAD')


def checkout_implicit_paths(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/a', b'child\n')
    r.setup('-C', 'sub', 'add', 'a')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './sub')
    r.setup('commit', '-qm', 'parent')
    (r.root / 'sub/a').unlink()
    yield step('checkout', '--recurse-submodules', '.')
    assert (r.root / 'sub/a').read_bytes() == b'child\n'
    yield step('symbolic-ref', 'HEAD')


def staged_resolution(r):
    seed(r)
    r.setup('branch', 'topic')
    r.write('a', b'resolved')
    r.setup('add', 'a')


def switch_operation_refs(r):
    staged_resolution(r)
    for name in ('CHERRY_PICK_HEAD', 'REVERT_HEAD'):
        r.setup('update-ref', name, 'HEAD')
        yield step('switch', 'topic')
        yield step('switch', '--discard-changes', 'topic')
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert r.setup('show', ':a') == b'resolved'
        r.setup('update-ref', '-d', name)


def checkout_autostash(r, interrupt=False):
    staged_resolution(r)
    stash = r.setup('stash', 'create').strip().decode()
    r.setup('update-ref', 'MERGE_AUTOSTASH', stash)
    r.write('.git/MERGE_HEAD', r.setup('rev-parse', 'HEAD'))
    if interrupt:
        hook = r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
if test "$1" = prepared && grep -q ' MERGE_AUTOSTASH$'; then exit 1; fi
exit 0
''')
        hook.chmod(0o755)
    yield step('checkout', '-f', 'topic')
    assert r.setup('rev-parse', '--verify', 'refs/stash').strip().decode() == stash
    if interrupt:
        assert r.setup('rev-parse', '--verify', 'MERGE_AUTOSTASH').strip().decode() == stash
    else:
        assert r.call(r.git, ['rev-parse', '--verify', 'MERGE_AUTOSTASH'])[0] != 0


def checkout_recreate(r):
    conflict(r)
    r.write('.git/MERGE_LABELS', b'ancestor\nleft\nright\n')
    r.write('.gitattributes', b'a conflict-marker-size=12\n')
    r.write('other', b'tracked')
    r.setup('add', 'other')
    r.write('other', b'dirty')
    yield step('checkout', '--conflict', 'diff3', '--', 'a', 'other')
    assert (r.root / 'other').read_bytes() == b'tracked'
    assert b'|||||||||||| ancestor' in (r.root / 'a').read_bytes()
    r.write('a', b'mistake')
    r.setup('add', 'a')
    yield step('checkout', '-m', 'a')
    yield step('ls-files', '--stage', '--resolve-undo')
    r.setup('rm', '-f', 'a')
    yield step('checkout', '--merge', '--', 'a')
    yield step('ls-files', '-u')


def checkout_incomplete(r):
    conflict(r)
    oid = r.setup('rev-parse', ':2:a').strip()
    r.setup('update-index', '--index-info', data=b'100644 ' + oid + b' 2\tz\n')
    r.write('a', b'valuable')
    before = (r.root / '.git/index').read_bytes()
    yield step('checkout', '-m', '--', 'a', 'z')
    assert (r.root / 'a').read_bytes() == b'valuable' and (r.root / '.git/index').read_bytes() == before


def restore_incomplete(r):
    conflict(r)
    oid = r.setup('rev-parse', ':2:a').strip()
    r.setup('update-index', '--index-info', data=b'100644 ' + oid + b' 3\ty\n100644 ' + oid + b' 2\tz\n')
    r.write('a', b'unsaved resolution\n')
    r.write('.gitattributes', b'a merge=custom\n')
    r.setup('config', 'merge.custom.driver', 'echo called >>.git/calls')
    before = (r.root / '.git/index').read_bytes()
    yield step('restore', '--merge', '--', 'a', 'z', 'y')
    yield step('checkout', '-m', '--', 'y', 'z')
    yield step('restore', '--merge', '--', 'a', 'y', 'absent')
    assert (r.root / 'a').read_bytes() == b'unsaved resolution\n'
    assert (r.root / '.git/index').read_bytes() == before and not (r.root / '.git/calls').exists()


def checkout_other_worktree(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked')
    yield step('checkout', '--ignore-other-worktrees', 'linked', '--')
    yield step('symbolic-ref', 'HEAD')
    yield step('-C', '../linked', 'symbolic-ref', 'HEAD')


def checkout_pick_lock(r):
    staged_resolution(r)
    r.setup('update-ref', 'CHERRY_PICK_HEAD', 'HEAD')
    lock = r.write('.git/CHERRY_PICK_HEAD.lock', b'held')
    message = r.write('.git/MERGE_MSG', b'conflict')
    yield step('checkout', '-f', 'topic')
    assert lock.read_bytes() == b'held' and not message.exists()
    yield step('rev-parse', '--verify', 'CHERRY_PICK_HEAD')


def checkout_cancel_pick(r):
    conflict(r)
    r.setup('update-ref', 'CHERRY_PICK_HEAD', 'HEAD')
    r.write('.git/MERGE_MSG', b'conflict')
    yield step('checkout', '-f', 'main')
    yield step('rev-parse', '--verify', 'CHERRY_PICK_HEAD')


def resolved_merge_preview(r):
    seed(r)
    r.write('.git/MERGE_HEAD', r.setup('rev-parse', 'HEAD'))
    yield step('commit', '--dry-run', '--porcelain')


def abort_merge(r):
    conflict(r)
    r.write('.git/MERGE_HEAD', r.setup('rev-parse', 'HEAD'))
    r.write('.git/MERGE_MSG', b'conflict')
    r.write('a', b'markers')
    yield step('reset', '--merge')


def stash_apply(r):
    seed(r)
    r.write('a', b'staged')
    r.setup('add', 'a')
    r.write('a', b'changed')
    r.setup('stash', 'push', '-m', 'save')
    yield step('stash', 'apply', '-q')
    r.setup('reset', '--hard', '-q')
    yield step('stash', 'pop', '-q', '--index')


def stash_drop(r):
    seed(r)
    r.write('a', b'local')
    r.setup('stash', 'push')
    yield step('stash', 'drop')


def stash_autostash(r):
    seed(r)
    r.write('a', b'local')
    item = r.setup('stash', 'create', 'autostash').strip().decode()
    r.setup('reset', '--hard')
    yield step('stash', 'apply', item)
    assert (r.root / 'a').read_bytes() == b'local'
    r.setup('stash', 'push')
    yield step('stash', 'show', 'stash@{0}', 'stash@{0}')


def stash_create(r):
    seed(r)
    r.write('a', b'local')
    yield step('stash', 'create', 'draft')
    item = r.setup('stash', 'create', 'draft').strip().decode()
    yield step('stash', 'store', '-m', 'again', item)
    yield step('stash', 'list')
    yield step('stash', 'clear')


def read_multi(r):
    branches(r)
    yield step('read-tree', '-mi', 'main', 'topic')
    yield step('read-tree', '-mi', 'topic', 'main')
    yield step('read-tree', '-mu', 'main', 'topic')
    yield step('read-tree', '--reset', '-u', 'main')


def read_three(r):
    branches(r)
    r.setup('switch', '-qc', 'side', 'topic')
    r.write('a', b'side\n')
    r.setup('commit', '-qam', 'side')
    yield step('read-tree', '-mi', 'topic', 'side', 'main')


def read_tree_unborn(r):
    seed(r)
    r.setup('config', 'core.ignorecase', 'false')
    r.setup('checkout', '--orphan', 'new')
    r.setup('rm', '-qf', 'a')
    r.write('a', b'untracked\n')
    yield step('merge', 'main')
    assert (r.root/'a').read_bytes() == b'untracked\n'
    assert not r.setup('ls-files', '-s')


def read_pinned(r):
    seed(r)
    r.write('a', b'incoming\n')
    r.write('new', b'added\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'target')
    target = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('read-tree', '--reset', '-u', 'HEAD^')
    r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>.git/receipt\n').chmod(0o755)
    yield step('read-tree', '-u', '-m', target)
    assert (r.root / 'a').read_bytes() == b'incoming\n'
    assert (r.root / 'new').read_bytes() == b'added\n'
    assert (r.root / '.git/receipt').read_bytes() == b'1 0\n'
    assert r.setup('rev-parse', 'HEAD').strip().decode() == target
    yield step('ls-files', '-st')


def read_recursive(r, disabled):
    registered_child(r)
    tip = r.setup('rev-parse', 'HEAD:sub')
    r.setup('-C', 'sub', 'checkout', '-q', '--detach', 'HEAD^')
    old = r.setup('-C', 'sub', 'rev-parse', 'HEAD')
    r.setup('add', 'sub')
    r.setup('config', 'submodule.recurse', 'true')
    options = ('--no-recurse-submodules',) if disabled else ()
    yield step('read-tree', '-mu', *options, 'HEAD')
    assert r.setup('rev-parse', ':sub') == tip
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == (old if disabled else tip)
    assert (r.root / 'sub/a').read_bytes() == (b'one' if disabled else b'two')
    yield step('ls-files', '-st')


def read_linked(r, trees):
    seed(r)
    r.write('sub/b', b'original\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'target')
    r.write('a', b'incoming\n')
    r.setup('rm', '-q', 'sub/b')
    r.setup('commit', '-qam', 'target')
    r.setup('switch', '-q', 'main')
    for path in ('a', 'sub/b'):
        os.link(r.root / path, r.root / ('keep-' + path.split('/')[-1]))
        os.utime(r.root / path, (1577880000,) * 2)
    r.setup('update-index', '--refresh')
    yield step('read-tree', '-mu', *trees, 'target')
    assert (r.root / 'a').read_bytes() == b'incoming\n' and not (r.root / 'sub').exists()
    for name, data in [('keep-a', b'first\n'), ('keep-b', b'original\n')]:
        f = r.root / name
        assert f.read_bytes() == data and f.stat().st_nlink == 1
    assert not list((r.root / '.git').glob('.fori-stage-*'))
    yield step('ls-files', '-st')


def read_update(kind):
    def run(r):
        for name in ('a', 'b', 'c', 'out/file', 'in/base'):
            r.write(name, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'remote')
        r.write('a', b'incoming\n')
        r.write('in/new', b'new\n').chmod(0o755)
        r.write('out/file', b'outside\n')
        r.write('out/new', b'excluded\n')
        if kind == 'delete':
            r.setup('rm', '-q', 'b')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'remote')
        r.setup('switch', '-q', 'main')
        if kind == 'conflict':
            r.write('a', b'ours\n')
            r.setup('commit', '-qam', 'ours')
        if kind.startswith('sparse'):
            r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'in')
        r.write('c', b'unstaged\n')
        if kind == 'dirty':
            r.write('a', b'local edit\n')
        if kind == 'untracked':
            r.write('in/new', b'keep\n')
        args = ['--aggressive'] if kind == 'delete' else []
        if kind != 'sparse-two':
            args.append('HEAD^' if kind == 'conflict' else 'HEAD')
        yield step('read-tree', '-mu', *args, 'HEAD', 'remote')
        yield step('ls-files', '-st')
        assert (r.root/'c').read_bytes() == b'unstaged\n'
        if kind.startswith('sparse'):
            assert not (r.root/'out').exists()
        if kind == 'conflict':
            assert (r.root/'a').read_bytes() == b'ours\n' and r.setup('ls-files', '-u')
        if kind == 'untracked':
            assert (r.root/'in/new').read_bytes() == b'keep\n' and (r.root/'a').read_bytes() == b'base\n'
        if kind == 'dirty':
            assert (r.root/'a').read_bytes() == b'local edit\n' and not (r.root/'in/new').exists()
    return run


def patch_hardlinks(r, command):
    original = b''.join(b'%02d\n' % n for n in range(20))
    dirty = original.replace(b'03', b'first').replace(b'18', b'last')
    a = r.write('a', original)
    b = r.write('sub/b', original)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked pair')
    a.write_bytes(dirty)
    b.unlink()
    os.link(a, b)
    other = r.root/'unselected'
    os.link(a, other)
    os.utime(a, (1577880000,) * 2)
    with other.open('rb') as source:
        yield step(command, '-p', '--', 'a', 'sub/b', data=b'y\nn\nn\ny\n')
        assert source.read() == dirty and other.read_bytes() == dirty
    assert a.read_bytes() == dirty.replace(b'first', b'03')
    assert b.read_bytes() == dirty.replace(b'last', b'18')
    assert all(path.stat().st_nlink == 1 for path in (a, b, other))
    yield step('status', '--porcelain=v2', '-z')


def restore_hardlinks(r):
    r.write('z', b'first\n')
    r.write('sub/a', b'second\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'separate files')
    r.write('z', b'shared edits\n')
    (r.root/'sub/a').unlink()
    os.link(r.root/'z', r.root/'sub/a')
    os.link(r.root/'z', r.root/'keep')
    yield step('restore', '--', 'z', 'sub/a')
    assert (r.root/'z').read_bytes() == b'first\n'
    assert (r.root/'sub/a').read_bytes() == b'second\n'
    assert (r.root/'keep').read_bytes() == b'shared edits\n'


def overlay_paths(case):
    @pin_replaced
    def scenario(r):
        for path in ('a', 'gone', 'sibling'):
            os.utime(r.write(path, b'committed\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('rm', '-q', 'gone')
        for path in ('a', 'added'):
            os.utime(r.write(path, b'staged\n'), (1577880010,) * 2)
        r.setup('add', 'a', 'added')
        a = r.write('a', b'dirty\n')
        added = r.write('added', b'unsaved addition\n')
        sibling = r.write('sibling', b'local edits\n')
        original = added.stat()
        index = r.root / '.git/index'
        before = index.read_bytes()
        args = {
            'work': ('restore', '--overlay', '-s', 'HEAD', '.'),
            'index': ('restore', '--overlay', '-S', '.'),
            'both': ('restore', '-SW', '--overlay', '.'),
            'implicit': ('checkout', '--overlay', 'a'),
            'explicit': ('checkout', '--overlay', 'HEAD', '--', '.'),
            'cached': ('restore', '--overlay', 'a'),
            'retain': ('restore', '--no-overlay', '--overlay', '-SW', '.'),
            'remove': ('restore', '--overlay', '--no-overlay', '-SW', '.'),
            'remove-path': ('checkout', '--overlay', '--no-overlay', 'HEAD', '--', 'added'),
            'missing': ('restore', '--overlay', '--source=HEAD', 'a', 'added'),
            'missing-index': ('restore', '--overlay', '-S', 'added'),
            'missing-path': ('checkout', '--overlay', 'HEAD', 'added'),
            'file': ('restore', '-SW', '--overlay', '--pathspec-from-file=-'),
            'checkout-file': ('checkout', '--overlay', '--pathspec-from-file=-', 'HEAD'),
        }[case]
        data = b'a\ngone\n' if case in ('file', 'checkout-file') else b''
        yield step(*args, data=data)
        if case in ('remove', 'remove-path'):
            assert not added.exists() and not r.setup('ls-files', '--', 'added')
        else:
            assert os.path.samestat(original, added.stat()) and added.read_bytes() == b'unsaved addition\n'
            assert r.setup('show', ':added') == b'staged\n'
        if case.startswith('missing') or case == 'remove-path':
            assert a.read_bytes() == b'dirty\n' and sibling.read_bytes() == b'local edits\n'
            if case != 'remove-path':
                assert index.read_bytes() == before
            return
        if case in ('cached', 'implicit'):
            assert a.read_bytes() == b'staged\n' and sibling.read_bytes() == b'local edits\n'
            return
        if case == 'work':
            assert index.read_bytes() == before
            assert r.setup('show', ':a') == b'staged\n'
        else:
            assert r.setup('show', ':a') == r.setup('show', ':gone') == b'committed\n'
        if case == 'index':
            assert a.read_bytes() == b'dirty\n' and not (r.root / 'gone').exists()
        else:
            assert a.read_bytes() == (r.root / 'gone').read_bytes() == b'committed\n'
        assert sibling.read_bytes() == (b'local edits\n' if case in ('index', 'file', 'checkout-file') else b'committed\n')
    return scenario


def overlay_list_errors(r, command):
    seed(r)
    a = r.write('a', b'unsaved edits\n')
    index = r.root / '.git/index'
    original, before = a.stat(), index.read_bytes()
    source = ('HEAD',) if command == 'checkout' else ('-SW',)
    for data in (b'a\n"bad\\q"\n', b'a\n\n', b'a\0\0'):
        flags = ('--pathspec-file-nul',) if b'\0' in data else ()
        yield step(command, '--overlay', '--pathspec-from-file=-', *flags, *source, data=data)
        assert os.path.samestat(original, a.stat()) and a.read_bytes() == b'unsaved edits\n'
        assert index.read_bytes() == before and not (r.root / '.git/index.lock').exists()


def overlay_patch(r, command):
    patch_seed(r)
    a = r.write('a', b'local edits\n')
    index = r.root / '.git/index'
    before = index.read_bytes()
    for flags in (('-p', '--overlay'), ('--overlay', '--patch')):
        yield step(command, *flags, '--', 'a', data=b'y\n')
        assert index.read_bytes() == before and a.read_bytes() == b'local edits\n'
    with a.open('rb'):
        yield step(command, '-p', '--overlay', '--no-overlay', '--', 'a', data=b'y\n')
    assert a.read_bytes() == b'first\n'
    check_patch_stat(r)


@pin_replaced
def overlay_patch_stats(r):
    base = b''.join(b'%02d\n' % n for n in range(24))
    for name in ('a', 'b'):
        os.utime(r.write(name, base), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('a', 'b'):
        r.write(name, base.replace(b'03', b'first').replace(b'19', b'second'))
    yield step('restore', '--no-overlay', '-p', '--', 'a', 'b', data=b'y\ny\ny\nn\n')
    a = r.root / 'a'
    assert a.read_bytes() == base and (r.root / 'b').read_bytes() == base.replace(b'19', b'second')
    mtime = b'mtime: %d:%d' % divmod(a.stat().st_mtime_ns, 10**9)
    assert mtime in r.setup('ls-files', '--debug', 'a')
    assert b'mtime: 1577880000:0' in r.setup('ls-files', '--debug', 'b')


def overlay_side(r, side):
    seed(r)
    blob = r.setup('rev-parse', ':a').strip()
    stage = b'3' if side == '--ours' else b'2'
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(blob) + b'\ta\n100644 ' + blob + b' ' + stage + b'\ta\n')
    stages = r.setup('ls-files', '-u')
    a = r.write('a', b'local edits\n')
    yield step('restore', '--overlay', side, 'a')
    assert a.read_bytes() == b'local edits\n' and r.setup('ls-files', '-u') == stages
    yield step('restore', '--no-overlay', side, 'a')
    assert not a.exists() and r.setup('ls-files', '-u') == stages


def checkout_overlay_shape(r):
    r.write('shape/sub/one', b'one\n')
    r.write('shape/two', b'two\n')
    r.write('shape.txt', b'sibling\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directory')
    r.setup('branch', 'directory')
    r.setup('rm', '-qr', 'shape')
    r.write('shape', b'file\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'file')
    yield step('checkout', 'directory', '--', '.')
    yield step('checkout', 'main', '--', '.')


def checkout_paths(r):
    branches(r)
    r.write('a', b'unstaged')
    yield step('checkout', '--', 'a')
    yield step('checkout', 'topic', '--', 'a')
    yield step('checkout', '--no-overlay', 'topic', '--', 'nested')
    yield step('checkout', 'HEAD', '--', 'nested')


def reset_missing_literal(r):
    seed(r)
    r.write('new', b'staged')
    r.setup('add', 'new')
    (r.root / 'new').unlink()
    yield step('reset', 'new')
    yield step('ls-files', '-s', 'new')
    yield step('reset', '--', 'new')


def reset_inside_git(r):
    seed(r)
    r.cwd = r.root / '.git'
    yield step('reset')
    r.setup('config', 'core.bare', 'true')
    yield step('reset', '--mixed')


def reset_option_order(r):
    seed(r)
    r.write('a', b'second\n')
    r.write('--hard', b'literal\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'second')
    yield step('reset', 'HEAD~1', '--', '--hard')
    yield step('reset', 'HEAD~1', '--hard')
    yield step('rev-parse', 'HEAD', 'ORIG_HEAD')


def reset_filter(r):
    r.write('.gitattributes', b'*.txt filter=count\n')
    r.setup('config', 'filter.count.clean', 'echo %f >> seen; cat')
    r.setup('config', 'filter.count.smudge', 'cat')
    r.setup('config', 'filter.count.required', 'true')
    for n in range(8):
        os.utime(r.write(f'dir/{n}.txt', b'old\n'), (1577880000, 1577880000))
    r.setup('add', 'dir', '.gitattributes')
    r.setup('commit', '-qm', 'first')
    r.write('dir/1.txt', b'changed\n')
    r.setup('add', 'dir/1.txt')
    (r.root / 'seen').unlink()
    yield step('reset')


def stale_stat(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    for args in [('reset', '--merge', 'HEAD~'), ('reset', '--keep', 'HEAD~'),
                 ('read-tree', '-mu', 'HEAD', 'HEAD~'), ('checkout', '-q', 'HEAD~')]:
        os.utime(r.root / 'a', (1577880000, 1577880000))
        yield step(*args)


def reset_nonrecursive(r):
    seed(r)
    r.setup('config', 'worktree.useRelativePaths', 'true')
    r.setup('worktree', 'add', '--detach', '--no-checkout', '../linked')
    r.cwd = r.base / 'linked'
    yield step('reset', '--hard', '--no-recurse-submodules')
    (r.cwd / 'a').write_bytes(b'local edits\n')
    yield step('-c', 'submodule.recurse=true', 'reset', '--no-recurse-submodules', '--hard')


def resets(r):
    branches(r)
    r.setup('branch', 'back')
    yield step('reset', '--soft', 'topic')
    yield step('reset', '--hard', 'back')
    r.write('a', b'local changes')
    yield step('reset', '--keep', 'topic')
    yield step('reset', '--merge', 'topic')
    yield step('reset', '--hard', 'topic')
    yield step('reset', '--keep', 'back')
    yield step('reset', '--merge', 'topic')


def mixed(r):
    branches(r)
    r.write('a', b'staged')
    r.write('extra', b'extra')
    r.setup('add', 'a', 'extra')
    yield step('reset', '--', 'a')
    yield step('reset', 'HEAD', '--', 'extra')
    yield step('reset', 'topic')
    yield step('reset', '-q', '--mixed', 'ORIG_HEAD')


def reset_hooks(r):
    branches(r)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$@" >> trace\ncat >> trace\n').chmod(0o755)
    r.write('.git/MERGE_LABELS', b'labels')
    r.write('.git/MERGE_RR', b'resolve')
    r.write('.git/ORIG_HEAD.lock', b'busy')
    yield step('reset', '--soft', 'topic')
    (r.root / '.git/ORIG_HEAD.lock').unlink()
    yield step('reset', '--hard', 'topic')


def force_obstructions(r):
    seed(r)
    r.setup('branch', 'prev')
    r.write('file', b'target')
    r.write('dir/nested', b'nested')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'new')
    r.setup('switch', '-q', 'prev')
    r.write('file/extra/untracked', b'overwritten')
    r.write('dir', b'blocker')
    yield step('switch', '--discard-changes', 'main')
    yield step('switch', '-f', 'main')


def discard_untracked(r, case, preserve):
    patch_seed(r)
    r.write('old', b'tracked\n')
    r.setup('add', 'old')
    r.setup('commit', '-qm', 'old')
    r.setup('switch', '-qc', 'target')
    r.setup('rm', 'old')
    os.utime(r.write('a', b'incoming\n'), (1577880010,) * 2)
    if case in ('incoming', 'parent', 'directory-blocker'):
        r.write('old/child' if case == 'parent' else 'old', b'new target\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'target')
    r.setup('switch', '-q', 'main')
    r.setup('rm', 'old')
    edit = r.write('a', b'unsaved\n')
    if case == 'ignored':
        r.write('.git/info/exclude', b'old\n')
    if case == 'link':
        local = r.root/'old'
        local.symlink_to('absent')
    else:
        local = r.write('old/private' if case in ('directory', 'directory-blocker') else 'old', b'private\n')
        os.link(local, r.root/'alias')
    original = local.lstat()
    before = branch_state(r)
    flags = ['--no-overwrite-ignore'] if preserve else ['-f', '--no-force']
    yield step('switch', '--discard-changes', *flags, 'target')
    assert os.path.samestat(original, local.lstat())
    if case == 'link':
        assert os.readlink(local) == 'absent'
    else:
        assert local.read_bytes() == b'private\n' and local.samefile(r.root/'alias')
    if case in ('incoming', 'parent', 'directory-blocker'):
        assert before == branch_state(r) and edit.read_bytes() == b'unsaved\n'
    else:
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/target\n'
        assert edit.read_bytes() == r.setup('show', ':a') == b'incoming\n'
        assert not r.setup('ls-files', '--', 'old')


def deleted_directory(r, command, case):
    patch_seed(r)
    r.write('old', b'tracked\n')
    r.setup('add', 'old')
    r.setup('commit', '-qm', 'old')
    r.setup('switch', '-qc', 'target')
    r.setup('rm', 'old')
    r.write('a', b'incoming\n')
    if case in ('sibling', 'collision', 'parent'):
        r.write('old/child', b'incoming child\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'target')
    r.setup('switch', '-q', 'main')
    r.setup('rm', 'old')
    if case in ('ignored', 'protected'):
        r.write('.git/info/exclude', b'old/local\n')
    name = {'parent': 'old', 'collision': 'old/child'}.get(case, 'old/local')
    local = r.write(name, b'untracked\n')
    identity = local.stat()
    before = branch_state(r)
    flags = ['--no-overwrite-ignore'] if case == 'protected' else []
    yield step(command, *flags, 'target')
    assert os.path.samestat(identity, local.stat()) and local.read_bytes() == b'untracked\n'
    if case == 'ignored':
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/target\n'
        assert (r.root/'a').read_bytes() == b'incoming\n'
    else:
        assert before == branch_state(r) and (r.root/'a').read_bytes() == b'first\n'
        if case == 'sibling':
            assert not (r.root/'old/child').exists()


def blocked_groups(r, command, case, advice):
    patch_seed(r)
    r.write('z', b'tracked\n')
    r.setup('add', 'z')
    r.setup('commit', '-qm', 'tracked')
    r.setup('switch', '-qc', 'target')
    r.setup('rm', 'z')
    for name in ('a', 'new', 'parent/first', 'parent/second'):
        r.write(name, b'incoming\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'target')
    r.setup('switch', '-q', 'main')
    if advice == 'config':
        r.setup('config', 'advice.commitBeforeMerge', 'false')
    elif advice == 'env':
        r.env['GIT_ADVICE'] = '0'
    files = []
    if case in ('both', 'mixed'):
        files.append(r.write('a', b'local edit\n'))
    if case == 'both':
        files.append(r.write('z', b'staged\n'))
        r.setup('add', 'z')
    if case in ('removed', 'mixed'):
        r.setup('rm', '--cached', 'z')
        files.append(r.write('z', b'not tracked\n'))
    if case in ('repeated', 'mixed'):
        files.append(r.write('parent', b'blocking two paths\n'))
        files.append(r.write('new/file' if case == 'mixed' else 'new', b'untracked\n'))
    saved = [(f, f.stat(), f.read_bytes()) for f in files]
    before = branch_state(r)
    yield step(command, '-q', 'target')
    assert before == branch_state(r)
    for path, identity, data in saved:
        assert os.path.samestat(identity, path.stat()) and path.read_bytes() == data


def discard_outputs(r, command, kind):
    for name in ('one', 'two', 'extra'):
        r.write(name, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    if kind == 'module':
        oid = r.setup('rev-parse', 'HEAD').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'module')
        r.setup('commit', '-qm', 'module')
    r.setup('switch', '-qc', 'target')
    r.setup('rm', '-q', 'extra')
    if kind == 'module':
        r.setup('update-index', '--force-remove', 'module')
    for name in ('one', 'two'):
        r.write(name, name.encode() + b'\n')
    r.setup('commit', '-qam', 'target')
    r.setup('switch', '-q', 'main')
    if kind == 'module':
        r.write('module/local', b'kept\n')
    else:
        r.write('.git/info/attributes', b'one filter=view\ntwo filter=view\n')
        r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z')
    with ExitStack() as held:
        for name in ('one', 'two', 'extra'):
            held.enter_context(r.write(name, b'unsaved edit\n').open('rb'))
        yield step(*command.split(), 'target')
    assert not (r.root/'extra').exists() and not list((r.root/'.git').glob('.fori-stage-*'))
    for name in ('one', 'two'):
        expected = name if kind == 'module' else name.upper()
        assert (r.root/name).read_bytes() == expected.encode() + b'\n'
    if kind == 'module':
        assert (r.root/'module/local').read_bytes() == b'kept\n'
    else:
        assert (r.root/'.git/calls').read_bytes() == b'one\ntwo\n'
    yield step('ls-files', '--stage', '-z')


def forced_aliases(r, command):
    seed(r)
    r.setup('switch', '-qc', 'target')
    r.write('new', b'incoming\n')
    r.write('a', b'target\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'target')
    r.setup('switch', '-q', 'main')
    r.write('.git/info/exclude', b'new/\n')
    local = r.write('new/sub/local', b'not in a blob\n')
    os.link(local, r.root / 'kept')
    (r.root / 'new/link').symlink_to('../kept')
    (r.root / 'new/empty').mkdir()
    if command != ('switch',):
        r.write('a', b'local edit\n')
    yield step(*command, 'target')
    assert (r.root / 'a').read_bytes() == b'target\n'
    assert (r.root / 'new').read_bytes() == b'incoming\n'
    kept = r.root / 'kept'
    assert kept.read_bytes() == b'not in a blob\n' and kept.stat().st_nlink == 1
    assert not list((r.root / '.git').glob('.fori-stage-*'))


def switch_removed_child(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'sub')
    r.setup('commit', '-qm', 'link')
    r.setup('switch', '-qc', 'folder', 'HEAD^')
    r.write('sub/plain', b'tracked\n')
    r.setup('add', 'sub/plain')
    r.setup('commit', '-qm', 'folder')
    r.setup('rm', '--cached', 'sub/plain')
    loose = r.write('sub/plain', b'local\n')
    before = (r.root / '.git/index').read_bytes()
    yield step('switch', '-q', 'main')
    assert r.setup('branch', '--show-current') == b'folder\n'
    assert (r.root / '.git/index').read_bytes() == before and loose.read_bytes() == b'local\n'
    r.write('.git/info/exclude', b'sub/plain\n')
    yield step('switch', '-q', 'main')
    assert r.setup('branch', '--show-current') == b'main\n' and loose.read_bytes() == b'local\n'


def restore_staged_link(r):
    seed(r)
    ids = [r.setup('rev-parse', 'HEAD').strip()]
    for name in ('ours', 'theirs'):
        r.setup('commit', '--allow-empty', '-qm', name)
        ids.append(r.setup('rev-parse', 'HEAD').strip())
    r.setup('update-index', '--add', '--cacheinfo', '160000', ids[1].decode(), 'sub')
    r.setup('commit', '-qm', 'link')
    stages = b''.join(b'160000 ' + oid + b' %d\tsub\n' % i for i, oid in enumerate(ids, 1))
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(ids[0]) + b'\tsub\n' + stages)
    loose = r.write('sub/plain', b'local\n')
    yield step('restore', '--staged', 'sub')
    assert r.setup('ls-files', '--stage', 'sub') == b'160000 ' + ids[1] + b' 0\tsub\n'
    assert r.setup('ls-files', '--resolve-undo', 'sub') == stages and loose.read_bytes() == b'local\n'


def gitlinks(r):
    seed(r)
    r.setup('branch', 'empty')
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'module')
    r.setup('commit', '-qm', 'module')
    r.setup('switch', '-q', 'empty')
    yield step('switch', 'main')
    r.write('module/nested', b'must survive')
    yield step('switch', 'empty')
    yield step('switch', 'main')


@pin_replaced
def spelling(r):
    seed(r)
    names = [('Readme.md', 'README.md'), ('Notes/page', 'notes/page'),
             ('Docs/Item', 'docs/item'), ('Café.md', 'café.md')]
    for src, _ in names:
        r.write(src, b'one\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'before')
    r.setup('switch', '-qc', 'topic')
    for src, dest in names:
        r.setup('rm', '-q', '--', src)
        r.write(dest, b'two\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'after')
    r.setup('switch', '-q', 'main')
    for hook in ('post-index-change', 'post-checkout'):
        r.write('.git/hooks/' + hook, b'#!/bin/sh\necho "$*" >>.git/seen\n').chmod(0o755)
    yield step('switch', '-q', 'topic')
    yield step('switch', '-q', 'main')
    yield step('read-tree', '-mu', 'HEAD', 'topic')
    yield step('reset', '--hard', '-q', 'main')
    r.write('Readme.md', b'local\n')
    yield step('switch', '-q', 'topic')
    assert (r.root / 'Readme.md').read_bytes() == b'local\n'


def collisions(r):
    seed(r)
    r.setup('branch', 'single')
    for name in ('Case', 'case'):
        oid = r.setup('hash-object', '-w', '--stdin', data=name.encode()).strip().decode()
        r.setup('-c', 'core.ignorecase=false', 'update-index', '--add', '--cacheinfo', '100644', oid, name)
    r.setup('commit', '-qm', 'two spellings')
    r.setup('switch', '-q', 'single')
    # Parallel Git workers can race each other for the first spelling.
    # Test the deterministic last-spelling-wins contract in index order.
    r.setup('config', 'checkout.workers', '1')
    yield step('switch', '-q', 'main')


def fallback_rules(r):
    seed(r)
    r.write('dir/two', b'two\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'two')
    r.write('.gitattributes', b'two -crlf\n')
    r.setup('config', 'core.autocrlf', 'true')
    with (r.root / 'dir/two').open('rb'):
        (r.root / 'dir/two').unlink()
        yield step('read-tree', '--reset', '-u', 'HEAD')


def path_attribute_change(r, command, layer):
    prefix = 'dir/' if layer in ('nested', 'outside', 'prior') else ''
    attrs, name = prefix + '.gitattributes', prefix + 'item'
    r.write(name, b'original\n')
    r.write('sibling', b'other\n')
    source = b'item text eol=lf\n' if layer in ('root', 'nested') else b'item filter=view\n'
    if layer != 'remove':
        r.write(attrs, source)
    first = '!' if layer == 'outside' else prefix + '!first'
    earlier = layer in ('prior', 'outside', 'aged', 'racy')
    if earlier:
        stamp = 2000000000 if layer == 'racy' else 1577880000
        os.utime(r.write(first, b'first\n'), (stamp,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.setup('config', 'filter.view.smudge', 'echo view >>.git/calls; sed s/^/view:/')
    if layer in ('prior', 'outside'):
        r.write(first, b'pending first\n')
    r.write(attrs, b'item text eol=crlf\n')
    if layer == 'remove':
        r.setup('add', attrs)
    r.write(name, b'pending\n')
    r.write('sibling', b'pending sibling\n')
    with ExitStack() as held:
        paths = [attrs, name, 'sibling'] + ([first] if earlier else [])
        for path in paths:
            held.enter_context((r.root/path).open('rb'))
        yield step(*command.split(), '--', *paths)
    assert (r.root/attrs).exists() == (layer != 'remove')
    if layer != 'remove':
        assert (r.root/attrs).read_bytes() == source
    calls = r.root/'.git/calls'
    if layer in ('driver', 'outside', 'aged'):
        assert calls.read_bytes() == b'view\n' and (r.root/name).read_bytes() == b'view:original\n'
    else:
        expected = b'original\n' if layer in ('root', 'nested') else b'original\r\n'
        assert not calls.exists() and (r.root/name).read_bytes() == expected
    assert (r.root/'sibling').read_bytes() == b'other\n'
    yield step('ls-files', '--stage', '-z')


def displaced_attributes(r, command, case):
    prefix = 'dir/' if case == 'nested' else ''
    attrs, first, item = (prefix + name for name in ('.gitattributes', '!first', 'one'))
    r.write(first, b'first\n')
    r.write(item, b'one\n')
    remove = case in ('remove', 'nested')
    if not remove:
        r.write(attrs, b'one -text\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    old = r.write(attrs, b'one text eol=lf\n')
    os.utime(old, (1577880000,) * 2)
    r.setup('add', attrs)
    r.write(first, b'pending first\n')
    r.write(item, b'pending one\n')
    with ExitStack() as held:
        for name in (first, item, attrs):
            held.enter_context((r.root/name).open('rb'))
        if case == 'absent':
            old.unlink()
        else:
            old.write_bytes(b'one text eol=crlf\n')
        if case == 'linked':
            os.link(old, r.root/'alias')
        yield step(*command.split(), '--', first, attrs, item)
    assert (r.root/first).read_bytes() == b'first\n'
    assert (r.root/item).read_bytes() == (b'one\n' if case == 'absent' else b'one\r\n')
    assert old.exists() != remove
    if not remove:
        assert old.read_bytes() == b'one -text\n'
    if case == 'linked':
        assert not old.samefile(r.root/'alias') and (r.root/'alias').read_bytes() == b'one text eol=crlf\n'
    yield step('ls-files', '--stage', '-z')


def path_output_shapes(r, command, shape):
    r.write('one', b'one\n')
    r.write('two', b'two\n')
    if shape == 'directory':
        r.write('item/sub/file', b'new child\n')
    elif shape == 'file':
        r.write('item', b'new file\n')
    elif shape == 'link':
        (r.root/'item').symlink_to('one')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    if shape == 'module':
        oid = r.setup('rev-parse', 'HEAD').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'item')
        r.write('item/local', b'keep\n')
    else:
        r.setup('rm', '-qr', 'item')
        r.write('item/sub/file' if shape == 'file' else 'item', b'old\n')
        r.setup('add', 'item')
    r.write('one', b'pending one\n')
    r.write('two', b'pending two\n')
    with ExitStack() as held:
        for name in ('one', 'two', 'item/sub/file' if shape == 'file' else 'item'):
            if (r.root/name).is_file():
                held.enter_context((r.root/name).open('rb'))
        yield step(*command.split(), '--', 'item', 'one', 'two')
    assert (r.root/'one').read_bytes() == b'one\n' and (r.root/'two').read_bytes() == b'two\n'
    if shape == 'module':
        assert (r.root/'item/local').read_bytes() == b'keep\n'
    elif shape == 'directory':
        assert (r.root/'item/sub/file').read_bytes() == b'new child\n'
    elif shape == 'file':
        assert (r.root/'item').read_bytes() == b'new file\n'
    else:
        assert os.readlink(r.root/'item') == 'one'
    yield step('ls-files', '--stage', '-z')


def path_filter_outputs(r, command, driver):
    names = ['one', 'two']
    for name in names:
        os.utime(r.write(name, name.encode() + b'\n'), (1577880000,) * 2)
    r.setup('add', *names)
    r.setup('commit', '-qm', 'original')
    r.write('.git/info/attributes', b'one filter=test\ntwo filter=test\n')
    if driver == 'delay':
        delay_driver(r)
    else:
        r.setup('config', 'filter.test.smudge', 'echo %f >>.git/calls; sed s/^/view:/')
        r.setup('config', 'filter.test.clean', 'sed s/^view://')
    hook = r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho post-checkout >&2\n')
    hook.chmod(0o755)
    with ExitStack() as held:
        for name in names:
            path = r.write(name, b'unsaved local edit\n')
            held.enter_context(path.open('rb'))
        yield step(*command.split(), *names, data=b'')
        for name in names:
            original = name.encode() + b'\n'
            assert (r.root/name).read_bytes() == (original if driver == 'delay' else b'view:' + original)
            assert r.setup('show', ':' + name) == original
        if driver == 'delay':
            protocol = (r.root/'protocol').read_bytes()
            assert protocol.count(b'command=smudge\n') == 4
        else:
            assert (r.root/'.git/calls').read_bytes() == b'one\ntwo\n'
        assert not list((r.root/'.git').glob('.fori-stage-*'))
        yield step('diff-files', '--name-only', '-z')


def omitted_checkout(r, command, missing):
    names = ['good.delayed', 'omit.delayed', 'one', 'two']
    for name in names:
        os.utime(r.write(name, name.encode() + b'\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.write('.git/info/attributes', b'*.delayed filter=test\n')
    delay_driver(r)
    with ExitStack() as held:
        for name in names:
            path = r.root/name
            held.enter_context(path.open('rb'))
            if missing or name == 'omit.delayed':
                path.unlink()
            else:
                path.write_bytes(b'pending edit\n')
        yield step(*command.split(), *names)
    assert not (r.root/'omit.delayed').exists()
    for name in ('good.delayed', 'one', 'two'):
        assert (r.root/name).read_bytes() == name.encode() + b'\n'
    protocol = (r.root/'protocol').read_bytes()
    assert protocol.count(b'pathname=good.delayed\n') == 2
    assert protocol.count(b'pathname=omit.delayed\n') == 1
    assert not list((r.root/'.git').glob('.fori-stage-*'))
    yield step('diff-files', '--name-only', '-z')


def checkout_partial(r):
    r.setup('config', 'checkout.workers', '2')
    r.setup('config', 'checkout.thresholdForParallelism', '0')
    r.write('.gitattributes', b'*.delayed filter=test\n')
    for name in ('missing', 'good', 'omit.delayed', 'good.delayed'):
        r.write(name, name.encode())
    r.setup('add', '.')
    oid = r.setup('rev-parse', ':missing').strip().decode()
    (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()
    for name in ('missing', 'good', 'omit.delayed', 'good.delayed'):
        (r.root / name).unlink()
    delay_driver(r)
    yield step('checkout', '.')
    assert not (r.root / 'missing').exists() and not (r.root / 'omit.delayed').exists()
    for name in ('good', 'good.delayed'):
        assert (r.root / name).read_bytes() == name.encode()
    yield step('diff-files', '--name-only')


def delayed(r):
    seed(r)
    r.write('.gitattributes', b'*.delayed filter=test\n')
    for name in ('one.delayed', 'two.delayed', 'three.delayed'):
        r.write(name, name.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'filtered')
    r.setup('branch', 'filtered')
    r.setup('reset', '--hard', 'HEAD^')
    delay_driver(r)
    yield step('switch', '-q', 'filtered')
    assert (r.root / 'protocol').read_bytes().count(b'command=list_available_blobs') == 2


def delayed_alias(r):
    seed(r)
    r.setup('branch', 'plain')
    for name, data, mode in [('A/x', b'X', '100644'), ('A/y', b'Y', '100644'),
                             ('A/z', b'Z', '100644'), ('a', b'target', '120000'),
                             ('.gitattributes', b'A/z filter=test\n', '100644')]:
        oid = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
        r.setup('-c', 'core.ignorecase=false', 'update-index', '--add', '--cacheinfo', mode, oid, name)
    r.setup('commit', '-qm', 'alias')
    r.setup('checkout', '-qf', 'plain')
    (r.root / 'target').mkdir()
    local = r.root / 'target/local'
    local.write_bytes(b'keep\n')
    delay_driver(r)
    yield step('switch', '-q', 'main')
    assert not (r.root / 'target/z').exists()
    assert local.read_bytes() == b'keep\n'
    assert not (r.root / 'A').is_symlink()
    assert (r.root / 'A/z').is_file()


DELAY_DRIVER = br'''import sys
src, dst = sys.stdin.buffer, sys.stdout.buffer

def receive():
    while True:
        head = src.read(4)
        if not head:
            sys.exit(0)
        size = int(head, 16)
        if not size:
            return
        yield src.read(size-4)

def send(*lines):
    for line in lines:
        dst.write(b'%04x' % (4+len(line)) + line)
    dst.write(b'0000')
    dst.flush()

assert list(receive()) == [b'git-filter-client\n', b'version=2\n']
send(b'git-filter-server\n', b'version=2\n')
assert b'capability=delay\n' in list(receive())
send(b'capability=smudge\n', b'capability=clean\n', b'capability=delay\n')
pending = {}
while True:
    header = list(receive())
    if header == [b'command=list_available_blobs\n']:
        with open('protocol', 'ab') as out:
            out.writelines(header)
        send(*(b'pathname='+p+b'\n' for p in reversed(pending)))
        send(b'status=success\n')
        continue
    fields = dict(line.rstrip(b'\n').split(b'=', 1) for line in header)
    path = fields[b'pathname']
    body = b''.join(receive())
    if fields[b'command'] == b'smudge':
        with open('protocol', 'ab') as out:
            out.writelines(header)
        if b'can-delay' in fields and path != b'three.delayed':
            if path != b'omit.delayed':
                pending[path] = body
            send(b'status=delayed\n')
            continue
        if path in pending:
            assert not body
            body = pending.pop(path)
    send(b'status=success\n')
    send(body)
    send()
'''


def delay_driver(r):
    r.write('.git/delay.py', DELAY_DRIVER)
    r.setup('config', 'filter.test.process', 'python3 .git/delay.py')
    r.setup('config', 'filter.test.required', 'true')


def filters(r):
    seed(r)
    r.setup('config', 'filter.demo.smudge', 'echo %f >> seen; tr a-z A-Z')
    r.setup('config', 'filter.demo.required', 'true')
    r.setup('config', 'filter.demo.clean', 'cat')
    r.write('.gitattributes', b'*.txt filter=demo text=auto eol=crlf\n')
    for name in ('plain.txt', 'other.txt', 'binary.txt'):
        r.write(name, b'ab\0cd\n' if name == 'binary.txt' else b'text\n')
    r.setup('add', '.')
    with ExitStack() as held:
        for name in ('plain.txt', 'other.txt', 'binary.txt'):
            path = r.root / name
            held.enter_context(path.open('rb'))
            path.unlink()
        yield step('checkout-index', '-au')


def worktree_move_empty(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../source')
    r.setup('worktree', 'add', '-q', '--detach', 'source')
    r.write('source/pending', b'staged\n')
    r.setup('-C', 'source', 'add', 'pending')
    (r.root / 'source').rename(r.base / 'offline')
    index = r.root / '.git/worktrees/source1/index'
    original = index.stat().st_ino, index.read_bytes()
    for force in ((), ('-f',), ('-ff',)):
        yield step('worktree', 'move', *force, '../source', '')
        assert original == (index.stat().st_ino, index.read_bytes())
        assert not (r.root / 'source').exists()
        assert (r.base / 'source/.git').is_file()
    yield step('worktree', 'repair', '../offline')
    assert r.setup('-C', '../offline', 'show', ':pending') == b'staged\n'


def worktree_move_invalid(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../source')
    r.write('file', b'keep\n')
    r.write('occupied/source/kept', b'keep\n')
    config = r.root / '.git/config'
    admin = r.root / '.git/worktrees/source'
    paths = [config, admin / 'gitdir', admin / 'index', r.base / 'source/.git']
    before = [(p.stat().st_ino, p.read_bytes()) for p in paths]
    for name in ('../missing/leaf', '../missing/.', '../missing/..', '../source', '../source/child',
                 'file', 'file/child', 'occupied', './occupied/'):
        yield step('worktree', 'move', '--relative-paths', 'source', name)
        assert [(p.stat().st_ino, p.read_bytes()) for p in paths] == before
        assert not (r.base / 'missing').exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_move_prefix(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../source')
    r.write('sub/occupied/source/file', b'keep\n')
    for name in ('occupied', './occupied/', 'missing/.', '../missing/leaf'):
        yield step('-C', 'sub', 'worktree', 'move', 'source', name)
        assert (r.base / 'source/.git').is_file()
    yield step('-C', 'sub', 'worktree', 'move', 'source', '')
    assert (r.root / 'sub/source/.git').is_file()
    yield step('worktree', 'list', '--porcelain')


def worktree_selection_end(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../-f')
    yield step('worktree', 'lock', '--reason', '--end-of-options', '--end-of-options', '-f')
    assert (r.root / '.git/worktrees/-f/locked').read_bytes() == b'--end-of-options\n'
    yield step('worktree', 'unlock', '--end-of-options', '-f')
    yield step('worktree', 'move', '--end-of-options', '-f', '-moved')
    assert (r.root / '-moved/.git').is_file()
    yield step('worktree', 'repair', '--end-of-options', '-moved')
    yield step('worktree', 'remove', '--end-of-options', '-moved')
    assert not (r.root / '-moved').exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_selection_help(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    for cmd in ('lock', 'unlock', 'move', 'remove', 'repair'):
        for flag in ('--help', '-hff', '--no-', '--no-r=bad', '--f=bad', '--unknown=bad'):
            yield step('worktree', cmd, flag, 'linked')
    for cmd in ('move', 'remove'):
        yield step('worktree', cmd, '-ffh', 'linked')
        yield step('worktree', cmd, '--no-f=1', 'linked')
    for arg in ('--n', '--no'):
        yield step('worktree', 'move', arg, 'linked', '../other')
    assert (r.base / 'linked/.git').is_file()
    yield step('worktree', 'list', '--porcelain')


def worktree_selection_negate(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    r.setup('worktree', 'lock', '--reason', 'keep', 'linked')
    for flag in ('--n', '--no', '--no-f'):
        yield step('worktree', 'remove', '-ff', flag, 'linked')
        assert (r.base / 'linked/.git').is_file()
        assert (r.root / '.git/worktrees/linked/locked').read_bytes() == b'keep\n'
    yield step('worktree', 'unlock', 'linked')
    yield step('worktree', 'list', '--porcelain')


def worktree_relative_tracking(r):
    seed(r)
    r.setup('remote', 'add', 'origin', 'nowhere')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    r.setup('worktree', 'add', '-q', '--detach', '../held')
    (r.base / 'held').rename(r.base / 'offline')
    yield step('worktree', 'add', '-f', '--relative-paths', '--track', '-b', 'topic', '../held', 'origin/topic')
    for key, value in [('core.repositoryformatversion', b'1'), ('extensions.relativeWorktrees', b'true'),
                       ('branch.topic.remote', b'origin'), ('branch.topic.merge', b'refs/heads/topic')]:
        assert r.setup('config', '--local', '--get-all', key).splitlines() == [value]
    assert (r.base / 'held/.git').read_bytes().startswith(b'gitdir: ../')
    assert r.setup('-C', '../held', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'origin/topic')
    yield step('worktree', 'list', '--porcelain')


def worktree_relative_parents(r):
    seed(r)
    (r.base / 'folder').mkdir()
    (r.base / 'alias').symlink_to('folder')
    yield step('worktree', 'add', '-q', '--detach', '--relative-paths', '../alias/missing/deep/linked')
    linked = r.base / 'folder/missing/deep/linked'
    assert linked.joinpath('a').read_bytes() == b'first\n'
    assert r.setup('-C', '../alias/missing/deep/linked', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
    yield step('worktree', 'move', '--relative-paths', 'linked', '../folder/next')
    assert r.setup('-C', '../folder/next', 'show', ':a') == b'first\n'
    yield step('worktree', 'list', '--porcelain')


def worktree_readonly_parent(r):
    seed(r)
    r.write('folder/nested', b'nested checkout\n')
    r.setup('add', 'folder/nested')
    r.setup('commit', '-qm', 'nested')
    parent = r.base / 'readonly'
    target = parent / 'linked'
    target.mkdir(parents=True)
    target.chmod(0o750)
    before = target.stat()
    parent.chmod(0o555)
    try:
        yield step('worktree', 'add', '-q', '--relative-paths', '-b', 'reuse', '../readonly/linked')
        after = target.stat()
        assert (after.st_ino, after.st_mode) == (before.st_ino, before.st_mode)
        assert (target / 'folder/nested').read_bytes() == b'nested checkout\n'
        assert (target / '.git').read_bytes().startswith(b'gitdir: ../')
        assert sorted(p.name for p in parent.iterdir()) == ['linked']
        assert not list((r.root / '.git').glob('.fori-stage-*'))
        yield step('-C', '../readonly/linked', 'status', '--porcelain')
        yield step('-C', '../readonly/linked', 'show', ':folder/nested')
    finally:
        parent.chmod(0o755)


def worktree_destination_reuse(r):
    seed(r)
    folder = r.base / 'folder'
    target = folder / 'linked'
    target.mkdir(parents=True)
    initial = target.stat().st_ino
    yield step('worktree', 'add', '-q', '--detach', '../folder/linked')
    assert target.stat().st_ino == initial
    (target / 'pending').write_bytes(b'staged\n')
    r.setup('-C', '../folder/linked', 'add', 'pending')
    r.setup('worktree', 'add', '-q', '--detach', '../next/linked')
    (r.base / 'next/linked').rename(r.base / 'offline')
    (r.base / 'next/linked').mkdir()
    yield step('worktree', 'move', '--force', '../folder/linked', '../next')
    assert not target.exists()
    assert (r.base / 'next/linked').stat().st_ino == initial
    assert r.setup('-C', '../next/linked', 'show', ':pending') == b'staged\n'
    yield step('worktree', 'list', '--porcelain')


def worktree_move_destination(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '-b', 'topic', '../linked')
    (r.base / 'linked/a').write_bytes(b'edited\n')
    (r.base / 'next/linked').mkdir(parents=True)
    yield step('worktree', 'move', 'linked', '../next')
    for name, locked in [('other', False), ('locked', True)]:
        r.setup('worktree', 'add', '-q', '../' + name)
        if locked:
            r.setup('worktree', 'lock', '--reason', 'travel', name)
        (r.base / name).rename(r.base / ('offline-' + name))
        source = '../other' if locked else '../next/linked'
        yield step('worktree', 'move', source, '../' + name)
        yield step('worktree', 'move', '-f', source, '../' + name)
        if locked:
            yield step('worktree', 'move', '-f', '-f', source, '../' + name)
        yield step('worktree', 'list', '--porcelain', '-z')


def worktree_remove_access(r):
    seed(r)
    root = r.base / 'linked'
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    (root / 'a').chmod(0o444)
    (root / 'empty').mkdir()
    (root / 'empty').chmod(0o555)
    yield step('worktree', 'remove', '../linked')
    assert not root.exists()
    assert not (r.root / '.git/worktrees/linked').exists()
    r.setup('worktree', 'add', '-q', '--no-checkout', '--detach', '../linked')
    yield step('worktree', 'remove', '--force', '../linked')
    assert not root.exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_remove_tree(r):
    seed(r)
    root = r.base / 'linked'
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    outside = r.base / 'outside'
    outside.mkdir()
    (outside / 'keep').write_bytes(b'outside\n')
    (root / 'local/deep').mkdir(parents=True)
    (root / 'local/deep/pending').write_bytes(b'staged\n')
    r.setup('-C', '../linked', 'add', 'local/deep/pending')
    (root / 'local/deep/pending').write_bytes(b'unstaged\n')
    (root / 'local/deep/link').symlink_to('../../../outside')
    assert (root / 'local/deep/link/keep').read_bytes() == b'outside\n'
    (root / 'private').write_bytes(b'untracked\n')
    yield step('worktree', 'remove', '../linked')
    assert r.setup('-C', '../linked', 'show', ':local/deep/pending') == b'staged\n'
    yield step('worktree', 'remove', '--force', '../linked')
    assert not root.exists()
    assert (outside / 'keep').read_bytes() == b'outside\n'
    yield step('worktree', 'list', '--porcelain')


def worktree_remove_gitlink(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    r.setup('-C', '../linked', 'init', '-q', 'nested')
    head = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('-C', '../linked', 'update-index', '--add', '--cacheinfo', f'160000,{head},nested')
    yield step('worktree', 'remove', '../linked')
    assert (r.base / 'linked/nested/.git/HEAD').is_file()


def worktree_remove_refresh(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '-b', 'topic', '../linked')
    linked = r.base / 'linked'
    index = r.root / '.git/worktrees/linked/index'
    trace = r.root / '.git/trace-refresh'
    r.write('.git/hooks/post-index-change', b'''#!/bin/sh
lock=-
test ! -e "$GIT_DIR/index.lock" || lock=L
test "$GIT_WORK_TREE" = . && test "$GIT_DIR" -ef ../repo/.git/worktrees/linked || exit 1
echo "$*:${PWD##*/}:$lock" >> ../repo/.git/trace-refresh
''').chmod(0o755)
    (linked / 'local').write_bytes(b'untracked\n')
    os.utime(linked / 'a', (1577880000, 1577880000))
    yield step('worktree', 'remove', 'linked')
    assert trace.read_bytes() == b'0 0:linked:-\n'
    (linked / 'local').unlink()
    os.utime(linked / 'a', (1577880010, 1577880010))
    yield step('worktree', 'remove', 'linked')
    assert trace.read_bytes() == b'0 0:linked:-\n' * 2
    r.setup('worktree', 'add', '-q', '../linked', 'topic')
    (linked / 'a').write_bytes(b'staged\n')
    r.setup('-C', '../linked', 'add', 'a')
    trace.unlink()
    stamp = (linked / 'a').stat().st_mtime_ns
    os.utime(index, ns=(stamp + 3000000000,) * 2)
    yield step('worktree', 'remove', 'linked')
    assert not trace.exists()
    os.utime(index, ns=(stamp, stamp))
    yield step('worktree', 'remove', 'linked')
    assert trace.read_bytes() == b'0 0:linked:-\n'


def worktree_literal_suffix(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../path/item')
    (r.root / 'item').mkdir()
    kept = r.base / 'path/item/local'
    kept.write_bytes(b'untracked')
    for name in ('item/', 'item/.', 'path/./item', 'path//item'):
        yield step('worktree', 'lock', name)
        yield step('worktree', 'move', '-ff', name, '../wrong')
        yield step('worktree', 'remove', '-ff', name)
        assert kept.read_bytes() == b'untracked'
    yield step('worktree', 'lock', '--reason', 'keep', 'path/item')
    yield step('worktree', 'unlock', 'item/')
    yield step('worktree', 'list', '--porcelain')
    yield step('worktree', 'unlock', '../path/./item/')


def worktree_folded_suffix(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../first/item')
    r.setup('worktree', 'add', '-q', '--detach', '../second/ITEM')
    folded = ('-c', 'core.ignoreCase=true', 'worktree')
    yield step(*folded, 'remove', '-f', 'item')
    yield step(*folded, 'lock', 'FIRST/ITEM')
    yield step(*folded, 'list', '--porcelain')
    yield step('-c', 'core.ignoreCase=false', 'worktree', 'unlock', 'item')
    yield step(*folded, 'move', 'Second/item', '../moved')
    yield step(*folded, 'lock', 'ITEM')


def worktree_selection_options(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../-linked')
    yield step('worktree', 'lock', '--reason=old', '--reason', 'trip', '--', '-linked')
    yield step('worktree', 'list', '--porcelain')
    yield step('worktree', 'remove', '-ff', '--no-force', '-f', '--', '-linked')
    yield step('worktree', 'move', '--force', '--no-force', '--', '-linked', '../moved')
    yield step('worktree', 'unlock', '--', '-linked')
    yield step('worktree', 'lock', '--reason=old', '--no-reason', '--', '-linked')
    yield step('worktree', 'remove', '--', '-linked')
    yield step('worktree', 'unlock', '--', '-linked')
    yield step('worktree', 'move', '--', '-linked', '../-moved')
    yield step('worktree', 'remove', '--', '-moved')


def worktree_selection_errors(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    for cmd in ('lock', 'unlock', 'move', 'remove'):
        yield step('worktree', cmd, '-h')
        yield step('worktree', cmd)
        yield step('worktree', cmd, '--invalid', 'linked')
    yield step('worktree', 'lock', 'linked', '--reason')
    yield step('worktree', 'lock', 'linked', '--no-reason=x')
    yield step('worktree', 'remove', '-ffx', 'linked')
    yield step('worktree', 'remove', '--force=yes', 'linked')
    yield step('worktree', 'move', '--relative-paths=no', 'linked', '../other')
    yield step('worktree', 'move', '.', '../other')
    yield step('worktree', 'remove', '.')
    yield step('worktree', 'list', '--porcelain')


def worktree_manage(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked')
    yield step('worktree', 'lock', '../linked', '--reason', 'travel')
    yield step('worktree', 'list', '--porcelain')
    yield step('worktree', 'unlock', '../linked')
    yield step('worktree', 'move', '../linked', '../moved')
    (r.base / 'moved').rename(r.base / 'renamed')
    yield step('worktree', 'repair', '../renamed')
    yield step('worktree', 'list', '--porcelain')
    (r.base / 'renamed' / 'a').write_bytes(b'dirty')
    yield step('worktree', 'remove', '../renamed')
    yield step('worktree', 'remove', '-f', '../renamed')


def worktree_repair_main(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    link = r.base / 'linked/.git'
    original = link.read_bytes()
    link.unlink()
    yield step('worktree', 'repair', '.')
    assert link.read_bytes() == original
    yield step('worktree', 'repair', '.git', './.')
    yield step('-C', '../linked', 'worktree', 'repair', '../' + r.root.name)
    yield step('worktree', 'list', '--porcelain')


def worktree_repair_batch(r):
    seed(r)
    for name in ('first', 'second'):
        r.setup('worktree', 'add', '-q', '--detach', '../' + name)
        r.setup('-C', '../' + name, 'update-ref', 'refs/worktree/keep', 'HEAD')
    (r.base / 'first/.git').unlink()
    second = r.root / '.git/worktrees/second/gitdir'
    second.unlink()
    yield step('worktree', 'repair', '--relative-paths', '../second')
    for name in ('first', 'second'):
        link = r.base / name / '.git'
        back = r.root / '.git/worktrees' / name / 'gitdir'
        assert link.read_bytes().startswith(b'gitdir: ../') and not os.path.isabs(back.read_bytes().rstrip())
        assert (back.parent / os.fsdecode(back.read_bytes().rstrip())).resolve() == link.resolve()
        assert r.setup('-C', '../' + name, 'rev-parse', 'refs/worktree/keep') == r.setup('rev-parse', 'HEAD')
    yield step('worktree', 'repair', '--no-relative-paths', '../second', '../first', '../second')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_repair_options(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    link = r.base / 'linked/.git'
    saved = link.read_bytes()
    link.unlink()
    for args in [('-h',), ('--help-all',), ('--bad',), ('-z',), ('missing', '--bad'),
                 ('--relative-paths=yes',), ('--no-r=1',), ('--no-',)]:
        yield step('worktree', 'repair', *args)
        assert not link.exists()
    yield step('worktree', 'repair', '--relative', '--no-r', '--')
    assert link.read_bytes() == saved


def worktree_repair_dash(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    moved = r.root / '-moved'
    (r.base / 'linked').rename(moved)
    yield step('worktree', 'repair', '--', '-moved')
    assert (r.root / '.git/worktrees/linked/gitdir').read_bytes().rstrip() == os.fsencode(moved / '.git')
    yield step('worktree', 'list', '--porcelain')


def worktree_repair_relative(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    moved = r.base / 'moved'
    (r.base / 'linked').rename(moved)
    pointer = r.root / '.git/worktrees/linked/gitdir'
    link = moved / '.git'
    yield step('worktree', 'repair', '../moved', '--rel')
    assert not os.path.isabs(pointer.read_bytes().rstrip())
    assert link.read_bytes().startswith(b'gitdir: ../')
    yield step('worktree', 'repair', '--relative-paths', '../moved', '--no-relative-paths')
    assert pointer.read_bytes().rstrip() == os.fsencode(link)
    assert link.read_bytes().rstrip() == b'gitdir: ' + os.fsencode(pointer.parent)
    yield step('worktree', 'list', '--porcelain')


def worktree_repair_subdir(r):
    seed(r)
    (r.root / 'here').mkdir()
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    (r.base / 'linked').rename(r.base / 'moved')
    yield step('-C', 'here', 'worktree', 'repair', '../moved')
    yield step('worktree', 'list', '--porcelain')


def worktree_repair_errors(r):
    seed(r)
    (r.root / 'empty').mkdir()
    (r.root / 'other/.git').mkdir(parents=True)
    yield step('worktree', 'repair', 'absent', 'empty', 'other', 'missing')
    yield step('worktree', 'repair', '--', '--missing', '-')


def worktree_repair(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked')
    link = r.base / 'linked' / '.git'
    link.write_bytes(b'gitdir: ' + os.fsencode(r.base / 'old' / '.git' / 'worktrees' / 'linked') + b'\n')
    yield step('worktree', 'repair')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_misdirected(r):
    seed(r)
    r.setup('init', '-q', '../other')
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    link = r.base / 'linked/.git'
    before = link.read_bytes()
    other = r.base / 'other/.git'
    head = (other / 'HEAD').read_bytes()
    link.write_bytes(b'gitdir: ' + os.fsencode(other.resolve()) + b'\n')
    yield step('worktree', 'repair')
    assert link.read_bytes() == before
    assert (other / 'HEAD').read_bytes() == head and not (other / 'index').exists()
    yield step('-C', '../linked', 'status', '--porcelain')


def worktree_relocated(r):
    seed(r)
    r.setup('worktree', 'add', '--detach', '-q', '../linked')
    link = r.base / 'linked'
    (link / '.git').write_bytes(b'gitdir: ' + os.fsencode(r.base / 'old/.git/worktrees/linked') + b'\n')
    link.rename(r.base / 'moved')
    yield step('worktree', 'repair', '../moved')
    (r.root / '.git/worktrees/linked/gitdir').unlink()
    yield step('worktree', 'repair', '../moved')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_replaced(r):
    import shutil
    seed(r)
    r.setup('worktree', 'add', '--detach', '-q', '../linked')
    root = r.base / 'linked'
    shutil.rmtree(root)
    root.write_bytes(b'replacement')
    yield step('worktree', 'repair')
    yield step('worktree', 'prune')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_prune_batch(r):
    seed(r)
    registrations = r.root / '.git/worktrees'
    for name in ('alpha', 'beta', 'kept'):
        r.setup('worktree', 'add', '-q', '--detach', '../' + name)
        admin = registrations / name
        # Removing these entries needs write permission on their parent only.
        (admin / 'index').chmod(0o444)
        (admin / 'empty').mkdir()
        (admin / 'empty').chmod(0o555)
        if name == 'kept':
            r.setup('worktree', 'lock', '../kept')
        (r.base / name).rename(r.base / ('offline-' + name))
    yield step('worktree', 'prune', '--dry-run', '--expire=all')
    assert len(list(registrations.iterdir())) == 3
    yield step('worktree', 'prune', '--expire=all')
    assert list(registrations.iterdir()) == [registrations / 'kept']
    yield step('worktree', 'unlock', '../kept')
    yield step('worktree', 'prune', '--expire=all')
    assert not registrations.exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_prune_returned(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--relative-paths', '--detach', '../linked')
    r.setup('worktree', 'add', '-q', '--detach', '../missing')
    root = r.base / 'linked'
    admin = r.root / '.git/worktrees/linked'
    (root / 'a').write_bytes(b'only staged\n')
    r.setup('-C', '../linked', 'add', 'a')
    (root / 'a').write_bytes(b'not staged\n')
    index = (admin / 'index').read_bytes()
    root.rename(r.base / 'offline')
    (r.base / 'missing').rename(r.base / 'other')
    yield step('worktree', 'prune', '--dry-run', '--expire=all')
    (r.base / 'offline').rename(root)
    yield step('worktree', 'prune', '--expire=all')
    assert not (admin.parent / 'missing').exists()
    assert (admin / 'index').read_bytes() == index
    assert (root / 'a').read_bytes() == b'not staged\n'
    yield step('-C', '../linked', 'show', ':a')
    yield step('worktree', 'list', '--porcelain')


def worktree_prune_locked(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--lock', '../linked')
    (r.base / 'linked').rename(r.base / 'gone')
    pointer = r.root / '.git/worktrees/linked/gitdir'
    pointer.write_bytes(b'\0')
    yield step('worktree', 'prune')
    assert pointer.read_bytes() == b'\0'


def checkout_symlink_submodule(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/file', b'child')
    r.setup('-C', 'sub', 'add', 'file')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('submodule', 'absorbgitdirs', 'sub')
    r.setup('switch', '-qc', 'link')
    r.setup('rm', '-qf', 'sub')
    sentinel = r.write('target/keep', b'valuable')
    os.symlink('target', r.root / 'sub')
    r.setup('add', 'sub')
    r.setup('commit', '-qm', 'link')
    yield step('checkout', '--recurse-submodules', 'main')
    assert sentinel.read_bytes() == b'valuable' and (r.root / 'sub/file').read_bytes() == b'child'


def worktree_expire(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked')
    (r.base / 'linked').rename(r.base / 'gone')
    yield step('worktree', 'prune', '--verbose', '--expire=2.days.ago')
    assert (r.root / '.git/worktrees/linked/index').exists()
    yield step('worktree', 'prune', '-v', '--expire', 'now')
    assert not (r.root / '.git/worktrees/linked').exists()


def worktree_list_expiry(r):
    seed(r)
    # Compare seconds, not elapsed wall time. A missing index has no grace period.
    for name in ('younger', 'boundary', 'absent', 'locked'):
        r.setup('worktree', 'add', '-q', '--detach', '../' + name)
        if name == 'locked':
            r.setup('worktree', 'lock', '--reason', 'keep\nthis', '../locked')
        (r.base / name).rename(r.base / ('gone-' + name))
        index = r.root / '.git/worktrees' / name / 'index'
        if name == 'absent':
            index.unlink()
        else:
            stamp = 1700000001 if name == 'younger' else 1700000000
            os.utime(index, (stamp, stamp))
    yield step('worktree', 'list', '--expire=@1700000000')
    yield step('worktree', 'list', '--verbose', '--expire', '@1699999999')
    yield step('worktree', 'list', '--porcelain', '--expire', '@1700000000')
    yield step('worktree', 'list', '--porcelain', '-z', '--expire=2023-11-15T00:13:19+02:00')
    yield step('worktree', 'list', '--porcelain', '--expire=2023-11-14T22:13:20Z')
    yield step('worktree', 'list', '--porcelain', '-z', '--expire=now', '--no-expire')
    yield step('worktree', 'list', '--porcelain', '--expire=never', '--expire=all')
    assert len(list((r.root / '.git/worktrees').iterdir())) == 4


def expiry_link(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    r.write('../linked/pending', b'pending')
    r.setup('-C', '../linked', 'add', 'pending')
    (r.base / 'linked').rename(r.base / 'moved')
    index = r.root / '.git/worktrees/linked/index'
    stamp = 1700000000 * 10**9 + 500000000
    os.utime(index, ns=(stamp, stamp))
    return index


def worktree_expiry_relative(r):
    index = expiry_link(r)
    original = index.stat().st_ino, index.read_bytes()
    # The staged index is one second newer than each cutoff, even before its fractional mtime.
    for age, seconds in [('1.day.ago', 86400), ('yesterday', 86400), ('one week ago', 604800),
                         ('1.day.2.hours.ago', 93600), ('90.minutes', 5400), ('2.seconds.ago', 2)]:
        r.env['GIT_TEST_DATE_NOW'] = str(1700000000 + seconds - 1)
        yield step('worktree', 'list', '--porcelain', '-z', '--expire=' + age)
        yield step('worktree', 'prune', '-nv', '--expire', age)
        yield step('worktree', 'prune', '-v', '--expire=' + age)
        assert (index.stat().st_ino, index.read_bytes()) == original
    # At equality Git compares whole seconds and removes the missing checkout.
    r.env['GIT_TEST_DATE_NOW'] = '1700086400'
    yield step('worktree', 'list', '--porcelain', '--expire=1.day.ago')
    yield step('worktree', 'prune', '-nv', '--expire=1.day.ago')
    assert (index.stat().st_ino, index.read_bytes()) == original
    yield step('worktree', 'prune', '-v', '--expire=1.day.ago')
    assert not index.parent.exists()


def worktree_expiry_calendar(r):
    index = expiry_link(r)
    original = index.stat().st_ino, index.read_bytes()
    r.env['GIT_TEST_DATE_NOW'] = '1711886400'  # Sunday, March 31, 2024 at noon UTC
    # March 31 minus one month normalizes to March 2, not February 29.
    for age, boundary in [('1.month.ago', 1709380800), ('one year ago', 1680264000),
                          ('last.sunday', 1711281600), ('2.sundays.ago', 1710676800),
                          ('2024-02-29', 1709208000), ('02/29/2024', 1709208000), ('29.02.2024', 1709208000)]:
        os.utime(index, (boundary + 1, boundary + 1))
        yield step('worktree', 'list', '--porcelain', '-z', '--expire=' + age)
        yield step('worktree', 'prune', '-v', '--expire', age)
        assert (index.stat().st_ino, index.read_bytes()) == original
        os.utime(index, (boundary, boundary))
        yield step('worktree', 'list', '--porcelain', '--expire=' + age)
        yield step('worktree', 'prune', '-nv', '--expire', age)
        assert (index.stat().st_ino, index.read_bytes()) == original
    yield step('worktree', 'prune', '-v', '--expire=02-29-2024')
    assert not index.parent.exists()


def worktree_expiry_headers(r):
    index = expiry_link(r)
    for cutoff in ('@0 +0000', '@99999999 +0100', '@1699999999 -1100', '1700000000 +1200',
                   '0001700000000', '@4102444800 -1130', '@18446744073709551614 +0000'):
        yield step('worktree', 'list', '--porcelain', '-z', '--expire', cutoff)
        yield step('worktree', 'prune', '-nv', '--expire=' + cutoff)
    yield step('worktree', 'prune', '--expire=@1699999999 -1100')
    assert index.is_file()
    yield step('worktree', 'prune', '-v', '--expire', '@1700000000 +1200')
    assert not index.parent.exists()


def worktree_expiry_epoch(r):
    index = expiry_link(r)
    # A short epoch is unambiguous only in the object-header form.
    os.utime(index, (99999999, 99999999))
    yield step('worktree', 'prune', '--expire=@99999998 +0000')
    assert index.is_file()
    yield step('worktree', 'list', '--porcelain', '--expire=@99999999 -0130')
    yield step('worktree', 'prune', '-v', '--expire=@99999999 -0130')
    assert not index.parent.exists()


def worktree_expiry_zones(r):
    index = expiry_link(r)
    for cutoff in ('2023-11-15T00:13:19+0200', '2023-11-14 17:13:20 -0500',
                   '2023-11-15 00:13:19 +02:00', '2023-11-14T22:13:20.125Z'):
        yield step('worktree', 'list', '--porcelain', '--expire=' + cutoff)
        yield step('worktree', 'prune', '-nv', '--expire', cutoff)
    yield step('worktree', 'prune', '--expire=2023-11-14 17:13:19 -0500')
    assert index.is_file()
    yield step('worktree', 'prune', '--expire=2023-11-15T00:13:20+0200')
    assert not index.parent.exists()


def worktree_expiry_rejections(r):
    index = expiry_link(r)
    original = (index.stat().st_ino, index.read_bytes())
    for args in [('--expire=4102444800', '--expire=all'), ('--expire=now', '--expire=@4102444800'),
                 ('--expire', '4102444800 +0000'), ('--expire=9999999999',),
                 ('--expire=@18446744073709551615 +0000',), ('--expire=18446744073709551616',),
                 ('--expire', '-'), ('--expire', '--verbose')]:
        yield step('worktree', 'list', '--porcelain', *args)
        yield step('worktree', 'prune', *args)
        assert (index.stat().st_ino, index.read_bytes()) == original
    yield step('worktree', 'repair', '../moved')
    assert r.setup('-C', '../moved', 'show', ':pending') == b'pending'


def worktree_expiry_flags(r):
    index = expiry_link(r)
    for action in ('list', 'prune'):
        for flag in ('--help', '--n', '--no-', '--no-e=yes', '--v=1', '--no-v=yes'):
            yield step('worktree', action, flag)
        yield step('worktree', action, '--expire=never', '--end-of-options')
        yield step('worktree', action, '--end-of-options', '--expire=now')
        yield step('worktree', action, '--expire=never', '-')
        assert index.is_file()


def worktree_prune_boundary(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    (r.base / 'linked').rename(r.base / 'gone')
    admin = r.root / '.git/worktrees/linked'
    os.utime(admin / 'index', (1700000000, 1700000000))
    yield step('worktree', 'prune', '-nv', '--expire=@1700000000')
    yield step('worktree', 'prune', '--expire=all', '--no-expire')
    yield step('worktree', 'prune', '--expire', '1699999999', '--verbose')
    yield step('worktree', 'prune', '--expire=2023-11-15T00:13:19+02:00')
    assert (admin / 'index').is_file()
    yield step('worktree', 'prune', '-n', '--no-dry-run', '-v', '--expire=@1700000000')
    assert not admin.exists()
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_expiry_options(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    (r.base / 'linked').rename(r.base / 'gone')
    yield step('worktree', 'list', '--porc', '-z', '--exp=never')
    yield step('worktree', 'list', '--porcelain', '--no-porcelain', '-vv', '--no-verbose', '--')
    yield step('worktree', 'list', '-zv', '--porcelain')
    yield step('worktree', 'list', '--porcelain=yes')
    for command in ('list', 'prune'):
        yield step('worktree', command, '-h')
        yield step('worktree', command, '--expire')
        yield step('worktree', command, '--expire=')
        yield step('worktree', command, '--', '--expire=now')
        yield step('worktree', command, '-')
        yield step('worktree', command, '--unknown')
    assert (r.root / '.git/worktrees/linked/index').is_file()


def worktree_prune(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked')
    (r.base / 'linked').rename(r.base / 'gone')
    yield step('worktree', 'prune', 'abc')
    yield step('worktree', 'prune', '--dry-run')
    yield step('worktree', 'prune')
    yield step('worktree', 'list', '--porcelain')


def rm_materialized_sparse(r):
    seed(r)
    r.write('outside/file', b'original\n')
    r.setup('add', 'outside/file')
    r.setup('commit', '-qm', 'outside')
    r.setup('sparse-checkout', 'set', '--no-cone', '/a')
    r.setup('update-index', '--no-skip-worktree', 'outside/file')
    r.write('outside/file', b'keep local changes\n')
    yield step('rm', '-f', 'outside/file')
    yield step('ls-files', '-s', 'outside/file')
    assert (r.root / 'outside/file').read_bytes() == b'keep local changes\n'
    yield step('rm', '--sparse', '-f', 'outside/file')


def many_files_index(r):
    import hashlib
    r.setup('config', 'feature.manyFiles', 'true')
    # UNTR embeds the absolute worktree name, different even for two Git controls.
    r.setup('config', 'core.untrackedCache', 'false')
    r.write('file', b'first\n')
    yield step('add', 'file')
    path = r.root / '.git/index'
    size = hashlib.new(r.algo).digest_size
    data = path.read_bytes()
    assert int.from_bytes(data[4:8], 'big') == 4
    assert data[-size:] == bytes(size)
    r.write('file', b'second\n')
    yield step('-c', 'index.skipHash=false', 'add', 'file')
    data = path.read_bytes()
    assert data[-size:] == hashlib.new(r.algo, data[:-size]).digest()


def refresh_gitlink(r):
    seed(r)
    r.setup('init', '-q', '--object-format=' + r.algo, 'child')
    r.setup('-C', 'child', 'commit', '--allow-empty', '-qm', 'first')
    r.setup('add', 'child')
    r.setup('-C', 'child', 'commit', '--allow-empty', '-qm', 'second')
    yield step('update-index', '--refresh')
    yield step('update-index', '--ignore-submodules', '--refresh')


def stash_nested_untracked(r):
    seed(r)
    r.setup('init', '-q', 'child')
    r.write('child/canary', b'keep me\n')
    yield step('stash', 'push', '-u')
    yield step('ls-tree', '-r', 'stash^3')
    r.write('a', b'changed\n')
    r.write('extra', b'extra\n')
    yield step('stash', 'push', '--include-untracked')
    yield step('stash', 'show', '--include-untracked')
    assert (r.root / 'child/canary').read_bytes() == b'keep me\n'


def stash_reset_filters(r, route):
    for name in ('one', 'two'):
        r.write(name, name.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('.git/info/attributes', b'two filter=view\n')
    r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; cat')
    if route == 'clean':
        r.setup('config', 'filter.view.clean', 'cat')
    if route == 'staged':
        r.write('one', b'staged\n')
        r.setup('add', 'one')
    args = ['stash', 'push', '-q']
    if route == 'keep':
        args.append('--keep-index')
    if route == 'include':
        args.append('-u')
        r.write('extra', b'untracked\n')
    with ExitStack() as held:
        for name in ('one', 'two'):
            held.enter_context(r.write(name, b'pending ' + name.encode() + b'\n').open('rb'))
        yield step(*args)
    assert (r.root/'.git/calls').read_bytes() == b'two\n'
    assert not list((r.root/'.git').glob('.fori-stage-*'))
    for name in ('one', 'two'):
        assert (r.root/name).read_bytes() == name.encode() + b'\n'
        assert r.setup('show', 'refs/stash:' + name) == b'pending ' + name.encode() + b'\n'
    yield step('ls-files', '--stage', '-z')


def stash_exchange(r):
    seed(r)
    yield step('stash', 'export', '--print')
    for msg in ('change one', 'change two'):
        r.write('a', msg.encode() + b'\n')
        r.setup('stash', 'push', '-m', msg)
    yield step('stash', 'export', '--print')
    yield step('stash', 'export', '--to-ref', 'refs/heads/transfer')
    yield step('stash', 'clear')
    yield step('stash', 'import', 'transfer')
    yield step('stash', 'list')
    yield step('stash', 'export', '--print', 'stash@{1}', 'stash@{0}')
    yield step('stash', 'import', 'HEAD')
    yield step('stash', 'list')


def patch_list_options(r, cmd, case):
    option = '--pathspec-from-file'
    missing = option + '=:(optional)absent'
    active = option + '=list'
    names = ('a', 'b', '-p', '--', missing)
    for name in names:
        os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in names:
        os.utime(r.write(name, b'staged\n'), (1577880010,) * 2)
    r.setup('add', '.')
    original = {name: r.write(name, b'local edits\n').stat() for name in names}
    r.write('list', b'b\n')
    r.write(':(optional)absent', b'b\n')
    args = {
        'missing': [missing, '-p'],
        'detached': ['-p', option, ':(optional)absent'],
        'clear': [active, option + '=', '--patch'],
        'empty': [option, '', '-p'],
        'negated': ['--no-pathspec-from-file', '-p'],
        'nul': ['-p', '--pathspec-file-nul', '--no-pathspec-fi'],
        'late': ['-p', 'a', missing],
        'context': ['-U', '1', missing, '-p'],
        'cluster': [missing, '-pU1'],
        'flag-value': [option, '-p', option + '=', '-p'],
        'separator-value': ['-p', '--pathspec-fr', '--', option + '='],
        'literal': ['-p', missing],
        'literal-separator': [missing, '-p'],
        'literal-flag': [missing, '-p'],
        'previous': [active, missing, '-p'],
        'retained': [active, '--no-pathspec-from-file', '-p'],
        'stdin': ['-p', option + '=-'],
        'active': ['-p', option + '=:(optional)list'],
        'orphan-nul': [missing, '--pathspec-file-nul', '-p'],
        'staged': [missing, '-Sp'],
        'both': ['-SWp', missing],
        'source': ['--source', 'HEAD', '--pathspec-fr=:(optional)absent', '-p'],
        'quiet': ['-qp', missing],
        'intent': [missing, '-Np'],
        'tree': ['HEAD', missing, '-p'],
    }[case]
    name = {'literal': missing, 'literal-separator': '--', 'literal-flag': '-p'}.get(case, 'a')
    if case not in ('late', 'active'):
        args.extend(['--', name])
    index = r.root/'.git/index'
    before = index.read_bytes()
    head = r.setup('reflog', '--format=%H', 'HEAD')
    yield step(cmd, *args, data=b'y\n' * len(names))
    assert r.setup('reflog', '--format=%H', 'HEAD') == head
    assert not (r.root/'.git/index.lock').exists() and not (r.root/'.git/ORIG_HEAD').exists()
    rejected = case in ('previous', 'retained', 'stdin', 'active', 'orphan-nul')
    if rejected:
        assert index.read_bytes() == before
    for path, stat in original.items():
        selected = path == name and not rejected
        # Divergent combined changes fall back to the worktree, not the index.
        unstaged = selected and (cmd == 'reset' or case == 'staged')
        assert r.setup('show', ':' + path) == (b'base\n' if unstaged else b'staged\n')
        file = r.root/path
        if not selected or cmd == 'reset' or case == 'staged':
            assert os.path.samestat(stat, file.stat()) and file.read_bytes() == b'local edits\n'
        else:
            assert file.read_bytes() == (b'base\n' if case in ('both', 'source', 'tree') else b'staged\n')


def reset_patch_options(case):
    def scenario(r):
        names = ('a', 'b', '-U1', '-p', '--', '--hard', '--soft', '--mixed', '--keep', '--merge',
                 '--unknown', '-q', '-N', '--no-refresh', '--recurse-submodules', '--unified=1')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        for name in names:
            os.utime(r.write(name, b'staged\n'), (1577880010,) * 2)
        r.setup('add', '.')
        original = {name: r.write(name, b'local edits\n').stat() for name in names}
        head = r.setup('rev-parse', 'HEAD')
        index = r.root / '.git/index'
        before = index.read_bytes()
        modes = ('hard', 'soft', 'mixed', 'merge', 'keep')
        args = {
            'late': ('a', 'b', '--patch'),
            'between': ('a', '-p', 'b'),
            'repeat': ('-p', 'a', '-p'),
            'context': ('-p', 'a', '-U1', '--unified=1'),
            'before': ('--inter-hunk-context', '2', 'a', '-p'),
            'cluster': ('-pU1', 'a'),
            'quiet': ('-qp', 'a'),
            'intent': ('-Np', 'a'),
            'controls': ('-p', 'a', '-q', '-N', '--no-refresh', '--recurse-submodules'),
            'default': ('-U0', 'a', '-p', '--unified=-1', '--inter-hunk-context=-1'),
            'source': ('HEAD', '-U1', '-p', '--', 'a'),
            'at': ('@', '-p', '--', 'a'),
            'source-after': ('-p', 'HEAD', '-U1', '--', 'a'),
            'literal': ('-p', '--', '-p', '--', '--hard', '-U1'),
            'glob': ('-p', 'a*'),
            'magic': ('-p', ':(glob)a*'),
            'top': ('-p', ':(top)a'),
            'cancel-nul': ('-p', '--no-pathspec-file-nul', 'a'),
            'unknown': ('-p', 'a', '--unknown'),
            'negative': ('-p', 'a', '--inter-hunk-context=-2'),
            'bad-number': ('-p', 'a', '-Utwo'),
            'path-file': ('-p', 'a', '--pathspec-from-file=-'),
            **{mode: ('-p', 'a', '--' + mode) for mode in modes},
        }[case]
        yield step('reset', *args, data=b'y\n' * len(names))
        if case in (*modes, 'unknown', 'negative', 'bad-number', 'path-file'):
            selected = ()
            assert index.read_bytes() == before
        elif case == 'literal':
            selected = args[2:]
        elif case in ('late', 'between'):
            selected = ('a', 'b')
        else:
            selected = ('a',)
        changed = set(r.setup('diff', '--cached', '--name-only', '-z').rstrip(b'\0').split(b'\0'))
        assert changed == {name.encode() for name in names if name not in selected}
        assert r.setup('rev-parse', 'HEAD') == head and not (r.root / '.git/index.lock').exists()
        for name, old in original.items():
            path = r.root / name
            assert os.path.samestat(old, path.stat()) and path.read_bytes() == b'local edits\n'
    return scenario


def reset_patch_ambiguous(r):
    seed(r)
    r.setup('branch', 'topic')
    r.write('topic', b'staged\n')
    r.setup('add', 'topic')
    path = r.write('topic', b'unsaved\n')
    index = r.root / '.git/index'
    before = index.read_bytes()
    yield step('reset', 'topic', '-p', data=b'y\n')
    assert index.read_bytes() == before and path.read_bytes() == b'unsaved\n'
    yield step('reset', 'topic', '-p', '--', 'topic', data=b'y\n')
    assert not r.setup('ls-files', '--', 'topic') and path.read_bytes() == b'unsaved\n'


def reset_patch_source(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.write('a', b'third\n')
    r.setup('add', 'a')
    yield step('reset', '-p', 'HEAD^', '--', 'a', data=b'y\n')
    yield step('show', ':a')
    yield step('reset', '-p', '@', data=b'y\n')
    yield step('show', ':a')


def sparse_transition(r, collapsed, operation):
    for path in ('root', 'in/a', 'out/sub/b', 'out/c'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    for path in ('in/a', 'out/sub/b', 'out/d'):
        r.write(path, b'branch\n')
    r.setup('rm', '-q', 'out/c')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'topic')
    r.setup('switch', '-q', 'main')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index' if collapsed else '--no-sparse-index', 'in')
    if operation == 'switch':
        yield step('switch', 'topic')
    elif operation == 'locked':
        yield step('reset', '--mixed', 'HEAD')
        r.write('.git/index.lock', b'held')
        yield step('reset', '--mixed', 'topic')
        assert (r.root / '.git/index.lock').read_bytes() == b'held'
        assert (r.root / 'in/a').read_bytes() == b'base\n'
        (r.root / '.git/index.lock').unlink()
    else:
        r.write('in/a', b'local\n')
        yield step('reset', operation, 'topic')
    yield step('ls-files', '-t', '--sparse', '-s')
    yield step('status', '--porcelain=v2', '-z')
    assert not (r.root / 'out').exists()


def sparse(r):
    branches(r)
    r.setup('sparse-checkout', 'set', '--cone', 'other')
    yield step('switch', 'topic')


def worktree_reuse(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--lock', '../nested/wt')
    (r.base / 'nested/wt').rename(r.base / 'moved')
    yield step('worktree', 'add', '-q', '--detach', '../nested/wt')
    yield step('worktree', 'add', '-q', '--detach', '-f', '../nested/wt')
    yield step('worktree', 'add', '-q', '--detach', '-ff', '../nested/wt')
    yield step('worktree', 'add', '-q', '--detach', '../other/more/linked')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_inherit(r):
    seed(r)
    r.write('included/file', b'visible\n')
    r.write('other/file', b'outside\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    r.setup('sparse-checkout', 'set', '--cone', 'included')
    r.setup('config', '--worktree', 'example.setting', 'inherited')
    for name, options in [('populated', []), ('empty', ['--no-checkout'])]:
        yield step('worktree', 'add', '-q', '--detach', *options, '../' + name, 'HEAD')
        root = r.base / name
        admin = r.root / '.git/worktrees' / name
        assert r.setup('-C', '../' + name, 'config', '--worktree', 'example.setting') == b'inherited\n'
        assert (admin / 'info/sparse-checkout').read_bytes() == (r.root / '.git/info/sparse-checkout').read_bytes()
        assert (root / 'included/file').exists() == (name == 'populated')
        assert not (root / 'other').exists()
        assert not (admin / 'locked').exists()
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_hook_result(r, empty):
    seed(r)
    if empty:
        r.setup('rm', '-q', '-r', '.')
        r.setup('commit', '-qm', 'empty')
    tip = r.setup('rev-parse', 'HEAD')
    r.env['PEER_GIT'] = r.git
    r.write('.git/hooks/post-checkout', b'''#!/bin/sh
set -e
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
peer update-ref refs/worktree/side HEAD
echo "$2" >note
peer add note
echo local >note
exit "$HOOK_STATUS"
''').chmod(0o755)
    for name, status in (('active', '0'), ('veto', '7')):
        r.env['HOOK_STATUS'] = status
        root = r.base/name
        if name == 'veto':
            root.mkdir()
        path = '../' + name
        yield step('worktree', 'add', '-q', '--lock', '--reason', 'keep', '--relative-paths', '-b', name, path)
        assert r.setup('-C', path, 'symbolic-ref', 'HEAD') == b'refs/heads/' + name.encode() + b'\n'
        assert r.setup('-C', path, 'rev-parse', 'refs/worktree/side') == tip
        assert r.setup('-C', path, 'show', ':note') == tip and (root/'note').read_bytes() == b'local\n'
        assert (r.root/'.git/worktrees'/name/'locked').read_bytes() == b'keep\n'
        r.setup('-C', path, 'fsck', '--strict')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_post_checkout(r):
    seed(r)
    r.env['PEER_GIT'] = r.git
    r.write('.git/hooks/post-checkout', b'''#!/bin/sh
set -e
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
echo saved >pending
"$PEER_GIT" -c core.hooksPath=/dev/null add pending
echo local >pending
''').chmod(0o755)
    for name in ('new', 'existing'):
        root = r.base / name
        options = []
        if name == 'existing':
            root.mkdir()
            options = ['--lock', '--reason', 'keep this checkout']
        yield step('worktree', 'add', '-q', '--detach', '--relative-paths', *options, '../' + name)
        assert (root / 'pending').read_bytes() == b'local\n'
        assert r.setup('-C', '../' + name, 'show', ':pending') == b'saved\n'
        assert (r.root / '.git/worktrees' / name / 'locked').exists() == bool(options)
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_failure(r):
    seed(r)
    hook = r.write('.git/hooks/reference-transaction', b'#!/bin/sh\ntest "$1" != prepared\n')
    hook.chmod(0o755)
    yield step('worktree', 'add', '-q', '--detach', '../new')
    hook.unlink()
    r.write('.gitattributes', b'a filter=fail\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attributes')
    r.setup('config', 'filter.fail.smudge', 'false')
    r.setup('config', 'filter.fail.required', 'true')
    yield step('worktree', 'add', '-q', '--detach', '../new')
    r.setup('config', 'filter.fail.smudge', 'cat')
    hook = r.write('.git/hooks/post-checkout', b'''#!/bin/sh
echo "$GIT_DIR:$GIT_WORK_TREE:$@" >seen
test -e ../repo/.git/worktrees/new/locked && echo locked >>seen
exit 7
''')
    hook.chmod(0o755)
    yield step('worktree', 'add', '-q', '--detach', '../new')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_previous(r):
    seed(r)
    add = ('worktree', 'add')
    for selector in ('-', '@{-1}', '@{-0}'):
        yield step(*add, '../missing', selector)
        assert not (r.base/'missing').exists()
    r.setup('branch', 'older')
    r.write('a', b'new')
    r.setup('commit', '-qam', 'second')
    r.setup('branch', 'newer')
    for branch in ('older', 'newer', 'main'):
        r.setup('checkout', '-q', branch)
    yield step(*add, '../old', '@{-2}')
    assert r.setup('-C', '../old', 'symbolic-ref', 'HEAD') == b'refs/heads/older\n'
    assert (r.base/'old/a').read_bytes() == r.setup('show', 'older:a')
    yield step(*add, '../occupied', '@{-2}')
    assert not (r.base/'occupied').exists()
    yield step(*add, '../new', '-')
    assert r.setup('-C', '../new', 'symbolic-ref', 'HEAD') == b'refs/heads/newer\n'
    yield step(*add, '../peeled', '@{-2}^0')
    yield step(*add, '--detach', '../detached', '@{-1}')
    for name in ('peeled', 'detached'):
        assert r.setup('-C', '../' + name, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_shadow(r):
    seed(r)
    r.setup('tag', 'topic')
    r.setup('tag', 'fresh')
    r.write('a', b'branch')
    r.setup('commit', '-qam', 'branch')
    r.setup('branch', 'topic')
    r.setup('checkout', '-q', 'topic')
    r.setup('checkout', '-q', 'main')
    yield step('worktree', 'add', '../attached', '@{-1}')
    assert (r.base/'attached/a').read_bytes() == b'branch'
    assert r.setup('-C', '../attached', 'symbolic-ref', 'HEAD') == b'refs/heads/topic\n'
    yield step('worktree', 'add', '--detach', '../detached', 'topic')
    assert r.setup('-C', '../detached', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'refs/tags/topic')
    yield step('worktree', 'add', '-B', 'fresh', '../new', 'HEAD')
    assert r.setup('-C', '../new', 'symbolic-ref', 'HEAD') == b'refs/heads/fresh\n'
    assert (r.base/'new/a').read_bytes() == b'branch'
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_remote_collision(r):
    seed(r)
    r.setup('remote', 'add', 'first', '../first')
    r.setup('remote', 'add', 'second', '../second')
    r.write('a', b'remote')
    r.setup('commit', '-qam', 'remote')
    for name in ('topic', 'defaulted', 'disabled', 'mapped', 'local'):
        r.setup('tag', name, 'HEAD~')
        r.setup('update-ref', 'refs/remotes/first/' + name, 'HEAD')
    r.setup('config', '--replace-all', 'remote.second.fetch', '+refs/heads/defaulted:refs/remotes/second/other')
    r.setup('update-ref', 'refs/remotes/second/other', 'HEAD~')
    r.setup('branch', 'local', 'HEAD~')
    r.write('a', b'current')
    r.setup('commit', '-qam', 'current')
    yield step('worktree', 'add', '--guess-remote', '../explicit', 'topic')
    assert r.setup('-C', '../explicit', 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
    assert r.setup('-C', '../explicit', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'refs/tags/topic')
    yield step('worktree', 'add', '--guess-remote', '../topic')
    assert (r.base/'topic/a').read_bytes() == b'remote'
    assert r.setup('-C', '../topic', 'rev-parse', '--symbolic-full-name', '@{u}') == b'refs/remotes/first/topic\n'
    r.setup('config', 'worktree.guessRemote', 'true')
    yield step('worktree', 'add', '../mapped')
    assert (r.base/'mapped/a').read_bytes() == b'remote'
    yield step('worktree', 'add', '--no-guess-remote', '../disabled')
    assert (r.base/'disabled/a').read_bytes() == b'current'
    yield step('worktree', 'add', '../local')
    assert r.setup('-C', '../local', 'symbolic-ref', 'HEAD') == b'refs/heads/local\n'
    yield step('-c', 'checkout.defaultRemote=second', 'worktree', 'add', '../defaulted')
    assert r.setup('-C', '../defaulted', 'rev-parse', '--symbolic-full-name', '@{u}') == b'refs/remotes/second/other\n'
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_remote_ambiguous(r):
    seed(r)
    for remote in ('one', 'two'):
        r.setup('remote', 'add', remote, '../' + remote)
        r.setup('update-ref', 'refs/remotes/' + remote + '/topic', 'HEAD')
    yield step('worktree', 'add', '../spaced path', 'topic')
    assert not (r.base/'spaced path').exists()
    r.setup('tag', 'topic')
    for config, flags in [((), ()), ((), ('-q',)), (('-c', 'advice.checkoutAmbiguousRemoteBranchName=false'), ())]:
        yield step(*config, 'worktree', 'add', '--guess-remote', *flags, '../topic')
        assert not (r.base/'topic').exists()
        assert not r.setup('for-each-ref', 'refs/heads/topic')


def worktree_remote(r):
    seed(r)
    r.setup('remote', 'add', 'origin', 'nowhere')
    for name in ('topic', 'byname', 'third'):
        r.setup('update-ref', 'refs/remotes/origin/' + name, 'HEAD')
    yield step('worktree', 'add', '-q', '../remote', 'topic')
    yield step('worktree', 'add', '-q', '--guess-remote', '../byname')
    yield step('worktree', 'add', '-q', '-b', 'new', '--track', '../third', 'origin/third')
    yield step('worktree', 'list', '--porcelain', '-z')


def checkout_ambiguous(r):
    seed(r)
    r.write('all', b'hello\n')
    r.setup('add', 'all')
    r.setup('commit', '-qm', 'all')
    r.setup('branch', 'a')
    r.write('all', b'local\n')
    yield step('checkout', 'a', 'all')
    assert (r.root / 'all').read_bytes() == b'local\n'
    (r.root / 'sub').mkdir()
    yield step('-C', 'sub', 'checkout', 'a', '../all')
    r.write('sub/a', b'local\n')
    yield step('-C', 'sub', 'checkout', 'a', '../all')
    yield step('checkout', 'HEAD', 'main', '--')
    yield step('checkout', 'a', '--', 'all')


def checkout_tracking(r):
    seed(r)
    r.setup('branch', '--track', 'behind', 'main')
    r.write('a', b'next')
    r.setup('commit', '-qam', 'next')
    yield step('checkout', 'behind')
    yield step('checkout', 'HEAD')
    yield step('switch', 'behind')
    yield step('checkout', '--detach', 'behind')


def worktree_bisect(r):
    seed(r)
    r.setup('switch', '--detach')
    r.write('.git/BISECT_LOG', b'bisect\n')
    r.write('.git/BISECT_START', b'main\n')
    yield step('worktree', 'add', '../busy', 'main')
    assert not (r.base / 'busy').exists()


def stash_cache(r):
    seed(r)
    r.write('dir/f', b'base')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'base')
    r.write('dir/f', b'staged')
    r.setup('add', 'dir')
    yield step('stash', 'create', 'cache')


def worktree_bad_head(r):
    seed(r)
    r.setup('symbolic-ref', 'HEAD', 'refs/heads/badbranch')
    for flags in [(), ('-b', 'foo'), ('--detach',), ('-q',)]:
        yield step('worktree', 'add', *flags, '../foo')
        assert not (r.base / 'foo').exists()


def worktree_bare_common(r):
    seed(r)
    r.setup('worktree', 'add', '../secondary')
    r.setup('config', 'core.bare', 'true')
    r.setup('config', 'extensions.worktreeConfig', 'true')
    r.cwd = r.base / 'secondary'
    yield step('worktree', 'list', '--porcelain', '-z')
    r.cwd = r.root


def worktree_bare_config(r):
    seed(r)
    r.setup('config', 'extensions.worktreeConfig', 'true')
    r.setup('config', 'unset', 'core.bare')
    r.setup('config', '--worktree', 'core.bare', 'true')
    r.cwd = r.root / '.git'
    yield step('worktree', 'add', '../../secondary')
    r.cwd = r.base / 'secondary'
    yield step('worktree', 'list', '--porcelain', '-z')
    yield step('checkout', 'main')
    r.cwd = r.root


def worktree_unborn(r):
    for flags in [('-b', 'a', '-B', 'b'), ('--detach', '-b', 'a'), ('--orphan', '--detach'),
                  ('--orphan', '--no-checkout'), ('--orphan', '--track')]:
        yield step('worktree', 'add', *flags, '../foo')
    r.setup('remote', 'add', 'upstream', '../upstream')
    yield step('worktree', 'add', '--guess-remote', '../foo')
    yield step('worktree', 'add', '../foo')
    yield step('worktree', 'remove', '-f', '../foo')


def worktree_orphan(r):
    seed(r)
    yield step('worktree', 'add', '--orphan', '-q', '../blank')
    yield step('worktree', 'list', '--porcelain')
    yield step('worktree', 'add', '--force', '-q', '../same', 'main')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_literal_dot(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    r.write('../linked/pending', b'staged\n')
    r.setup('-C', '../linked', 'add', 'pending')
    (r.base / 'linked').rename(r.base / 'moved')
    index = r.root / '.git/worktrees/linked/index'
    original = index.stat().st_ino, index.read_bytes()
    for name in ('../linked/.', '../linked/.///', '../linked/./.'):
        yield step('worktree', 'add', '-f', name)
        assert not (r.base / 'linked').exists()
        assert original == (index.stat().st_ino, index.read_bytes())
        assert not r.setup('for-each-ref', 'refs/heads/linked')
    yield step('worktree', 'repair', '../moved')
    assert r.setup('-C', '../moved', 'show', ':pending') == b'staged\n'


def worktree_add_literal_registration(r):
    seed(r)
    yield step('worktree', 'add', '--detach', '../first/.')
    yield step('worktree', 'add', '-b', 'second', '../other/./.')
    yield step('worktree', 'add', '../third///')
    for name, registration in (('first', '-'), ('other', '-1'), ('third', 'third')):
        admin = r.root / '.git/worktrees' / registration
        assert (r.base / name / '.git').read_text().strip() == 'gitdir: ' + str(admin)
        assert (admin / 'HEAD').is_file()
    yield step('worktree', 'list', '--porcelain')


def worktree_add_invalid_names(r):
    seed(r)
    for name in ('bad name', 'topic.lock', 'a..b', '.hidden', 'HEAD', 'bad:ref', 'ending.', 'x@{y'):
        yield step('worktree', 'add', '../' + name)
        assert not (r.base / name).exists()
    for name in ('.', '..', '../missing/..', ''):
        yield step('worktree', 'add', name)
    assert not (r.base / 'missing').exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_add_original_log(r):
    seed(r)
    r.setup('config', 'core.logAllRefUpdates', 'always')
    r.setup('branch', 'topic')
    for name, target, message in [('detached', '--detach', b'reset: updating ORIG_HEAD'),
                                  ('attached', 'topic', b'custom action: updating ORIG_HEAD')]:
        if name == 'attached':
            r.env['GIT_REFLOG_ACTION'] = 'custom   action'
        path = '../' + name
        yield step('worktree', 'add', '-q', path, target)
        assert r.setup('-C', path, 'reflog', 'show', '--format=%gs', 'ORIG_HEAD') == message + b'\n'
        yield step('-C', path, 'reflog', 'list')
        yield step('-C', path, 'reflog', 'show', '--format=%H %gs', 'ORIG_HEAD')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_private_peer(r):
    seed(r)
    r.setup('branch', 'topic')
    tip = r.setup('rev-parse', 'topic')
    r.env.update(PEER_GIT=r.git, DEST=str(r.base / 'linked'), RECEIPT=str(r.root / 'receipt'))
    r.write('.git/hooks/post-index-change', b'''#!/bin/sh
set -e
test ! -e "$RECEIPT" || exit 0
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
cd "$DEST"
"$PEER_GIT" -c core.hooksPath=/dev/null update-ref refs/worktree/side HEAD
echo done >"$RECEIPT"
''').chmod(0o755)
    r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho "$2" >seen\n').chmod(0o755)
    yield step('worktree', 'add', '-q', '../linked', 'topic')
    assert (r.root / 'receipt').read_bytes() == b'done\n'
    assert r.setup('-C', '../linked', 'rev-parse', 'refs/worktree/side') == tip
    assert r.setup('-C', '../linked', 'rev-parse', 'ORIG_HEAD') == tip
    assert (r.base / 'linked/seen').read_bytes() == tip
    assert not (r.root / '.git/worktrees/linked/locked').exists()
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_unrelated_peer(r):
    seed(r)
    r.setup('branch', 'side')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('branch', 'topic')
    tip = r.setup('rev-parse', 'topic')
    r.env.update(PEER_GIT=r.git, PRIMARY=str(r.root), RECEIPT=str(r.root / 'receipt'))
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
set -e
while read old new name; do
    test "$1" = committed && test "$name" = HEAD && test ! -e "$RECEIPT" || continue
    unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
    "$PEER_GIT" -C "$PRIMARY" -c core.hooksPath=/dev/null update-ref refs/heads/side refs/heads/topic
    echo done >"$RECEIPT"
done
''').chmod(0o755)
    r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho "$2" >seen\n').chmod(0o755)
    yield step('worktree', 'add', '-q', '../linked', 'topic')
    assert (r.root / 'receipt').read_bytes() == b'done\n'
    assert r.setup('rev-parse', 'side') == tip == (r.base / 'linked/seen').read_bytes()
    assert (r.base / 'linked/a').read_bytes() == b'second\n'
    assert not (r.root / '.git/worktrees/linked/locked').exists()
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_branch_peer(r, action):
    seed(r)
    first = r.setup('rev-parse', 'HEAD').strip()
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    if action == 'reset':
        r.setup('branch', 'topic', 'HEAD^')
    r.env['PEER_GIT'] = r.git
    r.env['PEER_ACTION'] = action
    r.env['RECEIPT'] = str(r.root / 'receipt')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
topic=no
while read old new name; do
    test "$name" != refs/heads/topic || topic=yes
done
test "$1" = committed && test "$topic" = yes && test ! -f "$RECEIPT" || exit 0
case "$PEER_ACTION" in
    take|force|reset) set -- worktree add -q ../other topic ;;
    current) set -- switch -q topic ;;
    delete) set -- update-ref -d refs/heads/topic ;;
    move) set -- update-ref refs/heads/topic HEAD^ ;;
esac
"$PEER_GIT" -c core.hooksPath=/dev/null "$@" && echo ok >"$RECEIPT"
''').chmod(0o755)
    r.write('.git/hooks/post-checkout', b'#!/bin/sh\necho "$2" >seen\n').chmod(0o755)
    options = ['-B' if action == 'reset' else '-b', 'topic']
    if action == 'force':
        options.append('--force')
    if action == 'delete':
        options.append('--no-checkout')
    if action == 'current':
        options = []  # Infer the new branch name from the directory.
    yield step('worktree', 'add', '-q', *options, '../topic')
    assert (r.root / 'receipt').read_bytes() == b'ok\n'
    root = r.base / 'topic'
    if action in ('force', 'move'):
        tip = r.setup('rev-parse', 'refs/heads/topic').strip()
        assert (root / 'seen').read_bytes() == tip + b'\n'
        if action == 'move':
            assert tip == first and (root / 'a').read_bytes() == b'first\n'
    else:
        assert not root.exists() and not (r.root / '.git/worktrees/topic').exists()
    if action in ('take', 'force', 'reset'):
        assert r.setup('-C', '../other', 'symbolic-ref', 'HEAD') == b'refs/heads/topic\n'
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_ambiguous(r):
    seed(r)
    r.write('next', b'next')
    r.setup('add', 'next')
    r.setup('commit', '-qm', 'next')
    r.setup('branch', 'topic')
    r.setup('tag', 'topic', 'HEAD~')
    r.setup('branch', 'existing')
    before = r.setup('for-each-ref')
    log = r.setup('reflog', 'show', 'existing')
    for args in [('-B', 'existing'), ('-qb', 'new')]:
        yield step('worktree', 'add', '--no-checkout', *args, '../other', 'topic')
        assert r.setup('for-each-ref') == before and r.setup('reflog', 'show', 'existing') == log
        assert not (r.base/'other').exists() and not (r.root/'.git/worktrees').exists()
    yield step('worktree', 'add', '--no-checkout', '-b', 'full', '../full', 'refs/heads/topic')
    assert r.setup('rev-parse', 'full') == r.setup('rev-parse', 'HEAD')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'worktree', 'add', '-B', 'existing', '../other', 'topic')
    assert r.setup('rev-parse', 'existing') == r.setup('rev-parse', 'HEAD~')


def worktree_add_branch_errors(r):
    seed(r)
    r.setup('branch', 'taken')
    r.setup('worktree', 'add', '-q', '--detach', '../kept')
    index = r.root / '.git/worktrees/kept/index'
    original = index.stat().st_ino, index.read_bytes()
    for flags in (('-b', 'taken'), ('--orphan', '-b', 'taken'), ('-b', ''), ('-B', 'bad name'),
                  ('-qbHEAD',), ('--orphan', '-b', '.hidden')):
        yield step('worktree', 'add', *flags, '../trial')
        assert (index.stat().st_ino, index.read_bytes()) == original
        assert not (r.base / 'trial').exists()
    for value in ('true', 'false'):
        yield step('-c', 'advice.refSyntax=' + value, 'worktree', 'add', '-q', '../bad name')
    assert not (r.base / 'trial').exists()
    yield step('for-each-ref', '--format=%(refname)', 'refs/heads')


def worktree_add_destination_errors(r):
    seed(r)
    r.setup('branch', 'other')
    r.write('taken/file', b'keep\n')
    for name in ('taken', './taken', 'taken/', 'taken/.', '.', '..', ''):
        yield step('worktree', 'add', '--detach', name)
    for args in (('', 'other'), ('', 'invalid-revision'), ('--orphan', ''), ('-qd', ''),
                 ('--no-track', '../trial', 'HEAD'), ('--track', '../trial', 'other')):
        yield step('worktree', 'add', *args)
    assert (r.root / 'taken/file').read_bytes() == b'keep\n'
    assert not (r.base / 'trial').exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_add_tracking(r):
    seed(r)
    r.setup('remote', 'add', 'origin', 'nowhere')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    for option in ('--track=direct', '--track=inherit', '--no-track=direct', '--track='):
        yield step('worktree', 'add', '-q', option, '-b', 'topic', '../trial', 'origin/topic')
        assert not (r.base / 'trial').exists()
        assert not r.setup('for-each-ref', 'refs/heads/topic')
    yield step('worktree', 'add', '-q', '--track', '--no-track', '-bplain', '../plain', 'origin/topic')
    yield step('worktree', 'add', '-qbtopic', '../trial', '--tra', 'origin/topic')
    yield step('for-each-ref', '--format=%(refname) %(upstream)', 'refs/heads')


def worktree_add_clusters(r):
    seed(r)
    yield step('worktree', 'add', '-qd', '--lock', '--reason=one', '--rea=two words', '--', '-linked', 'HEAD')
    yield step('worktree', 'add', '-dq', '--no-detach', '-bfirst', '-bsecond', '../other')
    yield step('worktree', 'add', '-qBfresh', '--no-checkout', '--checkout', '../fresh', 'HEAD')
    yield step('worktree', 'add', '-q', '--orphan', '--no-orphan', '--lock', '--reason', 'old',
               '--no-reason', '--no-lock', '--det', '../detached')
    yield step('worktree', 'list', '--porcelain', '-z')


def worktree_add_force_reset(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--lock', '--detach', '../missing')
    (r.base / 'missing').rename(r.base / 'moved')
    admin = r.root / '.git/worktrees/missing'
    original = (admin / 'locked').read_bytes()
    for flags in (('-qff', '--no-force'), ('--force', '--no-force', '-qf')):
        yield step('worktree', 'add', *flags, '--detach', '../missing')
        assert (admin / 'locked').read_bytes() == original
        assert not (r.base / 'missing').exists()
    yield step('worktree', 'add', '-qffd', '../missing')
    yield step('worktree', 'list', '--porcelain')


def worktree_add_usage(r):
    seed(r)
    for args in [('-h',), ('--help-all',), (), ('-qb',), ('-B',), ('--reason',), ('--re',),
                 ('--no-r',), ('--no-reason=x',), ('--lock=no',), ('--unknown',), ('-qdx',),
                 ('--reason=held',), ('-bfirst', '-Bsecond', '../bad'), ('-dbnew', '../bad'),
                 ('--orphan', '--no-checkout', '../bad'), ('-qd', '--no-track', '../bad', 'HEAD'),
                 ('-q', '../bad', 'HEAD', 'extra')]:
        yield step('worktree', 'add', *args)
    yield step('worktree', 'list', '--porcelain')


def worktree_options(r):
    branches(r)
    r.setup('tag', '-am', 'tagged', 'version', 'topic')
    (r.base / 'empty').mkdir()
    yield step('worktree', 'add', '-q', '--lock', '--reason', 'held', '../empty', 'version')
    yield step('worktree', 'list', '--porcelain', '-z')
    r.setup('switch', '-q', 'topic')
    yield step('worktree', 'add', '-q', '--lock', '../previous', '-')
    yield step('worktree', 'list', '--porcelain')


def module_source(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignored\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '--object-format=' + r.algo, '../child')


def linked_modules(r):
    module_source(r)
    for version in (b'one', b'two'):
        r.write('../child/a', version)
        r.setup('-C', '../child', 'add', 'a')
        r.setup('-C', '../child', 'commit', '-qm', version.decode())
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '../child', 'sub')
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    r.setup('commit', '-qam', 'one')
    r.setup('-C', 'sub', 'checkout', '-q', 'origin/HEAD')
    r.setup('commit', '-qam', 'two')
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    main = r.root / '.git/modules/sub/config'
    original = main.read_bytes()
    yield step(*permit, '-C', '../linked', 'submodule', 'update', '--init')
    assert (r.root / '.git/worktrees/linked/modules/sub/config').is_file()
    yield step('-C', '../linked', 'checkout', '--recurse-submodules', 'HEAD^')
    assert (r.base / 'linked/sub/a').read_bytes() == b'one'
    assert (r.root / 'sub/a').read_bytes() == b'two' and main.read_bytes() == original
    yield step('worktree', 'move', '../linked', '../moved')
    yield step('worktree', 'remove', '../linked')
    assert (r.base / 'linked/sub/a').read_bytes() == b'one'


def registered_child(r):
    module_source(r)
    for text in ('one', 'two'):
        r.write('../child/a', text.encode())
        r.setup('-C', '../child', 'add', 'a')
        r.setup('-C', '../child', 'commit', '-qm', text)
    add = ('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', 'sub')
    if r.env['GIT_DEFAULT_REF_FORMAT'] == 'reftable':
        # Even equal-length clone paths can compress differently and change the next checkout's compaction.
        child = str((r.root.parent / 'child').resolve())
        r.setup('-c', 'remote.origin.url=file://localhost/repo',
                '-c', f'url.{child}.insteadOf=file://localhost/child', *add)
        r.setup('config', 'submodule.sub.url', child)
        r.setup('-C', 'sub', 'config', 'remote.origin.url', child)
    else:
        r.setup(*add)
    r.setup('commit', '-qm', 'register')


def module_registration(r):
    module_source(r)
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'child')
    r.write('local', b'staged\n')
    r.setup('add', 'local')
    r.write('local', b'worktree\n')
    r.setup('clone', '-q', '../child', 'existing')
    r.write('existing/pending', b'child edit\n')
    r.setup('-C', 'existing', 'add', 'pending')
    for path in ('existing', 'fresh'):
        yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '--name', 'lib/' + path, '../child', path)
        assert r.setup('rev-parse', ':' + path) == r.setup('-C', path, 'rev-parse', 'HEAD')
        assert r.setup('show', ':.gitmodules') == (r.root/'.gitmodules').read_bytes()
        assert r.setup('config', '-f', '.gitmodules', 'submodule.lib/' + path + '.path') == path.encode() + b'\n'
        assert r.setup('config', 'submodule.lib/' + path + '.url').strip().endswith(b'/child')
        assert r.setup('show', ':local') == b'staged\n' and (r.root/'local').read_bytes() == b'worktree\n'
        assert r.setup('-C', 'existing', 'show', ':pending') == b'child edit\n'


def module_active_add(r):
    registered_child(r)
    r.setup('config', 'submodule.active', 'lib/*')
    for path in ('lib/foo', 'other'):
        yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', path)
    assert r.call(r.git, ['config', 'submodule.lib/foo.active'])[0] == 1
    assert r.setup('config', 'submodule.other.active') == b'true\n'


def module_child_paths(r):
    registered_child(r)
    admin = r.root / '.git/modules/sub'
    r.env.update(GIT_DIR=str(admin), GIT_WORK_TREE=str(r.root / 'sub'),
                 GIT_COMMON_DIR=str(admin), GIT_INDEX_FILE=str(admin / 'index'))
    yield step('-C', 'sub', 'rev-parse', '--show-superproject-working-tree', '--git-path', 'index')
    yield step('-C', 'sub', 'rev-parse', '--path-format=relative', '--git-path', 'index')
    for key in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_COMMON_DIR', 'GIT_INDEX_FILE'):
        del r.env[key]


def module_linked_add(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'earlier', 'HEAD^')
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    linked = r.base / 'linked'
    admin = r.root / '.git/worktrees/linked/modules/team/core'
    primary = r.root / '.git/modules/sub/config'
    original = primary.read_bytes()
    yield step('-C', '../linked', '-c', 'protocol.file.allow=always', 'submodule', 'add',
               '-b', 'earlier', '--name', 'team/core', '../child', 'deps/child')
    child = linked / 'deps/child'
    assert (child / 'a').read_bytes() == b'one'
    assert r.setup('-C', '../linked/deps/child', 'branch', '--show-current') == b'earlier\n'
    assert r.setup('-C', '../linked', 'rev-parse', ':deps/child') == r.setup('-C', '../child', 'rev-parse', 'earlier')
    assert (child / (child / '.git').read_text().strip().removeprefix('gitdir: ')).resolve() == admin
    backlink = r.setup('config', '-f', str(admin / 'config'), 'core.worktree').strip().decode()
    assert (admin / backlink).resolve() == child
    assert not (r.root / '.git/modules/team').exists() and primary.read_bytes() == original


def module_add_transport(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    yield step(*permit, 'submodule', 'add', '../child', r'with\slash')
    assert (r.root / r'with\slash/a').read_bytes() == b'two'


def module_inherited_clone(r):
    import shutil
    registered_child(r)
    r.setup('submodule', 'deinit', 'sub')
    shutil.rmtree(r.root / '.git/modules/sub')
    r.env['GIT_DIR'] = '.git'
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'update', '-q', '--init', 'sub')
    del r.env['GIT_DIR']
    assert (r.root / 'sub/a').read_bytes() == b'two'
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_dirty_switch(r):
    registered_child(r)
    r.setup('switch', '-qc', 'previous')
    old = r.setup('-C', 'sub', 'rev-parse', 'HEAD^').strip().decode()
    r.setup('update-index', '--cacheinfo', '160000,' + old + ',sub')
    r.setup('commit', '-qm', 'previous')
    r.setup('switch', '-q', 'main')
    r.write('sub/a', b'local edit')
    yield step('switch', '-q', '--recurse-submodules', 'previous')
    assert (r.root / 'sub/a').read_bytes() == b'local edit'
    assert r.setup('branch', '--show-current') == b'main\n'


def module_index_pin(r):
    registered_child(r)
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    yield step('update-index', '--add', 'sub')
    assert r.setup('rev-parse', ':sub') == r.setup('-C', 'sub', 'rev-parse', 'HEAD')


def module_selected_clone(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '../child', 'other')
    r.setup('commit', '-qm', 'other')
    exclude = '--recurse-submodules=:(exclude)sub'
    yield step(*permit, 'clone', '-q', exclude, '--recurse-submodules=.', exclude, '../repo', '../copy')
    assert r.setup('-C', '../copy', 'config', '--get-all', 'submodule.active') == b'.\n:(exclude)sub\n'
    assert (r.base / 'copy/other/a').is_file() and not (r.base / 'copy/sub/.git').exists()
    yield step('-C', '../copy', *permit, 'submodule', 'update', '--init', '.', ':(exclude)sub')
    assert not (r.base / 'copy/sub/.git').exists()
    yield step('-C', '../copy', 'submodule', 'init', '--', 'other', 'sub')
    assert r.setup('-C', '../copy', 'config', 'submodule.sub.active') == b'true\n'
    yield step('-C', '../copy', *permit, 'submodule', 'update', '--init')
    assert (r.base / 'copy/sub/a').read_bytes() == b'two'


def module_destination(r):
    import shutil
    registered_child(r)
    r.setup('submodule', 'deinit', 'sub')
    shutil.rmtree(r.root / '.git/modules/sub')
    r.setup('config', 'submodule.sub.url', '../child')
    loose = r.write('sub/loose', b'local')
    cmd = ('-c', 'protocol.file.allow=always', 'submodule', 'update', 'sub')
    yield step(*cmd)
    assert loose.read_bytes() == b'local'
    loose.unlink()
    yield step(*cmd)
    assert (r.root / 'sub/a').read_bytes() == b'two'


def module_named_reuse(r):
    import shutil
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '--name', 'custom', '../child', 'another')
    original = r.setup('-C', 'another', 'rev-parse', 'HEAD')
    shutil.rmtree(r.root / 'another')
    r.setup('rm', '-f', 'another')
    yield step(*permit, 'submodule', 'add', '-f', '--name', 'custom', '../missing', 'another')
    assert r.setup('-C', 'another', 'rev-parse', 'HEAD') == original
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.custom.url') == b'../missing\n'


def module_untracked_mapping(r):
    module_source(r)
    r.setup('init', '-q', 'one')
    r.setup('-C', 'one', 'commit', '--allow-empty', '-qm', 'one')
    r.setup('config', '-f', '.gitmodules', 'submodule.one.ignore', 'all')
    yield step('submodule', 'add', './one')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.one.ignore') == b'all\n'
    yield step('submodule', 'no-such-subcommand')
    tip = r.setup('-C', 'one', 'rev-parse', 'HEAD')
    yield step('rm', '-f', 'one', '.gitmodules')
    assert not (r.root / '.gitmodules').exists() and not (r.root / 'one').exists()
    assert r.setup('--git-dir=.git/modules/one', '--work-tree=.', 'rev-parse', 'HEAD') == tip


def module_deinit_embedded(r):
    module_source(r)
    r.setup('init', '-q', 'one')
    r.setup('-C', 'one', 'commit', '--allow-empty', '-qm', 'one')
    r.setup('submodule', 'add', './one')
    tip = r.setup('-C', 'one', 'rev-parse', 'HEAD')
    yield step('submodule', 'deinit', 'one')
    assert (r.root / 'one/.git').is_file()
    assert r.setup('-C', 'one', 'rev-parse', 'HEAD') == tip
    r.setup('commit', '-qm', 'register')
    yield step('submodule', 'deinit', 'one')
    assert not (r.root / 'one/.git').exists()
    assert r.setup('--git-dir=.git/modules/one', 'rev-parse', 'HEAD') == tip


def module_foreach_rejections(r):
    registered_child(r)
    helper = ('submodule--helper', 'foreach')
    marker = r.root / 'sub/marker'
    script = 'printf prepared >marker'
    for args in [('sh', '-c', script), (script, '--unknown'), (script, '--super-prefix'),
                 (script, '--quiet=yes'), (script, '--recursive=false'), ('--cached', script),
                 ('-h',), ('--bad',), ('-z',)]:
        yield step(*helper, *args)
        assert not marker.exists()
    for flag in ('--', '--no-quiet', '--no-recursive', '--super-prefix=outer/'):
        yield step('submodule', 'foreach', flag, script)
        assert not marker.exists()
    yield step(*helper, '--', 'sh', '-c', script)
    assert marker.read_bytes() == b'prepared'


def module_foreach_arguments(r):
    registered_child(r)
    helper = ('submodule--helper', 'foreach')
    for args in [('echo', '--quiet'), ('echo', '--', '--quiet'), ('echo', '-'),
                 ('--quiet', 'echo', '--no-quiet'), ('echo', '--recursive', '--no-recursive'),
                 ('--super-prefix', 'prefix:', 'echo "$displaypath"'),
                 ('--super-prefix=one/', 'echo "$displaypath"', '--super-prefix=two/'),
                 ('--super-prefix=one/', '--no-super-prefix', 'echo "$displaypath"')]:
        yield step(*helper, *args)
    yield step('submodule', 'foreach', 'echo', '--quiet', '--recursive')
    yield step('submodule', 'foreach', 'sh', '-c', 'printf public >public-marker')
    assert (r.root / 'sub/public-marker').read_bytes() == b'public'


def module_foreach_shell(r):
    registered_child(r)
    command = 'printf "<%s>\\n"'
    values = ('two words', 'a"b', 'one;two', '$name', '', '*')
    yield step('submodule', 'foreach', command, *values)
    yield step('submodule--helper', 'foreach', '--', command, *values)
    yield step('submodule', 'foreach', '--quiet', 'printf "%s" >result', 'literal $name *')
    assert (r.root / 'sub/result').read_bytes() == b'literal $name *'
    yield step('submodule', 'foreach', 'missing-foreach-program', 'argument')


def module_foreach_siblings(r):
    registered_child(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../child', 'two words')
    helper = ('submodule--helper', 'foreach')
    script = 'printf "%s" "$displaypath" >visited; test "$sm_path" != sub'
    yield step(*helper, '--super-prefix=outer/', '--', script)
    assert (r.root / 'sub/visited').read_bytes() == b'outer/sub'
    assert not (r.root / 'two words/visited').exists()
    yield step(*helper, '--super-prefix=some space/', 'printf "%s" "$displaypath" >visited', '--quiet')
    assert (r.root / 'sub/visited').read_bytes() == b'some space/sub'
    assert (r.root / 'two words/visited').read_bytes() == b'some space/two words'


def module_foreach_recursive(r):
    registered_child(r)
    child = ('-C', 'sub')
    r.setup(*child, '-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../child', 'nested')
    r.setup(*child, 'commit', '-qm', 'nested')
    helper = ('submodule--helper', 'foreach', '--recursive', '--super-prefix=top/')
    show = 'echo "$name:$sm_path:$path:$displaypath"'
    yield step(*helper, '--', show)
    yield step(*helper, show, '--quiet')
    yield step(*helper, show, '--no-recursive')
    yield step(*helper, '--', 'test "$sm_path" != nested')
    yield step('submodule', 'foreach', '--recursive', 'test "$sm_path" != nested')
    yield step(*helper, '--', 'printf "%s" >display "$displaypath"')
    assert (r.root / 'sub/display').read_bytes() == b'top/sub'
    assert (r.root / 'sub/nested/display').read_bytes() == b'top/sub/nested'
    assert not (r.root / 'top').exists()


def module_foreach_layout(r):
    registered_child(r)
    r.env.update(GIT_DIR=str(r.root / '.git'), GIT_WORK_TREE=str(r.root))
    yield step('submodule', 'foreach', '-q', 'echo "$name:$GIT_DIR"')


def module_deinit_batch(r):
    registered_child(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', 'other')
    r.setup('commit', '-qm', 'register sibling')
    for name in ('other', 'sub'):
        r.setup('-C', name, 'update-ref', 'refs/heads/saved', 'HEAD')
        r.write(name + '/local', b'untracked\n')
        r.write(name + '/a', b'staged\n')
        r.setup('-C', name, 'add', 'a')
    yield step('submodule', 'deinit', '--force', '--all')
    for name in ('other', 'sub'):
        assert not list((r.root / name).iterdir())
        repo = '--git-dir=.git/modules/' + name
        assert r.setup(repo, 'show', ':a').strip() == b'staged'
        assert r.setup(repo, 'rev-parse', 'saved') == r.setup('rev-parse', ':' + name)
        assert b'worktree =' not in (r.root / '.git/modules' / name / 'config').read_bytes()
    yield step('submodule', 'status')


def module_deinit_empty(r):
    import shutil
    registered_child(r)
    shutil.rmtree(r.root / 'sub')
    (r.root / 'sub').mkdir()
    yield step('submodule', 'deinit', 'sub')
    assert b'worktree =' not in (r.root / '.git/modules/sub/config').read_bytes()


def module_status_index_flags(r):
    registered_child(r)
    child = ('-C', 'sub')
    if r.env['GIT_DEFAULT_REF_FORMAT'] == 'reftable':
        assert r.setup(*child, 'reflog', '-1', '--format=%gs') == b'clone: from file://localhost/child\n'
        source = os.fsencode((r.root.parent / 'child').resolve()) + b'\n'
        assert r.setup('config', 'submodule.sub.url') == r.setup(*child, 'config', 'remote.origin.url') == source
        assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.url') == b'../child\n'
    pin = r.setup('rev-parse', ':sub')
    r.setup(*child, 'checkout', '-q', 'HEAD^')
    actual = r.setup(*child, 'rev-parse', 'HEAD')
    assert pin != actual
    for flag in ('assume-unchanged', 'skip-worktree'):
        r.setup('update-index', '--' + flag, 'sub')
        index = (r.root / '.git/index').read_bytes()
        yield step('submodule', 'status')
        yield step('submodule', 'status', '--cached', 'sub')
        assert (r.root / '.git/index').read_bytes() == index
        r.setup('update-index', '--no-' + flag, 'sub')
        yield step('submodule', 'status')
        yield step('submodule', '--cached')
    assert r.setup('rev-parse', ':sub') == pin
    assert r.setup(*child, 'rev-parse', 'HEAD') == actual


def module_status_unborn(r):
    registered_child(r)
    r.setup('-C', 'sub', 'symbolic-ref', 'HEAD', 'refs/heads/unborn')
    for flags in [(), ('--cached',), ('--recursive',), ('--quiet',)]:
        yield step('submodule', 'status', *flags)
    assert r.setup('-C', 'sub', 'symbolic-ref', 'HEAD') == b'refs/heads/unborn\n'
    assert (r.root / 'sub/a').read_bytes() == b'two'


def module_status_missing_pin(r):
    registered_child(r)
    pin = '1' * len(r.setup('rev-parse', ':sub').strip())
    r.setup('update-index', '--cacheinfo', '160000,' + pin + ',sub')
    yield step('submodule', 'status', '--cached')
    yield step('submodule', 'status')
    r.setup('-C', 'sub', 'tag', 'present')
    yield step('submodule', '--cached', 'status')
    r.setup('update-index', '--assume-unchanged', 'sub')
    yield step('submodule', 'status', '--recursive')
    assert r.setup('rev-parse', ':sub').strip() == pin.encode()
    assert r.call(r.git, ['-C', 'sub', 'cat-file', '-e', pin])[0] != 0


def module_status_replacement(r):
    registered_child(r)
    (r.root / 'sub').rename(r.base / 'saved')
    r.write('sub', b'local replacement')
    original = (r.root / 'sub').stat().st_ino
    yield step('submodule', 'status')
    yield step('submodule', 'status', '--recursive', '--cached')
    yield step('submodule--helper', 'status', '--super-prefix=outer/')
    assert (r.root / 'sub').stat().st_ino == original
    assert (r.root / 'sub').read_bytes() == b'local replacement'
    assert (r.base / 'saved/a').read_bytes() == b'two'


def module_status_helper(r):
    registered_child(r)
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    for args in [('--super-prefix', 'outer/'), ('--super-prefix=a', '--super-prefix=b:'),
                 ('--super-prefix=outer/', '--no-super-prefix'), ('-q', 'sub', '--no-quiet'),
                 ('--cached', '--no-cached'), ('--recursive', '--no-recursive'),
                 ('--super-prefix',), ('--bad',), ('-z',), ('--cached=1',), ('--recursive=false',),
                 ('--quiet=yes',), ('-h',), ('--', '--super-prefix=late')]:
        yield step('submodule--helper', 'status', *args)
    yield step('submodule', 'status', '--super-prefix=outer/')
    yield step('submodule', 'status', '--no-cached')


def module_status_recursive(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'outer')
    helper = ('-C', '../outer', 'submodule--helper', 'status', '--recursive', '--super-prefix=top/')
    yield step(*helper)
    r.setup('-C', '../outer/middle', *permit, 'submodule', 'update', '--init')
    r.setup('-C', '../outer/middle/sub', 'checkout', '-q', 'HEAD^')
    yield step(*helper)
    yield step(*helper, '--cached')
    yield step(*helper, '--no-recursive')
    yield step(*helper, '--quiet')
    r.setup('-C', '../outer/middle', 'update-index', '--skip-worktree', 'sub')
    yield step(*helper)


def module_summary_limits(r):
    registered_child(r)
    r.write('sub/a', b'three')
    r.setup('-C', 'sub', 'commit', '-qam', 'three')
    r.write('sub/a', b'four')
    r.setup('-C', 'sub', 'commit', '-qam', 'four')
    for args in [('-n1',), ('--summary-limit=bad', '-n', '1'), ('-n08', '--summary-limit=0x2'),
                 ('-n1k',), ('--summary-limit', '-1'), ('-n0', '--cached', '--files'),
                 ('-n', '08'), ('-n2g',), ('--summary-limit=',), ('--summary-limit',),
                 ('-n', ''), ('--unsupported',), ('--no-files',)]:
        yield step('submodule', 'summary', *args)
    assert r.setup('-C', 'sub', 'show', 'HEAD:a') == b'four'


def module_summary_operands(r):
    registered_child(r)
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    for args in [('--', 'HEAD'), ('HEAD', '--'), ('HEAD', '--files'), ('sub', '-n0'),
                 ('--', 'HEAD', '--', 'sub'), ('--cached', 'HEAD'), ('--files', '--', 'HEAD')]:
        yield step('submodule', 'summary', *args)
    for args in [('HEAD', '--'), ('sub', '-n0'), ('--', 'sub', '-n0'), ('-n08', '-n1'),
                 ('-n', 'bad'), ('-n',), ('--summary-limit',), ('--cached', '--no-cached'),
                 ('--files', '--no-files'), ('--no-summary-limit',)]:
        yield step('submodule--helper', 'summary', *args)


def module_summary_helper(r):
    registered_child(r)
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD~')
    before = r.setup('ls-files', '--stage')
    for args in [('-h',), ('--help-all',), ('sub', '-h'), ('--bad',), ('--f',), ('--no-f',),
                 ('-files',), ('-no-files',), ('--files=yes',), ('--no-s=3',), ('--s',),
                 ('sub', '--fi', '--ca'), ('sub', '--fi', '--ca', '--no-ca', '--s=1'),
                 ('--for', '--no-for', 'HEAD', '-n1'), ('--no-s', '--files', '--cached'),
                 ('-n0', '--bad'), ('--s=bad', '-n1'), ('--end-of-options', '--cached'),
                 ('--cached', '--no-cached', 'sub', '--summary-lim', '0x1'), ('-',)]:
        yield step('submodule--helper', 'summary', *args)
    assert r.setup('ls-files', '--stage') == before


def module_summary_conflicts(r):
    registered_child(r)
    one = r.setup('-C', 'sub', 'rev-parse', 'HEAD~').strip()
    two = r.setup('rev-parse', ':sub').strip()
    blob = r.setup('rev-parse', 'HEAD:.gitmodules').strip()
    r.setup('update-index', '--cacheinfo', '160000,' + one.decode() + ',sub')
    yield step('submodule', 'summary')
    assert r.setup('rev-parse', ':sub').strip() == one
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'third')
    head = r.setup('-C', 'sub', 'rev-parse', 'HEAD')
    for stages in [((1, one), (2, one), (3, two)), ((1, two), (3, one)),
                   ((2, blob), (3, two)), ((2, head.strip()), (3, one))]:
        rows = b'0 ' + b'0' * len(two) + b'\tsub\n'
        for stage, oid in stages:
            mode = b'100644' if oid == blob else b'160000'
            rows += b'%s %s %d\tsub\n' % (mode, oid, stage)
        r.setup('update-index', '--index-info', data=rows)
        before = r.setup('ls-files', '--stage')
        for args in [(), ('--cached',), ('--files',), ('--files', '-n1'), ('--cached', 'other')]:
            yield step('submodule', 'summary', *args)
        r.setup('config', 'submodule.sub.ignore', 'all')
        for args in [(), ('--cached',), ('--files',)]:
            yield step('submodule--helper', 'summary', '--for-status', *args)
        r.setup('config', '--unset', 'submodule.sub.ignore')
        assert r.setup('ls-files', '--stage') == before and r.setup('-C', 'sub', 'rev-parse', 'HEAD') == head
    (r.root/'sub').rename(r.base/'offline')
    for args in [(), ('--cached',), ('--files',)]:
        yield step('submodule', 'summary', *args)
    assert r.setup('ls-files', '--stage') == before


def module_summary_encoding(r):
    registered_child(r)
    child = ('-C', 'sub')
    for encoding, message in [('ISO-8859-1', b'\n caf\xe9  \n suite\t\n\nbody\n'),
                              ('UTF-8', b'\xc3\xa9t\xc3\xa9\n\n\xe2\x82\xac\n'),
                              # Apple's iconv replaces the other letters by similar ones, but not this caron.
                              ('ISO-8859-2', b'\xb3\xf3d\xbc\xb7\n')]:
        r.setup(*child, '-c', 'i18n.commitEncoding=' + encoding, 'commit', '--allow-empty',
                '--cleanup=verbatim', '-q', '-F', '-', data=message)
    r.setup('config', 'i18n.logOutputEncoding', 'ASCII')
    r.setup(*child, 'config', 'i18n.commitEncoding', 'ISO-8859-1')
    yield step('submodule', 'summary')
    for output in ('UTF-8', 'ISO-8859-1', 'ASCII'):
        r.setup(*child, 'config', 'i18n.logOutputEncoding', output)
        yield step('submodule', 'summary', '--files')
        yield step('submodule--helper', 'summary', '-n2')
    r.setup('add', 'sub')
    r.setup(*child, 'checkout', '-q', 'HEAD~3')
    yield step('submodule', 'summary', '--cached')
    yield step('submodule', 'summary', '--files')


def module_summary_tips(r):
    registered_child(r)
    child = ('-C', 'sub')
    r.setup(*child, 'config', 'core.abbrev', '12')
    r.setup(*child, 'tag', '-a', '-m', 'prior', 'prior', 'HEAD^')
    r.setup(*child, 'tag', '-a', '-m', 'nested', 'outer', 'prior')
    r.setup(*child, 'tag', '-a', '-m', 'blob', 'payload', 'HEAD:a')
    r.setup(*child, 'tag', '-a', '-m', 'same', 'same', 'HEAD')
    for name in ('prior', 'outer', 'same', 'HEAD:a', 'HEAD^{tree}', 'payload'):
        oid = r.setup(*child, 'rev-parse', name).strip().decode()
        r.setup('update-index', '--cacheinfo', '160000', oid, 'sub')
        index = (r.root/'.git/index').read_bytes()
        yield step('submodule', 'summary', '--cached')
        yield step('submodule--helper', 'summary', '--files')
        assert (r.root/'.git/index').read_bytes() == index
    r.setup('add', 'sub')
    r.setup(*child, 'fsck', '--full', '--strict')


def module_summary_index_flags(r):
    registered_child(r)
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'three')
    for target in ('HEAD~', 'HEAD~2'):
        oid = r.setup('-C', 'sub', 'rev-parse', target).strip().decode()
        for flag in ('--skip-worktree', '--assume-unchanged', '--no-assume-unchanged'):
            r.setup('update-index', '--cacheinfo', '160000', oid, 'sub')
            r.setup('update-index', flag, 'sub')
            index = (r.root/'.git/index').read_bytes()
            for args in [(), ('--files',), ('--cached',), ('--for-status',)]:
                yield step('submodule', 'summary', *args)
            assert (r.root/'.git/index').read_bytes() == index
    assert r.setup('-C', 'sub', 'log', '-1', '--format=%s') == b'three\n'


def module_summary_clean(r):
    registered_child(r)
    (r.root/'sub').rename(r.base/'saved')
    index = (r.root/'.git/index').read_bytes()
    for rules, data in [('text', b'a\r\nb\r\n'), ('text=auto', b'auto\r\n'),
                        ('ident', b'$Id: expanded $\n'), ('ident eol=lf', b'$Id: expanded $\r\n'),
                        ('-text', b'raw\r\n'), ('working-tree-encoding=UTF-16LE', b'a\x00b\x00'),
                        ('filter=unconfigured', b'unfiltered')]:
        r.write('.gitattributes', ('sub ' + rules + '\n').encode())
        r.write('sub', data)
        yield step('submodule', 'summary')
        yield step('submodule--helper', 'summary', '--files')
        assert (r.root/'.git/index').read_bytes() == index
        assert (r.root/'sub').read_bytes() == data
    # Once a regular file is staged, text=auto must inspect its previous line endings.
    for original in (b'one\r\n', b'two\n'):
        r.write('.gitattributes', b'sub -text\n')
        r.write('sub', original)
        r.setup('add', 'sub')
        r.write('.gitattributes', b'sub text=auto\n')
        r.write('sub', b'next\r\n')
        yield step('submodule', 'summary')
        yield step('submodule', 'summary', '--cached')
        assert r.setup('show', ':sub') == original
        assert (r.root/'sub').read_bytes() == b'next\r\n'
    assert (r.base/'saved/a').read_bytes() == b'two'


def module_summary_unborn(r):
    module_source(r)
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'initial')
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', 'sub')
    for args in [(), ('HEAD',), ('--', 'HEAD'), ('sub',), ('--files', 'sub'),
                 ('--files', '--cached', 'sub'), ('-n0', 'sub')]:
        yield step('submodule', 'summary', *args)


def module_summary_subdirectory(r):
    registered_child(r)
    (r.root / 'inside').mkdir()
    (r.root / 'sub').rename(r.base / 'saved')
    r.write('sub', b'first')
    r.setup('add', 'sub')
    r.write('sub', b'second')
    for args in [('../sub',), ('--cached', '../sub'), ('HEAD', '--', '../sub'), ('.',)]:
        yield step('-C', 'inside', 'submodule', 'summary', *args)
    assert r.setup('show', ':sub') == b'first'
    assert (r.root / 'sub').read_bytes() == b'second'


def module_summary_replacement(r):
    registered_child(r)
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    r.setup('add', 'sub')
    (r.root / 'sub').rename(r.base / 'saved')
    r.write('sub', b'replacement')
    for flag in ((), ('--files',), ('--cached',), ('--for-status',)):
        yield step('submodule', 'summary', *flag)
    r.setup('add', 'sub')
    index = (r.root / '.git/index').read_bytes()
    r.write('sub', b'modified replacement')
    for flag in ((), ('--files',), ('--cached',)):
        yield step('submodule', 'summary', *flag)
    assert (r.root / 'sub').read_bytes() == b'modified replacement'
    (r.root / 'sub').unlink()
    yield step('submodule', 'summary')
    yield step('submodule', 'summary', '--cached')
    assert (r.root / '.git/index').read_bytes() == index
    assert (r.base / 'saved/a').read_bytes() == b'one'


def module_deinit_operands(r):
    registered_child(r)
    r.write('sub/a', b'staged')
    r.setup('-C', 'sub', 'add', 'a')
    r.write('sub/a', b'local')
    r.write('sub/untracked', b'keep')
    files = [r.root / name for name in ('.git/config', '.git/modules/sub/config', '.git/modules/sub/index',
                                        'sub/.git', 'sub/a', 'sub/untracked')]
    original = [(p.stat().st_ino, p.read_bytes()) for p in files]
    for args in [('sub', '--force'), ('sub', '-f'), ('sub', '--'), ('--force', 'sub', '-q'),
                 ('-f', '--', 'sub', '--force'), ('--all', 'sub'), ('--invalid',), ('--force', 'sub', 'missing')]:
        yield step('submodule', 'deinit', *args)
        assert [(p.stat().st_ino, p.read_bytes()) for p in files] == original
    assert r.setup('-C', 'sub', 'show', ':a') == b'staged'
    yield step('submodule', '-q', '--quiet', 'deinit', '--force', '--', 'sub')
    assert not list((r.root / 'sub').iterdir())


def module_helper_usage(r):
    registered_child(r)
    for action in ('deinit', 'init', 'sync', 'status', 'foreach'):
        for option in ('-qh', '--help', '--help-all', '-qx', '--no-', '--q=yes', '--no-q=0'):
            yield step('submodule--helper', action, 'sub', option)
    for action in ('init', 'deinit', 'sync', 'status', 'foreach'):
        yield step('submodule', action, '-qq', 'sub')
        yield step('submodule', action, '--q', 'sub')


def module_helper_force(r):
    registered_child(r)
    r.write('sub/a', b'staged change')
    r.setup('-C', 'sub', 'add', 'a')
    r.write('sub/a', b'unstaged change')
    r.write('sub/loose', b'keep')
    helper = ('submodule--helper', 'deinit')
    for args in [('-qf', 'sub', '--no-f'), ('--force', '--no-force', '--all'),
                 ('sub', '-ff', '--no-force'), ('-qf', 'sub', '--no'), ('-fqx', 'sub'),
                 ('--f', 'sub', '--all'), ('--all', '--no-a', '-f'), ('-qf', '--', 'sub', '--no-f')]:
        yield step(*helper, *args)
        assert r.setup('-C', 'sub', 'show', ':a') == b'staged change'
        assert (r.root / 'sub/a').read_bytes() == b'unstaged change'
        assert (r.root / 'sub/loose').read_bytes() == b'keep'
    yield step(*helper, '--all', 'sub', '--no-all', '-qf')
    assert not list((r.root / 'sub').iterdir())


def module_init_batch(r, helper):
    registered_child(r)
    r.setup('config', '--remove-section', 'submodule.sub')
    r.setup('remote', 'add', 'origin', 'host:team/project')
    tip = r.setup('rev-parse', ':sub').strip().decode()
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.update', 'checkout')
    for name, path in (('second', 'lib/two'), ('third', 'lib/three')):
        key = 'submodule.' + name
        r.setup('config', '-f', '.gitmodules', key + '.path', path)
        r.setup('config', '-f', '.gitmodules', key + '.url', '../' + name)
        r.setup('config', '-f', '.gitmodules', key + '.update', 'merge')
        r.setup('update-index', '--add', '--cacheinfo', '160000', tip, path)
    r.setup('add', '.gitmodules')
    r.setup('config', 'submodule.second.active', 'false')
    r.setup('config', 'submodule.third.url', 'chosen')
    r.setup('config', 'submodule.third.update', 'none')
    command = ('submodule--helper', 'init', '--', 'lib', 'sub') if helper else ('submodule', 'init')
    yield step(*command)
    for name, url, update in (('sub', 'host:team/child', 'checkout'), ('second', 'host:team/second', 'merge'),
                              ('third', 'chosen', 'none')):
        key = 'submodule.' + name
        assert r.setup('config', '--get-all', key + '.url').strip() == url.encode()
        assert r.setup('config', '--get-all', key + '.update').strip() == update.encode()
    assert r.setup('config', 'submodule.second.active') == b'true\n'
    config = r.root/'.git/config'
    before = config.stat().st_ino, config.read_bytes()
    yield step(*command)
    assert (config.stat().st_ino, config.read_bytes()) == before


def module_helper_init(r):
    registered_child(r)
    r.setup('config', '--remove-section', 'submodule.sub')
    helper = ('submodule--helper', 'init')
    for args in [('sub', '--no-q=1'), ('sub', '--recursive'), ('-qq', '--', 'sub', '--q'), ('-',)]:
        yield step(*helper, *args)
        assert r.call(r.git, ['config', 'submodule.sub.url'])[0] == 1
    yield step(*helper, '-qq', 'sub', '--no-q')
    assert r.setup('config', 'submodule.sub.url').strip().endswith(b'/child')
    r.setup('config', '--remove-section', 'submodule.sub')
    yield step(*helper, 'sub', '--q')
    assert r.setup('config', 'submodule.sub.url').strip().endswith(b'/child')


def module_sync_edits(r):
    registered_child(r)
    r.setup('remote', 'add', 'origin', 'host:team/project')
    r.setup('-C', 'sub', 'remote', 'rename', 'origin', 'source')
    r.setup('-C', 'sub', 'remote', 'add', 'other', 'host:keep')
    index = r.setup('ls-files', '--stage')
    yield step('submodule', 'set-url', 'sub', '../new')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.url') == b'../new\n'
    assert r.setup('config', 'submodule.sub.url') == b'host:team/new\n'
    assert r.setup('-C', 'sub', 'config', 'remote.source.url') == b'host:team/new\n'
    yield step('submodule--helper', 'set-branch', '-b', 'topic', 'sub')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch') == b'topic\n'
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.url', '../next')
    yield step('submodule', 'sync', '--recursive')
    assert r.setup('config', 'submodule.sub.url') == b'host:team/next\n'
    assert r.setup('-C', 'sub', 'config', 'remote.source.url') == b'host:team/next\n'
    assert r.setup('-C', 'sub', 'config', 'remote.other.url') == b'host:keep\n'
    assert r.setup('ls-files', '--stage') == index


def module_helper_sync(r):
    registered_child(r)
    helper = ('submodule--helper', 'sync')
    r.setup('config', 'submodule.sub.url', '../keep')
    r.setup('-C', 'sub', 'config', 'remote.origin.url', '../keep-child')
    for args in [('sub', '--s'), ('sub', '--no-s=one'), ('-qq', 'sub', '--n'), ('--', 'sub', '-q')]:
        yield step(*helper, *args)
        assert r.setup('config', 'submodule.sub.url') == b'../keep\n'
        assert r.setup('-C', 'sub', 'config', 'remote.origin.url') == b'../keep-child\n'
    yield step(*helper, '--s=outer/', 'sub', '--r', '--no-rec', '-qq', '--no-q')
    assert r.setup('config', 'submodule.sub.url').strip().endswith(b'/child')
    assert r.setup('-C', 'sub', 'config', 'remote.origin.url').strip() != b'../keep-child'
    yield step(*helper, '--super-prefix', 'top:', 'sub', '--no-s')
    r.setup('-C', 'sub', '-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../child', 'nested')
    r.setup('-C', 'sub', 'config', 'submodule.nested.url', '../keep-nested')
    yield step(*helper, '--super-prefix=nested/', '--recursive', '--no-r')
    assert r.setup('-C', 'sub', 'config', 'submodule.nested.url') == b'../keep-nested\n'
    yield step(*helper, '--super-prefix=nested/', '--recursive')
    assert r.setup('-C', 'sub', 'config', 'submodule.nested.url').strip().endswith(b'/child')
    assert not (r.root / 'outer').exists()


def module_foreach_label(r):
    registered_child(r)
    r.setup('mv', 'sub', "odd'! $name")
    command = 'printf "%s|%s|%s" "$0" "$path" "$#"'
    yield step('submodule--helper', 'foreach', '-qq', '--', command)
    yield step('submodule', 'foreach', command)
    yield step('submodule--helper', 'foreach', '--', 'printf "%s|%s"', '$0', '$path')


def module_helper_abbreviations(r):
    registered_child(r)
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    yield step('submodule--helper', 'status', '--c', 'sub', '--s=outer/')
    yield step('submodule--helper', 'status', '--c', '-qq', '--no-c', '--no-q', '--r')
    yield step('submodule--helper', 'status', '-')
    helper = ('submodule--helper', 'foreach')
    script = 'printf "%s" "$displaypath" >visited'
    for flag in ('-qqx', '--no', '--no-s=x', '--s'):
        yield step(*helper, script, flag)
        assert not (r.root / 'sub/visited').exists()
    yield step(*helper, script, '-qq', '--no-q', '--s=outer/')
    assert (r.root / 'sub/visited').read_bytes() == b'outer/sub'


def module_deinit_helper(r):
    registered_child(r)
    r.write('sub/loose', b'keep')
    yield step('submodule', 'deinit', 'sub', '--force')
    assert (r.root / 'sub/loose').read_bytes() == b'keep'
    # Direct parse-options callers can intermix options and paths until an explicit separator.
    yield step('submodule--helper', 'deinit', '--', 'sub', '--force')
    assert (r.root / 'sub/loose').read_bytes() == b'keep'
    yield step('submodule--helper', 'deinit', 'sub', '--force')
    assert not list((r.root / 'sub').iterdir())


def module_path_operands(r):
    registered_child(r)
    r.setup('config', 'submodule.sub.url', '../keep')
    r.setup('-C', 'sub', 'config', 'remote.origin.url', '../also-keep')
    for args in [('sync', 'sub', '--recursive'), ('sync', 'sub', '--quiet'), ('status', 'sub', '-q'),
                 ('status', 'sub', '--cached'), ('status', '--', 'sub', '--'), ('--cached', 'sync', 'sub'),
                 ('--quiet', '--cached', 'status', 'sub'), ('--cached', 'summary', '--files')]:
        yield step('submodule', *args)
        assert r.setup('config', 'submodule.sub.url') == b'../keep\n'
        assert r.setup('-C', 'sub', 'config', 'remote.origin.url') == b'../also-keep\n'
    r.setup('config', '--remove-section', 'submodule.sub')
    for args in [('sub', '--quiet'), ('--recursive', 'sub'), ('sub', '--')]:
        yield step('submodule', 'init', *args)
        assert r.call(r.git, ['config', 'submodule.sub.url'])[0] == 1
    yield step('submodule', '--quiet', '-q', 'init', '--', 'sub')
    assert r.setup('config', 'submodule.sub.url').strip().endswith(b'/child')


def module_edit_operands(r):
    registered_child(r)
    manifest = r.root / '.gitmodules'
    original = manifest.read_bytes()
    for args in [('set-branch', 'sub', '-b', 'other'), ('set-branch', '-d', '-btopic', 'sub'),
                 ('set-branch', '-b'), ('set-branch', '-b', 'topic', 'sub', '-q'),
                 ('set-url', 'sub', '../other', '--quiet'), ('set-url', 'sub')]:
        yield step('submodule', *args)
        assert manifest.read_bytes() == original
    yield step('submodule', '-q', '-q', 'set-branch', '-bother', '-btopic', '--', 'sub')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch') == b'topic\n'
    assert r.setup('show', ':.gitmodules') == original


def module_edit_helper(r):
    registered_child(r)
    manifest = r.root/'.gitmodules'
    before = manifest.read_bytes()
    staged = r.setup('ls-files', '--stage')
    for action in ('set-branch', 'set-url'):
        operands = ('-btopic', 'sub') if action == 'set-branch' else ('sub', '../other')
        for args in [('-h',), ('--help-all',), ('-quiet',), ('--bad',), ('--no-',), ('--quiet=yes',),
                     ('--no-q=1',), ('-qx',), (*operands, '-qh'), (*operands, '--bad')]:
            yield step('submodule--helper', action, *args)
            assert manifest.read_bytes() == before
    for args in [('-default',), ('--br',), ('-qb',), ('--no-b=bad',), ('--def=yes',),
                 ('sub', '-qdbtopic'), ('-btopic', 'sub', '--no-b'), ('-btopic', '--end-of-options', 'sub', '-q')]:
        yield step('submodule--helper', 'set-branch', *args)
        assert manifest.read_bytes() == before
    helper = ('submodule--helper', 'set-branch')
    yield step(*helper, 'sub', '-qd', '--no-def', '-qbfirst', '--br=next')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch') == b'next\n'
    yield step(*helper, '--br', 'discard', '--no-b', '--def', '--end-of-options', 'sub')
    assert manifest.read_bytes() == before
    yield step(*helper, '-branch', 'sub')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch') == b'ranch\n'
    yield step('submodule--helper', 'set-url', 'sub', '-qq', '--no-q', '../other')
    assert r.setup('config', 'submodule.sub.url').strip().endswith(b'/other')
    assert r.setup('ls-files', '--stage') == staged


def module_edit_prefix(r):
    registered_child(r)
    r.setup('remote', 'add', 'origin', 'host:team/project')
    (r.root/'inside/deep').mkdir(parents=True)
    prefix = ('-C', 'inside/deep')
    staged = r.setup('ls-files', '--stage')
    original = (r.root/'.gitmodules').read_bytes()
    for command in ('submodule', 'submodule--helper'):
        for path in ('../../sub', './sub', 'sub/', 'missing'):
            yield step(*prefix, command, 'set-branch', '-btopic', path)
            yield step(*prefix, command, 'set-url', path, '../other')
            assert (r.root/'.gitmodules').read_bytes() == original
    yield step(*prefix, 'submodule', 'set-branch', '-b', 'topic', 'sub')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch') == b'topic\n'
    yield step(*prefix, 'submodule--helper', 'set-branch', 'sub', '--def')
    assert (r.root/'.gitmodules').read_bytes() == original
    yield step(*prefix, 'submodule', 'set-url', 'sub', '../other')
    assert r.setup('config', 'submodule.sub.url') == b'host:team/other\n'
    assert r.setup('-C', 'sub', 'config', 'remote.origin.url') == b'host:team/other\n'
    r.setup('config', 'submodule.sub.active', 'false')
    yield step(*prefix, 'submodule--helper', 'set-url', '--end-of-options', 'sub', '../inactive')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.url') == b'../inactive\n'
    assert r.setup('config', 'submodule.sub.url') == b'host:team/other\n'
    assert r.setup('-C', 'sub', 'config', 'remote.origin.url') == b'host:team/other\n'
    assert not (r.root/'inside/deep/.gitmodules').exists() and r.setup('ls-files', '--stage') == staged


def module_helper_separators(r):
    registered_child(r)
    for action in ('init', 'sync', 'status', 'deinit', 'foreach'):
        yield step('submodule--helper', action, '-quiet')
    for action in ('init', 'sync', 'status', 'deinit'):
        yield step('submodule--helper', action, '--end-of-options', 'sub', '--quiet')
        assert (r.root/'sub/a').read_bytes() == b'two'
    yield step('submodule--helper', 'foreach', '--end-of-options', 'printf', '%s', '--quiet')


def module_deinit_dirty(r):
    registered_child(r)
    # Isolate mtime precision from the wall-clock second of the rewrite.
    r.setup('-C', 'sub', 'config', 'core.trustctime', 'false')
    stamp = 1577880000 * 10**9
    tracked = r.root / 'sub/a'
    os.utime(tracked, ns=(stamp, stamp))
    r.setup('-C', 'sub', 'update-index', '--refresh')
    index = r.root / '.git/modules/sub/index'
    original = index.read_bytes()
    r.write('sub/a', b'local')
    yield step('submodule', 'deinit', 'sub')
    assert (r.root / 'sub/a').read_bytes() == b'local'
    r.write('sub/a', b'two')
    os.utime(tracked, ns=(stamp, stamp + 10000000))
    r.write('sub/loose', b'foreign')
    yield step('submodule', 'deinit', 'sub')
    assert index.read_bytes() == original
    os.utime(tracked, ns=(stamp, stamp + 10**9))
    yield step('submodule', 'deinit', 'sub')
    assert index.read_bytes() != original
    assert (r.root / 'sub/loose').read_bytes() == b'foreign'
    yield step('submodule', 'deinit', '--force', 'sub')
    assert not list((r.root / 'sub').iterdir())


def module_absorb_linked(r):
    seed(r)
    module_source(r)
    r.setup('worktree', 'add', '--relative-paths', '-q', '--detach', '../linked')
    r.setup('-C', '../linked', 'init', '-q', 'parent')
    r.setup('-C', '../linked/parent', 'commit', '--allow-empty', '-qm', 'parent')
    r.setup('-C', '../linked', 'submodule', 'add', './parent', 'parent')
    assert (r.base / 'linked/parent/.git').is_dir()
    yield step('-C', '../linked', 'submodule', 'absorbgitdirs')
    assert (r.base / 'linked/parent/.git').is_file()
    assert (r.root / '.git/worktrees/linked/modules/parent/config').is_file()
    assert not (r.root / '.git/modules/parent').exists()


def module_new_layout(r):
    seed(r)
    registered_child(r)
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', '-c', 'protocol.file.allow=always', 'submodule', 'add', '../repo', 'middle')
    r.setup('-C', '../outer/middle', 'reset', '--hard', 'HEAD^')
    yield step('-C', '../outer', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', '--recursive')
    assert (r.base / 'outer/middle/sub/a').read_bytes() == b'two'


def module_configured(r):
    registered_child(r)
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.submodulePathConfig', 'true')
    r.setup('config', 'submodule.sub.gitdir', '.git/modules/sub')
    yield step('config', 'submodule.sub.gitdir')
    yield step('submodule--helper', 'gitdir', 'sub')


def module_reference(r):
    registered_child(r)
    yield step('-c', 'protocol.file.allow=always', 'clone', '--recursive', '--reference', '../repo', '../repo', '../copy')
    for suffix in ('', 'modules/sub/'):
        alternate = (r.base / 'copy/.git' / suffix / 'objects/info/alternates').read_text().strip()
        assert alternate == str(r.root / '.git' / suffix / 'objects')
    assert r.setup('-C', '../copy/sub', 'config', 'submodule.alternateErrorStrategy') == b'die\n'


def module_update_reference(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('clone', '-q', '../repo', '../common objects')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'middle')
    r.setup('clone', '-q', '../outer', '../copy')
    pool = r.base / 'common objects'
    yield step('-C', '../copy', *permit, 'submodule', 'update', '--init', '--recursive', '--reference=' + str(pool))
    for suffix in ('', 'modules/sub/'):
        alternate = r.base / 'copy/.git/modules/middle' / suffix / 'objects/info/alternates'
        assert alternate.read_text().splitlines() == [str(pool / '.git/objects')]
    assert r.setup('-C', '../copy/middle/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_single_reference(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'other', 'HEAD^')
    r.setup('clone', '-q', '../child', '../second pool')
    for dest, cmd, expected in [('wrapper', 'submodule', ['second pool']),
                                ('helper', 'submodule--helper', ['child', 'second pool'])]:
        root = r.base/dest
        r.setup('clone', '-q', '../repo', '../' + dest)
        r.setup('-C', '../' + dest, 'config', 'remote.origin.url', r.root.as_uri())
        yield step('-C', '../' + dest, '-c', 'protocol.file.allow=always', cmd, 'update', '--init', '-q',
                   '--single-branch', '--reference', '../child', '--reference=../second pool', 'sub')
        alternate = root/'.git/modules/sub/objects/info/alternates'
        assert alternate.read_text().splitlines() == [str(r.base/name/'.git/objects') for name in expected]
        child = ('-C', '../' + dest + '/sub')
        assert not r.setup(*child, 'for-each-ref', 'refs/remotes/origin/other')
        assert b'*' not in r.setup(*child, 'config', 'remote.origin.fetch')
        assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        assert (root/'sub/a').read_bytes() == b'two'
        r.setup(*child, 'fsck', '--full', '--strict')


def module_prefix_reference(r):
    registered_child(r)
    for dest, cmd, extra in [('all', 'submodule', []), ('limited', 'submodule--helper', ['--single-branch']),
                             ('independent', 'submodule', ['--single-branch', '--dissociate'])]:
        root = r.base/dest
        r.setup('clone', '-q', '../repo', '../' + dest)
        r.setup('-C', '../' + dest, 'config', 'remote.origin.url', r.root.as_uri())
        (root/'inside/deep').mkdir(parents=True)
        yield step('-C', '../' + dest + '/inside/deep', '-c', 'protocol.file.allow=always', cmd, 'update',
                   '--init', '-q', '--reference=../child', *extra, '../../sub')
        alternate = root/'.git/modules/sub/objects/info/alternates'
        if '--dissociate' in extra:
            assert not alternate.exists()
        else:
            assert alternate.read_text().splitlines() == [str(r.base/'child/.git/objects')]
        assert not (root/'inside/sub').exists()
        assert r.setup('-C', '../' + dest + '/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        r.setup('-C', '../' + dest + '/sub', 'fsck', '--full', '--strict')


def module_borrowed_pin(r):
    registered_child(r)
    # The superproject pins the second commit, but only a side branch still advertises it.
    r.setup('-C', '../child', 'branch', 'pin')
    r.setup('-C', '../child', 'reset', '--hard', 'HEAD^')
    r.setup('clone', '-q', '../repo', '../copy')
    r.setup('-C', '../copy', 'config', 'remote.origin.url', r.root.as_uri())
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init',
               '--quiet', '--single-branch', '--no-fetch', '--reference=../child')
    child = ('-C', '../copy/sub')
    assert not r.setup(*child, 'for-each-ref', 'refs/remotes/origin/pin')
    assert r.setup(*child, 'rev-parse', 'origin/HEAD') == r.setup('-C', '../child', 'rev-parse', 'HEAD')
    assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    assert (r.base/'copy/sub/a').read_bytes() == b'two'
    admin = r.base/'copy/.git/modules/sub'
    assert not (admin/'FETCH_HEAD').exists()
    assert (admin/'objects/info/alternates').read_text().splitlines() == [str(r.base/'child/.git/objects')]
    r.setup(*child, 'fsck', '--full', '--strict')


def module_relative_pools(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '--name', 'parent', '../repo', 'deep/middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'outer')
    r.setup('clone', '-q', '../repo', '../common pool')
    for dest, cmd, flags in [('ordinary', 'submodule', []), ('single', 'submodule--helper', ['--single-branch']),
                             ('independent', 'submodule', ['--single-branch', '--dissociate'])]:
        root = r.base/dest
        r.setup('clone', '-q', '../outer', '../' + dest)
        r.setup('init', '--bare', '-q', '../' + dest + '/deep/common pool')
        (root/'inside').mkdir()
        yield step('-C', '../' + dest + '/inside', *permit, cmd, 'update', '-q', '--init', '--recursive',
                   '--reference=./../common pool', *flags, '../deep/middle')
        admin = root/'.git/modules/parent'
        for gitdir, pool in [(admin, r.base/'common pool/.git'), (admin/'modules/sub', root/'deep/common pool')]:
            alt = gitdir/'objects/info/alternates'
            if '--dissociate' in flags:
                assert not alt.exists()
            else:
                assert alt.read_text().splitlines() == [str(pool/'objects')]
        for path, source in [('deep/middle', '.'), ('deep/middle/sub', '../child')]:
            child = ('-C', '../' + dest + '/' + path)
            assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('-C', source, 'rev-parse', 'HEAD')
            r.setup(*child, 'fsck', '--full', '--strict')


def module_sibling_pools(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    for side in ('left', 'right'):
        r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', side + '/middle')
        r.setup('clone', '-q', '../child', '../outer/' + side + '/pool')
    r.setup('-C', '../outer', 'commit', '-qm', 'parents')
    # Neither populated parent should need a reference relative to the outer checkout.
    assert not (r.base/'pool').exists()
    yield step('-C', '../outer', *permit, 'submodule--helper', 'update', '--init', '--recursive', '-q',
               '--single-branch', '--reference', '../pool', '--reference', str(r.base/'child'))
    for side in ('left', 'right'):
        admin = r.base/'outer/.git/modules'/side/'middle'
        assert not (admin/'objects/info/alternates').exists()
        alt = admin/'modules/sub/objects/info/alternates'
        assert alt.read_text().splitlines() == [str(r.base/'outer'/side/'pool/.git/objects'),
                                                 str(r.base/'child/.git/objects')]
        child = ('-C', '../outer/' + side + '/middle/sub')
        assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        r.setup(*child, 'fsck', '--full', '--strict')


def module_incoming_pool(r):
    module_source(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'leaf')
    r.setup('commit', '--allow-empty', '-qm', 'before')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'parent')
    r.setup(*permit, 'submodule', 'add', '-q', '../child', 'sub')
    r.setup('commit', '-qm', 'add leaf')
    r.setup('-C', '../outer/middle', 'fetch', '-q', '--no-recurse-submodules', 'origin')
    pin = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('-C', '../outer', 'update-index', '--cacheinfo', '160000', pin, 'middle')
    r.setup('clone', '-q', '../child', '../outer/pool')
    yield step('-C', '../outer', *permit, 'submodule', 'update', '-q', '--init', '--recursive', '--reference=../pool')
    alt = r.base/'outer/.git/modules/middle/modules/sub/objects/info/alternates'
    assert alt.read_text().splitlines() == [str(r.base/'outer/pool/.git/objects')]
    assert r.setup('-C', '../outer/middle/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    r.setup('-C', '../outer/middle/sub', 'fsck', '--full', '--strict')


def module_nested_single_reference(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'middle')
    for dest in ('fresh', 'existing'):
        r.setup('clone', '-q', '../outer', '../' + dest)
        prefix = ('-C', '../' + dest, *permit, 'submodule', 'update', '-q', '--init')
        if dest == 'existing':
            r.setup(*prefix, 'middle')
        yield step(*prefix, '--recursive', '--single-branch', '--reference', str(r.base/'child'))
        admin = r.base/dest/'.git/modules/middle'
        assert (admin/'objects/info/alternates').exists() == (dest == 'fresh')
        alternate = admin/'modules/sub/objects/info/alternates'
        assert alternate.read_text().splitlines() == [str(r.base/'child/.git/objects')]
        for path in ('middle', 'middle/sub'):
            r.setup('-C', '../' + dest + '/' + path, 'fsck', '--full', '--strict')
        assert r.setup('-C', '../' + dest + '/middle/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_add_reference(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    yield step(*permit, 'submodule', 'add', '--reference', '../child', '../child', 'borrowed')
    alternate = r.root / '.git/modules/borrowed/objects/info/alternates'
    assert alternate.read_text().splitlines() == [str(r.base / 'child/.git/objects')]
    yield step(*permit, 'submodule', 'add', '--reference=../child', '--dissociate', '../child', 'independent')
    assert not (r.root / '.git/modules/independent/objects/info/alternates').exists()
    assert (r.root / 'independent/a').read_bytes() == b'two'


def module_missing_reference(r):
    registered_child(r)
    r.setup('clone', '../repo', '../bare-copy')
    for option, dest in (('--reference', 'required'), ('--reference-if-able', 'optional')):
        yield step('-c', 'protocol.file.allow=always', 'clone', '--recursive', option, '../bare-copy', '../repo', '../' + dest)
        assert (r.base / dest / '.git/objects/info/alternates').is_file()
        assert (r.base / dest / 'sub/a').exists() == (dest == 'optional')
        if dest == 'required':
            yield step('-C', '../required', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init')
            assert not (r.base / 'required/sub/a').exists()


def module_hook_index(r, split):
    registered_child(r)
    r.setup('-C', 'sub', 'switch', '-q', '--detach', 'HEAD^')
    r.env['PEER_GIT'] = r.git
    script = b'''#!/bin/sh
set -e
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
echo "$2" >note
'''
    if split:
        # The link extension contains the hash of the raw shared index, including file stat data.
        script += b'''"$PEER_GIT" read-tree --empty
"$PEER_GIT" read-tree HEAD
blob=$("$PEER_GIT" hash-object -w note)
"$PEER_GIT" update-index --add --cacheinfo 100644,"$blob",note
"$PEER_GIT" update-index --split-index
'''
    else:
        script += b'"$PEER_GIT" add note\n"$PEER_GIT" -c index.skipHash=true update-index --index-version=4\n'
    r.write('.git/modules/sub/hooks/post-checkout', script).chmod(0o755)
    yield step('submodule', 'update', 'sub')
    r.write('../templates/hooks/post-checkout', script).chmod(0o755)
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', 'second')
    for path in ('sub', 'second'):
        args = ('-C', path)
        tip = r.setup('rev-parse', ':' + path)
        assert r.setup(*args, 'rev-parse', 'HEAD') == tip == r.setup(*args, 'show', ':note')
        index = r.root/'.git/modules'/path/'index'
        if split:
            assert r.setup(*args, 'rev-parse', '--shared-index-path').strip()
        else:
            data = index.read_bytes()
            assert int.from_bytes(data[4:8], 'big') == 4 and data.endswith(bytes(len(tip.strip()) // 2))
        r.setup(*args, 'fsck', '--strict')


def module_add_checkout(r):
    seed(r)
    module_source(r)
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'empty')
    r.setup('-C', '../child', 'branch', 'topic/empty')
    r.write('../child/main', b'main')
    r.setup('-C', '../child', 'add', 'main')
    r.setup('-C', '../child', 'commit', '-qm', 'main')
    permit = ('-c', 'protocol.file.allow=always')
    for path in ('plain', 'hook'):
        if path == 'hook':
            hook = r.write('../templates/hooks/post-checkout', b'#!/bin/sh\necho staged >note && git add note\n')
            hook.chmod(0o755)
        yield step(*permit, 'submodule', 'add', '-b', 'topic/empty', '../child', path)
        assert r.setup('-C', path, 'symbolic-ref', 'HEAD') == b'refs/heads/topic/empty\n'
        assert r.setup('rev-parse', ':' + path) == r.setup('-C', '../child', 'rev-parse', 'topic/empty')
        assert not (r.root/path/'main').exists()
        assert r.setup('-C', path, 'ls-files') == (b'note\n' if path == 'hook' else b'')
        r.setup('-C', path, 'fsck', '--strict')


def module_readd(r):
    import shutil
    seed(r)
    module_source(r)
    r.write('../child/a', b'file')
    r.setup('-C', '../child', 'add', 'a')
    r.setup('-C', '../child', 'commit', '-qm', 'first')
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '../child', 'deep/sub')
    r.setup('reset', '--hard', 'HEAD')
    shutil.rmtree(r.root / 'deep')
    yield step(*permit, 'submodule', 'add', '--force', '../child', 'deep/sub')
    assert (r.root / 'deep/sub/a').read_bytes() == b'file'
    assert r.setup('-C', 'deep/sub', 'symbolic-ref', 'HEAD') == r.setup('-C', '../child', 'symbolic-ref', 'HEAD')


def module_relocated(r):
    import shutil
    registered_child(r)
    oid = r.setup('rev-parse', ':sub').decode().strip()
    r.setup('rm', '--cached', 'sub')
    shutil.rmtree(r.root / 'sub')
    (r.root / 'moved/sub dir').mkdir(parents=True)
    r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'moved/sub dir')
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.path', 'moved/sub dir')
    r.setup('commit', '-qam', 'move')
    yield step('submodule', 'update')
    assert r.setup('-C', 'moved/sub dir', 'rev-parse', 'HEAD').strip() == oid.encode()
    assert (r.root / 'moved/sub dir/a').read_bytes() == b'two'


def module_readd_pool(r):
    import shutil
    seed(r)
    module_source(r)
    r.write('../child/a', b'kept')
    r.setup('-C', '../child', 'add', 'a')
    r.setup('-C', '../child', 'commit', '-qm', 'source')
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '--reference', '../child', '../child', 'sub')
    admin = r.root/'.git/modules/sub'
    alternate = admin/'objects/info/alternates'
    saved = admin.stat().st_ino, alternate.stat().st_ino, alternate.read_bytes()
    r.setup('reset', '--hard', 'HEAD')
    shutil.rmtree(r.root/'sub')
    yield step(*permit, 'submodule', 'add', '--force', '../child', 'sub')
    assert (admin.stat().st_ino, alternate.stat().st_ino, alternate.read_bytes()) == saved
    assert r.setup('-C', 'sub', 'symbolic-ref', 'HEAD') == r.setup('-C', '../child', 'symbolic-ref', 'HEAD')
    assert (r.root/'sub/a').read_bytes() == b'kept'
    r.setup('-C', 'sub', 'fsck', '--strict')


def module_retained_pool(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('clone', '-q', '../repo', '../copy')
    r.setup('-C', '../copy', *permit, 'submodule', 'update', '--init', '--reference', '../child')
    admin = r.base/'copy/.git/modules/sub'
    alternate = admin/'objects/info/alternates'
    saved = admin.stat().st_ino, alternate.stat().st_ino, alternate.read_bytes()
    for command in ('submodule', 'submodule--helper'):
        r.setup('-C', '../copy', 'submodule', 'deinit', '-q', 'sub')
        yield step('-C', '../copy', *permit, command, 'update', '--init', '--no-fetch', '--reference=../missing')
        assert (admin.stat().st_ino, alternate.stat().st_ino, alternate.read_bytes()) == saved
        assert (r.base/'copy/sub/a').read_bytes() == b'two'
        r.setup('-C', '../copy/sub', 'fsck', '--strict')


def module_retained_borrow(r):
    import os
    registered_child(r)
    r.setup('submodule', 'deinit', '-q', 'sub')
    objects = r.root/'.git/modules/sub/objects'
    r.setup('init', '-q', '--bare', '../other pool')
    stores = (r.base/'other pool/objects', r.base/'child/.git/objects')
    alternate = objects/'info/alternates'
    data = ''.join(os.path.relpath(path, objects) + '\n' for path in stores).encode()
    alternate.write_bytes(data)
    r.write('../child/a', b'borrowed')
    r.setup('-C', '../child', 'commit', '-qam', 'borrowed')
    pin = r.setup('-C', '../child', 'rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--cacheinfo', '160000,' + pin + ',sub')
    yield step('submodule', 'update', '--init', '--recursive', '--no-fetch')
    assert (r.root/'sub/a').read_bytes() == b'borrowed'
    assert alternate.read_bytes() == data and not (objects/pin[:2]/pin[2:]).exists()
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip().decode() == pin
    r.setup('-C', 'sub', 'fsck', '--strict')


def module_retained_fetch(r):
    registered_child(r)
    r.setup('submodule', 'deinit', 'sub')
    admin = r.root / '.git/modules/sub'
    identity = admin.stat().st_ino
    r.write('../child/a', b'incoming')
    r.setup('-C', '../child', 'commit', '-qam', 'incoming')
    pin = r.setup('-C', '../child', 'rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--cacheinfo', '160000,' + pin + ',sub')
    assert r.call(r.git, ['--git-dir=.git/modules/sub', 'cat-file', '-e', pin])[0] != 0
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', 'sub')
    assert admin.stat().st_ino == identity
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip().decode() == pin
    assert (r.root / 'sub/a').read_bytes() == b'incoming'


def module_retained_command(r):
    import shutil
    registered_child(r)
    r.setup('config', 'submodule.sub.update', '!echo >called; false')
    shutil.rmtree(r.root / 'sub')
    yield step('submodule', 'update')
    assert (r.root / 'sub/called').is_file()


def module_storage(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    url = '../child'
    yield step(*permit, 'submodule', 'add', '--object-storage-format=files://outside', url, 'other')
    assert not (r.root / 'other').exists() and not (r.root / '.git/modules/other').exists()
    yield step(*permit, 'submodule', 'add', '--object-storage-format', 'files', url, 'other')
    r.setup('commit', '-qm', 'other')
    r.setup('clone', '-q', r.root.as_uri(), '../copy')
    update = ('-C', '../copy', *permit, 'submodule', 'update', '--init')
    yield step(*update, '--object-storage-format=garbage')
    assert not (r.base / 'copy/.git/modules').exists()
    yield step(*update, '--object-storage-format=files')
    assert (r.base / 'copy/.git/modules/other/objects/pack').is_dir()
    assert (r.base / 'copy/other/a').read_bytes() == b'two'


def module_filter_only(r):
    registered_child(r)
    src = ('-C', '../child')
    r.setup(*src, 'config', 'uploadpack.allowFilter', 'true')
    r.setup(*src, 'config', 'uploadpack.allowAnySHA1InWant', 'true')
    r.setup('clone', '-q', '--filter=blob:none', '--no-checkout', (r.base / 'child').as_uri(), '../filtered')
    client = ('-C', '../filtered')
    r.setup(*client, 'config', '--unset-all', 'remote.origin.promisor')
    assert r.setup(*client, 'config', 'remote.origin.partialclonefilter') == b'blob:none\n'
    assert r.call(r.git, [*client, 'config', 'extensions.partialclone'])[0] == 1
    oid = r.setup(*src, 'rev-parse', 'HEAD:a').strip()
    missing = (*client, 'rev-list', '--objects', '--missing=print', 'HEAD')
    assert b'?' + oid in r.setup(*missing).splitlines()
    config = r.base / 'filtered/.git/config'
    before = config.read_bytes()
    yield step(*client, 'cat-file', '-p', oid.decode())
    assert b'?' + oid not in r.setup(*missing).splitlines()
    assert config.read_bytes() == before


def recommended_children(r):
    registered_child(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '--name', 'full', '../child', 'other')
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.shallow', 'true')
    r.setup('config', '-f', '.gitmodules', 'submodule.full.shallow', 'false')
    r.setup('commit', '-qam', 'recommend depth for one child')


def module_recommended_clone(r):
    recommended_children(r)
    r.setup('-C', '../child', 'branch', 'side', 'HEAD^')
    yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', r.root.as_uri(), '../copy')
    assert r.setup('-C', '../copy/sub', 'rev-parse', 'origin/side') == r.setup('-C', '../child', 'rev-parse', 'side')
    for path, count in [('sub', b'1\n'), ('other', b'2\n')]:
        assert r.setup('-C', '../copy/' + path, 'rev-list', '--count', 'HEAD') == count
        assert (r.base / 'copy' / path / 'a').read_bytes() == b'two'


def module_recommended_update(r):
    recommended_children(r)
    for dest, options, count in [('honor', ('--depth=2',), b'1\n'),
                                 ('ignore', ('--recommend-shallow', '--no-recommend-shallow'), b'2\n')]:
        r.setup('clone', '-q', r.root.as_uri(), '../' + dest)
        yield step('-C', '../' + dest, '-c', 'protocol.file.allow=always', 'submodule', 'update', '-q', '--init', *options)
        assert r.setup('-C', '../' + dest + '/sub', 'rev-list', '--count', 'HEAD') == count
        assert r.setup('-C', '../' + dest + '/other', 'rev-list', '--count', 'HEAD') == b'2\n'


def module_recommended_pin(r):
    registered_child(r)
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.shallow', 'true')
    r.setup('commit', '-qam', 'recommend shallow')
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'advance')
    r.setup('init', '-q', '../outer')
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'middle')
    r.setup('clone', '-q', (r.base / 'outer').as_uri(), '../copy')
    yield step('-C', '../copy', *permit, 'submodule', 'update', '--init', '--recursive', '-q')
    leaf = ('-C', '../copy/middle/sub')
    assert r.setup(*leaf, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    assert r.setup(*leaf, 'rev-list', '--count', 'HEAD') == b'2\n'
    assert r.setup(*leaf, 'rev-parse', '--is-shallow-repository') == b'true\n'


def module_shallow(r):
    registered_child(r)
    r.setup('clone', '../repo', '../copy')
    r.setup('-C', '../copy', 'config', 'submodule.sub.url', 'file://' + str(r.base / 'child'))
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', '--depth=1')
    assert r.setup('-C', '../copy/sub', 'rev-list', '--count', 'HEAD') == b'1\n'


def module_recursive_depth(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('commit', '--allow-empty', '-qm', 'middle tip')
    r.setup('branch', 'side')
    r.setup('-C', '../child', 'branch', 'side')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'outer')
    for dest, flags, count, side in [('default', ('--depth=1',), b'1\n', False),
                                     ('all', ('--single-branch', '--no-single-branch', '--depth', '2'), b'2\n', True)]:
        copy = '../' + dest
        r.setup('clone', '-q', (r.base / 'outer').as_uri(), copy)
        update = ('-C', copy, *permit, 'submodule', 'update', '-q', '--init', '--recursive', *flags)
        yield step(*update)
        for path, src in (('/middle', '.'), ('/middle/sub', '../child')):
            child = ('-C', copy + path)
            assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('-C', src, 'rev-parse', 'HEAD')
            assert r.setup(*child, 'rev-list', '--count', 'HEAD') == count
            assert bool(r.setup(*child, 'for-each-ref', 'refs/remotes/origin/side')) == side
            assert (b'*' in r.setup(*child, 'config', 'remote.origin.fetch')) == side
        yield step(*update)


def module_current_depth(r):
    permit = shallow_parents(r)
    r.setup('-C', '../child', 'branch', 'side')
    for path, option, count in [('left', '--recommend-shallow', b'1\n'), ('right', '--no-recommend-shallow', b'2\n')]:
        yield step('-C', '../outer', *permit, 'submodule', 'update', '--init', '--recursive', '-q',
                   '--no-single-branch', '--depth=2', option, '--', path)
        child = ('-C', '../outer/' + path + '/sub')
        assert r.setup(*child, 'rev-list', '--count', 'HEAD') == count
        assert r.setup(*child, 'rev-parse', 'origin/side') == r.setup('rev-parse', ':sub')
        if path == 'left':
            assert not (r.base / 'outer/right/sub/.git').exists()


def module_update_branch(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'side', 'HEAD^')
    for dest, flags, count, side in [('one', ('--no-single-branch', '--single-branch'), b'2\n', False),
                                     ('all', ('--depth=1', '--no-single-branch'), b'1\n', True)]:
        copy = '../' + dest
        r.setup('clone', '-q', r.root.as_uri(), copy)
        yield step('-C', copy, '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', '-q', *flags)
        child = ('-C', copy + '/sub')
        assert r.setup(*child, 'rev-list', '--count', 'HEAD') == count
        assert bool(r.setup(*child, 'for-each-ref', 'refs/remotes/origin/side')) == side
        assert (b'*' in r.setup(*child, 'config', 'remote.origin.fetch')) == side


def module_single_pin(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'side')
    r.setup('-C', '../child', 'reset', '-q', '--hard', 'HEAD^')
    r.setup('clone', '-q', r.root.as_uri(), '../copy')
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update',
               '--init', '--single-branch', '-q')
    child = ('-C', '../copy/sub')
    assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    assert r.setup(*child, 'rev-parse', 'origin/HEAD') == r.setup('-C', '../child', 'rev-parse', 'HEAD')
    assert not r.setup(*child, 'for-each-ref', 'refs/remotes/origin/side')
    assert (r.base / 'copy/sub/a').read_bytes() == b'two'


def module_shallow_pin(r):
    registered_child(r)
    pin = r.setup('rev-parse', ':sub').strip()
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'later')
    r.setup('clone', '../repo', '../copy')
    r.setup('-C', '../copy', 'config', 'submodule.sub.url', 'file://' + str(r.base / 'child'))
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--quiet', '--init', '--depth=1')
    assert r.setup('-C', '../copy/sub', 'rev-parse', 'HEAD').strip() == pin
    assert r.setup('-C', '../copy/sub', 'rev-list', '--count', 'HEAD') == b'1\n'
    assert (r.base / 'copy/sub/a').read_bytes() == b'two'


def module_push_embedded(r):
    module_source(r)
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'base')
    r.setup('clone', '-q', '../child', 'embedded')
    pin = r.setup('-C', 'embedded', 'rev-parse', 'HEAD').strip().decode()
    for path in ('embedded', 'absent'):
        r.setup('update-index', '--add', '--cacheinfo', '160000,' + pin + ',' + path)
    r.setup('commit', '-qm', 'unmapped children')
    r.setup('init', '-q', '--bare', '../upstream')
    yield step('push', '-q', '--recurse-submodules=check', '../upstream', 'HEAD:refs/heads/main')
    assert r.setup('-C', '../upstream', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    assert not (r.root / 'absent').exists()
    assert not (r.root / '.gitmodules').exists()
    assert (r.root / 'embedded/.git').is_dir()


def module_push_names(r):
    registered_child(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '--name', 'custom', '../child', 'libs/other')
    r.setup('config', 'submodule.custom.active', 'false')
    r.setup('commit', '-qm', 'named siblings')
    pin = r.setup('-C', '../child', 'rev-parse', 'HEAD')
    r.setup('init', '-q', '--bare', '../upstream')
    r.setup('remote', 'add', 'origin', '../upstream')
    check = ('push', '-q', '--recurse-submodules=check', 'origin', 'HEAD:refs/heads/main')
    yield step(*check)
    first = r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../upstream', 'rev-parse', 'main') == first
    r.write('libs/other/a', b'unpublished')
    r.setup('-C', 'libs/other', 'commit', '-qam', 'private child')
    r.setup('commit', '-qam', 'new pin')
    yield step(*check)
    assert r.setup('-C', '../upstream', 'rev-parse', 'main') == first
    assert r.setup('-C', '../child', 'rev-parse', 'HEAD') == pin


def module_recursive_names(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '--name', 'custom', '../child', 'libs/other')
    paths = ('sub', 'libs/other')
    for path in paths:
        r.setup('-C', path, 'checkout', '-q', 'HEAD^')
    r.setup('commit', '-qam', 'older pins')
    r.setup('init', '-q', '../outer')
    outer = ('-C', '../outer')
    r.setup(*outer, *permit, 'submodule', 'add', '--name', 'parent', '../repo', 'middle')
    r.setup(*outer, 'commit', '-qm', 'outer')
    r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    for path in paths:
        r.setup('-C', path, 'checkout', '-q', 'origin/HEAD')
    r.setup('commit', '-qam', 'new pins')
    r.setup(*outer, '-C', 'middle', 'fetch', '-q', '--no-recurse-submodules', 'origin')
    tables = r.base / 'outer/.git/modules/parent/reftable/tables.list'
    if r.env['GIT_DEFAULT_REF_FORMAT'] == 'reftable':
        # The clone URLs compress differently at the default 412:206 boundary.
        # Require compaction on both sides and still compare every record.
        r.setup(*outer, '-C', 'middle', 'config', 'reftable.geometricFactor', '4')
    pin = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup(*outer, 'update-index', '--cacheinfo', '160000,' + pin + ',middle')
    yield step(*outer, 'submodule', 'update', '--recursive')
    if r.env['GIT_DEFAULT_REF_FORMAT'] == 'reftable':
        assert len(tables.read_bytes().splitlines()) == 1
    for path, name in zip(paths, ('sub', 'custom')):
        child = (*outer, '-C', 'middle/' + path)
        assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':' + path)
        admin = r.base / 'outer/.git/modules/parent/modules' / name
        assert r.setup(*child, 'rev-parse', '--absolute-git-dir').strip() == os.fsencode(admin.resolve())


def module_nested_init(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup(*permit, 'submodule', 'add', '-q', '../child', 'other')
    r.setup('commit', '-qm', 'sibling')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '--name', 'parent', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'outer')
    outer = r.base / 'outer'
    original = (outer / '.git/config').read_bytes()
    update = ('-C', '../outer', *permit, 'submodule', 'update', '--init', '--recursive', '--', 'middle')
    yield step(*update)
    for path in ('sub', 'other'):
        assert r.setup('-C', '../outer/middle/' + path, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':' + path)
        assert (outer / '.git/modules/parent/modules' / path / 'config').is_file()
    assert (outer / '.git/config').read_bytes() == original
    yield step(*update)


def module_sibling_init(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    outer = r.base / 'outer'
    parents = (('left', 'first'), ('right', 'second'))
    pins = {}
    for path, name in parents:
        if path == 'right':
            r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
            r.setup('add', 'sub')
            r.setup('commit', '-qm', 'older nested pin')
        pins[path] = r.setup('rev-parse', ':sub')
        r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '--name', name, '../repo', path)
    r.setup('-C', '../outer', 'commit', '-qm', 'parents')
    original = (outer / '.git/config').read_bytes()
    update = ('-C', '../outer', *permit, 'submodule', 'update', '--init', '--recursive')
    yield step(*update)
    assert pins['left'] != pins['right']
    for path, name in parents:
        child = '../outer/' + path + '/sub'
        assert r.setup('-C', child, 'rev-parse', 'HEAD') == pins[path]
        admin = outer / '.git/modules' / name / 'modules/sub'
        assert r.setup('-C', child, 'rev-parse', '--absolute-git-dir').strip() == os.fsencode(admin.resolve())
    assert (outer / '.git/config').read_bytes() == original
    yield step(*update)


def shallow_parents(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('config', '-f', '.gitmodules', 'submodule.sub.shallow', 'true')
    r.setup('commit', '-qam', 'recommend shallow')
    r.setup('init', '-q', '../outer')
    for path in ('left', 'right'):
        r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '../repo', path)
        r.setup('-C', '../outer/' + path, 'remote', 'set-url', 'origin', r.root.as_uri())
    r.setup('-C', '../outer', 'commit', '-qm', 'parents')
    return permit


def module_sibling_shallow(r):
    permit = shallow_parents(r)
    yield step('-C', '../outer', *permit, 'submodule', 'update', '-q', '--init', '--recursive')
    for path in ('left', 'right'):
        child = '../outer/' + path + '/sub'
        assert r.setup('-C', child, 'rev-list', '--count', 'HEAD') == b'1\n'
        assert r.setup('-C', child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        assert (r.base / 'outer' / path / 'sub/a').read_bytes() == b'two'


def module_nested_command(r):
    registered_child(r)
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', '-c', 'protocol.file.allow=always', 'submodule', 'add', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'outer')
    r.setup('-C', '../outer/middle', '-c', 'protocol.file.allow=always', 'submodule', 'update', '--init')
    r.setup('-C', '../outer/middle/sub', 'reset', '--hard', 'HEAD^')
    r.setup('-C', '../outer/middle', 'config', 'submodule.sub.update', '!echo >called; false')
    yield step('-C', '../outer', 'submodule', 'update', '--recursive')
    assert (r.base / 'outer/middle/sub/called').is_file()
    r.setup('-C', '../outer/middle', 'config', '--unset', 'submodule.sub.update')
    yield step('-C', '../outer', 'submodule', 'update', '--recursive')
    assert r.setup('-C', '../outer/middle/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_recursive_hook(r):
    r.setup('commit', '--allow-empty', '-qm', 'before submodule')
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    outer = ('-C', '../outer')
    r.setup('init', '-q', '../outer')
    r.setup(*outer, *permit, 'submodule', 'add', '-q', '../repo', 'middle')
    r.setup(*outer, 'commit', '-qm', 'outer')
    r.setup(*outer, '-C', 'middle', 'checkout', '-q', 'HEAD^')
    hook = r.write('../outer/.git/modules/middle/hooks/post-checkout', b'#!/bin/sh\necho ok >>note\n')
    hook.chmod(0o755)
    update = (*outer, *permit, 'submodule', 'update', '--init', '--recursive', '-q')
    yield step(*update)
    assert r.setup(*outer, '-C', 'middle/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    yield step(*update)
    assert (r.base / 'outer/middle/note').read_bytes() == b'ok\n'


def module_incoming_groups(r, mode):
    r.setup('commit', '--allow-empty', '-qm', 'before')
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    outer = ('-C', '../outer')
    paths = ('a/left', 'z/right')
    for path, name in zip(paths, ('alpha', 'omega')):
        r.setup(*outer, *permit, 'submodule', 'add', '-q', '--name', name, '../repo', path)
        parent = (*outer, '-C', path)
        if mode == path:
            r.setup(*parent, *permit, 'submodule', 'update', '-q', '--init')
            r.setup(*parent, '-C', 'sub', 'checkout', '-q', 'HEAD^')
            r.setup(*parent, 'commit', '-qam', 'old pin')
        elif mode == 'detach':
            r.setup(*parent, 'switch', '-qc', 'previous', 'HEAD^')
            r.setup(*parent, 'remote', 'add', 'other', str(r.base/'absent/repo'))
            r.setup(*parent, 'config', 'branch.previous.remote', 'other')
        else:
            r.setup(*parent, 'checkout', '-q', 'HEAD^')
    r.setup(*outer, 'commit', '-qm', 'parents')
    # The outer index pins the incoming commits, not the checked out ones.
    for path in paths:
        assert r.setup(*outer, 'rev-parse', ':' + path) == r.setup('rev-parse', 'HEAD')
    args = ('submodule', 'update', '--init', '--recursive')
    if mode == 'helper':
        args = ('submodule--helper', 'update', '--init', '--recursive', '--super-prefix=top//')
    elif mode == 'staged':
        args += ('--single-branch',)
    elif mode == 'pools':
        for path in paths:
            r.setup('clone', '-q', '../child', '../outer/' + path + '/pool')
        args += ('--reference=pool',)
    yield step(*outer, *permit, *args)
    for path, name in zip(paths, ('alpha', 'omega')):
        parent = (*outer, '-C', path)
        assert r.setup(*parent, 'rev-parse', 'HEAD') == r.setup(*outer, 'rev-parse', ':' + path)
        assert r.setup(*parent, '-C', 'sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        assert (r.base/'outer'/path/'sub/a').read_bytes() == b'two'
        assert r.setup(*parent, 'config', 'submodule.sub.active') == b'true\n'
        if mode == 'detach':
            for args, key in ((parent, 'submodule.sub.url'), ((*parent, '-C', 'sub'), 'remote.origin.url')):
                assert r.setup(*args, 'config', key).strip().decode() == str(r.base/'child')
        if mode == 'pools':
            alt = r.base/'outer/.git/modules'/name/'modules/sub/objects/info/alternates'
            assert alt.read_text().splitlines() == [str(r.base/'outer'/path/'pool/.git/objects')]
        r.setup(*parent, 'fsck', '--strict')
        r.setup(*parent, '-C', 'sub', 'fsck', '--strict')
    yield step(*outer, *permit, *args)


def module_recursive_groups(r, moving, blocked, init=False):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    outer = ('-C', '../outer')
    paths = ('a/left', 'z/right')
    for path, name in zip(paths, ('alpha', 'omega')):
        r.setup(*outer, *permit, 'submodule', 'add', '--name', name, '../repo', path)
    r.setup(*outer, 'commit', '-qm', 'parents')
    r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    pin = r.setup('rev-parse', ':sub')
    old = r.setup('-C', '../child', 'rev-parse', 'HEAD^')
    for path in paths:
        parent = (*outer, '-C', path)
        r.setup(*parent, '-C', 'sub', 'checkout', '-q', 'HEAD^')
        if path in moving:
            r.setup(*parent, 'commit', '-qam', 'previous pin')
        if path in blocked:
            r.write('../outer/' + path + '/sub/a', b'local')
    if init:
        yield step(*outer, 'submodule--helper', 'update', '--recursive', '--init', '--super-prefix=prefix//')
    else:
        yield step(*outer, 'submodule', 'update', '--recursive')
    for path in paths:
        parent = (*outer, '-C', path)
        leaf = (*parent, '-C', 'sub')
        assert r.setup(*parent, 'rev-parse', 'HEAD') == r.setup(*outer, 'rev-parse', ':' + path)
        assert r.setup(*parent, 'rev-parse', ':sub') == pin
        assert r.setup(*leaf, 'rev-parse', 'HEAD') == (old if path in blocked else pin)
        assert (r.base/'outer'/path/'sub/a').read_bytes() == (b'local' if path in blocked else b'two')
        r.setup(*parent, 'fsck', '--strict')
        r.setup(*leaf, 'fsck', '--strict')


def module_fetch_reshape(r):
    seed(r)
    module_source(r)
    source = ('-C', '../child')
    permit = ('-c', 'protocol.file.allow=always')
    r.write('../child/deep', b'file')
    r.write('../child/flat/old', b'child')
    r.setup(*source, 'add', '.')
    r.setup(*source, 'commit', '-qm', 'base')
    r.setup(*permit, 'submodule', 'add', '../child', 'sub')
    r.setup(*source, 'rm', '-q', 'deep', 'flat/old')
    r.write('../child/flat', b'file')
    r.write('../child/deep/new', b'new')
    r.setup(*source, 'add', '.')
    r.setup(*source, 'commit', '-qm', 'incoming')
    tip = r.setup(*source, 'rev-parse', 'HEAD')
    r.setup('update-index', '--cacheinfo', '160000', tip.strip().decode(), 'sub')
    yield step(*permit, 'submodule', 'update')
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == tip
    assert (r.root/'sub/flat').read_bytes() == b'file' and (r.root/'sub/deep/new').read_bytes() == b'new'
    r.setup('-C', 'sub', 'fsck', '--strict')


def module_ignored_batch(r, mode):
    seed(r)
    module_source(r)
    source = ('-C', '../child')
    permit = ('-c', 'protocol.file.allow=always')
    r.write('../child/.gitignore', b'/generated\n/cache\n')
    r.write('../child/base', b'original')
    r.setup(*source, 'add', '.')
    r.setup(*source, 'commit', '-qm', 'base')
    r.write('../child/generated', b'incoming')
    r.write('../child/cache', b'tracked')
    r.setup(*source, 'add', '-f', 'generated', 'cache')
    r.setup(*source, 'commit', '-qm', 'outputs')
    target = r.setup(*source, 'rev-parse', 'HEAD')
    for name in ('first', 'second'):
        r.setup(*permit, 'submodule', 'add', '../child', name)
        r.setup('-C', name, 'switch', '-q', '--detach', 'HEAD^')
        r.write(name + '/generated', b'local')
        r.write(name + '/cache/file', b'local')
        r.write(name + '/other', b'keep')
    if mode == 'helper':
        yield step('submodule--helper', 'update', '--super-prefix=top//')
    else:
        flags = {'local': (), 'cached': ('--remote', '--no-fetch'), 'recursive': ('--recursive',)}[mode]
        yield step('submodule', 'update', *flags)
    for name in ('first', 'second'):
        assert r.setup('-C', name, 'rev-parse', 'HEAD') == target
        root = r.root/name
        assert (root/'generated').read_bytes() == b'incoming' and (root/'cache').read_bytes() == b'tracked'
        assert (root/'other').read_bytes() == b'keep'
        r.setup('-C', name, 'fsck', '--strict')


def module_force_batch(r, mode):
    seed(r)
    module_source(r)
    source = ('-C', '../child')
    permit = ('-c', 'protocol.file.allow=always')
    r.write('../child/one', b'original')
    if mode == 'reshape':
        r.write('../child/deep', b'file')
        r.write('../child/flat/old', b'child')
    r.write('../child/.gitmodules', b'# original\n')
    (r.base/'child/link').symlink_to('one')
    r.setup(*source, 'add', '.')
    r.setup(*source, 'commit', '-qm', 'base')
    names = ('first', 'second')
    if mode == 'fetch':
        for name in names:
            r.setup(*permit, 'submodule', 'add', '../child', name)
    r.write('../child/one', b'incoming')
    if mode == 'reshape':
        r.setup(*source, 'rm', '-q', 'deep', 'flat/old')
        r.write('../child/flat', b'file')
    r.write('../child/deep/new', b'new')
    r.setup(*source, 'add', '.')
    r.setup(*source, 'commit', '-qm', 'incoming')
    target = r.setup(*source, 'rev-parse', 'HEAD')
    for name in names:
        child = ('-C', name)
        if mode != 'fetch':
            r.setup(*permit, 'submodule', 'add', '../child', name)
            if name == 'second':
                r.setup(*child, 'switch', '-q', '--detach', 'HEAD^')
        r.write(name + '/one', b'dirty')
        r.write(name + '/.gitmodules', b'# dirty\n')
        r.write(name + '/added', b'staged')
        r.setup(*child, 'add', 'one', 'added')
        r.write(name + '/other', b'keep')
        (r.root/name/'link').unlink()
        (r.root/name/'link').symlink_to('other')
    if mode == 'helper':
        yield step('submodule--helper', 'update', '--force', '--super-prefix=prefix//')
    else:
        flags = {'local': (), 'reshape': (), 'cached': ('--remote', '--no-fetch'), 'fetch': ('--remote',)}[mode]
        yield step(*permit, 'submodule', 'update', '--force', *flags)
    for name in names:
        root = r.root/name
        assert r.setup('-C', name, 'rev-parse', 'HEAD') == target
        assert (root/'one').read_bytes() == b'incoming' and (root/'deep/new').read_bytes() == b'new'
        if mode == 'reshape':
            assert (root/'flat').read_bytes() == b'file'
        assert (root/'.gitmodules').read_bytes() == b'# original\n'
        assert str((root/'link').readlink()) == 'one' and (root/'other').read_bytes() == b'keep'
        assert not (root/'added').exists() and not r.setup('-C', name, 'diff', '--cached', '--name-only')
        r.setup('-C', name, 'fsck', '--strict')


def module_recursive_force(r, mode):
    registered_child(r)
    r.write('note', b'original')
    r.setup('add', 'note')
    r.setup('commit', '-qm', 'note')
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    outer = ('-C', '../outer')
    middle = (*outer, '-C', 'middle')
    leaf = (*middle, '-C', 'sub')
    r.setup(*outer, *permit, 'submodule', 'add', '--name', 'parent', '../repo', 'middle')
    r.setup(*outer, 'commit', '-qm', 'register')
    r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    parent = r.setup(*outer, 'rev-parse', ':middle')
    target = r.setup('rev-parse', ':sub')
    if mode in ('moving', 'leaf'):
        r.setup(*leaf, 'checkout', '-q', 'HEAD^')
    if mode == 'moving':
        r.setup(*middle, 'commit', '-qam', 'previous pin')
    r.setup(*leaf, 'switch', '-qc', 'attached')
    r.write('../outer/middle/note', b'parent edit')
    r.write('../outer/middle/sub/a', b'leaf edit')
    if mode == 'staged':
        r.setup(*middle, 'add', 'note')
        r.setup(*leaf, 'add', 'a')
        r.write('../outer/middle/sub/added', b'staged')
        r.setup(*leaf, 'add', 'added')
    r.write('../outer/middle/sub/other', b'keep')
    for admin in ('parent', 'parent/modules/sub'):
        hook = r.write('../outer/.git/modules/' + admin + '/hooks/post-checkout', b'#!/bin/sh\necho "$@" >>called\n')
        hook.chmod(0o755)
    old = [r.setup(*args, 'rev-parse', 'HEAD') for args in (middle, leaf)]
    cached = r.setup(*middle, 'ls-files', '--debug', 'sub')
    if mode == 'helper':
        yield step(*outer, 'submodule--helper', 'update', '--recursive', '-f', '--super-prefix=prefix//')
    else:
        yield step(*outer, 'submodule', 'update', '--recursive', '--force', '--checkout')
    root = r.base/'outer/middle'
    current = r.setup(*middle, 'ls-files', '--debug', 'sub')
    if mode == 'moving':
        assert current != cached and b'ctime: 0:0' in current
    else:
        assert current == cached
    for args, path, before, after in zip((middle, leaf), (root, root/'sub'), old, (parent, target)):
        assert r.setup(*args, 'rev-parse', 'HEAD') == after
        assert r.setup(*args, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
        assert (path/'called').read_bytes() == before.strip() + b' ' + after.strip() + b' 1\n'
        r.setup(*args, 'diff', '--cached', '--exit-code')
        r.setup(*args, 'fsck', '--strict')
    assert (root/'note').read_bytes() == b'original' and (root/'sub/a').read_bytes() == b'two'
    assert not (root/'sub/added').exists() and (root/'sub/other').read_bytes() == b'keep'


def module_recursive_fetch(r, mode, force=False):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always', '-c', 'maintenance.auto=false')
    outer = ()
    if mode in ('moving', 'stable'):
        r.setup('init', '-q', '../outer')
        outer = ('-C', '../outer')
        r.setup(*outer, *permit, 'submodule', 'add', '--name', 'parent', '../repo', 'middle')
        r.setup(*outer, 'commit', '-qm', 'register')
        r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    if mode == 'siblings':
        r.setup(*permit, 'submodule', 'add', '--name', 'second', '../child', 'other')
        r.setup('commit', '-qm', 'sibling')
    middle = (*outer, '-C', 'middle') if outer else ()
    old = r.setup(*middle, 'rev-parse', ':sub')
    r.write('../child/a', b'next')
    if force:
        r.write('../child/incoming', b'new')
        r.setup('-C', '../child', 'add', 'incoming')
    r.setup('-C', '../child', 'commit', '-qam', 'next')
    tip = r.setup('-C', '../child', 'rev-parse', 'HEAD')
    paths = ('sub', 'other') if mode == 'siblings' else ('sub',)
    root = r.base/('outer/middle' if outer else 'repo')
    for path in paths:
        assert r.setup(*middle, '-C', path, 'rev-parse', 'HEAD') == old != tip
        if force:
            (root/path/'a').write_bytes(b'inspected')
            (root/path/'added').write_bytes(b'staged')
            r.setup(*middle, '-C', path, 'add', 'a', 'added')
            (root/path/'a').write_bytes(b'worktree')
            (root/path/'other').write_bytes(b'keep')
        if mode != 'remote':
            r.setup(*middle, 'update-index', '--cacheinfo', '160000', tip.strip().decode(), path)
    if mode == 'moving':
        r.setup(*middle, 'commit', '-qm', 'new pin')
        parent = r.setup(*middle, 'rev-parse', 'HEAD')
        r.setup(*outer, 'add', 'middle')
        r.setup(*middle, 'checkout', '-q', 'HEAD^')
    extra = ['--force'] if force else []
    if mode == 'helper':
        yield step(*permit, 'submodule--helper', 'update', '--recursive', '--super-prefix=prefix//', *extra)
    else:
        if mode == 'remote':
            extra.append('--remote')
        yield step(*outer, *permit, 'submodule', 'update', '--recursive', *extra)
    if mode == 'moving':
        assert r.setup(*middle, 'rev-parse', 'HEAD') == parent
    for path in paths:
        args = (*middle, '-C', path)
        assert r.setup(*args, 'rev-parse', 'HEAD') == tip
        assert r.setup(*args, 'rev-parse', 'origin/HEAD') == tip
        assert r.setup(*args, 'show', ':a') == b'next'
        if force:
            assert (root/path/'a').read_bytes() == b'next' and (root/path/'incoming').read_bytes() == b'new'
            assert not (root/path/'added').exists() and (root/path/'other').read_bytes() == b'keep'
            assert r.setup(*args, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
            r.setup(*args, 'diff', '--cached', '--exit-code')
        assert r.setup(*middle, 'rev-parse', ':' + path) == (old if mode == 'remote' else tip)
        r.setup(*args, 'fsck', '--strict')
    r.setup(*middle, 'fsck', '--strict')


def module_cached_remote(r, mode, force=False):
    registered_child(r)
    tip = r.setup('rev-parse', ':sub')
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    if mode in ('manifest', 'override'):
        r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch', 'topic')
    r.setup('commit', '-qam', 'earlier leaf')
    old = r.setup('rev-parse', ':sub')
    r.setup('commit', '--allow-empty', '-qm', 'new parent')
    target = r.setup('rev-parse', 'HEAD')
    permit = ('-c', 'protocol.file.allow=always')
    outer = ('-C', '../outer')
    middle = (*outer, '-C', 'middle')
    leaf = (*middle, '-C', 'sub')
    r.setup('init', '-q', '../outer')
    r.setup(*outer, *permit, 'submodule', 'add', '--name', 'parent', '../repo', 'middle')
    r.setup(*middle, 'checkout', '-q', 'HEAD^')
    r.setup(*outer, 'commit', '-qam', 'older parent')
    r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    assert r.setup(*leaf, 'rev-parse', 'HEAD') == old != tip
    if mode in ('manifest', 'override'):
        topic = tip if mode == 'manifest' else old
        r.setup(*leaf, 'update-ref', 'refs/remotes/origin/topic', topic.strip().decode())
        r.setup(*leaf, 'update-ref', 'refs/remotes/origin/back', old.strip().decode())
        r.setup(*leaf, 'symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/back')
    if mode == 'override':
        r.setup(*middle, 'config', 'submodule.sub.branch', 'other')
        r.setup(*leaf, 'update-ref', 'refs/remotes/origin/other', tip.strip().decode())
    if mode == 'inherit':
        r.setup(*outer, 'switch', '-qc', 'follow')
        r.setup(*outer, 'config', 'submodule.parent.branch', '.')
        r.setup(*middle, 'update-ref', 'refs/remotes/origin/follow', target.strip().decode())
        r.setup(*middle, 'update-ref', 'refs/remotes/origin/back', 'HEAD')
        r.setup(*middle, 'symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/back')
    if force:
        r.setup(*middle, 'switch', '-qc', 'attached', target.strip().decode())
        r.setup(*leaf, 'switch', '-qc', 'attached', tip.strip().decode())
    if force or mode == 'blocked':
        r.write('../outer/middle/sub/a', b'local')
    if force:
        yield step(*outer, 'submodule', 'update', '--recursive', '--force', '--remote', '--no-fetch')
        for args in (middle, leaf):
            assert r.setup(*args, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
    elif mode == 'helper':
        yield step(*outer, 'submodule--helper', 'update', '--remote', '--no-fetch', '--recursive', '--super-prefix=top//')
    else:
        yield step(*outer, 'submodule', 'update', '--recursive', '--remote', '--no-fetch')
    assert r.setup(*middle, 'rev-parse', 'HEAD') == target != r.setup(*outer, 'rev-parse', ':middle')
    assert r.setup(*middle, 'rev-parse', ':sub') == old
    assert r.setup(*leaf, 'rev-parse', 'HEAD') == (old if mode == 'blocked' else tip)
    assert (r.base/'outer/middle/sub/a').read_bytes() == (b'local' if mode == 'blocked' else b'two')
    for args in (outer, middle, leaf):
        r.setup(*args, 'fsck', '--strict')


def module_incoming_chain(r, mode):
    r.setup('commit', '--allow-empty', '-qm', 'before')
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../layer')
    layer = ('-C', '../layer')
    paths = ['deep/part']
    if mode in ('twins', 'staged', 'mixed'):
        paths.append('second')
    for path in paths:
        r.setup(*layer, *permit, 'submodule', 'add', '-q', '--name', path.split('/')[-1], '../repo', path)
    r.setup(*layer, *permit, 'submodule', 'add', '-q', '../child', 'sibling')
    r.setup(*layer, 'commit', '-qm', 'layer')
    source = '../layer'
    if mode == 'deep':
        source = '../bridge'
        r.setup('init', '-q', source)
        r.setup('-C', source, *permit, 'submodule', 'add', '-q', '../layer', 'link')
        r.setup('-C', source, 'commit', '-qm', 'bridge')
    outer = ('-C', '../outer')
    r.setup('init', '-q', '../outer')
    r.setup(*outer, *permit, 'submodule', 'add', '-q', source, 'first')
    r.setup(*outer, 'commit', '-qm', 'outer')
    first = (*outer, '-C', 'first')
    r.setup(*first, *permit, 'submodule', 'update', '-q', '--init')
    r.setup(*first, 'commit', '--allow-empty', '-qm', 'move')
    worktree = 'first'
    modules = '../outer/.git/modules/first/modules/'
    if mode == 'deep':
        worktree += '/link'
        modules += 'link/modules/'
        r.setup(*outer, '-C', worktree, 'switch', '-qc', 'bridge')
        r.setup(*outer, '-C', worktree, *permit, 'submodule', 'update', '-q', '--init')
    layer = (*outer, '-C', worktree)
    r.setup(*layer, '-C', 'sibling', 'checkout', '-q', 'HEAD^')
    stable = mode in ('stable', 'mixed', 'known')
    for path in paths:
        parent = (*layer, '-C', path)
        if r.env['GIT_DEFAULT_REF_FORMAT'] == 'reftable':
            # Clone URLs can compress on opposite sides of the default compaction boundary.
            r.setup(*parent, 'config', 'reftable.geometricFactor', '4')
        if stable and path == paths[0]:
            r.setup(*parent, 'switch', '-qc', 'keep')
        else:
            r.setup(*parent, 'checkout', '-q', 'HEAD^')
        if mode == 'known':
            r.setup(*parent, 'submodule', 'init', '-q')
        admin = modules + path.split('/')[-1]
        if r.env['GIT_DEFAULT_REF_FORMAT'] == 'reftable':
            assert len((r.root/admin/'reftable/tables.list').read_bytes().splitlines()) == 1
        hook = r.write(admin + '/hooks/post-checkout', b'#!/bin/sh\necho moved >>receipt\n')
        hook.chmod(0o755)
    args = ('submodule', 'update', '--init', '--recursive')
    if mode == 'helper':
        args = ('submodule--helper', 'update', '--init', '--recursive', '--super-prefix=outer//')
    if mode == 'staged':
        args += ('--single-branch',)
    if mode == 'known':
        args = ('submodule', 'update', '--recursive')
    yield step(*outer, *permit, *args)
    assert r.setup(*first, 'rev-parse', 'HEAD') == r.setup(*outer, 'rev-parse', ':first')
    if mode == 'deep':
        assert r.setup(*layer, 'symbolic-ref', 'HEAD').strip() == b'refs/heads/bridge'
    assert r.setup(*layer, '-C', 'sibling', 'rev-parse', 'HEAD') == r.setup(*layer, 'rev-parse', ':sibling')
    for path in paths:
        parent = (*layer, '-C', path)
        assert r.setup(*parent, 'rev-parse', 'HEAD') == r.setup(*layer, 'rev-parse', ':' + path)
        assert r.setup(*parent, '-C', 'sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        root = r.base/'outer'/worktree/path
        assert (root/'sub/a').read_bytes() == b'two'
        if stable and path == paths[0]:
            assert r.setup(*parent, 'symbolic-ref', 'HEAD').strip() == b'refs/heads/keep'
            assert not (root/'receipt').exists()
        else:
            assert (root/'receipt').read_bytes() == b'moved\n'
        r.setup(*parent, 'fsck', '--strict')
        r.setup(*parent, '-C', 'sub', 'fsck', '--strict')
    yield step(*outer, *permit, *args)


def module_recursive_chain(r, blocked=None, helper=False, stable=False):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    for parent, source, path in (('layer', 'repo', 'deep/middle'), ('outer', 'layer', 'first')):
        r.setup('init', '-q', '../' + parent)
        args = ('-C', '../' + parent)
        r.setup(*args, *permit, 'submodule', 'add', '--name', 'nested', '../' + source, path)
        if parent == 'layer':
            r.setup(*args, *permit, 'submodule', 'add', '../child', 'sibling')
        r.setup(*args, 'commit', '-qm', 'parent')
    outer = ('-C', '../outer')
    r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    paths = ('first', 'first/deep/middle', 'first/deep/middle/sub', 'first/sibling')
    def head(path):
        return r.setup(*outer, '-C', path, 'rev-parse', 'HEAD')
    targets = list(map(head, paths))
    for path in paths[2:]:
        r.setup(*outer, '-C', path, 'checkout', '-q', 'HEAD^')
    if stable:
        r.setup(*outer, '-C', paths[1], 'switch', '-qc', 'keep')
    for path in reversed(paths[:1 if stable else 2]):
        r.write('../outer/' + path + '/local', b'previous')
        r.setup(*outer, '-C', path, 'add', '.')
        r.setup(*outer, '-C', path, 'commit', '-qm', 'previous')
    before = list(map(head, paths))
    assert [i for i in range(4) if before[i] == targets[i]] == ([1] if stable else [])
    if blocked is not None:
        local = r.write('../outer/' + paths[blocked] + ('/local' if blocked == 1 else '/a'), b'keep')
    if helper:
        yield step(*outer, 'submodule--helper', 'update', '--recursive', '--super-prefix=here//', '--init')
    else:
        yield step(*outer, 'submodule', 'update', '--recursive')
    if blocked is not None:
        assert local.read_bytes() == b'keep'
        targets[blocked:3] = before[blocked:3]
    assert list(map(head, paths)) == targets
    if stable:
        assert r.setup(*outer, '-C', paths[1], 'symbolic-ref', 'HEAD').strip() == b'refs/heads/keep'
    for path in paths:
        r.setup(*outer, '-C', path, 'fsck', '--strict')


def module_recursive_ancestors(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    for parent, source, path in (('layer', 'repo', 'deep/middle'), ('outer', 'layer', 'first')):
        r.setup('init', '-q', '../' + parent)
        args = ('-C', '../' + parent)
        r.setup(*args, *permit, 'submodule', 'add', '--name', 'nested', '../' + source, path)
        r.setup(*args, 'commit', '-qm', 'parent')
    outer = ('-C', '../outer')
    r.setup(*outer, *permit, 'submodule', 'add', '../child', 'sibling')
    r.setup(*outer, 'commit', '-qm', 'sibling')
    r.setup(*outer, *permit, 'submodule', 'update', '--init', '--recursive')
    leaf = 'first/deep/middle/sub'
    pin = r.setup('rev-parse', ':sub')
    for path in (leaf, 'sibling'):
        r.setup(*outer, '-C', path, 'checkout', '-q', 'HEAD^')
    # A finished subtree no longer controls the independent top-level sibling.
    hook = r.write('../outer/.git/modules/nested/modules/nested/modules/sub/hooks/post-checkout',
                   b'#!/bin/sh\necho "# finished" >>../.gitmodules\n')
    hook.chmod(0o755)
    yield step(*outer, 'submodule', 'update', '--recursive')
    assert (r.base/'outer/first/deep/middle/.gitmodules').read_bytes().endswith(b'# finished\n')
    for path in (leaf, 'sibling'):
        assert r.setup(*outer, '-C', path, 'rev-parse', 'HEAD') == pin
        r.setup(*outer, '-C', path, 'fsck', '--strict')


def module_recursive_prefix_obstruction(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    outer = ('-C', '../outer')
    middle = (*outer, '-C', 'middle')
    leaf = (*middle, '-C', 'sub')
    sibling = (*outer, '-C', 'sibling')
    r.setup(*outer, *permit, 'submodule', 'add', '--name', 'parent', '../repo', 'middle')
    r.setup(*outer, *permit, 'submodule', 'add', '../child', 'sibling')
    r.setup(*outer, 'commit', '-qm', 'outer')
    r.setup(*middle, *permit, 'submodule', 'update', '--init')
    update = (*outer, 'submodule--helper', 'update', '--recursive', '--super-prefix=display//')
    for blocked, ready, path in [(leaf, sibling, 'middle/sub'), (sibling, leaf, 'sibling')]:
        for child in (blocked, ready):
            r.setup(*child, 'checkout', '-q', 'HEAD^')
        before = r.setup(*blocked, 'rev-parse', 'HEAD')
        local = r.write('../outer/' + path + '/a', b'staged')
        r.setup(*blocked, 'add', 'a')
        local.write_bytes(b'local')
        yield step(*update)
        assert r.setup(*blocked, 'rev-parse', 'HEAD') == before
        assert r.setup(*blocked, 'show', ':a') == b'staged'
        assert local.read_bytes() == b'local'
        assert r.setup(*ready, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        r.setup(*blocked, 'checkout', '-qf', 'origin/HEAD')


def module_recursive_obstruction(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    outer = ('-C', '../outer')
    middle = ('-C', '../outer/middle')
    r.setup(*outer, *permit, 'submodule', 'add', '../repo', 'middle')
    r.setup(*outer, *permit, 'submodule', 'add', '../child', 'sibling')
    r.setup(*outer, 'commit', '-qm', 'outer')
    r.setup(*middle, *permit, 'submodule', 'update', '--init')
    r.setup(*middle, '-C', 'sub', 'checkout', '-q', 'HEAD^')
    r.setup(*middle, 'commit', '-qam', 'older pin')
    r.write('../outer/middle/sub/a', b'local')
    r.setup(*outer, '-C', 'sibling', 'checkout', '-q', 'HEAD^')
    yield step(*outer, 'submodule', 'update', '--recursive')
    assert (r.base / 'outer/middle/sub/a').read_bytes() == b'local'
    for name in ('middle', 'sibling'):
        assert r.setup(*outer, '-C', name, 'rev-parse', 'HEAD') == r.setup(*outer, 'rev-parse', ':' + name)


def module_add_rejections(r):
    registered_child(r)
    add = ('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q')
    original = [(r.root / name).read_bytes() for name in ('.gitmodules', '.git/config', '.git/index')]
    for args in [('--no-progress', '../child', 'new'), ('--no-dissociate', '../child', 'new'),
                 ('-b',), ('--branch', ''), ('--reference',), ('--name',), ('--ref-format',),
                 ('--depth',), ('--unknown',), (), ('-h',), ('../child', 'new', 'extra'),
                 ('--depth=bad', '../child', 'new'), ('--depth=2147483648', '../child', 'new'),
                 ('--ref-format=bad', '../child', 'new'), ('--name=', '../child', 'new')]:
        yield step(*add, *args)
        assert not (r.root / 'new').exists() and not (r.root / '.git/modules/new').exists()
        assert [(r.root / name).read_bytes() for name in ('.gitmodules', '.git/config', '.git/index')] == original


    helper = (*add[:2], 'submodule--helper', 'add', '-q')
    yield step(*helper, '--depth=bad', '--depth=0', '../child', 'new')
    assert not (r.root / 'new').exists() and not (r.root / '.git/modules/new').exists()
    assert [(r.root / name).read_bytes() for name in ('.gitmodules', '.git/config', '.git/index')] == original
    yield step(*helper, '--no-progress', '--no-dissociate', '../child', 'new')
    assert r.setup('rev-parse', ':new') == r.setup('-C', '../child', 'rev-parse', 'HEAD')


def module_add_helper_arguments(r):
    registered_child(r)
    files = [r.root/name for name in ('.gitmodules', '.git/config', '.git/index')]
    original = [f.read_bytes() for f in files]
    for args in [(), ('-h',), ('--help-all',), ('../child', 'new', '-qh'), ('-quiet',), ('-force',),
                 ('-branch',), ('-qfb',), ('--branch',), ('--name',), ('--n',), ('--no-',), ('--ref',),
                 ('--ref-',), ('--ref-s',), ('--no-d',), ('--depth=bad', '--no-depth'), ('--no-name=bad',),
                 ('--no-quiet=1',), ('--ref-format=bad',), ('../child', 'new', '--ref-format=bad'),
                 ('../child', '--object-storage-format=bad', 'new'), ('../child', 'new', '-qx'),
                 ('--end-of-options', '../child', 'new', '--quiet'), ('../child', 'new', '--depth=08')]:
        yield step('submodule--helper', 'add', *args)
        assert [f.read_bytes() for f in files] == original
        assert not (r.root/'new').exists() and not (r.root/'.git/modules/new').exists()


def module_add_helper_policy(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'side', 'HEAD~')
    helper = ('-c', 'protocol.file.allow=always', 'submodule--helper', 'add')
    yield step(*helper, '../child', '-qfbside', '--no-force', 'other', '--na=old', '--name=lib',
               '--depth=1', '--no-depth', '--ref-format=bad', '--ref-s=files', '--progress', '--no-pro')
    assert r.setup('-C', 'other', 'symbolic-ref', 'HEAD') == b'refs/heads/side\n'
    assert r.setup('-C', 'other', 'rev-parse', '--show-ref-format') == b'files\n'
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.lib.branch') == b'side\n'
    assert r.setup('rev-parse', ':other') == r.setup('-C', '../child', 'rev-parse', 'side')
    yield step(*helper, '--br=missing', '--no-branch', '--name=wrong', '--no-na', '--reference=missing',
               '--refe', '../child', '--di', '--no-dis', '-qq', '--end-of-options', '../child', 'borrow')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.borrow.path') == b'borrow\n'
    assert (r.root/'.git/modules/borrow/objects/info/alternates').read_text().splitlines() == [str(r.base/'child/.git/objects')]
    assert r.setup('rev-parse', ':borrow') == r.setup('-C', '../child', 'rev-parse', 'HEAD')
    r.setup('-C', 'borrow', 'fsck', '--full', '--strict')


def module_add_progress(r):
    from .transfer import fetch_packets
    registered_child(r)
    # Keep the recorded URL relative so both clients stage the same manifest blob.
    r.setup('config', 'remote.origin.url', r.root.as_uri())
    for path, cmd, flags in [('forced', 'submodule', ['--progress']),
                             ('silent', 'submodule--helper', ['--progress', '--no-progress'])]:
        packets = yield from fetch_packets(r, '-c', 'protocol.version=2', '-c', 'protocol.file.allow=always',
                                           cmd, 'add', '-q', *flags, '../child', path)
        assert b'> want ' in packets and (b'> no-progress' in packets) == (path == 'silent')
        assert r.setup('rev-parse', ':' + path) == r.setup('-C', path, 'rev-parse', 'HEAD')
        r.setup('-C', path, 'fsck', '--full', '--strict')


def module_add_collisions(r):
    registered_child(r)
    add = ('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '--name', 'sub')
    original = r.setup('ls-files', '--stage')
    yield step(*add, '../child', 'other')
    assert r.setup('ls-files', '--stage') == original and not (r.root/'other').exists()
    for number, path in enumerate(('other', 'third'), 1):
        yield step(*add, '--force', '../child', path)
        key = 'submodule.sub' + str(number)
        assert r.setup('config', '--blob', ':.gitmodules', key + '.path') == path.encode() + b'\n'
        assert r.setup('config', key + '.url').strip().endswith(b'/child')
        assert (r.root/'.git/modules'/('sub' + str(number))/'HEAD').exists()
        assert r.setup('rev-parse', ':' + path) == r.setup('-C', path, 'rev-parse', 'HEAD')
        r.setup('-C', path, 'fsck', '--full', '--strict')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.sub.path') == b'sub\n'
    assert (r.root/'sub/a').read_bytes() == b'two'


def module_add_values(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'side', 'HEAD^')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '--branch=absent', '-bside',
               '--ref-storage-format=bad', '--ref-format', 'files', '--depth=bad', '--depth', '0',
               '--name=old', '--name', 'chosen', '--', '../child', 'other')
    assert r.setup('-C', 'other', 'rev-parse', '--show-ref-format') == b'files\n'
    assert r.setup('-C', 'other', 'symbolic-ref', 'HEAD') == b'refs/heads/side\n'
    assert r.setup('rev-parse', ':other') == r.setup('-C', '../child', 'rev-parse', 'side')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.chosen.branch') == b'side\n'
    assert (r.root / 'other/a').read_bytes() == b'one'


def module_add_inferred(r):
    registered_child(r)
    for source, path in (('../child/', 'child'), ('../alternate/.git/', 'alternate'),
                         ('../repo:short.git', 'short')):
        if path != 'child':
            r.setup('clone', '-q', '../child', source.removesuffix('/.git/'))
        yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', source)
        key = 'submodule.' + path
        assert r.setup('config', '--blob', ':.gitmodules', key + '.path') == path.encode() + b'\n'
        assert r.setup('config', '--blob', ':.gitmodules', key + '.url') == source.encode() + b'\n'
        assert r.setup('rev-parse', ':' + path) == r.setup('-C', '../child', 'rev-parse', 'HEAD')
        assert (r.root / path / 'a').read_bytes() == b'two'


def module_add_paths(r):
    registered_child(r)
    (r.root / 'inside').mkdir()
    yield step('-C', 'inside', 'submodule', 'add', '../../child', 'invalid')
    r.env.update(GIT_CONFIG_COUNT='2', GIT_CONFIG_KEY_0='url.' + str(r.base) + '/.insteadOf',
                 GIT_CONFIG_VALUE_0='local:', GIT_CONFIG_KEY_1='protocol.file.allow', GIT_CONFIG_VALUE_1='always')
    yield step('-C', 'inside', 'submodule', 'add', 'local:child', '../sibling')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.sibling.path') == b'sibling\n'


def module_add_ignored(r):
    registered_child(r)
    r.write('.gitignore', b'ignored\n')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', 'ignored')
    assert not (r.root / 'ignored').exists()


def module_reconfigure(r):
    registered_child(r)
    origin = r.setup('-C', 'sub', 'remote', 'get-url', 'origin')
    yield step('submodule', 'add', '--force', '../other', 'sub')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.sub.url') == b'../other\n'
    assert r.setup('-C', 'sub', 'remote', 'get-url', 'origin') == origin


def module_name_conflict(r):
    registered_child(r)
    r.setup('mv', 'sub', 'renamed')
    yield step('submodule', 'add', '../child', 'sub')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.sub.path') == b'renamed\n'


def module_duplicate(r):
    registered_child(r)
    before = (r.root / '.gitmodules').read_bytes()
    yield step('submodule', 'add', '../different', 'sub')
    assert (r.root / '.gitmodules').read_bytes() == before
    assert r.setup('rev-parse', ':sub') == r.setup('-C', 'sub', 'rev-parse', 'HEAD')


def module_move(r):
    registered_child(r)
    r.write('sub/loose', b'preserve')
    yield step('mv', 'sub', 'moved')
    assert (r.root / 'moved/loose').read_bytes() == b'preserve'
    assert r.setup('-C', 'moved', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':moved')
    assert r.setup('config', '--blob', ':.gitmodules', 'submodule.sub.path') == b'moved\n'
    r.write('loose/file', b'untracked')
    yield step('mv', 'loose', 'other')
    assert (r.root / 'loose/file').read_bytes() == b'untracked'


def module_update_rejections(r):
    registered_child(r)
    r.write('sub/a', b'staged by user\n')
    r.setup('-C', 'sub', 'add', 'a')
    branch = r.setup('-C', 'sub', 'symbolic-ref', 'HEAD')
    for args in [('--no-dissociate', '--force', 'sub'), ('--force', '--no-quiet', 'sub'),
                 ('-j',), ('--depth',), ('--ref-format',), ('--reference', ''), ('--filter',),
                 ('--force', '--filter=blob:none', 'sub'),
                 ('--ref-format=unknown',), ('-jbad',), ('--jobs=',), ('--jobs=2g',),
                 ('--depth=bad',), ('--depth=2147483648',), ('--jobs=-1',), ('-h',)]:
        yield step('submodule', 'update', *args)
        assert r.setup('-C', 'sub', 'show', ':a') == b'staged by user\n'
        assert (r.root / 'sub/a').read_bytes() == b'staged by user\n'
        assert r.setup('-C', 'sub', 'symbolic-ref', 'HEAD') == branch


def module_helper_rejections(r):
    registered_child(r)
    path = r.write('sub/local', b'staged by user\n')
    r.setup('-C', 'sub', 'add', 'local')
    for flags in [('-v',), ('--verbose',), ('--jobs=08', '-j1'), ('--depth=bad', '--depth=0')]:
        yield step('submodule--helper', 'update', *flags, '--force', 'sub')
        assert path.read_bytes() == r.setup('-C', 'sub', 'show', ':local') == b'staged by user\n'


def module_helper_options(r):
    registered_child(r)
    child = ('-C', 'sub')
    branch = r.setup(*child, 'symbolic-ref', 'HEAD')
    path = r.write('sub/a', b'staged by user\n')
    r.setup(*child, 'add', 'a')
    path.write_bytes(b'worktree edit\n')
    helper = ('submodule--helper', 'update')
    for args in [('sub', '-fq', '--no-force'), ('-f', 'sub', '--no-fo', '-Nj2'),
                 ('--force', 'sub', '-qjbad'), ('sub', '--force', '--quiet=1'),
                 ('sub', '-f', '--ref'), ('-f', 'sub', '--jobs'), ('-f', 'sub', '-j'),
                 ('sub', '-jobs'), ('sub', '-fetch'), ('sub', '-ref-storage'), ('sub', '--f'),
                 ('sub', '-fh'), ('-f', 'sub', '--help-all'), ('-f', 'sub', '--filter=blob:none'),
                 ('sub', '--jobs=-1', '-j1', '--depth=1', '--no-depth'),
                 ('--ref-format=bad', 'sub', '--no-ref-storage-format', '--fetch'),
                 ('--reference=missing', '--no-reference', '--no-init', 'sub'),
                 ('--end-of-options', '--force'), ('--', '--help')]:
        yield step(*helper, *args)
        assert r.setup(*child, 'symbolic-ref', 'HEAD') == branch
        assert r.setup(*child, 'show', ':a') == b'staged by user\n'
        assert path.read_bytes() == b'worktree edit\n'
    yield step(*helper, 'sub', '-qNfj1', '--merge', '--checkout')
    assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    assert r.setup(*child, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
    assert path.read_bytes() == r.setup(*child, 'show', ':a') == b'two'
    r.setup(*child, 'switch', '-qC', 'topic', 'HEAD^')
    yield step(*helper, '--checkout', 'sub', '-m')
    assert r.setup(*child, 'symbolic-ref', 'HEAD') == b'refs/heads/topic\n'
    assert r.setup(*child, 'rev-parse', 'topic') == r.setup('rev-parse', ':sub')


def module_remote_clone(r):
    registered_child(r)
    source = ('-C', '../child')
    r.setup(*source, 'branch', 'earlier', 'HEAD^')
    r.write('../child/a', b'new tip')
    r.setup(*source, 'commit', '-qam', 'advance')
    for branch, content in [('HEAD', b'new tip'), ('earlier', b'one')]:
        if branch != 'HEAD':
            r.setup('config', '-f', '.gitmodules', 'submodule.sub.branch', branch)
            r.setup('commit', '-qam', 'choose branch')
        dest = '../copy-' + branch
        yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules',
                   '--remote-submodules', r.root.as_uri(), dest)
        assert r.setup('-C', dest + '/sub', 'rev-parse', 'HEAD') == r.setup(*source, 'rev-parse', branch)
        assert (r.base/('copy-' + branch)/'sub/a').read_bytes() == content


def module_require_init(r):
    registered_child(r)
    pin = r.setup('rev-parse', ':sub')
    helper = ('submodule--helper', 'update')
    r.setup('submodule', 'deinit', 'sub')
    yield step(*helper, '--require-init', 'sub', '--no-require-init')
    assert not (r.root/'sub/.git').exists()
    yield step(*helper, '--require-init', '--no-init', 'sub')
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == pin
    assert (r.root/'sub/a').read_bytes() == b'two'
    r.write('sub/a', b'local')
    yield step('submodule', 'update', '--require-init', 'sub')
    assert (r.root/'sub/a').read_bytes() == b'local'
    r.setup('submodule', 'deinit', '-f', 'sub')
    yield step(*helper, '--init', '--require-init', '--no-require-init', 'sub')
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == pin


def module_require_clone(r):
    registered_child(r)
    pin = r.setup('rev-parse', ':sub')
    for name, args in [('regular', ('submodule', 'update', '--require-init', 'sub')),
                       ('staged', ('submodule--helper', 'update', 'sub', '--single-branch', '--require-init'))]:
        r.setup('clone', '-q', r.root.as_uri(), '../' + name)
        yield step('-C', '../' + name, '-c', 'protocol.file.allow=always', *args)
        child = r.base/name/'sub'
        assert (child/'a').read_bytes() == b'two'
        assert r.setup('-C', str(child), 'rev-parse', 'HEAD') == pin
        assert r.setup('-C', str(child), 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'


def module_update_prefix(r):
    registered_child(r)
    helper = ('submodule--helper', 'update')
    child = ('-C', 'sub')
    pin = r.setup('rev-parse', ':sub')
    marker = r.write('../label/sub/a', b'not a checkout\n')
    for flags in [('--super-prefix=old/', 'sub', '--super-prefix', '../label//'),
                  ('--super-prefix=top:', 'sub'), ('--super-prefix=old/', '--no-super-prefix', 'sub')]:
        r.setup(*child, 'checkout', '-q', 'HEAD^')
        yield step(*helper, *flags)
        assert r.setup(*child, 'rev-parse', 'HEAD') == pin
        assert marker.read_bytes() == b'not a checkout\n'
    r.setup('config', 'submodule.sub.update', 'none')
    yield step(*helper, '--super-prefix=skip/', 'sub')
    r.setup('config', '--unset', 'submodule.sub.update')
    r.setup('submodule', 'deinit', 'sub')
    yield step(*helper, '--super-prefix=missing/', 'sub')
    assert not (r.root / 'sub/.git').exists()
    yield step(*helper, '--super-prefix=retained/', '--init', 'sub')
    assert r.setup(*child, 'rev-parse', 'HEAD') == pin
    assert r.setup(*child, 'rev-parse', '--absolute-git-dir').strip() == os.fsencode(r.root / '.git/modules/sub')


def module_recursive_prefix(r):
    registered_child(r)
    permit = ('-c', 'protocol.file.allow=always')
    r.setup('init', '-q', '../outer')
    r.setup('-C', '../outer', *permit, 'submodule', 'add', '-q', '--name', 'parent', '../repo', 'middle')
    r.setup('-C', '../outer', 'commit', '-qm', 'outer')
    r.setup('clone', '-q', '../outer', '../copy')
    for name in ('outer', 'copy'):
        root = r.base / name
        helper = ('-C', '../' + name, *permit, 'submodule--helper', 'update', '--recursive', '--super-prefix=top:/')
        yield step(*helper, '--init', 'middle')
        child = ('-C', '../' + name + '/middle/sub')
        assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
        admin = root / '.git/modules/parent/modules/sub'
        assert r.setup(*child, 'rev-parse', '--absolute-git-dir').strip() == os.fsencode(admin.resolve())
        assert not (root / 'top:').exists()
        r.setup(*child, 'checkout', '-q', 'HEAD^')
        yield step(*helper)
        assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_clone_arguments(r):
    seed(r)
    before = r.setup('ls-files', '--stage')
    for args in [(), ('-h',), ('--help-all',), ('-qh',), ('-path',), ('--pr',), ('--ref',), ('--ref-s',),
                 ('--unknown',), ('--no-url=bad',), ('--no-depth=2',), ('--depth=bad', '--no-depth'),
                 ('--depth=2g',), ('--quiet=yes',), ('--prefix',), ('--path', 'sub', '--url=x', '--no-path'),
                 ('--name=x', '--url=x', '--path='), ('--ref-format=bad', '--object-storage-format=bad'),
                 ('--object-storage-format=bad',), ('--ref-storage-format=bad', '--no-ref-format'),
                 ('--filter=auto',), ('--filter=invalid',), ('--filter=blob:none', '--no-filter'),
                 ('operand', '--depth=bad'), ('--end-of-options', '--bad'), ('--', '--bad')]:
        yield step('submodule--helper', 'clone', *args)
    assert not (r.root/'.git/modules').exists() and r.setup('ls-files', '--stage') == before


def module_clone_policy(r):
    registered_child(r)
    r.setup('-C', '../child', 'branch', 'extra', 'HEAD~')
    source = r.base/'child'
    pin = r.setup('rev-parse', ':sub')
    for label, args in [
            ('shallow', ('--ref-storage-format=bad', '--ref-format=reftable', '--depth=1')),
            ('all', ('--single-branch', '--depth', '1', '--no-single-branch')),
            ('single', ('--depth=1', '--no-depth', '--single-branch', '--object-storage-format=files')),
            ('borrow', ('--reference=missing', '--no-reference', '--reference', '../child', '--no-dissociate')),
            ('copy', ('--reference=' + str(source), '--dissociate', '--depth=-1'))]:
        dest = '../' + label
        r.setup('clone', '-q', r.root.as_uri(), dest)
        (r.base/label/'inside').mkdir()
        yield step('-C', dest + '/inside', '-c', 'protocol.file.allow=always', 'submodule--helper', 'clone', '-qq',
                   '--path=wrong', '--pa=sub', '--name=sub', '--url=' + source.as_uri(), '--prefix=ignored/',
                   '--progress', '--no-progress', '--require-init', *args)
        admin = r.base/label/'.git/modules/sub'
        child = ('-C', dest + '/sub')
        assert (r.base/label/'sub/.git').is_file() and not (r.base/label/'sub/a').exists()
        assert not (admin/'index').exists() and r.setup(*child, 'rev-parse', 'HEAD') == pin
        assert (admin/'shallow').exists() == (label in ('shallow', 'all'))
        assert bool(r.setup(*child, 'for-each-ref', 'refs/remotes/origin/extra')) == (label not in ('single', 'shallow'))
        if label == 'shallow':
            assert r.setup(*child, 'rev-parse', '--show-ref-format') == b'reftable\n'
        alternate = admin/'objects/info/alternates'
        assert alternate.exists() == (label == 'borrow')
        if alternate.exists():
            assert alternate.read_text().splitlines() == [str(source/'.git/objects')]
        r.setup(*child, 'fsck', '--full', '--strict')


def module_clone_progress(r):
    from .transfer import fetch_packets
    registered_child(r)
    for label, command in [
            ('forced', ('submodule', 'update', '--init', '--quiet', '--progress', 'sub')),
            ('cancel', ('submodule--helper', 'update', '--init', '--progress', '--no-progress', 'sub')),
            ('direct', ('submodule--helper', 'clone', '--quiet', '--progress', '--path=sub', '--name=sub',
                        '--url', (r.base/'child').as_uri()))]:
        dest = '../' + label
        r.setup('clone', '-q', r.root.as_uri(), dest)
        packets = yield from fetch_packets(r, '-C', dest, '-c', 'protocol.version=2',
                                           '-c', 'protocol.file.allow=always', *command)
        assert b'> want ' in packets
        assert (b'> no-progress' in packets) == (label == 'cancel')
        assert (r.base/label/'sub/a').exists() == (label != 'direct')
        r.setup('-C', dest + '/sub', 'fsck', '--full', '--strict')


def module_helper_filters(r):
    registered_child(r)
    filters = ('--filter=blob:none', '--filter', 'blob:limit=2k')
    for label, command in [
            ('clone-filter', ('submodule--helper', 'clone', '--path=sub', '--name=sub',
                              '--url', (r.base/'child').as_uri(), *filters)),
            ('update-filter', ('submodule--helper', 'update', '--init', *filters, 'sub')),
            ('cancel', ('submodule--helper', 'update', '--init', *filters, '--no-filter', 'sub')),
            ('wrapper', ('submodule', 'update', '--init', *filters, 'sub'))]:
        dest = '../' + label
        r.setup('clone', '-q', r.root.as_uri(), dest)
        yield step('-C', dest, '-c', 'protocol.file.allow=always', *command)
        child = ('-C', dest + '/sub')
        key = [*child, 'config', 'remote.origin.partialclonefilter']
        if label == 'cancel':
            assert r.call(r.git, key)[0] == 1
        else:
            expected = b'blob:limit=2048\n' if label == 'wrapper' else b'combine:blob:none+blob:limit=2k\n'
            assert r.setup(*key) == expected
        assert (r.base/label/'sub/a').exists() == (label != 'clone-filter')
        r.setup(*child, 'fsck', '--full', '--strict')
    yield step('submodule', 'update', '--progress', 'sub')
    yield step('submodule--helper', 'update', '--progress', '--no-progress', '--progress', 'sub')


def module_helper_clone_options(r):
    registered_child(r)
    r.setup('clone', '-q', '../repo', '../copy')
    pool = r.base / 'child'
    yield step('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule--helper', 'update',
               '--reference=missing', 'sub', '--no-reference', '-qij2', '--reference', str(pool),
               '--no-dissociate', '--ref-storage-format=bad', '--ref-format=files',
               '--filter=blob:none', '--no-filter', '--depth=1', '--no-depth')
    admin = r.base / 'copy/.git/modules/sub'
    assert (admin / 'objects/info/alternates').read_text().splitlines() == [str(pool / '.git/objects')]
    assert not (admin / 'shallow').exists()
    assert r.setup('-C', '../copy/sub', 'rev-parse', '--show-ref-format') == b'files\n'
    assert r.setup('-C', '../copy/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_populated_checkout(r):
    registered_child(r)
    admin = r.root/'.git/modules/sub'
    alternate = admin/'objects/info/alternates'
    listing = admin/'borrowed'
    listing.write_bytes((str(r.base/'child/.git/objects') + '\n').encode())
    alternate.symlink_to('../../borrowed')
    before = listing.stat().st_ino, listing.read_bytes(), alternate.lstat().st_ino
    pin = r.setup('rev-parse', ':sub').strip()
    hook = admin/'hooks/post-checkout'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\nprintf "%s %s %s\\n" "$1" "$2" "$3" >receipt\n')
    hook.chmod(0o755)
    for command, flags in (('submodule', ()), ('submodule--helper', ('--force',))):
        r.setup('-C', 'sub', 'switch', '-q', '--detach', 'HEAD^')
        old = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
        (r.root/'sub/receipt').unlink()
        if flags:
            r.write('sub/a', b'discard')
            r.setup('-C', 'sub', 'add', 'a')
        yield step(command, 'update', '--checkout', *flags, 'sub')
        assert r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip() == pin
        assert (r.root/'sub/receipt').read_bytes() == old + b' ' + pin + b' 1\n'
        assert (r.root/'sub/a').read_bytes() == b'two'
        assert (listing.stat().st_ino, listing.read_bytes(), alternate.lstat().st_ino) == before
        r.setup('-C', 'sub', 'fsck', '--strict')


def module_embedded_checkout(r):
    registered_child(r)
    r.setup('submodule', 'deinit', '-q', 'sub')
    r.setup('clone', '-q', '../child', 'sub')
    r.setup('config', 'submodule.sub.url', '../child')
    r.setup('-C', 'sub', 'switch', '-q', '--detach', 'HEAD^')
    admin = r.root/'sub/.git'
    identity = admin.stat().st_ino
    yield step('submodule', 'update', '--no-fetch', 'sub')
    assert admin.is_dir() and admin.stat().st_ino == identity
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    assert (r.root/'sub/a').read_bytes() == b'two'
    r.setup('-C', 'sub', 'fsck', '--strict')


def module_update_modes(r):
    registered_child(r)
    branch = r.setup('-C', 'sub', 'symbolic-ref', '--short', 'HEAD').strip().decode()
    tip = r.setup('rev-parse', ':sub').strip()
    for flags in [('--checkout', '--merge'), ('--rebase', '--checkout', '-m'),
                  ('--checkout', '-r'), ('-m', '-r'), ('-r',), ('--rebase', '--merge')]:
        r.setup('-C', 'sub', 'switch', '-qC', branch, 'HEAD^')
        before = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
        yield step('submodule', 'update', *flags, 'sub')
        assert r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip() == tip
        expected = before if '--checkout' in flags else tip
        assert r.setup('-C', 'sub', 'rev-parse', 'refs/heads/' + branch).strip() == expected


def module_update_values(r):
    import resource
    registered_child(r)
    r.setup('clone', '-q', '../repo', '../copy')
    pool = r.base / 'child'
    # Budget two descriptors per parallel clone slot. Always exercise the scaled
    # job count on a real checkout that needs no parallel clones.
    limit = resource.getrlimit(resource.RLIMIT_NOFILE)[0]
    jobs = '-j1k' if limit == resource.RLIM_INFINITY or limit >= 2048 else '-j0x2'
    update = ('-C', '../copy', '-c', 'protocol.file.allow=always', 'submodule', 'update',
              '-i', '-q', '-v', '--ref-storage-format=bad', '--ref-format', 'files', '--jobs=bad')
    values = ('--depth=bad', '--depth', '0', '--reference', 'missing', '--reference=' + str(pool), '--', 'sub')
    yield step(*update, jobs, *values)
    child = ('-C', '../copy/sub')
    assert r.setup(*child, 'rev-parse', '--show-ref-format') == b'files\n'
    assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    alternate = r.base / 'copy/.git/modules/sub/objects/info/alternates'
    assert alternate.read_text().splitlines() == [str(pool / '.git/objects')]
    r.setup(*child, 'checkout', '-q', 'HEAD^')
    assert r.setup(*child, 'rev-parse', 'HEAD') != r.setup('rev-parse', ':sub')
    yield step(*update, '-j1k', *values)
    assert r.setup(*child, 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')
    assert (r.base/'copy/sub/a').read_bytes() == b'two'
    assert alternate.read_text().splitlines() == [str(pool / '.git/objects')]


def module_update_verbosity(r):
    registered_child(r)
    for args in [('-q', '--verbose'), ('-v', '--quiet')]:
        r.setup('-C', 'sub', 'switch', '-q', '--detach', 'HEAD^')
        yield step('submodule', 'update', *args, '--jobs=0x2', 'sub')
        assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_update_strategy(r, strategy):
    registered_child(r)
    r.setup('-C', 'sub', 'reset', '--hard', 'HEAD^')
    r.setup('config', 'submodule.sub.update', strategy)
    branch = r.setup('-C', 'sub', 'symbolic-ref', 'HEAD')
    yield step('submodule', 'update', 'sub')
    assert r.setup('-C', 'sub', 'symbolic-ref', 'HEAD') == branch
    assert r.setup('-C', 'sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', ':sub')


def module_update_command(r):
    registered_child(r)
    r.setup('-C', 'sub', 'reset', '--hard', 'HEAD^')
    r.setup('config', 'submodule.sub.update', '!echo >called; false')
    yield step('submodule', 'update', 'sub', 'missing')
    assert not (r.root / 'sub/called').exists()
    yield step('submodule', 'update', 'sub')
    assert (r.root / 'sub/called').is_file()


def module_branch(r):
    registered_child(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', 'z')
    r.setup('commit', '-qm', 'second')
    yield step('branch', '--recurse-submodules', 'topic')
    r.setup('config', 'submodule.propagateBranches', 'true')
    r.setup('-C', 'z', 'branch', 'topic')
    yield step('branch', '--recurse-submodules', 'topic')
    for path in ('.', 'sub'):
        assert not r.setup('-C', path, 'branch', '--list', 'topic')
    r.setup('-C', 'z', 'branch', '-D', 'topic')
    yield step('branch', '--recurse-submodules', 'topic')
    for path in ('sub', 'z'):
        assert r.setup('-C', path, 'rev-parse', 'topic') == r.setup('rev-parse', 'topic:' + path)
    yield step('branch', '--recurse-submodules', '-D', 'topic')


def module_tracking(r):
    registered_child(r)
    r.setup('config', 'submodule.propagateBranches', 'true')
    r.setup('remote', 'add', 'origin', '../parent')
    r.setup('update-ref', 'refs/remotes/origin/future', 'HEAD')
    assert not r.setup('-C', 'sub', 'branch', '-r', '--list', 'origin/future')
    yield step('branch', '--recurse-submodules', 'tracked', 'origin/future')
    assert r.setup('-C', 'sub', 'config', 'branch.tracked.remote') == b'origin\n'
    assert r.setup('-C', 'sub', 'config', 'branch.tracked.merge') == b'refs/heads/future\n'


def module_alias(r, scheme):
    seed(r)
    module_source(r)
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'one')
    r.env.update(GIT_CONFIG_COUNT='2', GIT_CONFIG_KEY_0='url.' + str(r.base) + '/.insteadOf',
                 GIT_CONFIG_VALUE_0=scheme, GIT_CONFIG_KEY_1='protocol.file.allow', GIT_CONFIG_VALUE_1='always')
    url = scheme + 'child'
    yield step('submodule', 'add', url, 'sub')
    assert r.setup('-C', 'sub', 'config', 'remote.origin.url') == url.encode() + b'\n'
    assert r.setup('-C', 'sub', 'reflog', 'show', '--format=%gs', 'HEAD') == b'clone: from ' + url.encode() + b'\n'
    r.setup('-C', 'sub', 'remote', 'rename', 'origin', 'upstream')
    yield step('submodule', 'update', '--remote', '--no-fetch')


def module_unmerged(r):
    registered_child(r)
    one = r.setup('-C', 'sub', 'rev-parse', 'HEAD^').strip()
    two = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
    r.setup('update-index', '--force-remove', 'sub')
    r.setup('update-index', '--index-info', data=b'160000 ' + one + b' 2\tsub\n160000 ' + two + b' 3\tsub\n')
    yield step('submodule', 'update', 'sub')
    assert r.setup('ls-files', '-u').count(b'\tsub\n') == 2


def worktree_registration(r):
    registered_child(r)
    yield step('worktree', 'add', '', 'HEAD')
    yield step('-c', 'submodule.recurse=true', 'worktree', 'add', '--detach', '../.  weird*..?.lock.lock')
    assert (r.root / '.git/worktrees/---weird-.-/HEAD').is_file()
    assert not (r.base / '.  weird*..?.lock.lock/sub/.git').exists()
    yield step('worktree', 'list', '--porcelain')


def worktree_columns(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../wide-界')
    r.setup('worktree', 'add', '-q', '--detach', '../narrower')
    yield step('-c', 'core.quotePath=false', 'worktree', 'list')


def module_path_errors(r):
    registered_child(r)
    for verb in ('status', 'init', 'update', 'sync', 'deinit', 'absorbgitdirs'):
        yield step('submodule', verb, 'sub/inside', 'missing/')
    for verb in ('restore', 'checkout', 'commit'):
        yield step(verb, '--', 'sub/inside')
    yield step('ls-files', '--error-unmatch', 'sub/inside')


def comment_advice(r):
    seed(r)
    r.setup('config', 'core.commentChar', '!')
    r.write('../comments', b'[core]\ncommentString = :\ncommentString = %\ncommentChar = auto\n')
    r.setup('config', 'include.path', '~/comments')
    yield step('commit', '--allow-empty', '-qm', 'notice')
    r.env['GIT_AUTO_COMMENT_CHAR_CONFIG_WARNING_GIVEN'] = 'true'
    yield step('commit', '--allow-empty', '-qm', 'quiet')


def normalized_module(r):
    seed(r)
    module_source(r)
    r.setup('-C', '../child', 'commit', '--allow-empty', '-qm', 'initial')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '../child', './skip/../sub//./')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.sub.path') == b'sub\n'
    assert not (r.root / 'skip').exists()
    yield step('ls-files', '--stage')


def module_contains(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    for name in ('first', 'last'):
        r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', name)
    r.setup('-C', 'sub', 'tag', 'future')
    r.setup('-C', 'sub', 'checkout', '-q', 'HEAD^')
    r.setup('submodule', 'add', './sub', 'sub')
    yield step('submodule', 'status', '--recursive')


def unknown_module(r):
    seed(r)
    for action in ('status', 'init', 'sync', 'update', 'deinit'):
        yield step('submodule', action, 'missing', 'other')


def commit_verify(r):
    seed(r)
    r.write('.git/hooks/commit-msg', b'#!/bin/sh\nexit 1\n').chmod(0o755)
    yield step('commit', '--allow-empty', '-n', '--verify', '-m', 'rejected')
    assert r.setup('log', '-1', '--format=%s') == b'first\n'
    yield step('commit', '--allow-empty', '--verify', '-n', '-m', 'accepted')


def commit_program(r):
    seed(r)
    r.write('../signer', b'''#!/bin/sh
cat >/dev/null
echo '[GNUPG:] SIG_CREATED fixture' >&2
echo '-----BEGIN PGP SIGNATURE-----'
echo 'fixture'
echo '-----END PGP SIGNATURE-----'
''').chmod(0o755)
    yield step('-c', 'gpg.program=~/signer', 'commit', '-S', '--allow-empty', '-m', 'signed')
    assert b'gpgsig' in r.setup('cat-file', 'commit', 'HEAD')


def worktree_move_private(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '--lock', '--reason', 'keep', '../linked')
    (r.base / 'linked/pending').write_bytes(b'staged\n')
    r.setup('-C', '../linked', 'add', 'pending')
    r.setup('-C', '../linked', 'update-ref', 'refs/worktree/keep', 'HEAD')
    (r.base / 'linked/pending').write_bytes(b'local\n')
    (r.base / 'parent').mkdir()
    admin = r.root / '.git/worktrees/linked'
    for source, target, mode in [('linked', 'again', '--no-relative-paths'),
                                 ('again', 'parent/deep', '--relative-paths'),
                                 ('parent/deep', 'parent/last', '--relative-paths')]:
        yield step('worktree', 'move', '-f', '-f', mode, '../' + source, '../' + target)
        root = r.base / target
        assert (root / 'pending').read_bytes() == b'local\n'
        assert (admin / 'locked').read_bytes().strip() == b'keep'
        assert (admin / os.fsdecode((admin / 'gitdir').read_bytes().rstrip())).resolve() == root.resolve() / '.git'
        assert r.setup('-C', '../' + target, 'show', ':pending').strip() == b'staged'
        assert r.setup('-C', '../' + target, 'rev-parse', 'refs/worktree/keep') == r.setup('rev-parse', 'HEAD')
        yield step('worktree', 'list', '--porcelain', '-z')


def worktree_move_links(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../original')
    yield step('worktree', 'move', '--relative-paths', '../original', '../relative')
    assert (r.base / 'relative/.git').read_bytes().startswith(b'gitdir: ../')
    yield step('worktree', 'move', '--no-relative-paths', '../relative', '../absolute')
    assert (r.base / 'absolute/.git').read_bytes().startswith(b'gitdir: /')
    yield step('worktree', 'list', '-z')
    yield step('worktree', 'list', '--porcelain', '--verbose')


def monitor_flags(r):
    seed(r)
    r.write('.git/test-hook', b"#!/bin/sh\nprintf 'fixture-token\\000'\n").chmod(0o755)
    r.setup('config', 'core.fsmonitor', '.git/test-hook')
    r.setup('update-index', '--fsmonitor')
    r.setup('update-index', '--fsmonitor-valid', 'a')
    yield step('ls-files', '-f')
    yield step('update-index', '--refresh', '--force-write-index')
    yield step('ls-files', '-f')


def worktree_relative(r):
    branches(r)
    r.setup('config', 'worktree.useRelativePaths', 'true')
    yield step('worktree', 'add', '--detach', '../linkwt')
    yield step('worktree', 'add', '--detach', '--no-relative-paths', '../absolute')
    r.setup('config', 'worktree.useRelativePaths', 'false')
    yield step('worktree', 'add', '--detach', '--relative-paths', '../relative')
    yield step('worktree', 'list', '--porcelain', '-z')
    r.cwd = r.base / 'linkwt'
    yield step('status', '--porcelain')


def relative_repair(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../side')
    side = r.base / 'side'
    link = side / '.git'
    back = r.root / '.git/worktrees/side/gitdir'
    for args, relative in [(['--relative-paths', '../side'], True), (['../side'], False),
                           (['--relative-paths'], True), (['--no-relative-paths'], False)]:
        yield step('worktree', 'repair', *args)
        assert link.read_bytes().startswith(b'gitdir: ../') == relative
        assert back.read_bytes().startswith(b'../') == relative
        assert r.setup('-C', '../side', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
    r.setup('config', 'worktree.useRelativePaths', 'true')
    link.unlink()
    yield step('worktree', 'repair')
    assert link.read_bytes() == b'gitdir: ../repo/.git/worktrees/side\n'
    assert r.setup('-C', '../side', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')


def relative_move(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '--relative-paths', '../linkwt')
    (r.base / 'nested').mkdir()
    for mode, src, dest in [('false', 'linkwt', 'nested/absolute'),
                            ('true', 'nested/absolute', 'relative'),
                            ('true', 'relative', 'nested/again')]:
        r.setup('config', 'worktree.useRelativePaths', mode)
        yield step('worktree', 'move', '../' + src, '../' + dest)
        assert r.setup('-C', '../' + dest, 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        yield step('worktree', 'list', '--porcelain', '-z')


def relative_manage(r):
    seed(r)
    r.setup('config', 'worktree.useRelativePaths', 'true')
    r.setup('worktree', 'add', '-q', '--detach', '../linkwt')
    (r.base / 'linkwt').rename(r.base / 'moved')
    yield step('worktree', 'add', '-q', '--detach', '-f', '../linkwt')
    yield step('worktree', 'remove', '../linkwt')
    r.setup('worktree', 'add', '-q', '--detach', '../nested/other')
    (r.base / 'nested').rename(r.base / 'away')
    yield step('worktree', 'prune')
    yield step('worktree', 'list', '--porcelain')


def worktree_ranges(r):
    # Odd worker count and directory widths put both cuts inside a sibling run.
    r.setup('config', 'core.ignorecase', 'false')
    r.setup('config', 'checkout.workers', '3')
    names = [f'bucket/{i // 79:02}/{i:04}' for i in range(547)]
    # Overflow a checkout page inside one worker's range.
    def body(i):
        return bytes([i]) * (3 << 20) if i < 3 else f'{i}\n'.encode()

    for i, name in enumerate(names):
        r.write(name, body(i))
    r.setup('add', 'bucket')
    r.setup('commit', '-qm', 'ranges')
    r.setup('repack', '-ad')
    yield step('worktree', 'add', '-q', '--detach', '../side')
    for i, name in enumerate(names):
        assert (r.base / 'side' / name).read_bytes() == body(i)
    yield step('-C', '../side', 'status', '--porcelain')


def worktree_add(r):
    branches(r)
    yield step('worktree', 'add', '-q', '../linked')
    yield step('worktree', 'add', '-q', '--detach', '../other', 'topic')
    yield step('worktree', 'add', '-q', '../busy', 'topic')
    yield step('worktree', 'list', '--porcelain')
    r.cwd = r.base / 'linked'
    yield step('status', '--porcelain')


def worktrees(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked', '-b', 'busy')
    r.setup('worktree', 'add', '-q', '--detach', '../other')
    yield step('worktree', 'list', '--porcelain', '-z')
    yield step('switch', 'busy')
    yield step('worktree', 'lock', '--reason', '  a\nb  ', 'linked')
    yield step('worktree', 'list')
    yield step('worktree', 'list', '-v')
    yield step('worktree', 'list', '--porcelain', '-z')
    yield step('worktree', 'list', '--porcelain')
    yield step('worktree', 'lock', 'linked')
    yield step('worktree', 'unlock', '../linked')
    yield step('worktree', 'lock', 'linked')
    yield step('worktree', 'unlock', 'linked')
    r.cwd = r.base / 'linked'
    yield step('worktree', 'list', '--porcelain')
    yield step('switch', 'main')


def index_attribute_order(r, refresh, case):
    prefix = 'dir/' if case in ('nested', 'prior', 'outside') else ''
    attrs, item = prefix + '.gitattributes', prefix + 'one'
    first = '!' if case == 'outside' else prefix + '!first'
    r.write(attrs, b'one filter=view\n')
    r.write(item, b'one\n')
    stamp = 2000000000 if case == 'racy' else 1577880000
    os.utime(r.write(first, b'first\n'), (stamp,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.setup('config', 'filter.view.smudge', 'echo called >>.git/calls; tr a-z A-Z')
    r.write(attrs, b'one text eol=crlf\n')
    r.write(item, b'pending\n')
    if case in ('all', 'outside'):
        r.write(first, b'pending first\n')
    if case == 'missing':
        (r.root/attrs).unlink()
    if case == 'override':
        r.write('.git/info/attributes', b'one -filter\n')
    args = [item]
    data = b''
    if case in ('all', 'aged', 'racy', 'outside'):
        args = ['-a']
    elif case in ('early', 'late', 'prior'):
        args = [attrs, item] if case == 'early' else [item, attrs]
    elif case in ('stdin', 'nul'):
        args = ['--stdin']
        if case == 'nul':
            args.append('-z')
        sep = b'\0' if case == 'nul' else b'\n'
        data = item.encode() + sep + attrs.encode() + sep
    with ExitStack() as held:
        for name in (first, attrs, item):
            if (r.root/name).exists():
                held.enter_context((r.root/name).open('rb'))
        yield step('checkout-index', '-fu' if refresh else '-f', *args, data=data)
    incoming = case in ('early', 'aged', 'missing', 'outside')
    calls = r.root/'.git/calls'
    assert (r.root/item).read_bytes() == (b'ONE\n' if incoming else b'one\r\n')
    assert calls.read_bytes() == b'called\n' if incoming else not calls.exists()
    yield step('ls-files', '--stage', '-z')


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


cases = {'write-tree.df': write_conflicts, 'write-tree.cache': trees, 'read-tree.index': read_tree, 'read-tree.head': read_head,
         'checkout-index.files': checkout_index, 'checkout-index.attrs': index_attrs,
         **{f'checkout-index.rules-{mode}-{case}': partial(index_attribute_order, refresh=mode == 'refresh', case=case)
            for mode in ('plain', 'refresh')
            for case in ('only', 'early', 'late', 'all', 'racy', 'aged', 'missing', 'nested', 'prior', 'outside',
                         'override', 'stdin', 'nul')},
         'checkout-index.errors-raw': index_raw_diagnostics, 'checkout-index.errors-all': index_all_diagnostics,
         **{f'checkout-index.errors-{source}-{case}': lambda r, source=source, case=case: index_diagnostics(r, source, case)
            for source in ('argv', 'lf', 'nul')
            for case in ('reverse', 'mixed', 'repeat', 'refresh', 'quiet', 'existing', 'stage', 'ignore', 'subdir')},
         'checkout-index.stdin-quoted': index_stdin_quoted, 'checkout-index.stdin-literal': index_stdin_literal,
         'checkout-index.stdin-options': index_stdin_options, 'checkout-index.stdin-partial': index_stdin_partial,
         'checkout-index.stdin-records': index_stdin_records,
         'checkout-index.stdin-subdir': index_stdin_subdir, 'checkout-index.stdin-stage': index_stdin_stage,
         'checkout-index.options-paths': index_option_paths,
         **{'checkout-index.options-' + case: lambda r, case=case: index_option_order(r, case)
            for case in ('force', 'all', 'stdin', 'quiet', 'create', 'index', 'skip', 'output', 'stage', 'abbrev', 'strict')},
         **{'checkout-index.invalid-' + case: lambda r, args=args: index_invalid_option(r, args)
            for case, args in {'stage-temp': ('--stage=all', '--no-temp'), 'prefix': ('--prefix',),
                               'negated-stage': ('--no-stage',), 'value': ('--no-index=1',),
                               'ambiguous': ('--st',), 'short': ('-fx',)}.items()},
         'checkout-index.stdin-full': index_stdin_sparse(False), 'checkout-index.stdin-collapsed': index_stdin_sparse(True),
         'checkout-index.force-links': index_force_links, 'checkout-index.force-partial': index_force_partial,
         'restore.link-aliases': restore_link_aliases,
         'checkout-index.refresh': index_refresh, 'checkout-index.stage-cycle': index_stage_cycle,
         **{'checkout-index.stage-' + case: lambda r, case=case: index_stage_refresh(r, case)
            for case in ('base', 'all', 'stdin', 'repeat', 'prefix-digit', 'partial', 'blocked', 'missing', 'invalid')},
         'restore.paths': restore, 'restore.list-targets': restore_list_targets,
         **{f'restore.selection-{mode}-{case}': restore_selection(case, mode == 'patch')
            for mode in ('paths', 'patch')
            for case in ('source', 'attached', 'detached', 'both', 'repeat', 'work', 'index', 'enable', 'abbrev',
                         'abbrev-source', 'abbrev-clear', 'clear', 'clear-index', 'clear-both', 'replace', 'quiet',
                         'disable', 'disable-work', 'disable-index', 'negative-value', 'bad-value', 'empty-source',
                         'missing-value', 'literal') + (('list', 'list-index') if mode == 'paths' else
                                                       ('cluster', 'cluster-source', 'source-before'))},
         **{f'{cmd}.optional-list-{case}': lambda r, cmd=cmd, case=case: optional_paths(r, cmd, case)
            for cmd in ('restore', 'checkout', 'reset')
            for case in ('present', 'detached', 'explicit', 'previous', 'replace', 'negated', 'clear', 'nul',
                         'cancel-nul', 'subdir', 'stdin', 'dash', 'dangling', 'separator', 'flag', 'ambiguous',
                         'bad-nul', 'bad-negative', 'missing-value', 'no-source', 'conflict')},
         **{f'{cmd}.list-{case}': lambda r, cmd=cmd, run=run: run(r, cmd)
            for cmd in ('restore', 'checkout')
            for case, run in [('conflict', list_conflict), ('sparse', list_sparse), ('literal', list_literal_option)]},
         **{f'{cmd}.list-conflict-{case}-{suffix}':
            lambda r, cmd=cmd, flags=flags, bad=bad: list_conflict_order(r, cmd, flags, bad)
            for cmd, cases in LIST_CONFLICTS.items() for case, flags in cases.items()
            for bad, suffix in ((False, 'valid'), (True, 'malformed'))},
         **{f'checkout.list-implicit-{case}': pin_replaced(lambda r, case=case: implicit_list(r, case))
            for case in IMPLICIT_LISTS},
         **{f'{cmd}.list-source-{case}': pin_replaced(lambda r, cmd=cmd, case=case: list_source(r, cmd, case))
            for cmd in ('checkout', 'restore') for case in LIST_SOURCES},
         **{f'{cmd}.list-{case}': lambda r, cmd=cmd, case=case: path_file(r, cmd, case)
            for cmd in ('restore', 'checkout')
            for case in ('quoted', 'nul', 'subdir', 'magic', 'file', 'source', 'separator', 'repeat', 'unmatched')},
         **{f'{cmd}.list-error-{case}': lambda r, cmd=cmd, args=args: invalid_path_file(r, cmd, args)
            for cmd in ('restore', 'checkout')
            for case, args in {'missing': ('--pathspec-from-file',), 'nul': ('--pathspec-file-nul', '--', 'a'),
                               'explicit': ('--pathspec-from-file=absent', '--', 'a'),
                               'patch': ('-p', '--pathspec-from-file=absent')}.items()},
         'restore.list-error-empty': lambda r: invalid_path_file(r, 'restore', ['--pathspec-from-file=-']),
         'checkout.list-error-detach': lambda r: invalid_path_file(r, 'checkout', ['--pathspec-from-file=absent', '--detach']),
         'read-tree.undo': read_undo, 'restore.sides': restore_sides,
         'read-tree.multi': read_multi, 'read-tree.three': read_three,
         'read-tree.unborn-untracked': read_tree_unborn,
         'read-tree.pinned': read_pinned,
         'read-tree.recurse-config': lambda r: read_recursive(r, False),
         'read-tree.recurse-disable': lambda r: read_recursive(r, True),
         'read-tree.linked-one': lambda r: read_linked(r, ()),
         'read-tree.linked-two': lambda r: read_linked(r, ('HEAD',)),
         'read-tree.linked-three': lambda r: read_linked(r, ('--aggressive', 'HEAD', 'HEAD')),
         'read-tree.update-forward': read_update('forward'),
         'read-tree.update-conflict': read_update('conflict'),
         'read-tree.update-delete': read_update('delete'),
         'read-tree.update-dirty': read_update('dirty'),
         'read-tree.update-untracked': read_update('untracked'),
         'read-tree.update-sparse-two': read_update('sparse-two'),
         'read-tree.update-sparse-three': read_update('sparse-three'),
         'checkout.head': checkout_head, 'checkout.unborn': unborn,
         'checkout.orphan': orphan, 'switch.remote': remote,
         **{f'checkout.remote-selection-{case}': remote_selection(*params)
            for case, params in REMOTE_SELECTION.items()},
         **{f'checkout.remote-path-{case}': lambda r, case=case: remote_path(r, case)
            for case in ('explicit', 'disabled', 'cancel', 'quiet', 'resume', 'force')},
         **{f'checkout.force-path-{case}': lambda r, case=case: force_paths(r, case) for case in FORCE_PATHS},
         **{f'checkout.force-conflict-{case}': lambda r, case=case: force_conflict(r, case) for case in FORCE_CONFLICT},
         **{f'checkout.source-{cmd}-{case}': pin_replaced(lambda r, cmd=cmd, case=case: named_source(r, cmd, case))
            for cmd in ('checkout', 'restore', 'patch', 'checkout-patch') for case in SOURCE_NAMES},
         **{f'{cmd}.previous-{case}': pin_replaced(lambda r, cmd=cmd, case=case: previous_branch(r, cmd, case))
            for cmd in ('checkout', 'switch') for case in PREVIOUS},
         **{f'checkout.prior-path-{case}-{mode}': pin_replaced(lambda r, case=case, mode=mode: previous_paths(r, case, mode))
            for case in ('incomplete', 'collision', 'deleted') for mode in PREVIOUS_PATHS},
         **{f'switch.target-{case}': lambda r, case=case: switch_target(r, case) for case in SWITCH_TARGETS},
         **{f'{cmd}.detach-target-{case}': lambda r, cmd=cmd, case=case: detach_target(r, cmd, case)
            for cmd in ('switch', 'checkout') for case in DETACH_TARGETS},
         **{f'{cmd}.letter-branch-{name}': lambda r, cmd=cmd, name=name: single_letter_branch(r, cmd, name)
            for cmd in ('checkout', 'switch') for name in ('f', 'd')},
         'checkout.locked-tracking': checkout_locked_tracking, 'checkout.base': checkout_base,
         'checkout.names': checkout_names,
         'checkout.advice': checkout_advice,
         'restore.incompatible': restore_incompatible,
         'restore.recreate': restore_recreate,
         **{f'{cmd}.patch-conflict-{case}': patch_conflict(cmd, case, flags, accept)
            for cmd, extra in PATCH_CONFLICT_EXTRA.items()
            for case, (flags, accept) in (PATCH_CONFLICT | extra).items()},
         **{f'{command.split()[0]}.patch-conflict-{action}-{kind}-{case}': partial(
                patch_resolution_structure, command=command, kind=kind, create=action == 'create', case=case)
            for command, kind in TREE_CONFLICTS.items() if not kind.startswith('index')
            for action in ('create', 'remove')
            for case in ('take', 'skip', 'exec', 'empty', 'binary', 'short', 'wide', 'crlf', 'decline')
            if case != 'decline' or action == 'remove' and kind.startswith('both')},
         **{f'{command.split()[0]}.patch-conflict-mode-{kind}-{case}': partial(
                patch_resolution_mode, command=command, case=case)
            for command, kind in TREE_CONFLICTS.items() if not kind.startswith('index')
            for case in ('mode', 'mixed', 'text', 'chmod', 'down', 'reject', 'binary', 'short', 'wide', 'crlf', 'smudge',
                         'decline', 'binary-decline') if kind.startswith('both') or not case.endswith('decline')},
         **{f'{command.split()[0]}.patch-resolution-{kind}-{case}': partial(
                patch_tree_conflict, command=command, kind=kind, case=case)
            for command, kind in TREE_CONFLICTS.items()
            for case in ('only', 'outside', 'missing', 'first', 'second', 'quit', 'both', 'same')},
         **{f'{cmd}.patch-unmerged-{case}': lambda r, cmd=cmd, case=case: patch_unmerged(r, cmd, case)
            for cmd in ('checkout', 'restore')
            for case in ('only', 'mixed', 'outside', 'clean', 'decline') + (('manual',) if cmd == 'checkout' else ())},
         **{f'{cmd}.branch-tracking-{case}': branch_tracking(cmd, case, flags)
            for cmd in ('switch', 'checkout') for case, flags in BRANCH_TRACKING.items()},
         **{f'checkout.creation-orphan-edits-{case}': checkout_orphan_edits(flags, branch)
            for case, flags, branch in [('full', '--orphan=born', 'born'), ('short', '--or born', 'born'),
                                        ('quiet', '-q --orp born', 'born'), ('explicit', '--or born HEAD', 'born'),
                                        ('last', '--or born --orphan second', 'second'),
                                        ('again', '--or born --no-or --or again', 'again')]},
         **{f'{cmd}.creation-{case}': branch_cluster(cmd, *params)
            for cmd in ('checkout', 'switch') for case, params in creation_options(cmd).items()},
         **{f'{cmd}.branch-cluster-{case}': branch_cluster(cmd, *params)
            for cmd in ('switch', 'checkout') for case, params in branch_options(cmd).items()},
         **{f'{cmd}.branch-toggle-{case}': lambda r, cmd=cmd, case=case: branch_toggle(r, cmd, case)
            for cmd in ('switch', 'checkout')
            for case in ('cancel', 'resume', 'attach', 'detach') + (('discard',) if cmd == 'switch' else ())},
         **{f'{cmd}.conflict-options-{case}': lambda r, cmd=cmd, case=case: conflict_options(r, cmd, case)
            for cmd in ('restore', 'checkout')
            for case in ('last', 'repeat', 'cluster', 'reverse', 'quiet', 'implicit', 'merge', 'resume', 'detached',
                         'override', 'cancel', 'cancel-style', 'explicit', 'side', 'incompatible', 'style-side',
                         'abbr-side', 'abbr-theirs', 'abbr-merge', 'abbr-style', 'abbr-resume', 'abbr-cancel',
                         'abbr-clear', 'abbr-incompatible', 'abbr-style-side', 'abbr-patch-value', 'abbr-dash-value',
                         'abbr-invalid', 'abbr-empty', 'abbr-extra', 'abbr-neg-value', 'abbr-side-value', 'abbr-late') +
                        (('abbr-ignore-side', 'abbr-cancel-ignore', 'abbr-t',
                          'ignore-side', 'ignore-quiet', 'cancel-ignore', 'work', 'work-merge', 'staged',
                          'staged-merge', 'tree', 'tree-merge') if cmd == 'restore' else ())},
         **{f'{cmd}.merge-options-{case}': lambda r, cmd=cmd, case=case: branch_merge_options(r, cmd, case)
            for cmd in ('checkout', 'switch') for case in ('resume', 'override', 'cancel', 'clear',
                                                           'abbr-resume', 'abbr-override', 'abbr-cancel', 'abbr-clear')},
         'restore.resolution-links': restore_resolution_links,
         'checkout.resolution-driver': checkout_resolution_driver,
         'restore.mixed-links': restore_mixed_links,
         'restore.incomplete': restore_incomplete,
         'restore.smudge-conflict': restore_smudge,
         'restore.ignore': restore_ignore,
         'checkout.track-paths': checkout_track_paths,
         'checkout.local-upstream': checkout_local_upstream,
         'restore.empty-intent': restore_empty_intent, 'ls-files.invocation-prefix': ls_invocation_prefix,
         'add.parent-worktree': add_parent_worktree, 'checkout.ignored-directory': checkout_ignored_directory,
         'read-tree.empty-file': read_empty_file, 'index.path-limit': index_path_limit,
         'checkout.null-head': checkout_null_head, 'switch.operation-refs': switch_operation_refs,
         'checkout.autostash': checkout_autostash, 'checkout.pick-lock': checkout_pick_lock,
         'checkout.autostash-interrupt': lambda r: checkout_autostash(r, True),
         'checkout.recreate': checkout_recreate, 'checkout.incomplete': checkout_incomplete,
         'checkout.other-worktree': checkout_other_worktree, 'worktree.expire': worktree_expire,
         **{f'{command.split()[0]}.path-output-{kind}-{driver}': partial(path_filter_outputs, command=command, driver=driver)
            for kind, command in [('index', 'checkout'), ('source', 'checkout HEAD'), ('quiet', 'checkout -q HEAD'),
                                  ('paths', 'checkout HEAD --'), ('work', 'restore --'), ('both', 'restore -SWs HEAD --')]
            for driver in ('smudge', 'delay')},
         **{f'{command.split()[0]}.path-attributes-{layer}': partial(path_attribute_change, command=command, layer=layer)
            for command in ('checkout --no-overlay HEAD', 'restore -SW')
            for layer in ('root', 'nested', 'remove', 'driver', 'prior', 'outside', 'aged', 'racy')},
         **{f'{command.split()[0]}.displaced-attributes-{case}': partial(displaced_attributes, command=command, case=case)
            for command in ('checkout --no-overlay HEAD', 'restore -s HEAD')
            for case in ('remove', 'replace', 'nested', 'absent', 'linked')},
         **{f'{command.split()[0]}.output-shape-{shape}': partial(path_output_shapes, command=command, shape=shape)
            for command in ('checkout --no-overlay HEAD', 'restore -SW')
            for shape in ('module', 'file', 'directory', 'link')},
         'checkout.partial': checkout_partial,
         **{f'{command.split()[0]}.omitted-{kind}-{shape}': partial(omitted_checkout, command=command,
                                                                    missing=shape == 'missing')
            for kind, command in (('count', 'checkout'), ('explicit', 'checkout --'),
                                  ('index', 'restore --'), ('source', 'restore -s HEAD --'))
            for shape in ('missing', 'edited')},
         'restore.missing-side': restore_missing_side, 'restore.replaced-blob': restore_replaced_blob,
         'add.missing-conflict': add_missing_conflict, 'reset.missing-literal': reset_missing_literal,
         'reset.inside-git': reset_inside_git, 'checkout.cancel-pick': checkout_cancel_pick,
         'checkout.implicit-paths': checkout_implicit_paths,
         'commit.resolved-preview': resolved_merge_preview, 'update-index.refresh-gitlink': refresh_gitlink,
         'rm.materialized-sparse': rm_materialized_sparse, 'add.many-files-index': many_files_index,
         'checkout.tag': checkout_tag, 'update-ref.no-log': no_create_log, 'restore.monitor': monitor,
         'restore.monitor-delta': restore_monitor_delta,
         'checkout.special': checkout_special, 'checkout.unmerged': checkout_unmerged,
         'checkout.unresolved': checkout_unresolved,
         'switch.merging': switch_merging,
         'reset.copied-stat': reset_copied_stat,
         'reset.directory-obstruction': reset_directory_obstruction,
         'reset.displaced-aliases': reset_displaced_aliases,
         'reset.summary': reset_summary,
         'reset.keep-staged': reset_keep_staged,
         'clean.refusals': clean_refusals,
         'stash.empty-index': stash_empty_index,
         'checkout.paths': checkout_paths, 'checkout.post': post_checkout,
         'switch.mixed-clients': mixed_clients,
         'stash.staged': stash_staged, 'stash.staged-paths': stash_staged_paths, 'stash.paths': stash_paths, 'stash.multiple': stash_multiple,
         'stash.branch': stash_branch, 'stash.status': stash_status,
         'stash.untracked-batch': stash_untracked_batch,
         'stash.tracked-batch': stash_tracked_batch,
         'stash.during-rebase-apply': lambda r: stash_during_rebase(r, '--apply'),
         'stash.during-rebase-merge': lambda r: stash_during_rebase(r, '--merge'),
         'checkout.dirty': checkout_dirty, 'checkout-index.blocker': checkout_blocker,
         'checkout-index.displaced-tree': index_displaced_tree,
         'checkout.overlay-shape': checkout_overlay_shape,
         **{f'restore.overlay-{case}': overlay_paths(case)
            for case in ('work', 'index', 'both', 'implicit', 'explicit', 'cached', 'retain', 'remove', 'remove-path',
                         'missing', 'missing-index', 'missing-path', 'file', 'checkout-file')},
         'restore.overlay-list-errors': lambda r: overlay_list_errors(r, 'restore'),
         'checkout.overlay-list-errors': lambda r: overlay_list_errors(r, 'checkout'),
         'restore.overlay-patch': lambda r: overlay_patch(r, 'restore'),
         'checkout.overlay-patch': lambda r: overlay_patch(r, 'checkout'),
         'restore.overlay-patch-stats': overlay_patch_stats,
         'restore.overlay-ours': lambda r: overlay_side(r, '--ours'),
         'restore.overlay-theirs': lambda r: overlay_side(r, '--theirs'),
         'restore.hardlinks': restore_hardlinks,
         'restore.patch-hardlinks': lambda r: patch_hardlinks(r, 'restore'),
         'checkout.patch-hardlinks': lambda r: patch_hardlinks(r, 'checkout'),
         'checkout.patch': lambda r: patch_hunks(r, 'checkout'),
         'checkout.patch-sources': patch_sources, 'checkout.patch-empty': patch_empty,
         **{f'{cmd}.patch-options-{case}': patch_options(cmd, case)
            for cmd in ('checkout', 'restore')
            for case in ('late', 'context', 'before', 'cluster', 'source', 'source-after', 'default', 'literal',
                         'overlay', 'bad-option', 'negative')},
         'checkout.patch-options-multiple': patch_options('checkout', 'multiple'),
         'checkout.patch-options-previous': patch_previous,
         **{f'checkout.patch-editor-{dest}-{case}': patch_editor(dest, case)
            for dest in PATCH_DESTINATIONS for case in ('valid', 'invalid', 'retry', 'empty', 'body', 'same')},
         **{f'checkout.patch-editor-{dest}-{case}': patch_editor(dest, case)
            for dest in ('restore', 'reset', 'both', 'tree') for case in ('second', 'rollback', 'fix', 'warn', 'error')},
         **{f'checkout.patch-editor-{dest}-manual': patch_editor(dest, 'manual') for dest in ('work', 'reset', 'both')},
         **{f'checkout.patch-editor-{dest}-tail': patch_editor(dest, 'tail') for dest in ('restore', 'reset', 'source')},
         **{f'checkout.patch-policy-{dest}-{case}': patch_policy(dest, case)
            for dest in PATCH_DESTINATIONS
            for case in ('fix', 'error', 'many', 'mixed')},
         **{f'checkout.patch-policy-{dest}-{case}': patch_policy(dest, case)
            for dest in ('source', 'index', 'tree') for case in ('blank', 'blank-error')},
         **{f'checkout.patch-policy-{dest}-{case}': patch_policy(dest, case)
            for dest in ('restore', 'reset', 'both')
            for case in ('attribute', 'strip', 'limited', 'partial', 'display', 'nowarn')},
         **{f'checkout.patch-policy-{dest}-{case}': patch_policy(dest, case)
            for dest in ('restore', 'reset', 'both', 'source') for case in ('same', 'crlf', 'crlf-error')},
         **{f'checkout.patch-policy-{dest}-decline': patch_policy(dest, 'decline') for dest in ('both', 'combined')},
         **{f'checkout.patch-policy-{dest}-manual': patch_policy(dest, 'manual') for dest in ('work', 'reset', 'both')},
         'restore.patch-whitespace-style': lambda r: patch_style_switch(r, False),
         'restore.patch-whitespace-filter': lambda r: patch_style_switch(r, True),
         **{f'checkout.patch-whitespace-{case}': (lambda r, case=case: patch_whitespace(r, case))
            for case in ('stage', 'forward', 'both', 'attribute', 'ignore')},
         **{f'{cmd}.patch-paint-{case}': painted_patch(cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('quoted', 'high', 'raw', 'controls', 'delete', 'source', 'prompt', 'diff', 'whitespace')},
         **{f'{cmd}.patch-skipped-{case}': patch_skipped_display(cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('first', 'last', 'quoted', 'only', 'clean', 'off', 'short', 'long', 'quit', 'reverse')
            + (('manual',) if cmd != 'restore' else ())
            + (('custom', 'decline') if cmd != 'reset' else ())
            + (('index-conflict', 'index-only', 'index-mixed') if cmd != 'checkout' else ())},
         **{f'{cmd}.patch-display-{case}': patch_display_filter(cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('replace', 'off', 'short', 'long', 'failed', 'quit')},
         **{f'{cmd}.patch-display-manual': patch_display_filter(cmd, 'manual') for cmd in ('checkout', 'reset')},
         **{f'{cmd}.patch-names-{case}': patch_names(cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('space', 'quoted', 'controls', 'high', 'raw', 'prefix', 'delete', 'source')},
         **{f'{cmd}.patch-names-manual': patch_names(cmd, 'manual') for cmd in ('checkout', 'reset')},
         **{f'{cmd}.patch-names-{case}': (lambda r, cmd=cmd, case=case: patch_named_addition(r, cmd, case == 'empty'))
            for cmd in ('checkout', 'restore', 'reset') for case in ('empty', 'addition')},
         **{f'{cmd}.patch-split-mode-{direction}-{case}': split_patch_mode(cmd, direction == 'down', case)
            for cmd in ('checkout', 'restore') for direction in ('up', 'down')
            for case in ('pending', 'binary', 'both', 'quoted', 'skip', 'mode', 'text', 'all',
                         'fallback', 'decline', 'retry-text', 'retry-mode')},
         **{f'{args[0]}.patch-binary-mode-{route}-{case}': binary_mode_patch(route, case)
            for route, args in PATCH_MODES.items()
            for case in ('full', 'short', 'quoted', 'attribute', 'skip', 'down', 'filter', 'short-filter', 'broken',
                         'fallback', 'decline', 'mode', 'mismatch')
            if route in ('both', 'apply') or case not in ('fallback', 'decline', 'mode', 'mismatch')},
         **{f'{cmd}.patch-filter-range-{case}': filtered_patch_range(cmd, case)
            for cmd in ('checkout', 'restore', 'reset') for case in ('delete', 'opaque', 'rewrite')},
         **{f'{args[0]}.patch-filter-mode-{route}-{case}': filtered_patch_mode(route, case)
            for route, args in PATCH_MODES.items()
            for case in ('number', 'text', 'twice', 'quit', 'off', 'spoof', 'short', 'long', 'range', 'replace', 'manual')
            if case != 'manual' or route in ('work', 'index')},
         **{f'{args[0]}.patch-mode-{route}-{case}': patch_mode(route, case)
            for route, args in PATCH_MODES.items()
            for case in ('up', 'down', 'binary', 'empty', 'reject', 'mode', 'text', 'all', 'skip', 'filter')},
         **{f'{PATCH_MODES[route][0]}.patch-refresh-{route}-{rule}-{location}':
            patch_text_refresh(route, rule, location == 'nested')
            for route in ('work', 'apply') for rule in ('lf', 'crlf', 'wide', 'ident', 'raw-lf', 'raw-crlf')
            for location in ('present', 'nested')},
         **{f'{PATCH_MODES[route][0]}.patch-inactive-{route}-{driver}-{case}': inactive_patch_filter(route, driver, case)
            for route in ('work', 'apply') for driver in ('unset', 'empty', 'clean', 'optional', 'smudge', 'wide')
            for case in ('mode', 'mixed', 'binary', 'plain', 'restore' if route == 'work' else 'remove')},
         **{f'{PATCH_MODES[route][0]}.patch-converted-mode-{route}-{conversion}-{case}': converted_mode(route, conversion, case)
            for route in ('work', 'apply') for conversion in ('crlf', 'lf', 'wide', 'latin', 'ident')
            for case in ('mode', 'mixed', 'binary', 'keep', 'text', 'fallback')
            if route == 'apply' or case != 'fallback'},
         **{f'{PATCH_MODES[route][0]}.patch-smudge-mode-{route}-{conversion}-{case}': converted_mode(route, conversion, case)
            for route in ('work', 'apply') for conversion in ('copy', 'smudge', 'smudge-crlf', 'copy-wide')
            for case in ('mode', 'mixed', 'binary', 'keep', 'text', 'fallback', 'decline', 'skip', 'short')
            if route == 'apply' or case not in ('fallback', 'decline')},
         **{f'{cmd}.patch-converted-binary-{conversion}-{case}': converted_binary(cmd, conversion, case)
            for cmd in ('checkout', 'restore')
            for conversion in ('crlf', 'ident', 'latin', 'wide', 'smudge', 'copy', 'smudge-crlf', 'copy-wide')
            for case in ('same', 'staged', 'missing', 'add', 'dirty', 'decline', 'short')
            + (('work', 'keep') if cmd == 'restore' else ())},
         **{f'{cmd}.patch-combined-binary-{kind}-{case}': combined_binary(cmd, kind, case)
            for cmd in ('checkout', 'restore') for kind in ('same', 'missing', 'staged', 'add', 'dirty', 'intent')
            for case in ('short', 'short-no', 'full', 'skip', 'filter')
            + (('no', 'quote') if kind not in ('missing', 'add') else ('quit',))},
         **{f'{cmd}.patch-structure-{direction}-{case}': binary_structure(cmd, direction, case)
            for cmd, direction in [('checkout', 'work'), ('restore', 'work'), ('restore', 'work-head'),
                                   ('restore', 'work-forward'), ('reset', 'index'), ('restore', 'index'),
                                   ('reset', 'index-forward'), ('restore', 'index-forward')]
            for case in ('short', 'full', 'reject', 'quote', 'attr', 'filter')
            + (('manual',) if cmd != 'restore' else ())
            + (('add', 'add-full', 'add-filter') if direction != 'work' else ())},
         **{f'{cmd}.patch-structure-intent-{case}': binary_structure(cmd, 'intent', case)
            for cmd in ('checkout', 'restore') for case in ('add', 'add-full', 'add-filter')},
         **{f'{cmd}.patch-binary-{case}': binary_patch(cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('only', 'old', 'new', 'attribute', 'driver', 'macro', 'indexed', 'both')},
         **{f'{cmd}.patch-binary-{case}': binary_patch(cmd, case)
            for cmd in ('checkout', 'reset') for case in ('manual-single', 'manual-skip')},
         **{f'{cmd}.manual-{case}': manual_patch(cmd, case)
            for cmd in ('checkout', 'reset')
            for case in ('revisit', 'wrap', 'retract', 'eof', 'quit', 'single', 'help', 'before', 'late',
                         'cancel', 'enable', 'literal')},
         'checkout.manual-hunks': pin_replaced(lambda r: manual_hunks(r, 'checkout')),
         'reset.manual-hunks': pin_replaced(lambda r: manual_hunks(r, 'reset')),
         'checkout.manual-source-help': lambda r: manual_source_help(r, 'checkout'),
         'reset.manual-source-help': lambda r: manual_source_help(r, 'reset'),
         **{f'{cmd}.patch-split-stage': patch_fallback(cmd, 'second', 'split') for cmd in ('checkout', 'restore')},
         **{f'{cmd}.patch-fallback-{kind}-{decision}': patch_fallback(cmd, kind, decision)
            for cmd in ('checkout', 'restore') for kind in ('intent', 'empty', 'tracked', 'second')
            for decision in ('yes', 'no', 'eof', 'forward-yes', 'forward-no')},
         **{f'checkout.patch-fallback-{kind}-manual-{choice}': patch_fallback('checkout', kind, 'manual-' + choice)
            for kind in ('intent', 'second') for choice in ('yes', 'no')},
         **{f'checkout.patch-intent-{dest}-{case}': patch_intent(dest, case)
            for dest in ('work', 'restore', 'reset', 'staged', 'both', 'combined')
            for case in ('exec', 'decline', 'missing', 'outside', 'mixed')},
         **{f'checkout.patch-intent-{dest}-text': patch_intent(dest, 'text')
            for dest in ('work', 'restore', 'reset', 'staged')},
         **{f'checkout.patch-intent-{dest}-manual': patch_intent(dest, 'manual')
            for dest in ('work', 'reset', 'both')},
         **{f'{cmd}.patch-zero-{case}': empty_change(cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('add', 'delete', 'exec', 'intent', 'keep', 'skip', 'quit', 'source-delete', 'source-add')},
         **{f'{cmd}.patch-zero-manual-{case}': empty_change(cmd, 'manual-' + case)
            for cmd in ('checkout', 'reset') for case in ('add', 'delete', 'keep', 'skip', 'source-delete')},
         'checkout.manual-empty': lambda r: manual_empty(r, 'checkout'),
         'reset.manual-empty': lambda r: manual_empty(r, 'reset'),
         **{f'restore.patch-options-{case}': patch_options('restore', case)
            for case in ('mixed', 'stage', 'cluster-stage', 'attached', 'both')},
         'checkout.patch-parent': lambda r: patch_missing_parent(r, 'checkout'),
         'restore.patch-parent': lambda r: patch_missing_parent(r, 'restore'),
         'restore.missing-rules': lambda r: restore_missing_rules(r, False),
         'restore.patch-missing-rules': lambda r: restore_missing_rules(r, True),
         'checkout.patch-invalid': patch_invalid, 'checkout.merge-style': lambda r: local_merge(r, True, True),
         'stash.legacy': stash_legacy, 'stash.labels': stash_labels, 'clean.root': clean_root,
         'stash.patch-scope': stash_patch_scope, 'stash.intent': stash_intent,
         'worktree.move-links': worktree_move_links, 'ls-files.monitor-flags': monitor_flags,
         'worktree.move-private': worktree_move_private,
         'worktree.linked-modules': linked_modules,
         'submodule.move-link': module_move,
         'submodule.duplicate-link': module_duplicate,
         'submodule.add-rejections': module_add_rejections,
         'submodule.add-values': module_add_values,
         'submodule.add-helper-arguments': module_add_helper_arguments,
         'submodule.add-helper-policy': module_add_helper_policy,
         'submodule.add-progress': module_add_progress,
         'submodule.add-collisions': module_add_collisions,
         'submodule.add-inferred': module_add_inferred,
         'submodule.add-paths': module_add_paths,
         'submodule.add-ignored': module_add_ignored,
         'submodule.name-conflict': module_name_conflict,
         'submodule.reconfigure': module_reconfigure,
         'submodule.active-add': module_active_add,
         'submodule.registration': module_registration,
         'submodule.child-paths': module_child_paths,
         'submodule.add-transport': module_add_transport,
         'submodule.linked-add': module_linked_add,
         'submodule.index-pin': module_index_pin,
         'submodule.inherited-clone': module_inherited_clone,
         'submodule.dirty-switch': module_dirty_switch,
         'submodule.selected-clone': module_selected_clone,
         'submodule.destination': module_destination,
         'submodule.named-reuse': module_named_reuse,
         'submodule.untracked-mapping': module_untracked_mapping,
         'submodule.deinit-embedded': module_deinit_embedded,
         'submodule.foreach-rejections': module_foreach_rejections,
         'submodule.foreach-arguments': module_foreach_arguments,
         'submodule.foreach-shell': module_foreach_shell,
         'submodule.foreach-recursive': module_foreach_recursive,
         'submodule.foreach-siblings': module_foreach_siblings,
         'submodule.foreach-layout': module_foreach_layout,
         'submodule.deinit-empty': module_deinit_empty,
         'submodule.deinit-batch': module_deinit_batch,
         'submodule.status-index-flags': module_status_index_flags,
         'submodule.status-unborn': module_status_unborn,
         'submodule.status-missing-pin': module_status_missing_pin,
         'submodule.status-replacement': module_status_replacement,
         'submodule.status-helper': module_status_helper,
         'submodule.status-recursive': module_status_recursive,
         'submodule.summary-limits': module_summary_limits,
         'submodule.summary-operands': module_summary_operands,
         'submodule.summary-unborn': module_summary_unborn,
         'submodule.summary-encoding': module_summary_encoding,
         'submodule.summary-tips': module_summary_tips,
         'submodule.summary-index-flags': module_summary_index_flags,
         'submodule.summary-clean': module_summary_clean,
         'submodule.summary-helper': module_summary_helper,
         'submodule.summary-conflicts': module_summary_conflicts,
         'submodule.summary-replacement': module_summary_replacement,
         'submodule.summary-subdirectory': module_summary_subdirectory,
         'submodule.deinit-operands': module_deinit_operands,
         'submodule.helper-usage': module_helper_usage,
         'submodule.helper-force': module_helper_force,
         'submodule.helper-init': module_helper_init,
         'submodule.init-batch': lambda r: module_init_batch(r, False),
         'submodule.init-batch-helper': lambda r: module_init_batch(r, True),
         'submodule.helper-sync': module_helper_sync,
         'submodule.sync-edits': module_sync_edits,
         'submodule.helper-abbreviations': module_helper_abbreviations,
         'submodule.foreach-label': module_foreach_label,
         'submodule.deinit-helper': module_deinit_helper,
         'submodule.path-operands': module_path_operands,
         'submodule.edit-operands': module_edit_operands,
         'submodule.edit-helper': module_edit_helper,
         'submodule.edit-prefix': module_edit_prefix,
         'submodule.helper-separators': module_helper_separators,
         'submodule.deinit-dirty': module_deinit_dirty,
         'submodule.absorb-linked': module_absorb_linked,
         'submodule.new-layout': module_new_layout,
         'submodule.configured-reader': module_configured,
         'submodule.reference-levels': module_reference,
         'submodule.update-reference': module_update_reference,
         'submodule.single-reference': module_single_reference,
         'submodule.prefix-reference': module_prefix_reference,
         'submodule.nested-single-reference': module_nested_single_reference,
         'submodule.relative-pools': module_relative_pools,
         'submodule.sibling-pools': module_sibling_pools,
         'submodule.incoming-pool': module_incoming_pool,
         'submodule.borrowed-pin': module_borrowed_pin,
         'submodule.add-reference': module_add_reference,
         'submodule.push-embedded': module_push_embedded,
         'submodule.push-names': module_push_names,
         'submodule.recursive-names': module_recursive_names,
         'submodule.nested-init': module_nested_init,
         'submodule.sibling-init': module_sibling_init,
         'submodule.sibling-shallow': module_sibling_shallow,
         'submodule.nested-command': module_nested_command,
         'submodule.recursive-obstruction': module_recursive_obstruction,
         'submodule.recursive-ancestors': module_recursive_ancestors,
         'submodule.fetch-reshape': module_fetch_reshape,
         **{'submodule.ignored-batch-' + mode: lambda r, m=mode: module_ignored_batch(r, m)
            for mode in ('local', 'helper', 'cached', 'recursive')},
         **{'submodule.force-batch-' + mode: lambda r, m=mode: module_force_batch(r, m)
            for mode in ('local', 'helper', 'cached', 'fetch', 'reshape')},
         **{'submodule.recursive-force-' + mode: lambda r, m=mode: module_recursive_force(r, m)
            for mode in ('current', 'moving', 'leaf', 'staged', 'helper')},
         **{'submodule.recursive-force-fetch-' + mode: lambda r, m=mode: module_recursive_fetch(r, m, True)
            for mode in ('pinned', 'remote', 'moving', 'siblings', 'helper')},
         **{'submodule.recursive-force-cached-' + mode: lambda r, m=mode: module_cached_remote(r, m, True)
            for mode in ('default', 'manifest', 'override', 'inherit')},
         **{'submodule.recursive-fetch-' + mode: lambda r, m=mode: module_recursive_fetch(r, m)
            for mode in ('pinned', 'remote', 'moving', 'stable', 'siblings', 'helper')},
         **{'submodule.cached-remote-' + mode: lambda r, m=mode: module_cached_remote(r, m)
            for mode in ('default', 'manifest', 'override', 'inherit', 'helper', 'blocked')},
         **{'submodule.incoming-chain-' + mode: lambda r, m=mode: module_incoming_chain(r, m)
            for mode in ('moving', 'stable', 'twins', 'mixed', 'staged', 'helper', 'deep', 'known')},
         'submodule.recursive-chain': module_recursive_chain,
         'submodule.recursive-chain-parent': lambda r: module_recursive_chain(r, 1),
         'submodule.recursive-chain-stable': lambda r: module_recursive_chain(r, stable=True),
         'submodule.recursive-chain-stable-blocked': lambda r: module_recursive_chain(r, 2, stable=True),
         'submodule.recursive-chain-leaf': lambda r: module_recursive_chain(r, 2),
         'submodule.recursive-chain-prefix': lambda r: module_recursive_chain(r, helper=True),
         **{'submodule.incoming-groups-' + mode.split('/')[-1]: lambda r, m=mode: module_incoming_groups(r, m)
            for mode in ('both', 'helper', 'staged', 'pools', 'detach', 'a/left', 'z/right')},
         'submodule.recursive-groups': lambda r: module_recursive_groups(r, ('a/left', 'z/right'), ()),
         'submodule.recursive-stable': lambda r: module_recursive_groups(r, (), ()),
         'submodule.recursive-registered': lambda r: module_recursive_groups(r, ('a/left', 'z/right'), (), True),
         'submodule.recursive-both-blocked': lambda r: module_recursive_groups(r, ('a/left',), ('a/left', 'z/right')),
         'submodule.recursive-left-blocked': lambda r: module_recursive_groups(r, ('a/left',), ('a/left',)),
         'submodule.recursive-right-blocked': lambda r: module_recursive_groups(r, ('z/right',), ('z/right',)),
         'submodule.recursive-prefix-obstruction': module_recursive_prefix_obstruction,
         'submodule.recursive-hook': module_recursive_hook,
         'submodule.missing-reference': module_missing_reference,
         'submodule.relocated-child': module_relocated,
         'submodule.add-checkout': module_add_checkout,
         'submodule.hook-index-split': lambda r: module_hook_index(r, True),
         'submodule.hook-index-skip': lambda r: module_hook_index(r, False),
         'submodule.forced-readd': module_readd,
         'submodule.retained-command': module_retained_command,
         'submodule.readd-pool': module_readd_pool,
         'submodule.retained-pool': module_retained_pool,
         'submodule.retained-borrow': module_retained_borrow,
         'submodule.retained-fetch': module_retained_fetch,
         'submodule.storage': module_storage,
         'submodule.filter-only': module_filter_only,
         'submodule.recommended-clone': module_recommended_clone,
         'submodule.recommended-update': module_recommended_update,
         'submodule.recommended-pin': module_recommended_pin,
         'submodule.shallow-child': module_shallow,
         'submodule.recursive-depth': module_recursive_depth,
         'submodule.current-depth': module_current_depth,
         'submodule.update-branch': module_update_branch,
         'submodule.single-pin': module_single_pin,
         'submodule.shallow-pin': module_shallow_pin,
         'submodule.update-rejections': module_update_rejections,
         'submodule.helper-rejections': module_helper_rejections,
         'submodule.helper-options': module_helper_options,
         'submodule.helper-clone-options': module_helper_clone_options,
         'submodule.clone-arguments': module_clone_arguments,
         'submodule.clone-policy': module_clone_policy,
         'submodule.clone-progress': module_clone_progress,
         'submodule.helper-filters': module_helper_filters,
         'submodule.remote-clone': module_remote_clone,
         'submodule.require-init': module_require_init,
         'submodule.require-clone': module_require_clone,
         'submodule.update-prefix': module_update_prefix,
         'submodule.recursive-prefix': module_recursive_prefix,
         'submodule.populated-checkout': module_populated_checkout,
         'submodule.embedded-checkout': module_embedded_checkout,
         'submodule.update-modes': module_update_modes,
         'submodule.update-values': module_update_values,
         'submodule.update-verbosity': module_update_verbosity,
         'submodule.update-merge': lambda r: module_update_strategy(r, 'merge'),
         'submodule.update-rebase': lambda r: module_update_strategy(r, 'rebase'),
         'submodule.update-command': module_update_command,
         'submodule.branch-plan': module_branch,
         'submodule.branch-tracking': module_tracking,
         'submodule.path-errors': module_path_errors,
         'submodule.unmerged-update': module_unmerged,
         'submodule.url-alias': lambda r: module_alias(r, 'local://'),
         'submodule.remote-alias': lambda r: module_alias(r, 'local:'),
         'worktree.columns': worktree_columns,
         'worktree.registration-name': worktree_registration,
         'commit.comment-advice': comment_advice,
         'submodule.unknown-paths': unknown_module,
         'submodule.normalized-path': normalized_module,
         'submodule.contains': module_contains,
         'commit.verify-order': commit_verify,
         'commit.home-program': commit_program,
         'stash.exchange': stash_exchange, 'reset.patch-source': reset_patch_source,
         **{f'reset.stash-filter-{route}': partial(stash_reset_filters, route=route)
            for route in ('plain', 'clean', 'keep', 'staged', 'include')},
         **{f'{cmd}.patch-list-{case}': lambda r, cmd=cmd, case=case: patch_list_options(r, cmd, case)
            for cmd in ('checkout', 'restore', 'reset')
            for case in ('missing', 'detached', 'clear', 'empty', 'negated', 'nul', 'late', 'context', 'cluster',
                         'flag-value', 'separator-value', 'literal', 'literal-separator', 'literal-flag', 'previous',
                         'retained', 'stdin', 'active', 'orphan-nul') + {
                             'checkout': ('tree',), 'restore': ('staged', 'both', 'source'),
                             'reset': ('quiet', 'intent', 'tree')}[cmd]},
         'reset.patch-options-ambiguous': reset_patch_ambiguous,
         **{f'reset.patch-options-{case}': reset_patch_options(case)
            for case in ('late', 'between', 'repeat', 'context', 'before', 'cluster', 'quiet', 'intent', 'controls',
                         'default', 'source', 'at', 'source-after', 'literal', 'glob', 'magic', 'top', 'cancel-nul',
                         'unknown', 'negative', 'bad-number', 'path-file', 'hard', 'soft', 'mixed', 'merge', 'keep')},
         'stash.nested-untracked': stash_nested_untracked,
         'switch.sparse-index': lambda r: sparse_transition(r, True, 'switch'),
         'switch.sparse-full': lambda r: sparse_transition(r, False, 'switch'),
         'reset.sparse-hard': lambda r: sparse_transition(r, False, '--hard'),
         'reset.sparse-index-hard': lambda r: sparse_transition(r, True, '--hard'),
         'reset.sparse-mixed': lambda r: sparse_transition(r, False, '--mixed'),
         'reset.sparse-index-mixed': lambda r: sparse_transition(r, True, '--mixed'),
         'reset.sparse-index-lock': lambda r: sparse_transition(r, True, 'locked'),
         'stash.patch': lambda r: patch_hunks(r, 'stash'),
         'stash.patch-keep': lambda r: stash_patch_index(r, 'keep'),
         'stash.patch-unstage': lambda r: stash_patch_index(r, 'unstage'),
         'stash.patch-path': lambda r: stash_patch_index(r, 'path'),
         'stash.patch-context': lambda r: patch_repeated_context(r, 'stash'),
         'checkout.patch-context': lambda r: patch_repeated_context(r, 'checkout'),
         'reset.patch-context': lambda r: patch_repeated_context(r, 'reset'),
         'restore.patch': lambda r: patch_hunks(r, 'restore'),
         'restore.patch-smudge': lambda r: patch_conversion(r, 'smudge'),
         'restore.patch-combined': lambda r: patch_conversion(r, 'combined'),
         'restore.patch-index': lambda r: patch_conversion(r, 'index'),
         'restore.patch-encoding': lambda r: patch_conversion(r, 'latin'),
         'checkout.patch-ident': lambda r: patch_conversion(r, 'ident'),
         'reset.patch': lambda r: patch_hunks(r, 'reset'), 'reset.patch-addition': patch_addition,
         'checkout.implicit': checkout_implicit,
         'checkout.cwd': checkout_cwd, 'reset.abort': abort_merge, 'stash.locked': stash_locked, 'stash.refresh': stash_refresh, 'stash.extras': stash_extras, 'stash.extra-paths': stash_extra_paths,
         'stash.apply': stash_apply, 'stash.drop': stash_drop,
         'stash.push': stash_push, 'stash.create': stash_create, 'stash.autostash': stash_autostash,
         'switch.removed-child': switch_removed_child,
         'switch.ignored-aliases': lambda r: forced_aliases(r, ('switch',)),
         **{f'{command.split()[0]}.discard-outputs-{kind}': partial(discard_outputs, command=command, kind=kind)
            for command in ('switch -f', 'checkout -f', 'reset --hard', 'read-tree --reset -u')
            for kind in ('module', 'filter')},
         **{f'switch.discard-old-{case}-{int(preserve)}': pin_replaced(
             lambda r, case=case, preserve=preserve: discard_untracked(r, case, preserve))
            for case in ('file', 'ignored', 'link', 'directory', 'incoming', 'parent', 'directory-blocker')
            for preserve in (False, True)},
         **{f'{cmd}.deleted-dir-{case}': pin_replaced(
             lambda r, cmd=cmd, case=case: deleted_directory(r, cmd, case))
            for cmd in ('switch', 'checkout') for case in ('local', 'ignored', 'protected', 'sibling', 'collision', 'parent')},
         **{f'{cmd}.blocked-groups-{case}-{advice}':
             lambda r, cmd=cmd, case=case, advice=advice: blocked_groups(r, cmd, case, advice)
            for cmd in ('switch', 'checkout') for case in ('both', 'removed', 'repeated', 'mixed')
            for advice in ('default', 'config', 'env')},
         'switch.discard-aliases': lambda r: forced_aliases(r, ('switch', '--discard-changes')),
         'checkout.force-aliases': lambda r: forced_aliases(r, ('checkout', '-f')),
         'read-tree.reset-aliases': lambda r: forced_aliases(r, ('read-tree', '--reset', '-u')),
         'restore.staged-link': restore_staged_link,
         'switch.delay': delayed, 'switch.delay-alias': delayed_alias, 'switch.gitlinks': gitlinks, 'switch.case': collisions,
         'read-tree.fallback': fallback_rules, 'switch.force': force_obstructions,
         'switch.merge': local_merge, 'checkout.merge': lambda r: local_merge(r, True),
         'reset.hooks': reset_hooks, 'reset.option-order': reset_option_order,
         'reset.nonrecursive': reset_nonrecursive, 'checkout-index.filters': filters,
         'worktree.move-empty': worktree_move_empty, 'worktree.move-invalid': worktree_move_invalid,
         'worktree.move-prefix': worktree_move_prefix,
         'worktree.selection-end': worktree_selection_end, 'worktree.selection-help': worktree_selection_help,
         'worktree.selection-negate': worktree_selection_negate,
         'worktree.relative-tracking': worktree_relative_tracking,
         'worktree.relative-parents': worktree_relative_parents,
         'worktree.readonly-parent': worktree_readonly_parent,
         'worktree.destination-reuse': worktree_destination_reuse,
         'worktree.move-destination': worktree_move_destination, 'worktree.remove-refresh': worktree_remove_refresh,
         'worktree.remove-access': worktree_remove_access, 'worktree.remove-tree': worktree_remove_tree,
         'worktree.remove-gitlink': worktree_remove_gitlink,
         'worktree.literal-suffix': worktree_literal_suffix,
         'worktree.folded-suffix': worktree_folded_suffix,
         'worktree.selection-options': worktree_selection_options,
         'worktree.selection-errors': worktree_selection_errors,
         'worktree.manage': worktree_manage, 'worktree.prune': worktree_prune,
         'worktree.prune-locked': worktree_prune_locked, 'checkout.symlink-submodule': checkout_symlink_submodule,
         'worktree.prune-returned': worktree_prune_returned, 'worktree.prune-batch': worktree_prune_batch,
         'worktree.list-expiry': worktree_list_expiry,
         'worktree.prune-boundary': worktree_prune_boundary,
         'worktree.expiry-headers': worktree_expiry_headers,
         'worktree.expiry-relative': worktree_expiry_relative,
         'worktree.expiry-calendar': worktree_expiry_calendar,
         'worktree.expiry-zones': worktree_expiry_zones,
         'worktree.expiry-epoch': worktree_expiry_epoch,
         'worktree.expiry-rejections': worktree_expiry_rejections,
         'worktree.expiry-flags': worktree_expiry_flags,
         'worktree.expiry-options': worktree_expiry_options,
         'worktree.add-literal-dot': worktree_add_literal_dot,
         'worktree.add-literal-registration': worktree_add_literal_registration,
         'worktree.add-invalid-names': worktree_add_invalid_names,
         'worktree.add-ambiguous': worktree_add_ambiguous,
         'worktree.add-branch-errors': worktree_add_branch_errors,
         'worktree.add-post-checkout': worktree_add_post_checkout,
         'worktree.add-hook-branch': lambda r: worktree_add_hook_result(r, False),
         'worktree.add-hook-empty': lambda r: worktree_add_hook_result(r, True),
         'worktree.add-inherit': worktree_add_inherit,
         'worktree.add-unrelated-peer': worktree_add_unrelated_peer,
         'worktree.add-private-peer': worktree_add_private_peer,
         'worktree.add-original-log': worktree_add_original_log,
         **{'worktree.add-peer-' + action: (lambda r, a=action: worktree_add_branch_peer(r, a))
            for action in ('take', 'current', 'delete', 'move', 'reset', 'force')},
         'worktree.add-destination-errors': worktree_add_destination_errors,
         'worktree.add-tracking': worktree_add_tracking, 'worktree.add-clusters': worktree_add_clusters,
         'worktree.add-force-reset': worktree_add_force_reset, 'worktree.add-usage': worktree_add_usage,
         'worktree.options': worktree_options, 'worktree.orphan': worktree_orphan, 'worktree.unborn': worktree_unborn, 'worktree.bare-config': worktree_bare_config,
    'worktree.bare-common': worktree_bare_common, 'worktree.bad-head': worktree_bad_head,
         'update-ref.linked': linked_transaction,
         'update-ref.partial': partial_transaction,
         'update-ref.eof': ref_eof, 'update-ref.explicit': explicit_transaction, 'update-ref.quoted': quoted_transaction,
         'stash.missing-parent': missing_parent, 'stash.missing': stash_missing, 'stash.obstructed-extras': stash_obstructed_extras, 'stash.dirty-refresh': stash_dirty_refresh,
         'checkout.ambiguous': checkout_ambiguous, 'checkout.tracking': checkout_tracking, 'stash.recreated': stash_recreated,
         'switch.spelling': spelling, 'worktree.bisect': worktree_bisect, 'stash.cache': stash_cache,
         'stash.pop-unmerged': stash_pop_unmerged,
         'stash.recreated-directory': stash_recreated_directory,
         'switch.cwd-replace': cwd_replace, 'switch.undo': switch_undo, 'stash.unmerged': stash_unmerged, 'stash.missing-add': stash_missing_add,
         'stash.conflict-extras': stash_conflict_extras, 'stash.empty-dirs': stash_empty_dirs,
         'worktree.previous': worktree_previous, 'worktree.add-shadow': worktree_add_shadow,
         'worktree.remote-collision': worktree_remote_collision,
         'worktree.remote-ambiguous': worktree_remote_ambiguous,
         'worktree.remote': worktree_remote, 'worktree.failure': worktree_failure, 'worktree.reuse': worktree_reuse, 'switch.sparse': sparse, 'worktree.repair': worktree_repair,
         'worktree.repair-main': worktree_repair_main,
         'worktree.repair-batch': worktree_repair_batch,
         'worktree.repair-options': worktree_repair_options,
         'worktree.repair-dash': worktree_repair_dash,
         'worktree.repair-relative': worktree_repair_relative,
         'worktree.repair-subdir': worktree_repair_subdir,
         'worktree.repair-errors': worktree_repair_errors,
         'worktree.misdirected': worktree_misdirected,
         'worktree.relocated': worktree_relocated, 'worktree.replaced': worktree_replaced,
         'checkout.detached-messages': checkout_detached_messages, 'checkout.detach-paths': checkout_detach_paths, 'checkout.log': checkout_log, 'checkout.bisect': checkout_bisect, 'worktree.relative': worktree_relative,
         'worktree.relative-manage': relative_manage, 'worktree.relative-move': relative_move,
         'worktree.relative-repair': relative_repair,
         'worktree.ranges': worktree_ranges,
         'worktree.add': worktree_add, 'worktree.linked': worktrees, 'reset.modes': resets, 'reset.stale-stat': stale_stat, 'reset.filter': reset_filter, 'reset.mixed': mixed,
         'switch.same': same, 'switch.directory': directory_change,
         'switch.branches': switch, 'switch.blocks': blocks, 'switch.hooks': branch_hooks, 'switch.ignored': ignored,
         'update-ref.batch': ref_batch, 'update-ref.nul': ref_nul, 'update-ref.empty': empty_transaction, 'update-ref.direct': refs, 'symbolic-ref.hooks': ref_hooks}
