import os

from . import seed, step


def read_tree_directory_conflict(r):
    seed(r)
    r.write('d', b'file\n')
    r.write('d.txt', b'sibling\n')
    r.setup('add', 'd', 'd.txt')
    r.setup('commit', '-qm', 'file')
    r.setup('branch', 'incoming')
    r.setup('reset', '--hard', 'HEAD^')
    r.write('d/child', b'child\n')
    r.setup('add', 'd/child')
    r.setup('commit', '-qm', 'directory')
    yield step('read-tree', '-m', 'HEAD^', 'HEAD', 'incoming')
    assert r.setup('show', ':2:d/child') == b'child\n'
    assert r.setup('show', ':3:d') == b'file\n'
    yield step('ls-files', '--stage')


def read_tree_verify(r):
    seed(r)
    r.write('a', b'incoming\n')
    r.write('b', b'new\n')
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'incoming')
    r.setup('branch', 'incoming')
    r.setup('reset', '--hard', 'HEAD^')
    r.write('b', b'untracked\n')
    yield step('read-tree', '-m', 'HEAD', 'HEAD', 'incoming')
    assert r.setup('show', ':a') == b'incoming\n'
    assert r.setup('show', ':b') == b'new\n'
    assert (r.root / 'a').read_bytes() == b'first\n'
    assert (r.root / 'b').read_bytes() == b'untracked\n'
    r.setup('reset', '--mixed', 'HEAD')
    r.write('a', b'local edit\n')
    yield step('read-tree', '-n', '-m', 'HEAD', 'incoming')
    yield step('read-tree', '-m', 'HEAD', 'incoming')
    assert r.setup('show', ':a') == b'first\n'
    (r.root / 'a').unlink()
    yield step('read-tree', '-m', 'HEAD', 'incoming')
    assert r.setup('show', ':a') == b'incoming\n'
    assert not (r.root / 'a').exists()


