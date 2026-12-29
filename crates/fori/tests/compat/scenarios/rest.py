from . import seed, step


def aliases(r):
    seed(r)
    yield step('version')
    yield step('--version')
    yield step('-v')
    yield step('version', '--build-options', '--no-build-options')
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
    yield step('hook', 'list', 'pre-commit')
    yield step('hook', 'run', 'pre-commit')
    yield step('hook', 'run', '--ignore-missing', 'pre-commit')
    yield step('hook', 'run', 'custom-hook')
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


cases = {'rest.submodule-sparse': submodule_sparse, 'rest.submodule-foreach': submodule_foreach, 'rest.submodule-init': submodule_init, 'rest.update-server-info': server_info, 'rest.for-each-repo': for_each_repo, 'rest.hook': hook, 'rest.aliases': aliases, 'rest.commit-tree': commit_tree,
         'rest.ls-tree': ls_tree, 'rest.show-index': show_index, 'rest.verify': verify,
         'rest.mktag': mktag, 'rest.whatchanged': whatchanged, 'rest.merge-ours': merge_ours,
         'rest.sparse-rules': sparse_rules, 'rest.sparse-reapply': sparse_reapply,
         'rest.sparse-modify': sparse_modify, 'rest.sparse-cleanup': sparse_cleanup}