def write_tree_cached(r):
    seed(r)
    r.setup('write-tree')
    index = r.root / '.git/index'
    file = r.root / 'a'
    stamp = file.stat()
    r.write('a', b'other\n')
    os.utime(file, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    os.utime(index, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    before = index.read_bytes(), index.stat().st_mtime_ns
    yield step('write-tree')
    assert (index.read_bytes(), index.stat().st_mtime_ns) == before
    assert file.read_bytes() == b'other\n'


def history_fixup(r):
    seed(r)
    yield step('history', 'fixup')
    yield step('history', 'fixup', 'HEAD')
    r.write('a', b'rewritten base\n')
    r.setup('add', 'a')
    yield step('history', 'fixup', '--dry-run', 'HEAD')
    yield step('history', 'fixup', 'HEAD')
    assert r.setup('show', 'HEAD:a') == b'rewritten base\n'
    r.setup('branch', 'other')
    r.write('b', b'next\n')
    r.setup('add', 'b')
    r.setup('-c', 'maintenance.auto=false', 'commit', '-qm', 'next')
    r.write('a', b'changed again\n')
    r.setup('add', 'a')
    yield step('history', 'fixup', '--update-refs=head', '-n', 'HEAD~1')
    yield step('history', 'fixup', 'HEAD~1')
    assert r.setup('show', 'HEAD~1:a') == b'changed again\n'
    assert r.setup('rev-parse', 'other') == r.setup('rev-parse', 'HEAD~1')
    r.setup('rm', 'b')
    yield step('history', 'fixup', '--empty=abort', 'HEAD')
    yield step('history', 'fixup', '--empty=drop', 'HEAD')


def history_rewrite(action):
    def run(r):
        seed(r)
        r.setup('tag', 'start')
        original = b''.join(f'line {i}\n'.encode() for i in range(24))
        r.write('b', original)
        r.setup('add', 'b')
        r.setup('commit', '-qm', 'first')
        changed = original.replace(b'line 0\n', b'first change\n').replace(b'line 23\n', b'last change\n')
        r.write('b', changed)
        r.setup('commit', '-qam', 'second')
        r.env['GIT_EDITOR'] = 'printf "edited message\\n" > "$1"'
        before = r.setup('rev-parse', 'HEAD^{tree}')
        if action == 'split':
            yield step('history', 'split', 'HEAD', '--', 'b', data=b'n\ny\n')
            assert r.setup('show', 'HEAD^:b') == original.replace(b'line 23\n', b'last change\n')
        elif action == 'reword':
            yield step('history', 'reword', 'HEAD^')
            assert r.setup('log', '-1', '--format=%s', 'HEAD^') == b'edited message\n'
        elif action == 'squash':
            yield step('history', 'squash', '--no-edit', 'start..')
            assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'start')
        else:
            r.write('a', b'unrelated staged edit\n')
            r.setup('add', 'a')
            yield step('history', 'drop', 'HEAD')
            assert r.setup('show', ':a') == b'unrelated staged edit\n'
            assert (r.root/'b').read_bytes() == original
            return
        assert r.setup('rev-parse', 'HEAD^{tree}') == before
    return run


def history_autosquash(options, messages):
    def run(r):
        seed(r)
        r.setup('tag', 'start')
        for number, message in enumerate(messages):
            r.write(f'n{number}', b'x\n')
            r.setup('add', f'n{number}')
            r.setup('commit', '-qm', message)
        r.env['GIT_EDITOR'] = 'cat "$1" >>.git/seen; :'
        yield step('history', 'squash', *options, 'start..')
        yield step('log', '--format=%B')
    return run


def history_encoded(r):
    seed(r)
    for name, message in (('c', b'caf\xe9\n'), ('d', b'd\xe9j\xe0\n'), ('e', b'last\n')):
        r.write(name, b'x\n')
        r.setup('add', name)
        r.setup('-c', 'i18n.commitEncoding=latin1', 'commit', '-qF', '-', data=message)
    r.env['GIT_EDITOR'] = ':'
    yield step('history', 'reword', 'HEAD~3')
    yield step('history', 'drop', 'HEAD~')
    yield step('history', 'squash', '--no-edit', 'HEAD~2..')


def history_signed(r):
    seed(r)
    for name in ('c', 'd', 'e'):
        r.write(name, b'x\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
    r.write('.git/provider', b'#!/bin/sh\ncat >/dev/null\ntest -e .git/broken && exit 1\n'
            b'echo "[GNUPG:] SIG_CREATED " >&2\n'
            b'printf -- "-----BEGIN PGP SIGNATURE-----\\n\\nfixture\\n-----END PGP SIGNATURE-----\\n"\n').chmod(0o755)
    r.setup('config', 'gpg.program', './.git/provider')
    r.env['GIT_EDITOR'] = ':'
    yield step('history', 'reword', '-S', 'HEAD~')
    r.setup('config', 'commit.gpgSign', 'true')
    yield step('history', 'drop', 'HEAD~')
    yield step('history', 'squash', '--no-edit', 'HEAD~2..')
    r.write('.git/broken', b'')
    yield step('history', 'reword', 'HEAD')
    yield step('history', 'reword', '--no-gpg-sign', 'HEAD')


def aliases(r):
    seed(r)
    yield step('version')
    yield step('--version')
    yield step('-v')
    yield step('version', '--build-options', '--no-build-options')
    r.env['GIT_DIR'] = 'missing'
    yield step('version')
    del r.env['GIT_DIR']
    r.env['GIT_CONFIG_COUNT'] = '1'
    yield step('--version')
    yield step('-v')
    del r.env['GIT_CONFIG_COUNT']
    yield step('pickaxe', '--line-porcelain', 'HEAD', '--', 'a')
    r.write('a', b'second\n')
    yield step('stage', '--', 'a')
    yield step('fsck-objects', '--full')
    yield step('init-db', '--quiet')


def commit_tree(r):
    seed(r)
    r.write('msg', b'from file')
    tree = 'HEAD^{tree}'
    yield step('commit-tree', tree, data=b'no final newline')
    yield step('commit-tree', '-pHEAD', tree, '-mfirst', '-F', 'msg', '-m', 'last')
    yield step('commit-tree', '-p', 'HEAD', '-p', 'HEAD', tree, '-F-', data=b'raw\xff\n')
    yield step('commit-tree', tree, data=b'bad\0message')
    yield step('commit-tree', 'HEAD', '-m', 'wrong type')


def ls_tree(r):
    for name in ('a', 'd/one', 'd/sub/two', 'd/sub/quote"', 'd/sub/tab\t', 'd[a]/three'):
        r.write(name, name.encode())
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tree')
    r.setup('tag', '-a', 'tip', '-m', 'annotated')
    yield step('ls-tree', 'tip')
    yield step('ls-tree', '-rlt', '--abbrev=5', 'HEAD')
    yield step('ls-tree', '-rd', 'HEAD')
    yield step('ls-tree', '--object-only', '--abbrev', 'HEAD', 'd/')
    yield step('ls-tree', '--name-status', '-rz', 'HEAD', 'd[a]')
    yield step('ls-tree', '-rtz', '--format=%(path)%x00%(objecttype) %(objectsize) %%', 'HEAD')
    yield step('ls-tree', 'HEAD', '--', 'd/sub/', 'a')
    yield step('-C', 'd', 'ls-tree', 'HEAD')
    yield step('-C', 'd', 'ls-tree', '-r', 'HEAD', '../d[a]', 'sub')
    yield step('-C', 'd', 'ls-tree', '--full-tree', '--name-only', '-r', 'HEAD')


def show_index(r):
    seed(r)
    algo = r.setup('rev-parse', '--show-object-format').strip().decode()
    r.setup('repack', '-ad')
    idx, = (r.root / '.git/objects/pack').glob('*.idx')
    yield step('show-index', data=idx.read_bytes())
    oid = bytes.fromhex(r.setup('rev-parse', 'HEAD').decode())
    word = lambda n: n.to_bytes(4, 'big')
    fanout = word(0) * oid[0] + word(1) * (256 - oid[0])
    yield step('show-index', '--object-format', algo, data=fanout + word(42) + oid)
    v2 = b'\xfftOc' + word(2) + fanout + oid + word(0x1234) + word(1 << 31)
    yield step('show-index', '--object-format=' + algo, data=v2 + word(1) + word(12))
    yield step('show-index', data=v2)


def sparse_rules(r):
    seed(r)
    paths = b'a\ndeep/file\ndeep/one/file\ndeep/one/two/file\ndeep/two/file\nother/file\n'
    r.write('rules', b'deep/one\n' + br'"quoted\" dir"' + b'\n')
    yield step('sparse-checkout', 'list')
    yield step('sparse-checkout', 'check-rules', '--rules-file', 'rules', data=paths)
    yield step('sparse-checkout', 'check-rules', '--cone', '--rules-file=rules', '-z',
               data=paths.replace(b'\n', b'\0') + b'quoted" dir/file\n\0')
    r.write('rules', b'/*\n!/deep/\n/deep/one/\n!**/two/\n')
    yield step('sparse-checkout', 'check-rules', '--no-cone', '--rules-file=rules', data=paths)
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'deep/one', 'z', 'deep/one')
    yield step('sparse-checkout', 'list')
    yield step('sparse-checkout', 'check-rules', data=paths)
    r.setup('sparse-checkout', 'set', '--no-cone', '/deep/', '!/deep/one/')
    yield step('sparse-checkout', 'list')
    yield step('sparse-checkout', 'check-rules', data=paths)


def sparse_clean(r):
    for path in ('keep/file', 'other/a', 'sibling/deeper/b', 'sibling/inside/c'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    yield step('sparse-checkout', 'clean', '-n')
    for mode in ('--no-sparse-index', '--sparse-index'):
        r.setup('sparse-checkout', 'set', '--cone', mode, 'keep', 'sibling/inside')
        r.write('other/extra/sub/file', b'remove\n')
        r.write('sibling/deeper/new', b'remove\n')
        yield step('sparse-checkout', 'clean')
        yield step('sparse-checkout', 'clean', '--dry-run')
        yield step('sparse-checkout', 'clean', '-nv')
        r.write('other/a', b'local\n')
        yield step('sparse-checkout', 'clean', '--force')
        assert (r.root / 'other/a').read_bytes() == b'local\n'
        assert (r.root / 'other/extra/sub/file').exists()
        assert not (r.root / 'sibling/deeper').exists()
        (r.root / 'other/a').unlink()
        yield step('-c', 'clean.requireForce=false', 'sparse-checkout', 'clean', '-v')
        assert not (r.root / 'other').exists()


def sparse_cleanup(r):
    r.write('.gitignore', b'*.o\nobj/\n')
    for path in ('keep/a', 'outside/one', 'other/two'):
        r.write(path, b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'worktree')
    r.setup('sparse-checkout', 'set', '--cone', 'keep')
    r.write('outside/obj/a', b'ignored\n')
    r.write('other/obj/b', b'ignored, next to untracked\n')
    r.write('other/untracked', b'untracked\n')
    r.write('keep/a.o', b'inside\n')
    yield step('sparse-checkout', 'reapply')
    assert not (r.root / 'outside').exists()
    assert (r.root / 'other/obj/b').is_file()
    assert (r.root / 'other/untracked').is_file()
    assert (r.root / 'keep/a.o').is_file()
    lock = r.write('.git/info/sparse-checkout.lock', b'held')
    yield step('sparse-checkout', 'set', 'other')
    assert lock.read_bytes() == b'held'


def sparse_index(r):
    for path in ('top', 'one/a', 'one/child/b', 'one/other/c', 'two/d', 'three/e', 'three/deep/f'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sparse')
    root = r.setup('rev-parse', 'HEAD^{tree}')
    r.setup('config', 'advice.sparseIndexExpanded', 'false')
    yield step('sparse-checkout', 'set', '--sparse-index', 'one/child')
    assert r.setup('ls-files', '--sparse') == b'one/a\none/child/b\none/other/\nthree/\ntop\ntwo/\n'
    assert r.setup('write-tree') == root
    yield step('sparse-checkout', 'add', 'three/deep')
    assert (r.root / 'three/deep/f').read_bytes() == b'three/deep/f\n'
    assert b'two/\n' in r.setup('ls-files', '--sparse')
    yield step('sparse-checkout', 'reapply', '--no-cone', '--no-sparse-index')
    assert b'two/d\n' in r.setup('ls-files', '--sparse')
    yield step('sparse-checkout', 'reapply', '--cone', '--sparse-index')
    assert b'two/\n' in r.setup('ls-files', '--sparse')
    yield step('sparse-checkout', 'set', 'two')
    assert r.setup('ls-files', '--sparse') == b'one/\nthree/\ntop\ntwo/d\n'
    yield step('sparse-checkout', 'disable')
    assert r.setup('write-tree') == root
    assert (r.root / 'one/other/c').read_bytes() == b'one/other/c\n'


def sparse_modify(r):
    for path in ('top', 'one/a', 'one/child/b', 'one/other/c', 'two/d', 'three/e'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sparse')
    yield step('sparse-checkout', 'init', '--cone')
    yield step('sparse-checkout', 'set', 'one/child')
    yield step('sparse-checkout', 'list')
    yield step('sparse-checkout', 'add', '--stdin', data=b'two\none/child\n')
    yield step('sparse-checkout', 'add', 'one')
    yield step('sparse-checkout', 'disable')
    yield step('sparse-checkout', 'set', '--no-cone', '/one/', '!/one/child/')
    yield step('sparse-checkout', 'add', '/three/')
    yield step('sparse-checkout', 'disable')


def sparse_conflicts(r):
    for path in ('one/keep', 'two/conflict', 'two/dirty', 'two/clean'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sparse conflicts')
    oid = r.setup('rev-parse', 'HEAD:two/conflict').strip()
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(oid) + b'\ttwo/conflict\n' +
            b''.join(b'100644 ' + oid + b' %d\ttwo/conflict\n' % s for s in (1, 2, 3)))
    r.write('two/dirty', b'local\n')
    yield step('sparse-checkout', 'init', '--cone')
    yield step('sparse-checkout', 'add', '--unrecognized', 'one')
    yield step('sparse-checkout', 'add', '--end-of-options', 'one')
    yield step('sparse-checkout', 'reapply')
    assert (r.root / 'two/conflict').read_bytes() == b'two/conflict\n'
    assert (r.root / 'two/dirty').read_bytes() == b'local\n'
    assert not (r.root / 'two/clean').exists()
    yield step('sparse-checkout', 'disable')


def sparse_child(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, 'lib/one')
    r.write('lib/one/local', b'private\n')
    r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '--allow-empty', '-qm', 'base')
    r.write('.gitmodules', b'[submodule "child"]\n path = lib/one\n url = https://example.org/child\n')
    r.setup('add', '.gitmodules', 'lib/one')
    r.setup('commit', '-qm', 'child')
    yield step('sparse-checkout', 'init', '--cone')
    yield step('sparse-checkout', 'reapply')
    assert (r.root / 'lib/one/local').read_bytes() == b'private\n'
    yield step('sparse-checkout', 'disable')


def sparse_reapply(r):
    for path in ('top', 'one/a', 'one/b', 'two/c', 'three/d'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sparse')
    yield step('sparse-checkout', 'reapply')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'one')
    r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/two/\n')
    yield step('sparse-checkout', 'reapply')
    yield step('ls-files', '-t')
    r.write('one/a', b'local edits\n')
    yield step('sparse-checkout', 'reapply')
    assert (r.root / 'one/a').read_bytes() == b'local edits\n'
    r.setup('config', '--worktree', 'core.sparseCheckoutCone', 'false')
    r.write('.git/info/sparse-checkout', b'/one/\n/three/\n')
    yield step('sparse-checkout', 'reapply')
    yield step('ls-files', '-t')


def remote_ext(r):
    r.write('client', b'#!/bin/sh\nprintf "%s\\n" "$GIT_EXT_SERVICE" "$GIT_EXT_SERVICE_NOPREFIX" "$@"\ncat\n').chmod(0o755)
    yield step('remote-ext', 'remote', './client', data=b'capabilities\n')
    yield step('remote-ext', 'remote', './client %S %s %% two% words',
               data=b'capabilities\nconnect git-upload-pack\n')
    yield step('remote-ext', 'remote', './client %G/project %Vexample.org', data=b'connect git-upload-pack\n')
    yield step('remote-ext', 'remote', './client', data=b'bad\n')


def difftool(r):
    seed(r)
    r.write('a', b'edited\n')
    r.write('b name', b'added\n')
    cmd = 'printf "%s\\n" "$MERGED"; cat "$LOCAL" "$REMOTE"'
    r.setup('config', 'difftool.fixture.cmd', cmd)
    yield step('difftool', '-y', '--tool=fixture')
    r.setup('add', 'a', 'b name')
    yield step('difftool', '--no-prompt', '-t', 'fixture', '--cached')
    yield step('difftool', '-y', '-x', 'cat', '--cached', '--', 'b name')
    r.setup('commit', '-m', 'edited')
    yield step('difftool', '-y', '--extcmd=cat', 'HEAD^', 'HEAD')
    yield step('difftool', '-y', '-x', 'false', 'HEAD^', 'HEAD')
    yield step('difftool', '-y', '-t', 'fixture', '-x', 'cat')


def backfill(r):
    seed(r)
    r.write('dir/a', b'first\n')
    r.setup('add', '.')
    r.setup('commit', '-m', 'add')
    r.write('dir/a', b'second\n')
    r.setup('commit', '-am', 'change')
    yield step('backfill')
    yield step('backfill', '--no-include-edges', 'HEAD~2..HEAD', '--', 'dir/*')
    yield step('backfill', '--first-parent', '--all')
    yield step('backfill', '--stdin', data=b'HEAD\n^HEAD~2\n')
    yield step('backfill', '--objects', '--filter=tree:1')
    yield step('backfill', '--objects', '--filter=blob:limit=10m')
    r.setup('sparse-checkout', 'set', 'dir')
    yield step('backfill', '--sparse')
    yield step('backfill', '--no-sparse')


def repo_structure(r):
    yield step('repo', 'structure')
    yield step('repo', 'structure', '--format=lines')
    seed(r)
    r.setup('tag', '-a', 'annotated', '-m', 'tag')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('update-ref', 'refs/custom/testing', 'HEAD')
    r.write('d/b', b'x' * 3400)
    r.write('duplicate', b'first\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'second commit')
    r.setup('hash-object', '-w', '--stdin', data=b'unreachable')
    yield step('repo', 'structure', '--no-progress')
    yield step('repo', 'structure', '--format=lines')
    yield step('repo', 'structure', '--format=table', '-z')
    r.setup('repack', '-adq')
    yield step('repo', 'structure', '--format=nul')


def repo_info(r):
    yield step('repo', 'info', '--keys')
    yield step('repo', 'info', '-z', '--keys')
    yield step('repo', 'info', 'layout.bare', 'references.storageFormat', 'layout.bare',
               'layout.shallow', 'object.format', 'objects.storageFormat')
    yield step('repo', 'info', '--format=nul', 'path.workingtree.relative',
               'path.index.relative', 'path.gitdir.relative', 'path.superprojectworkingtree.relative')
    yield step('repo', 'info', '--format=nul', '--format=lines', 'path.prefix')
    yield step('repo', 'info', 'unknown', 'layout.bare', 'also.unknown')
    yield step('repo', 'info', '--keys', '--all')
    yield step('repo', 'info', '--format=table', 'layout.shallow')
    yield step('repo', 'info', '-h')
    r.write('a/b/c', b'')
    yield step('-C', 'a/b', 'repo', 'info', 'path.prefix', 'path.commondir.relative',
               'path.index.relative', 'path.gitdir.relative', 'path.workingtree.relative')


def credential(r):
    key = b'protocol=https\nhost=example.org\npath=repo.git\n'
    yield step('credential', 'capability')
    yield step('credential', 'fill', data=b'url=https://name:pass%23@example.org/repo.git\n')
    store = ('-c', 'credential.helper=store --file=creds', 'credential')
    yield step(*store, 'approve', data=key + b'username=foo\npassword=bar\n')
    yield step(*store, 'fill', data=key)
    yield step(*store, 'reject', data=key + b'username=foo\n')
    yield step(*store, 'approve', data=key + b'username=foo\npassword=bar\npassword_expiry_utc=1\n')
    first = "!f() { printf '%s\\n' username=user; }; f"
    second = "!f() { printf '%s\\n' password=secret; }; f"
    yield step('-c', 'credential.helper=' + first, '-c', 'credential.helper=' + second,
               '-c', 'credential.useHttpPath=true', 'credential', 'fill', data=key)
    token = "!f() { printf '%s\\n' 'capability[]=authtype' 'capability[]=state' authtype=Bearer credential=token 'state[]=next'; }; f"
    yield step('-c', 'credential.helper=' + token, 'credential', 'fill',
               data=b'capability[]=authtype\ncapability[]=state\n' + key + b'state[]=previous\n')
    yield step('credential-cache', 'capability')


def credential_store(r):
    args = ('credential-store', '--file=creds')
    key = b'protocol=https\nhost=example.org:9443\n'
    user = b'username=some@one\n'
    path = b'path=space here/a?b#c\n'
    yield step(*args, 'store', data=key + user)
    yield step(*args, 'store', data=key + user + path + b'password=a:%@\xff\n\n')
    yield step(*args, 'get', data=key + path)
    yield step(*args, 'store', data=key + user + path + b'password=second\n')
    yield step(*args, 'store', data=b'url=https://other:pw@example.org:9443/path/\n')
    yield step(*args, 'get', data=key)
    yield step(*args, 'get', data=key + user)
    yield step(*args, 'erase', data=b'\n')
    yield step(*args, 'erase', data=key + user + b'password=wrong\n')
    yield step(*args, 'erase', data=key + user + b'password=second\n')
    yield step(*args, 'get', data=key + user)
    yield step('credential-store', '--file', 'creds', 'erase', data=key)
    r.write('creds', b'bad\n\nhttps://a:b@server\r\nhttps://a:b@server/path\r\n')
    yield step(*args, 'get', data=b'host=server\n')
    yield step(*args, 'erase', data=b'host=server\n')


def url_parse(r):
    user = ':'.join(('user', 'pass'))
    urls = ('ssh://User@HOST:22/~u/repo?query', f'https://{user}@example.com:443/a/b/../c',
            'user@[myhost:123]:src', 'user@[2001:db8::1]:~user/repo#fragment', 'file:///git/repo', 'file://')
    yield step('url-parse', '--', *urls)
    for component in ('scheme', 'user', 'password', 'host', 'port', 'path'):
        yield step('url-parse', '-c', component, *urls)
    yield step('url-parse', '--component=path', 'host:path', './relative')
    yield step('url-parse', '--component=path', '/absolute')
    yield step('url-parse', '-chost', 'https://')
    yield step('url-parse', '--component=port', 'ssh://host:66000/x')
    yield step('url-parse', '-c', 'unknown', 'file:///repo')
    yield step('url-parse')


def fmt_merge_msg(r):
    seed(r)
    r.setup('checkout', '-qb', 'other')
    for msg in ('first change', 'next change', 'last change'):
        r.setup('commit', '--allow-empty', '-qm', msg)
    head = r.setup('rev-parse', 'HEAD').strip()
    parent = r.setup('rev-parse', 'HEAD^').strip()
    r.setup('checkout', '-q', 'main')
    fetch = (head + b"\t\tbranch 'other' of .\n" + parent + b"\t\tbranch 'old' of .\n" +
             head + b"\tnot-for-merge\tbranch 'skip' of .\n")
    yield step('fmt-merge-msg', data=fetch)
    yield step('fmt-merge-msg', '--log=2', '--into-name=topic', data=fetch)
    yield step('-c', 'merge.suppressDest=topic/*', 'fmt-merge-msg', '--into-name=topic/one', data=fetch)
    yield step('-c', 'merge.suppressDest=topic/*', 'fmt-merge-msg', '--into-name=topic/one/two', data=fetch)
    yield step('-c', 'merge.suppressDest=topic/*', '-c', 'merge.suppressDest=',
               'fmt-merge-msg', '--into-name=topic/one', data=fetch)
    yield step('fmt-merge-msg', '--log', '-m', 'custom title', data=fetch)
    r.write('heads', head + b"\t\tbranch 'other' of https://example.com/upstream\n")
    r.setup('config', 'merge.log', 'true')
    yield step('fmt-merge-msg', '-F', 'heads')
    yield step('fmt-merge-msg', '--no-log', '-Fheads')
    r.setup('tag', '-a', 'annotated', '-m', 'Annotation text', 'other')
    tag = r.setup('rev-parse', 'annotated').strip()
    yield step('fmt-merge-msg', data=tag + b"\t\ttag 'annotated' of .\n")
    yield step('fmt-merge-msg', data=b'')


def format_rev(r):
    seed(r)
    r.setup('tag', '-am', 'tagged', 'version')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    tip, tree, tag = (r.setup('rev-parse', arg).strip() for arg in ('HEAD', 'HEAD^{tree}', 'version'))
    text = b'fixed in ' + tip + b', not ' + tree + b'.\n' + tip + b' ' + tip + b'\n' + tag + b'\n'
    r.setup('notes', 'add', '-m', 'default')
    r.setup('notes', '--ref=review', 'add', '-m', 'custom')
    yield step('format-rev', '--stdin-mode=revs', '--format=tformat:%N', data=b'HEAD\nHEAD~\n')
    yield step('format-rev', '--stdin-mode=revs', '--format=%N', '--notes=review', data=b'HEAD\n')
    yield step('format-rev', '--stdin-mode=text', '--format=%s:%N', '--notes=*', data=text)
    yield step('format-rev', '--stdin-mode=text', '--format=reference', data=text)
    yield step('format-rev', '--stdin-mode=text', '--format=%s', '-z', data=text.replace(b'\n', b'\0'))
    yield step('format-rev', '--stdin-mode=revs', '--format=%h %s %aI', data=b'HEAD\nHEAD~\nversion')
    yield step('format-rev', '--stdin-mode', 'revs', '--format', 'oneline', '--null-input', data=b'version\0HEAD\0')
    yield step('format-rev', '--stdin-mode=revs', '--format=tformat:%s', '--null-output',
               data=b'HEAD\nno-such-name\n' + tree + b'\n' + b'1' * len(tip) + b'\nHEAD~\n')


def graft(r):
    seed(r)
    r.setup('tag', '-a', 'first', '-m', 'first')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.setup('tag', '-a', 'third', '-m', 'third')
    raw = r.setup('cat-file', 'commit', 'HEAD')
    expected = raw.replace(r.setup('rev-parse', 'HEAD~1').strip(), r.setup('rev-parse', 'first^{}').strip())
    yield step('replace', '--graft', 'HEAD')
    assert b'\nparent ' not in r.setup('cat-file', 'commit', 'HEAD')
    yield step('replace', '--format=long')
    yield step('replace', '-f', '-g', 'third', 'first')
    assert r.setup('cat-file', 'commit', 'HEAD') == expected
    yield step('replace', '-d', 'HEAD')
    yield step('replace', '--graft', 'HEAD', 'HEAD~1', 'first')
    assert r.setup('cat-file', 'commit', 'HEAD').count(b'\nparent ') == 2
    yield step('replace', '-d', 'HEAD')
    yield step('replace', '--graft', 'HEAD', 'HEAD~1')
    first = r.setup('rev-parse', 'first^{}').strip()
    tag = r.setup('cat-file', 'tag', 'first')
    merge = raw.replace(b'\nauthor ', b'\nparent ' + first + b'\nauthor ', 1)
    folded = b'mergetag' + b''.join(b' ' + line for line in tag.splitlines(keepends=True))
    merge = merge.replace(b'\n\n', b'\n' + folded + b'\n', 1)
    oid = r.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=merge).strip().decode('ascii')
    yield step('replace', '--graft', oid, 'HEAD')
    assert not r.setup('replace', '--list')
    yield step('replace', '--graft', oid, 'HEAD', first.decode('ascii'))
    assert folded in r.setup('cat-file', 'commit', oid)


def replace(r):
    seed(r)
    old, new, last = [r.setup('hash-object', '-w', '--stdin', data=data).strip().decode('ascii')
                      for data in (b'old', b'new', b'last')]
    yield step('replace')
    yield step('replace', old, new)
    yield step('replace', old, new)
    yield step('replace', '-l', old[:5] + '*')
    yield step('replace', '--format=medium')
    yield step('replace', '--list', '--format', 'long')
    yield step('replace', '--force', old, last)
    assert r.setup('cat-file', 'blob', old) == b'last'
    yield step('replace', '--delete', old[:12])
    yield step('replace', '-d', old)
    yield step('replace', old, 'HEAD')
    yield step('replace', '-f', old, 'HEAD')
    yield step('replace', '--format=long')
    yield step('replace', '-d', old)
    yield step('replace', old, last)
    yield step('replace', new, last)
    yield step('replace', '-d', old, last, new)
    assert not r.setup('replace', '--list')
    yield step('replace', old, last)
    yield step('replace', new, last)
    yield step('replace', '-d', new, old)
    assert not r.setup('replace', '--list')


def merge_one_file(r):
    seed(r)
    ids = [r.setup('hash-object', '-w', '--stdin', data=data).strip().decode('ascii')
           for data in (b'base\n', b'ours\n', b'theirs\n')]
    def merge(path, *sides):
        return step('merge-one-file', *sides, path, *('100644' if s else '' for s in sides))
    base, ours, theirs = ids
    # Cacheinfo doesn't require the input stages to already be in the index.
    yield merge('absent', '', ours, '')
    assert r.setup('cat-file', 'blob', ':absent') == b'ours\n'
    assert not (r.root / 'absent').exists()
    yield merge('a', '', ours, '')
    assert (r.root / 'a').read_bytes() == b'first\n'
    r.write('untracked', b'local\n')
    yield merge('untracked', '', '', theirs)
    yield merge('untracked', base, '', base)
    assert (r.root / 'untracked').read_bytes() == b'local\n'
    yield merge('untracked', '', ours, '')
    assert (r.root / 'untracked').read_bytes() == b'local\n'
    yield merge('added', '', '', theirs)
    assert (r.root / 'added').read_bytes() == b'theirs\n'
    yield merge('added', '', ours, ours)
    assert (r.root / 'added').read_bytes() == b'ours\n'
    yield merge('added', base, ours, '')
    yield merge('added', base, '', theirs)
    yield merge('added', base, '', '')
    yield merge('added', ours, ours, '')
    assert not (r.root / 'added').exists()
    r.setup('update-index', '--index-info', data=f'100644 {ours} 2\tstaged\n'.encode())
    yield merge('staged', '', ours, '')
    assert not r.setup('ls-files', '-u')


def merge_index(r):
    seed(r)
    base = b'1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n'
    left = base.replace(b'2', b'two')
    right = base.replace(b'10', b'ten')
    ids = [r.setup('hash-object', '-w', '--stdin', data=data).strip().decode('ascii')
           for data in (base, left, right)]
    def stages(path):
        r.write(path, left)
        info = ''.join(f'100644 {oid} {i}\t{path}\n' for i, oid in enumerate(ids, 1))
        r.setup('update-index', '--index-info', data=info.encode())
    stages('dir/merge me')
    r.write('program', b'#!/bin/sh\nprintf "%s\\\\n" "$@" >>args\n').chmod(0o755)
    yield step('merge-index', './program', '-a')
    assert (r.root / 'args').read_text().splitlines() == ids + ['dir/merge me'] + ['100644'] * 3
    yield step('merge-index', 'git-merge-one-file', '-a')
    assert (r.root / 'dir/merge me').read_bytes() == left.replace(b'10', b'ten')
    assert not r.setup('ls-files', '-u')
    stages('direct')
    yield step('merge-one-file', *ids, 'direct', '100644', '100644', '100644')
    assert r.setup('cat-file', 'blob', ':direct') == left.replace(b'10', b'ten')
    yield step('merge-index', './program', '--', 'direct')
    stages('one')
    stages('two')
    r.write('fail', b'#!/bin/sh\necho "$4" >>attempts\nexit 1\n').chmod(0o755)
    yield step('merge-index', '-o', '-q', './fail', '-a')
    assert (r.root / 'attempts').read_bytes() == b'one\ntwo\n'


def merge_octopus(r):
    seed(r)
    r.setup('tag', 'base')
    for name in ('left', 'right', 'third'):
        r.setup('checkout', '-q', '--detach', 'base')
        r.write(name, name.encode() + b'\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
        r.setup('tag', name)
    r.setup('reset', '--hard', 'left')
    yield step('merge-octopus', 'base', '--', 'HEAD', 'right')
    yield step('merge-octopus', 'base', '--', 'HEAD', 'right', 'third')
    assert r.setup('ls-files') == b'a\nleft\nright\nthird\n'
    yield step('merge-octopus', 'base', '--', 'HEAD', 'right', 'third')
    r.setup('reset', '--hard', 'base')
    yield step('merge-octopus', 'base', '--', 'HEAD', 'left', 'right', 'third')


def merge_resolve(r):
    r.write('a', b'one\ntwo\nthree\nfour\nfive\nsix\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'initial')
    r.setup('tag', 'base')
    r.write('a', b'ours\ntwo\nthree\nfour\nfive\nsix\n')
    r.setup('commit', '-qam', 'left')
    r.setup('tag', 'left')
    r.setup('checkout', '-q', '--detach', 'base')
    r.write('b', b'theirs\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'add')
    r.setup('tag', 'simple')
    r.write('a', b'one\ntwo\nthree\nfour\nfive\ntheirs\n')
    r.setup('commit', '-qam', 'right')
    r.setup('tag', 'right')
    r.setup('reset', '--hard', 'left')
    yield step('merge-resolve', '--', 'HEAD', 'simple')
    yield step('merge-resolve', 'base', '--', 'HEAD', 'simple')
    yield step('merge-resolve', 'base', '--', 'HEAD', 'simple')
    r.setup('reset', '--hard', 'left')
    yield step('merge-resolve', 'base', '--', 'HEAD', 'right')
    assert (r.root / 'a').read_bytes() == b'ours\ntwo\nthree\nfour\nfive\ntheirs\n'


def merge_recursive(r):
    base = b'one\ntwo\nthree\nfour\nfive\nsix\n'
    def commit(data, name):
        r.write('a', data)
        r.setup('add', 'a')
        r.setup('commit', '-m', name)
        r.setup('tag', name)
    commit(base, 'base')
    commit(base.replace(b'one', b'ours'), 'left')
    r.setup('checkout', '--detach', 'base')
    commit(base.replace(b'six', b'theirs'), 'clean')
    r.setup('checkout', '--detach', 'base')
    commit(base.replace(b'one', b'conflict'), 'right')
    for strategy, args in [('merge-recursive', ('base', '--', 'HEAD', 'clean')),
                           ('merge-recursive-ours', ('--ours', 'base', '--', 'HEAD', 'right')),
                           ('merge-recursive-theirs', ('--theirs', '--', 'HEAD', 'right')),
                           ('merge-subtree', ('base', '--', 'HEAD', 'clean')),
                           ('merge-recursive', ('--', 'HEAD', 'right'))]:
        r.setup('reset', '--hard', 'left')
        yield step(strategy, *args)
    assert r.setup('ls-files', '-u')
    r.setup('reset', '--hard', 'left')
    r.write('staged', b'keep me')
    r.setup('add', 'staged')
    yield step('merge-recursive', 'base', '--', 'HEAD', 'right')


def merge_ours(r):
    seed(r)
    r.write('a', b'changed\n')
    yield step('merge-ours', '--', 'HEAD', 'other')
    r.setup('add', 'a')
    yield step('merge-ours', '--', 'HEAD', 'other')


def whatchanged(r):
    seed(r)
    yield step('whatchanged')
    yield step('whatchanged', '--i-still-use-this', '--oneline')
    yield step('whatchanged', '--i-still-use-this', '--name-only', '--format=%s')


def mktag(r):
    seed(r)
    target = r.setup('rev-parse', 'HEAD')
    headers = b'object ' + target + b'type commit\ntag test\n'
    tagger = b'tagger Test <test@example.org> 1700000000 +0000\n'
    body = b'\nmessage\n'
    yield step('mktag', data=headers + tagger + body)
    yield step('mktag', '--strict', data=headers + body)
    yield step('mktag', '--no-strict', data=headers + body)
    yield step('mktag', data=headers.replace(b'type commit', b'type tree') + tagger + body)
    yield step('mktag', data=headers + tagger + b'extra field\n' + body)
    yield step('-c', 'fsck.extraHeaderEntry=ignore', 'mktag', data=headers + tagger + b'extra field\n' + body)


def submodule_foreach(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    for path in ('lib/one', 'lib/one/inner', 'two words'):
        r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, path)
        r.setup('-C', path, '-c', 'maintenance.auto=false', 'commit', '-qm', path, '--allow-empty')
    r.write('lib/one/.gitmodules', b'[submodule "inner"]\n path = inner\n url = ./inner\n')
    r.setup('-C', 'lib/one', 'add', '.gitmodules', 'inner')
    r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '-qm', 'nested')
    r.write('.gitmodules', b'[submodule "first"]\n path = lib/one\n url = ./one\n'
                           b'[submodule "second"]\n path = two words\n url = ./two\n')
    r.setup('add', '.gitmodules', 'lib/one', 'two words')
    show = 'echo "$name:$path:$sm_path:$displaypath:$sha1:$GIT_DIR"'
    yield step('submodule', 'foreach', '--recursive', show)
    yield step('submodule', 'foreach', '--quiet', 'echo', 'two words', '--quiet')
    yield step('-C', 'lib', 'submodule', 'foreach', '--recursive', show)
    yield step('submodule', 'foreach', '--recursive', 'read x; echo "$x"', data=b'one\ninner\ntwo\n')
    yield step('submodule', 'foreach', 'exit 3')
    yield step('submodule--helper', 'get-default-remote', 'lib/one')
    r.setup('-C', 'lib/one/inner', 'remote', 'add', 'nested', 'https://example.org/second')
    yield step('submodule--helper', 'get-default-remote', 'lib/one/inner')
    r.setup('-C', 'lib/one', 'remote', 'add', 'upstream', 'https://example.org/first')
    yield step('-C', 'lib', 'submodule--helper', 'get-default-remote', '../lib/one')
    r.setup('config', 'submodule.first.active', 'true')
    r.setup('config', 'submodule.second.active', 'true')
    r.setup('-C', 'lib/one', 'config', 'submodule.inner.active', 'true')
    yield step('submodule', 'status', '--recursive')
    r.setup('-C', 'lib/one/inner', '-c', 'maintenance.auto=false', 'commit', '-qm', 'newer', '--allow-empty')
    yield step('submodule', 'status', '--recursive', '--cached', '--', 'lib/one')
    yield step('-C', 'lib', 'submodule', 'status', '--recursive')
    r.setup('submodule', 'absorbgitdirs')
    yield step('-C', 'lib/one', '--git-dir=.git', 'rev-parse', '--git-dir')
    yield step('submodule', 'foreach', '--recursive', show)
    r.setup('-C', 'lib/one/inner', 'tag', 'v2')
    yield step('submodule', 'status', '--recursive')
    r.setup('-C', 'lib/one', 'config', '-f', '.gitmodules', '--rename-section',
            'submodule.inner', 'submodule.renamed')
    yield step('submodule', 'foreach', '--recursive', show)


def submodule_add_clone(r):
    seed(r)
    r.env['GIT_DEFAULT_OBJECT_STORAGE_FORMAT'] = 'files'
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    template = r.root / 'empty-template'
    template.mkdir()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '-b', 'main', 'source')
    r.write('source/file', b'child\n')
    r.setup('-C', 'source', 'add', 'file')
    r.setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qm', 'source')
    r.setup('config', 'remote.origin.url', str(r.root))
    (r.root / 'occupied').mkdir()
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', './source', 'occupied')
    assert not any((r.root / 'occupied').iterdir())
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '--name', 'first', './source', 'lib/one')
    assert r.setup('config', 'submodule.first.url').strip() == bytes(r.root / 'source')
    assert r.setup('config', 'submodule.first.active') == b'true\n'
    assert r.setup('show', ':.gitmodules') == (r.root / '.gitmodules').read_bytes()
    assert r.setup('-C', 'lib/one', 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert (r.root / 'lib/one/file').read_bytes() == b'child\n'
    yield step('-c', 'protocol.file.allow=always', 'submodule', '--quiet', 'add', './source', 'two')
    assert r.setup('-C', 'two', 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    r.setup('-C', 'source', 'branch', 'stable')
    r.write('source/file', b'newer\n')
    r.setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qam', 'newer')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '--branch', 'stable', './source', 'three')
    assert r.setup('-C', 'three', 'symbolic-ref', 'HEAD') == b'refs/heads/stable\n'
    assert r.setup('-C', 'three', 'config', 'branch.stable.remote') == b'origin\n'
    assert r.setup('-C', 'three', 'config', 'branch.stable.merge') == b'refs/heads/stable\n'
    assert (r.root / 'three/file').read_bytes() == b'child\n'
    r.setup('clone', '-q', '--bare', '--ref-format=' + refs, 'source', 'bare.git')
    r.setup('-C', 'bare.git', 'config', 'remote.origin.url', '../source')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', './bare.git', 'four')
    assert r.setup('-C', 'four', 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert (r.root / 'four/file').read_bytes() == b'newer\n'
    yield step('submodule', 'status')


def submodule_helper_clone(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    template = r.root / 'empty-template'
    template.mkdir()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '-b', 'main', 'source')
    r.write('source/one', b'blob\n')
    r.setup('-C', 'source', 'add', 'one')
    r.setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qm', 'first')
    oid = r.setup('-C', 'source', 'rev-parse', 'HEAD').strip().decode('ascii')
    r.setup('config', 'remote.origin.url', str(r.root))
    r.write('.gitmodules', b'[submodule "child"]\n path = nested/sub\n url = ./source\n')
    r.setup('add', '.gitmodules')
    r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'nested/sub')
    r.setup('-C', 'source', 'branch', 'extra')
    yield step('-c', 'protocol.file.allow=always', 'submodule--helper', 'clone', '--path', 'nested/sub',
               '--name', 'child', '--url', str(r.root / 'source'), '--require-init', '--quiet', '--no-single-branch')
    assert r.setup('-C', 'nested/sub', 'rev-parse', 'refs/remotes/origin/extra').strip().decode('ascii') == oid
    assert not (r.root / 'nested/sub/one').exists()
    assert (r.root / 'nested/sub/.git').read_bytes().startswith(b'gitdir: ../')
    assert r.setup('-C', 'nested/sub', 'rev-parse', 'HEAD').strip().decode('ascii') == oid
    r.setup('-C', 'nested/sub', 'fsck', '--strict')


def submodule_clone(r):
    seed(r)
    r.env['GIT_DEFAULT_OBJECT_STORAGE_FORMAT'] = 'files'
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    template = r.root / 'empty-template'
    template.mkdir()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    for name in ('two', 'one'):
        path = 'sources/' + name
        r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, path)
        r.write(path + '/tracked', name.encode() + b'\n')
        r.setup('-C', path, 'add', 'tracked')
        if name == 'one':
            r.write(path + '/.gitmodules', b'[submodule "leaf"]\n path = nested/sub\n url = ../two\n')
            r.setup('-C', path, 'add', '.gitmodules')
            r.setup('-C', path, 'update-index', '--add', '--cacheinfo', '160000', oid, 'nested/sub')
        r.setup('-C', path, '-c', 'maintenance.auto=false', 'commit', '-qm', name)
        oid = r.setup('-C', path, 'rev-parse', 'HEAD').strip().decode('ascii')
    r.setup('config', 'remote.origin.url', str(r.root))
    r.write('.gitmodules', b'[submodule "child"]\n path = lib/one\n url = ./sources/one\n'
                           b'[submodule "second"]\n path = lib/two\n url = ./sources/two\n')
    r.setup('add', '.gitmodules')
    r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'lib/one')
    second = r.setup('-C', 'sources/two', 'rev-parse', 'HEAD').strip().decode('ascii')
    r.setup('update-index', '--add', '--cacheinfo', '160000', second, 'lib/two')
    r.setup('commit', '-qm', 'outer')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', '--recursive', '--jobs', '2')
    for path, name in [('lib/one', 'one'), ('lib/one/nested/sub', 'two'), ('lib/two', 'two')]:
        assert (r.root / path / 'tracked').read_bytes() == name.encode() + b'\n'
        assert (r.root / path / '.git').read_bytes().startswith(b'gitdir: ../')
        assert r.setup('-C', path, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
        r.setup('-C', path, 'fsck', '--strict')
    yield step('submodule', 'status', '--recursive')
    yield step('submodule', 'update', '--init', '--recursive', '--no-fetch')


def submodule_first_checkout(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    template = r.root / 'empty-template'
    template.mkdir()
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_DEFAULT_OBJECT_STORAGE_FORMAT='files',
                 GIT_TEMPLATE_DIR=str(template))
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, 'source')
    r.write('source/value', b'base\n')
    r.setup('-C', 'source', 'add', 'value')
    r.setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qm', 'base')
    base = r.setup('-C', 'source', 'rev-parse', 'HEAD').strip().decode('ascii')
    r.write('source/value', b'newer\n')
    r.setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qam', 'newer')
    r.setup('config', 'remote.origin.url', str(r.root))
    manifest = '[submodule]\n fetchJobs = 2\n'
    for strategy in ('merge', 'rebase'):
        manifest += f'[submodule "{strategy}"]\n path = {strategy}\n url = ./source\n update = {strategy}\n'
        r.setup('update-index', '--add', '--cacheinfo', '160000', base, strategy)
    r.write('.gitmodules', manifest.encode())
    r.setup('add', '.gitmodules')
    r.setup('commit', '-qm', 'two strategies')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'update', '--init', '--filter', 'blob:none')
    yield step('submodule', 'update', '--jobs', '2')
    for strategy in ('merge', 'rebase'):
        assert r.setup('-C', strategy, 'config', 'remote.origin.promisor') == b'true\n'
        assert r.setup('-C', strategy, 'config', 'remote.origin.partialclonefilter') == b'blob:none\n'
        assert r.setup('config', f'submodule.{strategy}.update').strip().decode('ascii') == strategy
        assert r.setup('-C', strategy, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD\n'
        assert (r.root / strategy / 'value').read_bytes() == b'base\n'


def submodule_add(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    for path in ('lib/one', 'two'):
        r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, path)
        r.write(path + '/file', b'child\n')
        r.setup('-C', path, 'add', 'file')
        r.setup('-C', path, '-c', 'maintenance.auto=false', 'commit', '-qm', path)
    yield step('submodule', 'add', '--name', 'first', '-b', 'main', 'https://example.org/first', 'lib/one')
    assert r.setup('config', 'submodule.first.url') == b'https://example.org/first\n'
    assert r.setup('config', 'submodule.first.active') == b'true\n'
    assert r.setup('show', ':.gitmodules') == (r.root / '.gitmodules').read_bytes()
    yield step('submodule', '--quiet', 'add', 'https://example.org/two.git')
    assert r.setup('config', 'submodule.two.url') == b'https://example.org/two.git\n'
    assert r.setup('show', ':.gitmodules') == (r.root / '.gitmodules').read_bytes()
    yield step('submodule', 'status')


def submodule_summary(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, 'lib/one')
    def change(name):
        r.write('lib/one/tracked', name.encode() + b'\n')
        r.setup('-C', 'lib/one', 'add', 'tracked')
        r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '-qm', name)
    change('start')
    change('second')
    r.setup('add', 'lib/one')
    yield step('submodule', 'summary')
    yield step('-C', 'lib', 'submodule', 'summary', 'one')
    r.setup('commit', '-qm', 'gitlink')
    change('next')
    change('last')
    yield step('submodule', 'summary', '--files')
    yield step('submodule', 'summary', '--summary-limit=1')
    r.setup('add', 'lib/one')
    yield step('submodule', 'summary', '--cached')
    r.setup('-C', 'lib/one', 'reset', '--hard', 'HEAD~2')
    yield step('submodule', 'summary', '--files', '-n', '1')
    yield step('submodule', 'summary', 'HEAD^')
    yield step('submodule', 'summary', '--files', '--cached')
    change('diverged')
    yield step('submodule', 'summary', '--files')
    yield step('submodule', 'summary', '--files', '-n', '2')
    blob = r.setup('hash-object', '-w', '--stdin', data=b'blob\n').strip().decode('ascii')
    r.setup('update-index', '--add', '--cacheinfo', '100644', blob, 'lib/one')
    yield step('submodule', 'summary', '--files')
    yield step('submodule', 'summary', '--cached')
    yield step('submodule', 'summary', '--for-status')
    (r.root / 'lib/one').rename(r.root / 'saved')
    r.write('lib/one', b'blob\n')
    yield step('submodule', 'summary')
    r.setup('commit', '-qm', 'replace with blob')
    (r.root / 'lib/one').unlink()
    (r.root / 'saved').rename(r.root / 'lib/one')
    r.setup('update-index', '--remove', '--force-remove', 'lib/one')
    r.setup('add', 'lib/one')
    yield step('submodule', 'summary', '--cached')


def submodule_deinit(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, 'lib/one')
    r.write('lib/one/tracked', b'base\n')
    r.setup('-C', 'lib/one', 'add', 'tracked')
    r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '-qm', 'base')
    r.write('.gitmodules', b'[submodule "child"]\n path = lib/one\n url = https://example.org/child\n')
    r.setup('add', '.gitmodules', 'lib/one')
    r.setup('-c', 'maintenance.auto=false', 'commit', '-qm', 'parent')
    r.setup('submodule', 'init')
    yield step('submodule', 'absorbgitdirs', 'lib/one')
    assert (r.root / 'lib/one/.git').read_bytes() == b'gitdir: ../../.git/modules/child\n'
    yield step('submodule', 'absorbgitdirs')
    r.setup('config', 'submodule.child.extra', 'gone')
    r.setup('config', 'submodule.child2.extra', 'kept')
    yield step('submodule', 'deinit')
    yield step('-C', 'lib', 'submodule', 'deinit', 'one')
    assert not list((r.root / 'lib/one').iterdir())
    assert r.setup('config', 'submodule.child2.extra') == b'kept\n'
    assert b'worktree' not in (r.root / '.git/modules/child/config').read_bytes().lower()
    yield step('submodule', 'deinit', '--all')
    (r.root / 'lib/one').rmdir()
    yield step('submodule', 'deinit', '-q', '--all')
    assert (r.root / 'lib/one').is_dir()


def submodule_fetch(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo)
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, 'source')
    def commit(value):
        r.write('source/value', value)
        r.setup('-C', 'source', 'add', 'value')
        r.setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qm', value.decode('ascii').strip())
        return r.setup('-C', 'source', 'rev-parse', 'HEAD').strip().decode('ascii')
    base = commit(b'base\n')
    permit = ('-c', 'protocol.file.allow=always', '-c', 'maintenance.auto=false')
    r.setup('config', 'remote.origin.url', str(r.root))
    r.setup(*permit, 'submodule', 'add', './source', 'child')
    r.setup('commit', '-qm', 'base child')
    tip = commit(b'tip\n')
    yield step(*permit, 'submodule', 'update', '--remote', 'child')
    assert r.setup('-C', 'child', 'rev-parse', 'HEAD').strip().decode('ascii') == tip
    assert (r.root / 'child/value').read_bytes() == b'tip\n'
    yield step(*permit, 'submodule', 'update', '--remote', 'child')
    yield step('submodule', 'update', '--no-fetch', 'child')
    assert r.setup('-C', 'child', 'rev-parse', 'HEAD').strip().decode('ascii') == base
    missing = commit(b'next\n')
    r.setup('update-index', '--cacheinfo', '160000', missing, 'child')
    yield step(*permit, 'submodule', 'update', 'child')
    assert r.setup('-C', 'child', 'rev-parse', 'HEAD').strip().decode('ascii') == missing
    assert (r.root / 'child/value').read_bytes() == b'next\n'
    last = commit(b'last\n')
    r.write('child/value', b'unstaged\n')
    yield step(*permit, 'submodule', 'update', '--remote', '--force', 'child')
    assert r.setup('-C', 'child', 'rev-parse', 'HEAD').strip().decode('ascii') == last
    assert (r.root / 'child/value').read_bytes() == b'last\n'
    r.setup(*permit, 'submodule', 'add', '--name', 'named', './source', 'other')
    r.setup('commit', '-qm', 'two children')
    newest = commit(b'newest\n')
    yield step(*permit, 'submodule', 'update', '--remote')
    for child in ('child', 'other'):
        assert r.setup('-C', child, 'rev-parse', 'HEAD').strip().decode('ascii') == newest
    yield step('submodule', 'update', '--no-fetch')
    for child, expected in (('child', missing), ('other', last)):
        assert r.setup('-C', child, 'rev-parse', 'HEAD').strip().decode('ascii') == expected
        r.setup('-C', child, 'fsck', '--strict')
    r.write('child/value', b'keep dirty\n')
    yield step('submodule', 'update', '--remote', '--no-fetch')
    assert (r.root / 'child/value').read_bytes() == b'keep dirty\n'
    assert (r.root / 'other/value').read_bytes() == b'newest\n'


def submodule_update(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, 'lib/one')
    r.write('lib/one/tracked', b'base\n')
    r.setup('-C', 'lib/one', 'add', 'tracked')
    r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '-qm', 'base')
    first = r.setup('-C', 'lib/one', 'rev-parse', 'HEAD')
    r.write('.gitmodules', b'[submodule "child"]\n path = lib/one\n url = https://example.org/child\n')
    r.setup('add', '.gitmodules', 'lib/one')
    yield step('submodule', 'update', 'lib/one')
    yield step('submodule', 'update', '--init', 'lib/one')
    assert r.setup('config', 'submodule.child.url') == b'https://example.org/child\n'
    r.setup('submodule', 'absorbgitdirs')
    yield step('submodule', 'update', '--init', '--recursive')
    r.write('lib/one/tracked', b'next\n')
    r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '-qam', 'next')
    r.write('lib/one/tracked', b'local changes\n')
    yield step('submodule', 'update', '--no-fetch', 'lib/one')
    assert (r.root / 'lib/one/tracked').read_bytes() == b'local changes\n'
    r.write('lib/one/tracked', b'next\n')
    yield step('submodule', 'update', '--no-fetch', '--checkout', '--', 'lib/one')
    assert r.setup('-C', 'lib/one', 'rev-parse', 'HEAD') == first
    assert (r.root / 'lib/one/tracked').read_bytes() == b'base\n'
    r.write('lib/one/tracked', b'changed\n')
    yield step('-C', 'lib', 'submodule', 'update', '--force', 'one')
    assert (r.root / 'lib/one/tracked').read_bytes() == b'base\n'
    r.setup('-C', 'lib/one', 'remote', 'add', 'source', 'https://example.org/child')
    r.setup('-C', 'lib/one', 'update-ref', 'refs/remotes/source/main', 'main')
    r.setup('-C', 'lib/one', 'symbolic-ref', 'refs/remotes/source/HEAD', 'refs/remotes/source/main')
    yield step('submodule', 'update', '--remote', '--no-fetch')
    assert (r.root / 'lib/one/tracked').read_bytes() == b'next\n'
    r.setup('config', 'submodule.child.branch', '.')
    yield step('submodule', 'update', '--remote', '-N', 'lib/one')
    r.setup('config', 'submodule.child.branch', 'missing')
    yield step('submodule', 'update', '--remote', '-N')
    r.setup('config', 'submodule.child.update', 'none')
    yield step('submodule', 'update')
    yield step('submodule', '--quiet', 'update', '--checkout')


def submodule_sync(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode('ascii')
    for path in ('lib/one', 'lib/one/inner', 'excluded'):
        r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, '--ref-format=' + refs, path)
        r.setup('-C', path, '-c', 'maintenance.auto=false', 'commit', '-qm', path, '--allow-empty')
    r.write('lib/one/.gitmodules', b'[submodule "inner"]\n path = inner\n url = ./inner\n')
    r.setup('-C', 'lib/one', 'add', '.gitmodules', 'inner')
    r.setup('-C', 'lib/one', '-c', 'maintenance.auto=false', 'commit', '-qm', 'nested')
    r.setup('-C', 'lib/one', 'config', 'submodule.inner.active', 'true')
    r.setup('-C', 'lib/one', 'remote', 'add', 'upstream', 'https://example.org/old')
    r.setup('-C', 'lib/one', 'config', 'branch.main.remote', 'upstream')
    r.write('.gitmodules', b'[submodule "first"]\n path = lib/one\n url = ../one\n'
                           b'[submodule "second"]\n path = excluded\n url = ../two\n')
    r.setup('add', '.gitmodules', 'lib/one', 'excluded')
    r.setup('config', 'remote.origin.url', 'https://example.org/projects/main')
    r.setup('config', 'submodule.active', 'lib/*')
    yield step('submodule', 'init')
    yield step('submodule', 'status')
    yield step('-C', 'lib', 'submodule', 'status', '../lib/one')
    yield step('submodule', 'sync', '--recursive')
    assert r.setup('-C', 'lib/one', 'config', 'remote.upstream.url') == b'https://example.org/projects/one\n'
    assert r.setup('-C', 'lib/one/inner', 'config', 'remote.origin.url') == b'https://example.org/projects/one/inner\n'
    r.setup('submodule', 'absorbgitdirs')
    yield step('submodule', 'set-url', 'lib/one', 'https://example.org/new')
    yield step('submodule', '--quiet', 'sync', '--recursive')
    assert r.setup('-C', 'lib/one/inner', 'config', 'remote.origin.url') == b'https://example.org/new/inner\n'
    yield step('submodule', 'init', 'excluded')
    yield step('submodule', 'status', 'excluded/')


def submodule_sparse(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip().decode('ascii')
    r.write('.gitmodules', b'[submodule "hidden"]\n path = sub\n url = ../other\n')
    r.setup('config', 'remote.origin.url', 'https://example.com/group/project')
    r.setup('add', '.gitmodules')
    r.setup('update-index', '--add', '--cacheinfo', '160000,' + oid + ',sub')
    r.setup('commit', '-qm', 'subproject')
    r.setup('sparse-checkout', 'set', '--no-cone', '/sub')
    assert not (r.root / '.gitmodules').exists()
    yield step('submodule', 'init')
    assert r.setup('config', 'submodule.hidden.url') == b'https://example.com/group/other\n'
    yield step('submodule', 'status')
    assert not (r.root / '.gitmodules').exists()


def submodule_unmerged(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip()
    stages = bytearray()
    manifest = bytearray()
    for name, first in ((b'one', 1), (b'two', 2)):
        manifest.extend(b'[submodule "' + name + b'"]\n path = ' + name + b'\n url = ./source\n')
        for stage in range(first, 4):
            stages.extend(b'160000 %s %d\t%s\n' % (oid, stage, name))
    r.write('.gitmodules', bytes(manifest))
    r.setup('add', '.gitmodules')
    r.setup('update-index', '--index-info', data=bytes(stages))
    yield step('submodule', 'status')
    yield step('submodule', 'status', '--cached', '--recursive', '--', 'two')
    yield step('submodule--helper', 'status', '--quiet')


def submodule_init(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip().decode('ascii')
    r.write('.gitmodules', b'[submodule "child"]\n\tpath = lib/one\n\turl = https://example.com/one\n\tupdate = merge\n')
    r.setup('add', '.gitmodules')
    r.setup('update-index', '--add', '--cacheinfo', '160000,' + oid + ',lib/one')
    yield step('submodule', 'status')
    yield step('submodule--helper', 'gitdir', 'child')
    yield step('submodule', 'init', '--', 'lib/one')
    assert r.setup('config', '--get', 'submodule.child.url') == b'https://example.com/one\n'
    assert r.setup('config', '--get', 'submodule.child.update') == b'merge\n'
    yield step('submodule--helper', 'init')
    yield step('submodule', '--cached', 'status')
    yield step('submodule--helper', 'status', '--quiet')
    yield step('submodule', 'set-branch', '-b', 'feature/a', 'lib/one')
    assert r.setup('config', '-f', '.gitmodules', 'submodule.child.branch') == b'feature/a\n'
    yield step('submodule--helper', 'set-branch', '--branch=.', 'lib/one')
    yield step('submodule', 'set-branch', '--default', 'lib/one')
    yield step('submodule', 'set-branch', '-d', 'lib/one')
    yield step('submodule', 'set-url', 'lib/one', 'https://example.com/changed')
    assert r.setup('config', 'submodule.child.url') == b'https://example.com/changed\n'
    r.setup('config', 'remote.origin.url', 'https://example.com/team/repo')
    yield step('submodule', 'set-url', 'lib/one', '../sibling')
    assert r.setup('config', 'submodule.child.url') == b'https://example.com/team/sibling\n'
    r.setup('config', 'remote.origin.url', 'host:project/repo')
    yield step('submodule', 'sync', 'lib/one')
    assert r.setup('config', 'submodule.child.url') == b'host:project/sibling\n'
    lock = r.write('.gitmodules.lock', b'held')
    before = (r.root / '.gitmodules').read_bytes()
    yield step('submodule', 'set-branch', '-b', 'locked', 'lib/one')
    assert (r.root / '.gitmodules').read_bytes() == before and lock.read_bytes() == b'held'


def server_info(r):
    seed(r)
    r.setup('tag', '-a', '-m', 'advertised', 'annotated')
    r.setup('repack', '-ad')
    r.setup('update-server-info', '-f')
    files = [r.root / '.git/info/refs', r.root / '.git/objects/info/packs']
    expected = [path.read_bytes() for path in files]
    assert b'refs/tags/annotated^{}' in expected[0] and b'P pack-' in expected[1]
    for path in files:
        path.unlink()
    stale = r.write('.git/info/rev-cache', b'obsolete')
    yield step('update-server-info')
    assert not stale.exists() and [p.read_bytes() for p in files] == expected
    original = [p.stat().st_ino for p in files]
    yield step('update-server-info')
    assert [p.stat().st_ino for p in files] == original
    yield step('update-server-info', '--force')
    assert [p.read_bytes() for p in files] == expected
    assert all(p.stat().st_ino != ino for p, ino in zip(files, original))


def for_each_repo(r):
    seed(r)
    yield step('for-each-repo', '--config=missing.list', '--', 'help', '--unknown')
    yield step('for-each-repo', '--config=a.b.')
    r.setup('config', '--add', 'test.paths', '.')
    r.setup('config', '--add', 'test.paths', '.')
    yield step('for-each-repo', '--config=test.paths', '--', 'rev-parse', 'HEAD')
    r.setup('config', '--add', 'test.failure', 'missing')
    r.setup('config', '--add', 'test.failure', '.')
    yield step('for-each-repo', '--config', 'test.failure', 'rev-parse', 'HEAD')
    yield step('for-each-repo', '--keep-going', '--config=test.failure', 'rev-parse', 'HEAD')


def hook(r):
    yield step('hook', 'run', '-h')
    yield step('hook', 'list', '-h')
    yield step('hook', 'run', '--unknown')
    yield step('-c', 'hook.broken.event=pre-commit', 'hook', 'list', 'pre-commit')
    yield step('-c', 'hook.broken.event=pre-commit', '-c', 'hook.broken.enabled=false', 'hook', 'list', 'pre-commit')
    yield step('-c', 'hook.jobs=-2', 'hook', 'run', '--ignore-missing', 'pre-commit')
    yield step('-c', 'hook.pre-commit.jobs=-5', 'hook', 'run', '--ignore-missing', 'pre-commit')
    yield step('-c', 'hook.named.command=true', '-c', 'hook.named.jobs=2',
               'hook', 'run', '--ignore-missing', 'pre-commit')
    yield step('-c', 'hook.custom.event=custom', '-c', 'hook.custom.command=true',
               'hook', 'run', '--allow-unknown-hook-name', 'custom')
    yield step('hook', 'list', 'pre-commit')
    yield step('hook', 'run', 'pre-commit')
    yield step('hook', 'run', '--ignore-missing', 'pre-commit')
    yield step('hook', 'run', 'custom-hook')
    r.write('bad-hooks/pre-commit', b'#!/no/such/interpreter\n').chmod(0o755)
    yield step('-c', 'core.hooksPath=bad-hooks', 'hook', 'run', 'pre-commit')
    r.write('input', b'abc\x00def\n')
    r.write('.git/hooks/custom-hook', b'''#!/bin/sh
printf 'traditional:%s:%s\\n' "$1" "$2" >>record
cat >>record
echo ran
exit 4
''').chmod(0o755)
    r.write('configured', b'''#!/bin/sh
printf 'configured:%s:%s\\n' "$1" "$2" >>record
cat >>record
exit 2
''').chmod(0o755)
    r.setup('config', 'hook.first.command', './configured')
    r.setup('config', 'hook.first.event', 'custom-hook')
    yield step('hook', 'list', '--allow-unknown-hook-name', '--show-scope', '-z', 'custom-hook')
    yield step('hook', 'run', '--allow-unknown-hook-name', '--to-stdin=input',
               'custom-hook', '--', 'two words', '--arg')
    assert (r.root / 'record').read_bytes() == (
        b'configured:two words:--arg\nabc\x00def\ntraditional:two words:--arg\nabc\x00def\n')
    r.setup('config', 'hook.first.enabled', 'false')
    yield step('hook', 'list', '--allow-unknown-hook-name', 'custom-hook')
    r.setup('config', 'hook.custom-hook.enabled', 'false')
    yield step('hook', 'list', '--allow-unknown-hook-name', '--show-scope', 'custom-hook')
    yield step('hook', 'run', '--allow-unknown-hook-name', 'custom-hook')


def verify(r):
    seed(r)
    r.setup('tag', '-a', 'unsigned', '-m', 'message')
    yield step('verify-tag', '-v', 'unsigned', 'HEAD', 'missing')
    yield step('verify-commit', '-v', 'HEAD', 'unsigned', 'missing')
    r.write('provider', b'''#!/bin/sh
case "$1" in
--status-fd=2)
    cat >>signed
    echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
    echo '-----BEGIN PGP SIGNATURE-----'
    echo fixture
    echo '-----END PGP SIGNATURE-----';;
--keyid-format=long)
    cat >>verified
    echo '[GNUPG:] NEWSIG'
    echo '[GNUPG:] GOODSIG ABC Test <test@example.org>'
    echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC';;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.program', './provider')
    r.setup('config', 'user.signingKey', 'selected')
    r.setup('commit', '--allow-empty', '-S', '-qm', 'signed')
    r.setup('tag', '-s', 'signed-tag', '-m', 'signed too')
    yield step('verify-commit', '-v', 'HEAD')
    yield step('verify-tag', '-v', 'signed-tag')
    yield step('commit-tree', '-S', '-m', 'plumbing', 'HEAD^{tree}')
    r.setup('replace', 'HEAD', 'HEAD^')
    r.setup('replace', 'signed-tag', 'unsigned')
    yield step('verify-commit', '-v', 'HEAD')
    yield step('verify-tag', '-v', 'signed-tag')
    yield step('-c', 'core.useReplaceRefs=false', 'verify-commit', '-v', 'HEAD')


cases = {'rest.submodule-unmerged': submodule_unmerged, 'rest.read-tree-directory-conflict': read_tree_directory_conflict, 'rest.read-tree-verify': read_tree_verify, 'rest.submodule-first-checkout': submodule_first_checkout, 'rest.submodule-fetch': submodule_fetch, 'rest.history-fixup': history_fixup, 'rest.submodule-add-clone': submodule_add_clone, 'rest.submodule-helper-clone': submodule_helper_clone, 'rest.submodule-clone': submodule_clone, 'rest.submodule-add': submodule_add, 'rest.submodule-summary': submodule_summary, 'rest.submodule-deinit': submodule_deinit, 'rest.submodule-update': submodule_update, 'rest.submodule-sync': submodule_sync, 'rest.submodule-sparse': submodule_sparse, 'rest.submodule-foreach': submodule_foreach, 'rest.submodule-init': submodule_init, 'rest.update-server-info': server_info, 'rest.for-each-repo': for_each_repo, 'rest.hook': hook, 'rest.aliases': aliases, 'rest.commit-tree': commit_tree,
         'rest.write-tree-cached': write_tree_cached, 'rest.ls-tree': ls_tree, 'rest.show-index': show_index, 'rest.verify': verify,
         'rest.remote-ext': remote_ext, 'rest.difftool': difftool, 'rest.backfill': backfill, 'rest.repo-info': repo_info, 'rest.repo-structure': repo_structure,
         'rest.credential': credential, 'rest.credential-store': credential_store,
         'rest.url-parse': url_parse, 'rest.fmt-merge-msg': fmt_merge_msg, 'rest.merge-one-file': merge_one_file, 'rest.format-rev': format_rev, 'rest.graft': graft, 'rest.replace': replace, 'rest.merge-index': merge_index, 'rest.mktag': mktag, 'rest.whatchanged': whatchanged, 'rest.merge-ours': merge_ours, 'rest.merge-recursive': merge_recursive, 'rest.merge-resolve': merge_resolve, 'rest.merge-octopus': merge_octopus,
         'rest.sparse-conflicts': sparse_conflicts, 'rest.sparse-child': sparse_child,
         'rest.sparse-index': sparse_index, 'rest.sparse-rules': sparse_rules, 'rest.sparse-reapply': sparse_reapply,
         'rest.sparse-modify': sparse_modify, 'rest.sparse-cleanup': sparse_cleanup, 'rest.sparse-clean': sparse_clean}
cases.update({f'rest.history-{action}': history_rewrite(action) for action in ('reword', 'split', 'drop', 'squash')})
cases.update({'rest.history-encoded': history_encoded, 'rest.history-signed': history_signed})
cases.update({f'rest.history-autosquash-{name}': history_autosquash(options, messages) for name, options, messages in (
    ('edit', (), ('one\n\nbody', 'two', 'fixup! one', 'squash! two\n\nmore')),
    ('amend', (), ('one', 'fixup! one', 'amend! one\n\nreplaced', 'squash! one\n\ntail', 'two')),
    ('amend-plain', ('--no-edit',), ('one', 'amend! one\n\nreplaced', 'two')),
    ('fixup-plain', ('--no-edit',), ('one', 'fixup! one', 'two')),
    ('squash-plain', ('--no-edit',), ('one', 'squash! one')),
    ('amend-later', ('--no-edit',), ('one', 'two', 'amend! two\n\nreplaced')),
    ('outside', (), ('one', 'fixup! elsewhere')),
    ('same-target', (), ('fixup! elsewhere', 'squash! elsewhere', 'two')),
)})
