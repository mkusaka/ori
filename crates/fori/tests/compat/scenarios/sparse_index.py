"""Physical index form as observed through client commands."""
import os

from . import step


def shared_path(version):
    def scenario(r):
        r.setup('update-index', f'--index-version={version}')
        yield step('rev-parse', '--shared-index-path')
        # No machine-dependent inode or timestamp fields in an empty base.
        r.setup('update-index', '--split-index')
        yield step('rev-parse', '--shared-index-path')
        yield step('rev-parse', '--path-format=relative', '--shared-index-path')
        r.setup('update-index', '--no-split-index')
        yield step('rev-parse', '--shared-index-path')
    return scenario


def alternate(version):
    def scenario(r):
        blob = r.setup('hash-object', '-w', '--stdin', data=b'alternate\n').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{blob},file-in-alternate')
        r.setup('update-index', f'--index-version={version}')
        r.setup('update-index', '--split-index')
        git = r.root / '.git'
        alt = git / 'alternate'
        alt.mkdir()
        (git / 'index').rename(alt / 'index')
        shared, = git.glob('sharedindex.*')
        shared.rename(alt / shared.name)
        r.env['GIT_INDEX_FILE'] = str(alt / 'index')
        yield step('ls-files', '--cached')
        (alt / shared.name).rename(shared)
        yield step('ls-files', '--cached')
    return scenario


def materialized(version):
    def scenario(r):
        r.write('a', b'text\n')
        r.write('b', b'original-text\n')
        r.setup('add', 'a', 'b')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--no-cone', '/a')
        r.setup('update-index', f'--index-version={version}')
        yield step('grep', 'text')
        yield step('grep', '--cached', 'text')
        r.setup('update-index', '--assume-unchanged', 'b')
        yield step('grep', 'text')
        r.setup('update-index', '--no-assume-unchanged', 'b')
        r.write('b', b'new-text\n')
        yield step('grep', 'text')
        yield step('-c', 'sparse.expectFilesOutsideOfPatterns=true', 'grep', 'text')
        yield step('grep', '--cached', 'text')
    return scenario


def debug_flags(version):
    def scenario(r):
        blob = r.setup('hash-object', '-w', '--stdin', data=b'blob\n').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{blob},missing')
        r.setup('update-index', '--skip-worktree', 'missing')
        r.setup('update-index', f'--index-version={version}')
        yield step('ls-files', '--debug', 'missing')
        r.setup('update-index', '--assume-unchanged', 'missing')
        yield step('ls-files', '--debug', '-svz')
    return scenario


def move_batch(collapsed):
    def scenario(r):
        for path in ('in/a', 'in/b', 'in/dir/file', 'in/second/sub/file', 'in/dest/keep', 'out/hidden'):
            r.write(path, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--sparse-index' if collapsed else '--no-sparse-index', 'in')
        r.write('in/dir/file', b'staged\n')
        r.setup('add', 'in/dir/file')
        r.write('in/dir/file', b'local\n')
        r.write('in/dir/untracked', b'keep\n')
        # Force both clean sources to refresh even within the cached ctime second.
        for name in ('in/a', 'in/b'):
            os.utime(r.root / name, (1700000000,) * 2)
        yield step('mv', 'in/a', 'in/b', 'in/dest')
        yield step('mv', 'in/dir', 'in/second', 'in/dest')
        yield step('ls-files', '--sparse', '-st')
        assert r.setup('show', ':in/dest/dir/file') == b'staged\n'
        assert (r.root/'in/dest/dir/file').read_bytes() == b'local\n'
        assert (r.root/'in/dest/dir/untracked').read_bytes() == b'keep\n'
        assert not (r.root/'out').exists()
    return scenario


def move_outside(version):
    def scenario(r):
        r.write('inside/a', b'one\n')
        r.write('outside/b', b'two\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--cone', 'inside')
        r.setup('update-index', f'--index-version={version}')
        yield step('mv', 'inside/a', 'outside')
        yield step('mv', 'outside/b', 'inside')
        yield step('mv', 'outside', 'inside')
        r.write('outside/b', b'dirty\n')
        yield step('mv', '-k', 'outside/b', 'outside/c')
        yield step('-c', 'advice.updateSparsePath=false', 'mv', 'outside/b', 'inside')
    return scenario


def linked_sparse(version, form, detach):
    def scenario(r):
        r.setup('config', 'index.version', str(version))
        for path in ('top', 'in/file', 'out/file', 'out/second'):
            os.utime(r.write(path, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--no-cone' if form == 'pattern' else '--cone',
                '--sparse-index' if form == 'collapsed' else '--no-sparse-index', 'in')
        patterns = (r.root / '.git/info/sparse-checkout').read_bytes()
        yield step('worktree', 'add', '--detach' if detach else '--quiet', '../linked')
        linked = r.root.parent / 'linked'
        assert (linked / 'in/file').read_bytes() == b'base\n'
        assert not (linked / 'out').exists()
        registration = r.root / '.git/worktrees/linked'
        assert (registration / 'info/sparse-checkout').read_bytes() == patterns
        index = (registration / 'index').read_bytes()
        assert int.from_bytes(index[4:8], 'big') == max(version, 3)
        assert int.from_bytes(index[8:12], 'big') == (3 if form == 'collapsed' else 4)
        yield step('-C', '../linked', 'ls-files', '-t', '--sparse')
        yield step('-C', '../linked', 'sparse-checkout', 'set', '--cone', 'out')
        assert (linked / 'out/file').is_file() and not (linked / 'in').exists()
        assert (r.root / '.git/info/sparse-checkout').read_bytes() == patterns
        yield step('worktree', 'remove', '../linked')
        yield step('worktree', 'add', '--no-checkout', '--detach', '../linked')
        assert not (registration / 'index').exists()
        assert (registration / 'info/sparse-checkout').read_bytes() == patterns
        yield step('worktree', 'remove', '--force', '../linked')
    return scenario


def sparse_forward(version, cone, dirty, collapsed=False):
    def scenario(r):
        for path in ('in/file', 'out/file', 'other/file'):
            os.utime(r.write(path, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('checkout', '-qb', 'feature')
        for path in ('in/file', 'out/file'):
            os.utime(r.write(path, b'new\n'), (1577880010,) * 2)
        r.setup('commit', '-qam', 'change')
        r.setup('checkout', '-q', 'main')
        r.setup('update-index', f'--index-version={version}')
        flag = '--cone' if cone else '--no-cone'
        r.setup('sparse-checkout', 'set', flag, '--sparse-index' if collapsed else '--no-sparse-index', 'in')
        if dirty:
            os.utime(r.write('in/file', b'local\n'), (1577880020,) * 2)
        yield step('merge', 'feature')
        yield step('ls-files', '-t')
        yield step('status', '--porcelain')
        assert (r.root / 'in/file').read_bytes() == (b'local\n' if dirty else b'new\n')
        assert not (r.root / 'out/file').exists()
        assert r.setup('show', 'HEAD:out/file') == (b'base\n' if dirty else b'new\n')
    return scenario


def quiet_sparse(r):
    for name in ('inside/a', 'outside/b'):
        r.write(name, b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    r.env['GIT_ADVICE'] = 'false'
    yield step('mv', 'inside/a', 'outside')
    yield step('-c', 'advice.updateSparsePath=true', 'mv', 'inside/a', 'outside')
    assert (r.root/'inside/a').read_bytes() == b'tracked\n'
    r.setup('sparse-checkout', 'reapply', '--sparse-index')
    r.write('outside/untracked', b'keep\n')
    yield step('sparse-checkout', 'clean', '--dry-run')
    assert (r.root/'outside/untracked').read_bytes() == b'keep\n'


def clean_collapsed(r):
    for path in ('in/tracked', 'out/tracked'):
        r.write(path, b'keep\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    r.write('in/untracked', b'remove\n')
    r.write('extra/nested/file', b'remove\n')
    yield step('clean', '-fd')
    yield step('ls-files', '--sparse', '-t')
    assert not (r.root / 'extra').exists() and not (r.root / 'out').exists()
    assert (r.root / 'in/tracked').read_bytes() == b'keep\n'


def clone_sparse(r):
    for path in ('root', 'outside/file'):
        r.write(path, b'content\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    yield step('clone', '-q', '--sparse', '--template=', '--no-local', '--ref-format='+refs, '.', '../client')
    yield step('-C', '../client', 'ls-files', '-t')
    assert (r.base / 'client/root').is_file() and not (r.base / 'client/outside').exists()
    yield step('-C', '../client', 'sparse-checkout', 'reapply', '--no-cone')
    yield step('-C', '../client', 'sparse-checkout', 'list')


def switch_directories(r):
    for path in ('in/a', 'out/a', 'other/a'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'topic')
    r.setup('mv', 'out/a', 'other/b')
    r.write('out/b', b'new\n')
    r.write('in/a', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'changed')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('switch', 'main')
    yield step('checkout', 'topic')
    yield step('ls-files', '-s', '--sparse')
    assert r.setup('write-tree') == r.setup('rev-parse', 'HEAD^{tree}')
    assert not (r.root / 'out').exists() and not (r.root / 'other').exists()
    yield step('reset', '--mixed', 'main')
    yield step('ls-files', '-s', '--sparse')
    assert r.setup('write-tree') == r.setup('rev-parse', 'main^{tree}')


def overlay_selected(r):
    for path in ('in/old', 'out/a'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('rm', 'in/old')
    r.write('in/new', b'new\n')
    r.write('out/a', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'changed')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('checkout', 'HEAD^', '--', 'in')
    assert (r.root / 'in/old').is_file() and (r.root / 'in/new').is_file()
    yield step('restore', '--source=HEAD^', '--staged', 'out/a')
    assert not (r.root / 'out').exists()
    yield step('write-tree')


def replay_sparse(rebase, collapsed):
    def scenario(r):
        for path in ('in/a', 'in/b', 'out/file'):
            r.write(path, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('checkout', '-qb', 'topic')
        r.write('in/a', b'topic\n')
        r.setup('commit', '-qam', 'topic')
        r.setup('checkout', '-q', 'main')
        r.write('in/b', b'main\n')
        r.setup('commit', '-qam', 'main')
        r.setup('sparse-checkout', 'set', '--sparse-index' if collapsed else '--no-sparse-index', 'in')
        if rebase:
            yield step('rebase', 'topic')
        else:
            yield step('cherry-pick', 'topic')
        assert (r.root / 'in/a').read_bytes() == b'topic\n'
        if not rebase:
            yield step('revert', '--no-edit', 'HEAD')
            assert (r.root / 'in/a').read_bytes() == b'base\n'
        yield step('ls-files', '-s', '--sparse')
        assert (r.root / 'in/b').read_bytes() == b'main\n'
        assert not (r.root / 'out').exists()
    return scenario


def stash_blocked(version, cone):
    def scenario(r):
        for name in ('subdir/A', 'out/untouched', 'out/removeme', 'out/modified'):
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.write('subdir/A', b'added\n')
        r.write('out/addme', b'new\n')
        r.write('out/modified', b'stash\n')
        (r.root / 'out/removeme').unlink()
        r.setup('add', 'out/addme')
        r.setup('stash', 'push')
        flag = '--cone' if cone else '--no-cone'
        r.setup('sparse-checkout', 'set', flag, '--no-sparse-index', 'subdir')
        os.utime(r.write('out/modified', b'in the way\n'), (1577880020,) * 2)
        yield step('stash', 'apply')
        yield step('ls-files', '-t')
        assert (r.root / 'out/modified').read_bytes() == b'in the way\n'
        assert (r.root / 'subdir/A').read_bytes() == b'base\n'
        assert not (r.root / 'out/addme').exists()
        assert not (r.root / 'out/removeme').exists()
        assert not (r.root / 'out/untouched').exists()
    return scenario


def move_directory(version, form):
    def scenario(r):
        paths = ('sub/d', 'sub/dir/e', 'sub/dir2/e', 'outside/file', 'outside/nested/f')
        for path in paths:
            os.utime(r.write(path, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        if form == 'incoming':
            r.setup('sparse-checkout', 'set', '--cone', 'sub')
            yield step('mv', 'outside', 'sub')
            yield step('mv', '--sparse', 'outside', 'sub')
            assert (r.root / 'sub/outside/nested/f').read_bytes() == b'base\n'
        else:
            flag = '--cone' if form == 'cone' else '--no-cone'
            r.setup('sparse-checkout', 'set', flag, 'sub/dir', 'sub2/dir')
            for path in ('sub/d', 'sub/dir2/e'):
                os.utime(r.write(path, b'local\n'), (1577880010,) * 2)
            yield step('mv', 'sub', 'sub2')
            yield step('mv', '--sparse', 'sub', 'sub2')
            assert (r.root / 'sub2/dir2/e').read_bytes() == b'local\n'
            assert not (r.root / 'sub').exists()
        yield step('ls-files', '-t')
        yield step('commit', '-qm', 'move directory')
        yield step('status', '--porcelain')
    return scenario


def move_outgoing(version, form):
    def scenario(r):
        paths = ['sub/d', 'sub/dir/e', 'sub/dir/e2', 'sub/dir/e3', 'outside/file']
        if form == 'overwrite':
            paths.append('outside/dir/e2')
        for name in paths:
            os.utime(r.write(name, name.encode() + b'\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', 'sub')
        (r.root / 'sub/dir/deep').mkdir()
        if form == 'dirty':
            for path in ('sub/dir/e2', 'sub/dir/e3'):
                os.utime(r.write(path, b'local\n'), (1577880010,) * 2)
        yield step('mv', 'sub/dir', 'outside')
        yield step('mv', '--sparse', 'sub/dir', 'outside')
        if form == 'overwrite':
            assert (r.root / 'sub/dir/e').exists()
            yield step('mv', '--sparse', '-f', 'sub/dir', 'outside')
        assert not (r.root / 'sub/dir').exists()
        assert not (r.root / 'outside/dir/e').exists()
        if form == 'dirty':
            assert (r.root / 'outside/dir/e2').read_bytes() == b'local\n'
            assert (r.root / 'outside/dir/e3').read_bytes() == b'local\n'
        yield step('ls-files', '-t')
        yield step('commit', '-qm', 'move out')
        assert r.setup('show', 'HEAD:outside/dir/e2') == b'sub/dir/e2\n'
        yield step('status', '--porcelain')
    return scenario


def move_dirty(version):
    def scenario(r):
        for name in ('inside/a', 'outside/b'):
            os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', 'inside')
        os.utime(r.write('inside/a', b'local changes\n'), (1577880010,) * 2)
        yield step('mv', 'inside/a', 'outside')
        yield step('mv', '--sparse', 'inside/a', 'outside')
        yield step('ls-files', '-t')
        assert (r.root / 'outside/a').read_bytes() == b'local changes\n'
        assert not (r.root / 'inside/a').exists()
    return scenario


def move_force(link):
    def scenario(r):
        for path in ('inside/b', 'outside/b', 'sentinel'):
            os.utime(r.write(path, path.encode() + b'\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
        dest = r.root / 'inside/b'
        alias = r.root / 'keep'
        if link:
            dest.unlink()
            dest.symlink_to('../sentinel')
        else:
            dest.write_bytes(b'local edits\n')
        os.link(dest, alias, follow_symlinks=False)
        before = alias.lstat()
        yield step('mv', '--sparse', 'outside/b', 'inside')
        assert os.path.samestat(before, dest.lstat()) and alias.lstat().st_nlink == 2
        yield step('mv', '--sparse', '--force', 'outside/b', 'inside')
        assert not dest.is_symlink() and dest.read_bytes() == b'outside/b\n'
        assert os.path.samestat(before, alias.lstat()) and alias.lstat().st_nlink == 1
        if link:
            assert os.readlink(alias) == '../sentinel'
        else:
            assert alias.read_bytes() == b'local edits\n'
        assert (r.root / 'sentinel').read_bytes() == b'sentinel\n'
        assert not (r.root / 'outside').exists()
        assert not list((r.root / '.git').glob('.fori-stage-*'))
        yield step('ls-files', '-t')
        yield step('status', '--porcelain')
    return scenario


def move_sparse(version, cone):
    def scenario(r):
        for path in ('inside/a', 'inside/c', 'outside/b', 'outside/c'):
            file = r.write(path, path.encode() + b'\n')
            # Incoming mv carries the skipped source stat until status refreshes it.
            if cone and path.startswith('outside/'):
                os.utime(file, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        if cone:
            r.setup('sparse-checkout', 'set', '--cone', 'inside')
            yield step('mv', '--sparse', 'outside/b', 'inside')
            yield step('mv', '--sparse', 'outside/c', 'inside')
            yield step('mv', '--sparse', '--force', 'outside/c', 'inside')
            yield step('mv', '--sparse', 'inside/a', 'outside/a')
        else:
            r.setup('sparse-checkout', 'set', '--no-cone', '/inside/')
            r.write('outside/b', b'changed\n')
            yield step('mv', '--sparse', 'outside/b', 'outside/moved')
            # Force mv to refresh the renamed entry even within the same ctime second.
            os.utime(r.root / 'inside/a', (1577880000,) * 2)
            yield step('mv', '--sparse', 'inside/a', 'outside/c')
            assert (r.root / 'outside/moved').read_bytes() == b'changed\n'
        yield step('ls-files', '-t')
        if cone:
            for path in ('inside/b', 'inside/c'):
                assert b'mtime: 1577880000:0' in r.setup('ls-files', '--debug', path)
        yield step('status', '--porcelain')
        if cone:
            for path in ('inside/b', 'inside/c'):
                file = r.root / path
                assert file.read_bytes() == f'outside/{file.name}\n'.encode()
                disk = file.stat()
                cached = r.setup('ls-files', '--debug', path).splitlines()
                for key, stamp in (('ctime', disk.st_ctime_ns), ('mtime', disk.st_mtime_ns)):
                    seconds, nanos = divmod(stamp, 10**9)
                    assert f'  {key}: {seconds}:{nanos}'.encode() in cached, cached
    return scenario


def index_objects(version):
    def scenario(r):
        for name in ('deep/a', 'folder1/a', 'other/b'):
            r.write(name, name.encode() + b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'deep')
        image = r.root / '.git/index'
        before = image.read_bytes()
        yield step('ls-files', 'deep/a')
        yield step('cat-file', '-p', ':deep/a')
        yield step('cat-file', '-p', ':folder1/a')
        yield step('cat-file', '--batch', data=b':deep/a\n:folder1/a\n:other/b\n:folder1/a\n')
        yield step('-c', 'advice.sparseIndexExpanded=false', 'cat-file', '-p', ':0:folder1/a')
        yield step('cat-file', '-p', ':folder1/missing')
        yield step('cat-file', '-p', ':1:folder1/a')
        yield step('rev-parse', ':1:folder1/a')
        yield step('rev-parse', ':folder1/a', ':other/b', ':deep/a')
        assert image.read_bytes() == before
    return scenario


def intent_outside(version, collapsed, sibling=True):
    def scenario(r):
        names = ['in/file', 'out/file']
        if sibling:
            names.append('other/file')
        for name in names:
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        form = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', form, 'in', 'out')
        os.utime(r.write('out/newita', b'new\n'), (1577880010,) * 2)
        yield step('add', '-N', 'out/newita')
        yield step('sparse-checkout', 'set', 'in')
        yield step('ls-files', '--error-unmatch', 'out/newita')
        yield step('ls-files', '--sparse', '-t')
        yield step('status', '--porcelain')
        assert (r.root / 'out/newita').read_bytes() == b'new\n'
        assert not (r.root / 'out/file').exists()
        yield step('reset', '--hard')
        assert not (r.root / 'out/newita').exists()
        yield step('ls-files', '--sparse', '-t')
    return scenario


def explicit_outside(version, intent=False):
    def scenario(r):
        for name in ('inside/a', 'outside/b', 'outside/sub/c', 'other/d'):
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        if intent:
            os.utime(r.write('outside/newita', b'new\n'), (1577880010,) * 2)
            yield step('add', '--sparse', '-N', 'outside/newita')
            yield step('status', '--porcelain', '--', 'outside/newita')
            assert r.setup('show', ':outside/newita') == b''
            return
        yield step('add', '--sparse', 'outside/b')
        os.utime(r.write('outside/b', b'changed\n'), (1577880010,) * 2)
        yield step('add', '--sparse', 'outside/b')
        yield step('ls-files', '--sparse', '-t')
        os.utime(r.write('other/d', b'changed\n'), (1577880020,) * 2)
        yield step('-c', 'advice.sparseIndexExpanded=false', 'add', '--sparse', 'other/d')
        yield step('commit', '-qm', 'explicit')
        assert r.setup('show', 'HEAD:outside/b') == b'changed\n'
        assert not (r.root / 'outside/sub').exists()
    return scenario


def sibling_refresh(version):
    def scenario(r):
        for path in ('a', 'inside/b', 'folder1/a', 'folder1/sub/c', 'folder2/d'):
            r.write(path, b'content\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        r.write('folder1/.gitattributes', b'a -crlf myAttr\n')
        yield step('add', '--sparse', 'folder1/.gitattributes')
        r.write('folder1/a', b'content\n')
        yield step('commit', '-m', 'add .gitattributes')
        yield step('ls-files', '--sparse', '-t')
    return scenario


def cached_split(version):
    def scenario(r):
        blob = r.setup('hash-object', '-w', '--stdin', data=b'content\n').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{blob},a')
        r.setup('update-index', f'--index-version={version}')
        r.setup('update-index', '--split-index')
        yield step('diff', '--cached', '--raw', '-z')
        yield step('grep', '--cached', 'content')
    return scenario


def split_write(version):
    def scenario(r):
        blob = r.setup('hash-object', '-w', '--stdin', data=b'content\n').strip().decode()
        r.setup('config', 'splitIndex.maxPercentChange', '100')
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{blob},a')
        r.setup('update-index', f'--index-version={version}')
        yield step('update-index', '--split-index')
        yield step('rev-parse', '--shared-index-path')
        yield step('update-index', '--add', '--cacheinfo', f'100644,{blob},b')
        yield step('update-index', '--cacheinfo', f'100755,{blob},a')
        yield step('update-index', '--force-remove', 'a')
        yield step('update-index', '--add', '--cacheinfo', f'100644,{blob},a')
        yield step('ls-files', '--stage')
        yield step('update-index', '--no-split-index')
        yield step('rev-parse', '--shared-index-path')
    return scenario


def split_policy(version):
    def scenario(r):
        blob = r.setup('hash-object', '-w', '--stdin', data=b'content\n').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{blob},a')
        r.setup('update-index', f'--index-version={version}')
        r.setup('config', 'core.splitIndex', 'true')
        r.setup('config', 'splitIndex.maxPercentChange', '0')
        r.setup('config', 'splitIndex.sharedIndexExpire', 'never')
        for path in ('b', 'c', 'd'):
            yield step('update-index', '--add', '--cacheinfo', f'100644,{blob},{path}')
        r.setup('config', 'splitIndex.sharedIndexExpire', 'now')
        yield step('update-index', '--force-remove', 'c')
        yield step('rev-parse', '--shared-index-path')
        r.setup('config', 'core.splitIndex', 'false')
        yield step('update-index', '--force-remove', 'b')
        yield step('rev-parse', '--shared-index-path')
    return scenario


def split_merge(version):
    def scenario(r):
        blob = r.setup('hash-object', '-w', '--stdin', data=b'content\n').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{blob},a')
        r.setup('commit', '-qm', 'base')
        r.setup('config', 'splitIndex.maxPercentChange', '100')
        r.setup('update-index', f'--index-version={version}')
        r.setup('update-index', '--split-index')
        r.write('a', b'changed\n')
        yield step('read-tree', '-m', 'HEAD')
        yield step('ls-files', '--stage')
        yield step('rev-parse', '--shared-index-path')
    return scenario


def manually_skipped(version, dirty):
    def scenario(r):
        r.write('a', b'base\n')
        r.setup('add', 'a')
        r.setup('commit', '-qm', 'base')
        r.write('a', b'changed\n')
        r.write('b', b'added\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'next')
        r.setup('update-index', f'--index-version={version}')
        r.setup('update-index', '--skip-worktree', 'a', 'b')
        for name in ('a', 'b'):
            if dirty:
                r.write(name, b'local edits\n')
            else:
                (r.root / name).unlink()
        if dirty:
            yield step('rm', 'a')
            yield step('rm', '--ignore-unmatch', 'a')
        yield step('read-tree', '-m', '-u', 'HEAD^')
        yield step('ls-files', '-t')
        if dirty:
            assert (r.root / 'a').read_bytes() == b'local edits\n'
        else:
            yield step('diff-index', '--cached', '--exit-code', 'HEAD', '--diff-filter=D', '--', 'b')
    return scenario


def read_prefix_missing_parent(r):
    r.write('one', b'one\n')
    r.setup('add', 'one')
    r.setup('commit', '-qm', 'source')
    rules = r.write('missing/deep/.gitattributes', b'new/* filter=staged\n')
    r.setup('add', 'missing')
    rules.unlink()
    rules.parent.rmdir()
    rules.parent.parent.rmdir()
    r.write('.gitattributes', b'missing/deep/new/* filter=wrong\n')
    r.setup('config', 'filter.wrong.smudge', 'echo wrong >>.git/calls; cat')
    r.setup('config', 'filter.staged.smudge', 'echo %f >>.git/calls; cat')
    yield step('read-tree', '--prefix=missing/deep/new/', '-u', 'HEAD')
    assert (r.root / '.git/calls').read_bytes() == b'missing/deep/new/one\n'
    assert not rules.exists()
    assert r.setup('show', ':missing/deep/.gitattributes') == b'new/* filter=staged\n'


def read_prefix_rules(r):
    r.write('one', b'one\n')
    r.write('two', b'two\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.write('.gitattributes', b'dir/new/* filter=staged\n')
    r.setup('add', '.gitattributes')
    r.write('.gitattributes', b'dir/new/* filter=wrong\n')
    r.write('dir/.gitattributes', b'new/two filter=local\n')
    for driver in ('staged', 'wrong', 'local'):
        r.setup('config', f'filter.{driver}.smudge', f'echo {driver} %f >>.git/calls; cat')
    yield step('read-tree', '--prefix=dir/new/', '-u', 'HEAD')
    assert (r.root / '.git/calls').read_bytes() == b'staged dir/new/one\nlocal dir/new/two\n'
    assert r.setup('show', ':.gitattributes') == b'dir/new/* filter=staged\n'
    assert (r.root / '.gitattributes').read_bytes() == b'dir/new/* filter=wrong\n'


def read_prefix_filter(r):
    r.write('dir/a', b'original\n')
    r.write('plain', b'plain\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.write('.git/info/attributes', b'vendor/dir/* text eol=crlf filter=expand\n')
    r.setup('config', 'filter.expand.required', 'true')
    r.setup('config', 'filter.expand.clean', 'cat')
    r.setup('config', 'filter.expand.smudge', 'echo %f >>.git/receipt; sed "s/^/expanded:/"')
    yield step('read-tree', '--prefix=vendor/', '-u', 'HEAD')
    assert (r.root / '.git/receipt').read_bytes() == b'vendor/dir/a\n'
    assert (r.root / 'vendor/dir/a').read_bytes() == b'expanded:original\r\n'
    assert (r.root / 'vendor/plain').read_bytes() == b'plain\n'
    assert r.setup('show', ':vendor/dir/a') == b'original\n'
    yield step('ls-files', '--stage')


def read_prefix(r):
    r.write('nested/file', b'original\n')
    r.write('tool', b'#!/bin/sh\n')
    (r.root / 'tool').chmod(0o755)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'source')
    r.write('nested/file', b'staged\n')
    r.setup('add', 'nested/file')
    r.write('nested/file', b'local\n')
    # A retry can find empty directories left by a failed checkout.
    (r.root / 'vendor/lib/nested').mkdir(parents=True)
    yield step('read-tree', '--prefix=vendor/lib/', '-u', 'HEAD')
    yield step('ls-files', '--stage')
    assert r.setup('show', ':nested/file') == b'staged\n'
    assert (r.root / 'nested/file').read_bytes() == b'local\n'
    assert (r.root / 'vendor/lib/nested/file').read_bytes() == b'original\n'
    assert (r.root / 'vendor/lib/tool').stat().st_mode & 0o111


def read_tree_shrink(collapsed):
    def scenario(r):
        for name in ('inside/a', 'inside/deeper/b', 'inside/dirty', 'inside/missing', 'other/c'):
            os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
        r.write('.gitignore', b'inside/local\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'tracked')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        r.write('inside/dirty', b'local edit\n')
        r.write('inside/local', b'ignored\n')
        (r.root/'inside/missing').unlink()
        r.write('.git/info/sparse-checkout', b'/*\n!/*/\n')
        yield step('read-tree', '-mu', 'HEAD')
        yield step('ls-files', '--sparse', '-t')
        assert not (r.root/'inside/a').exists() and not (r.root/'inside/deeper').exists()
        assert (r.root/'inside/dirty').read_bytes() == b'local edit\n'
        assert (r.root/'inside/local').read_bytes() == b'ignored\n'
        assert not (r.root/'inside/missing').exists() and not (r.root/'other').exists()
    return scenario


def read_tree_reinclude(r):
    for name in ('inside/a', 'inside/deeper/b', 'other/c'):
        os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    r.write('.git/info/sparse-checkout', b'/*\n!/*/\n')
    yield step('read-tree', '-mu', 'HEAD')
    assert not (r.root/'inside').exists()
    r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/inside/\n')
    yield step('read-tree', '-mu', 'HEAD')
    yield step('ls-files', '--sparse', '-t')
    assert (r.root/'inside/a').read_bytes() == (r.root/'inside/deeper/b').read_bytes() == b'tracked\n'
    assert not (r.root/'other').exists()


def read_tree_reappeared(r):
    for name in ('inside/a', 'outside/b', 'outside/c'):
        r.write(name, b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    r.write('outside/b', b'preserve\n')
    r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/outside/\n')
    yield step('read-tree', '-mu', 'HEAD')
    yield step('ls-files', '-t')
    assert (r.root/'outside/b').read_bytes() == b'preserve\n'
    assert (r.root/'outside/c').read_bytes() == b'tracked\n'
    assert not (r.root/'inside').exists()


def read_patterns(version, collapsed):
    def scenario(r):
        for name in ('inside/a', 'outside/b', 'other/c'):
            os.utime(r.write(name, b'tracked\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        if collapsed:
            r.write('.git/info/sparse-checkout', b'/*\n!/*/\n')
            yield step('read-tree', '-mu', 'HEAD')
            yield step('ls-files', '--sparse', '-t')
            return
        r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/outside/\n')
        yield step('read-tree', '-mu', 'HEAD')
        yield step('ls-files', '--sparse', '-t')
        assert (r.root / 'outside/b').read_bytes() == b'tracked\n'
        assert not (r.root / 'inside/a').exists()
        for pattern in (b'!/inside/missing/*/', b'/inside/**', b'/inside/\n!/inside/*/\n/inside/'):
            r.write('.git/info/sparse-checkout', b'/*\n!/*/\n' + pattern + b'\n')
            yield step('read-tree', '-mu', 'HEAD')
            yield step('ls-files', '-t')
        r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/inside/\n!/inside/*/\n/inside/\\*/\n')
        yield step('sparse-checkout', 'list')
    return scenario


def change_patterns(version):
    def scenario(r):
        r.write('a', b'base\n')
        r.write('b', b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('switch', '-qc', 'feature')
        r.write('b', b'other\n')
        r.setup('commit', '-qam', 'change')
        r.setup('update-index', f'--index-version={version}')
        r.setup('config', 'core.sparseCheckout', 'true')
        r.write('.git/info/sparse-checkout', b'!/*\n/a\n')
        yield step('checkout', 'main')
        yield step('ls-files', '-t')
        assert not (r.root / 'b').exists()
        r.write('.git/info/sparse-checkout', b'/*\n')
        yield step('checkout', '-B', 'main')
        yield step('ls-files', '-t')
        assert (r.root / 'b').read_bytes() == b'base\n'
    return scenario


def populated_gitlink(version):
    def scenario(r):
        r.write('a', b'one\n')
        r.write('b', b'two\n')
        refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
        r.setup('init', '-q', f'--object-format={r.algo}', f'--ref-format={refs}', 'module')
        r.write('module/nested', b'keep\n')
        r.setup('-C', 'module', 'add', 'nested')
        r.setup('-C', 'module', 'commit', '-qm', 'nested')
        r.setup('add', 'a', 'b', 'module')
        r.setup('commit', '-qm', 'base')
        r.setup('branch', 'other')
        r.write('b', b'changed\n')
        r.setup('commit', '-qam', 'second')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--no-cone', '/*', '!b', '!/*/')
        yield step('checkout', 'other')
        yield step('-c', 'sparse.expectFilesOutsideOfPatterns=true', 'ls-files', '-t')
        assert (r.root / 'module/nested').read_bytes() == b'keep\n'
        assert not (r.root / 'b').exists()
    return scenario


def status_conversion(version):
    def scenario(r):
        for path in ('inside/a', 'outside/b', 'outside/c'):
            r.write(path, b'tracked\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        yield step('-c', 'index.sparse=false', 'status')
        yield step('-c', 'index.sparse=false', 'ls-files', '--sparse', '-t')
        yield step('status')
        yield step('ls-files', '--sparse', '-t')
    return scenario


def checkout_skipped(version, collapsed):
    def scenario(r):
        for path in ('inside/a', 'outside/b', 'outside/c'):
            r.write(path, path.encode() + b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        yield step('checkout-index', '--', 'outside/')
        yield step('checkout-index', '--', 'outside/b')
        yield step('checkout-index', '--all')
        assert not (r.root / 'outside').exists()
        yield step('checkout-index', '--ignore-skip-worktree-bits', '--all')
        yield step('ls-files', '-t')
        yield step('-c', 'sparse.expectFilesOutsideOfPatterns=true', 'ls-files', '-t')
        assert (r.root / 'outside/b').read_bytes() == b'outside/b\n'
    return scenario


def checkout_refresh(collapsed, mode):
    def scenario(r):
        for path in ('inside/a', 'outside/b', 'outside/c', 'other/d'):
            os.utime(r.write(path, path.encode() + b'\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        hook = r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>.git/calls\n')
        hook.chmod(0o755)
        calls = r.root / '.git/calls'
        before = (r.root / '.git/index').read_bytes()
        inside = r.write('inside/a', b'local change\n')
        outside = r.root / 'outside/b'
        if mode == 'partial':
            yield step('checkout-index', '-fuz', '--stdin', data=b'inside/a\0outside/b\0')
            assert inside.read_bytes() == b'inside/a\n' and not outside.exists()
            assert not calls.exists() and (r.root / '.git/index').read_bytes() == before
            return
        if mode in ('present', 'unselected', 'expect'):
            r.write('outside/b', b'outside change\n')
        if mode == 'blocked':
            blocker = r.write('outside', b'untracked\n')
            identity = blocker.stat()
            yield step('checkout-index', '-afu')
            assert inside.read_bytes() == b'inside/a\n'
            assert os.path.samestat(identity, blocker.stat()) and blocker.read_bytes() == b'untracked\n'
        elif mode == 'ignore':
            yield step('checkout-index', '-fu', '--ignore-skip-worktree-bits', 'outside/b')
            assert inside.read_bytes() == b'local change\n' and outside.read_bytes() == b'outside/b\n'
        elif mode == 'all':
            yield step('checkout-index', '-afu', '--ignore-skip-worktree-bits')
            assert inside.read_bytes() == b'inside/a\n' and outside.read_bytes() == b'outside/b\n'
            assert (r.root / 'other/d').read_bytes() == b'other/d\n'
        elif mode == 'present':
            yield step('checkout-index', '-afu')
            assert inside.read_bytes() == b'inside/a\n' and outside.read_bytes() == b'outside/b\n'
        else:
            opts = ('-c', 'sparse.expectFilesOutsideOfPatterns=true') if mode == 'expect' else ()
            yield step(*opts, 'checkout-index', '-fu', '--stdin', data=b'inside/a\n')
            assert inside.read_bytes() == b'inside/a\n'
            if mode == 'included':
                assert not outside.exists()
            else:
                assert outside.read_bytes() == b'outside change\n'
        assert calls.read_bytes() == b'0 0\n'
        if mode != 'all':
            assert not (r.root / 'outside/c').exists() and not (r.root / 'other').exists()
        # Inspect the published skip bits without clearing them on this read.
        listing = ('-c', 'sparse.expectFilesOutsideOfPatterns=true', 'ls-files', '--sparse', '-t')
        rows = r.setup(*listing).splitlines()
        if mode in ('present', 'unselected'):
            assert b'H outside/b' in rows and b'S outside/c' in rows
        else:
            assert (b'S outside/' if collapsed else b'S outside/b') in rows
        assert (b'S other/' if collapsed else b'S other/d') in rows
        yield step(*listing)
    return scenario


def checkout_unmerged(version, mode):
    def scenario(r):
        for path in ('inside/a', 'away/x', 'away/y', 'far/z', 'one', 'two'):
            os.utime(r.write(path, path.encode() + b'\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        ids = [r.setup('rev-parse', ':' + name).strip() for name in ('one', 'two')]
        names = ['one'] if mode != 'many' else ['one', 'p', 'q', 'r', 's', 't']
        rows = b''.join(b'100644 ' + oid + f' {stage}\t{name}\n'.encode()
                        for name in names for stage, oid in enumerate(ids, 2))
        r.setup('update-index', '--force-remove', 'one')
        r.setup('update-index', '--index-info', data=rows)
        listing = ('-c', 'sparse.expectFilesOutsideOfPatterns=true', 'ls-files', '--sparse')
        assert b'away/' in r.setup(*listing).splitlines()
        assert r.setup(*listing, '-u') == rows
        calls = r.root / '.git/calls'
        r.write('.git/hooks/post-index-change', b'#!/bin/sh\necho "$@" >>.git/calls\n').chmod(0o755)
        index = r.root / '.git/index'
        before = index.read_bytes()
        outside = r.root / 'away/x'
        if mode in ('present', 'unselected'):
            r.write('away/x', b'local edits\n')
        ignore = '--ignore-skip-worktree-bits'
        if mode == 'present':
            yield step('checkout-index', '-fu', '--stage=3', 'one')
        elif mode == 'unselected':
            r.write('inside/a', b'dirty\n')
            yield step('checkout-index', '-fu', 'inside/a')
            assert (r.root / 'inside/a').read_bytes() == b'inside/a\n'
        elif mode == 'stage':
            yield step('checkout-index', '-afu', '--stage=3', ignore)
        elif mode == 'all':
            yield step('checkout-index', '-afu', ignore)
        elif mode == 'partial':
            yield step('checkout-index', '-fuz', '--stdin', ignore, data=b'away/x\0missing\0')
        elif mode == 'skipped':
            yield step('checkout-index', '-fu', 'away/x')
        elif mode == 'existing':
            yield step('checkout-index', '-fnu', ignore, 'away/x')
        elif mode == 'many':
            yield step('-c', 'advice.sparseIndexExpanded=false', 'checkout-index', '-fu', ignore, 'away/x')
        elif mode == 'read-only':
            yield step('checkout-index', '-f', ignore, 'away/x')
        else:
            yield step('checkout-index', '-fu', ignore, 'away/x')
        assert (r.root / 'one').read_bytes() == (b'two\n' if mode in ('stage', 'present') else b'one\n')
        if mode in ('stage', 'existing', 'skipped'):
            assert not outside.exists()
        elif mode in ('present', 'unselected'):
            assert outside.read_bytes() == b'local edits\n'
        else:
            assert outside.read_bytes() == b'away/x\n'
        for path in ('away/y', 'far/z'):
            assert (r.root / path).exists() == (mode == 'all')
        assert r.setup(*listing, '-u') == rows
        if mode in ('partial', 'skipped', 'read-only'):
            assert not calls.exists() and index.read_bytes() == before
            return
        assert calls.read_bytes() == b'0 0\n'
        # Even the untouched far directory is expanded while TREE cannot be built.
        flags = r.setup(*listing, '-t').splitlines()
        assert b'S far/z' in flags and b'S away/y' in flags
        assert (b'H away/x' if mode in ('present', 'unselected') else b'S away/x') in flags
        yield step(*listing, '-t')
    return scenario


def staged_conversion(version, collapsed):
    def scenario(r):
        for path in ('top', 'in/file', 'out/file', 'other/file'):
            os.utime(r.write(path, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        os.utime(r.write('out/added', b'staged only\n'), (1577880010,) * 2)
        r.setup('add', 'out')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        yield step('sparse-checkout', 'set', '--cone', flag, 'in')
        yield step('ls-files', '--sparse', '-t')
        assert not (r.root / 'out').exists()
        yield step('sparse-checkout', 'disable')
        assert (r.root / 'out/added').read_bytes() == b'staged only\n'
        yield step('status', '--porcelain')
    return scenario


def grep_directory(version, collapsed):
    def scenario(r):
        for path in ('a', 'deep/a', 'folder1/a', 'folder1/sub/b', 'folder2/a', 'z'):
            r.write(path, b'match ' + path.encode() + b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'deep')
        before = (r.root / '.git/index').read_bytes()
        yield step('grep', 'match')
        yield step('grep', 'match', '--', 'folder1/*')
        yield step('grep', '--cached', 'match')
        for spec in ('folder1/a', 'folder1/*', 'deep/a', 'deep/*', '*/a', 'folder1/missing'):
            yield step('grep', '--cached', '-n', 'match', '--', spec)
        yield step('-C', 'deep', 'grep', '--cached', 'match', '--', '../folder1/*')
        assert (r.root / '.git/index').read_bytes() == before
    return scenario


def remove_patterns(version, collapsed):
    def scenario(r):
        for path in ('a', 'deep/a', 'deep/deeper/a', 'folder1/a', 'folder1/0/1', 'folder2/a'):
            os.utime(r.write(path, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'deep')
        for args in (('folder1/a',), ('--cached', 'folder1/a'), ('folder1/*',),
                     ('--sparse', 'folder1'), ('folder1/missing',), ('--sparse', 'folder1/a')):
            yield step('rm', '-n', *args)
        yield step('rm', 'deep/deep*')
        yield step('rm', '--sparse', 'folder1/a*')
        yield step('-c', 'advice.sparseIndexExpanded=false', 'rm', '*/a')
        yield step('rm', '**a')
        yield step('ls-files', '--sparse', '-t')
        yield step('status', '--porcelain')
    return scenario


def remove_directory(version, collapsed):
    def scenario(r):
        # Keep the two resulting cache trees in the fixture's object store.
        for path in ('inside/a', 'other/d'):
            r.write(path, b'tracked\n')
            r.setup('add', path)
            r.setup('write-tree')
        for path in ('outside/b', 'outside/deep/c'):
            r.write(path, b'tracked\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        yield step('rm', '--sparse', '-n', '-r', 'outside')
        yield step('rm', '--sparse', 'outside/*')
        yield step('ls-files', '--sparse', '-t')
        yield step('rm', '--sparse', '-r', 'other')
        yield step('ls-files', '--sparse', '-t')
        yield step('status', '--porcelain')
    return scenario


def racy_preflight(version):
    def scenario(r):
        stamp = (1577880000,) * 2
        for name in ('inside/a', 'inside/b', 'outside/c'):
            os.utime(r.write(name, b'tracked\n'), stamp)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        # An absent sibling never needs the configured input conversion.
        r.write('.git/info/attributes', b'inside/b working-tree-encoding=unknown-encoding\n')
        (r.root / 'inside/b').unlink()
        os.utime(r.root / '.git/index', stamp)
        os.utime(r.write('inside/a', b'new\n'), stamp)
        yield step('add', 'inside/a')
        yield step('ls-files', '--sparse', '-t')
        yield step('commit', '-qm', 'one file')
        assert r.setup('show', 'HEAD:inside/b') == b'tracked\n'
    return scenario


def racy_source_checkout(r):
    stamp = 1577880000
    for name in ('inside/a', 'inside/b', 'outside/c'):
        os.utime(r.write(name, b'base\n'), (stamp,) * 2)
    r.setup('config', 'core.checkStat', 'minimal')
    r.setup('config', 'core.trustctime', 'false')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    os.utime(r.root / '.git/index', (stamp,) * 2)
    os.utime(r.write('inside/b', b'edit\n'), (stamp,) * 2)
    yield step('checkout', 'HEAD', '--', 'inside')
    assert (r.root / 'inside/b').read_bytes() == b'base\n'
    yield step('ls-files', '--sparse', '-t')


def racy_siblings(version, collapsed):
    def scenario(r):
        stamp = 1577880000
        # Cross a file-worker boundary. Place one dirty sibling in each
        # half, with the same size and timestamp as the original.
        if collapsed:
            for n in range(520):
                os.utime(r.write(f'inside/m{n:03}', b'tracked\n'), (stamp,) * 2)
        for path in ('inside/a', 'inside/b', 'inside/c', 'outside/d'):
            os.utime(r.write(path, b'tracked\n'), (stamp,) * 2)
        r.setup('config', 'core.checkStat', 'minimal')
        r.setup('config', 'core.trustctime', 'false')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        os.utime(r.root / '.git/index', (stamp,) * 2)
        os.utime(r.write('inside/b', b'changed\n'), (stamp,) * 2)
        if collapsed:
            os.utime(r.write('inside/m519', b'changed\n'), (stamp,) * 2)
        os.utime(r.write('inside/a', b'new\n'), (stamp + 1,) * 2)
        yield step('add', 'inside/a')
        yield step('ls-files', '--sparse', '-t')
        yield step('diff-files', '--name-only')
        expected = b'inside/b\n' + (b'inside/m519\n' if collapsed else b'')
        assert r.setup('diff-files', '--name-only') == expected
        os.utime(r.root / '.git/index', (stamp,) * 2)
        yield step('commit', '-qm', 'partial add')
        yield step('status', '--porcelain')
    return scenario


def add_inside(version):
    def scenario(r):
        for path in ('inside/a', 'outside/b'):
            r.write(path, b'tracked\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        r.write('inside/a', b'changed\n')
        yield step('add', 'inside/a')
        r.write('inside/a', b'explicit\n')
        yield step('add', '--sparse', 'inside/a')
        yield step('ls-files', '--sparse', '-t')
        r.write('inside/new', b'new\n')
        yield step('add', 'inside/new')
        r.write('inside/new2', b'second\n')
        yield step('add', '--sparse', 'inside/new2')
        r.write('inside/dir/file', b'directory\n')
        yield step('add', '--sparse', 'inside')
        r.write('root', b'root\n')
        r.write('inside/sub/x', b'sub\n')
        yield step('add', '.')
        yield step('ls-files', '-t', '--sparse')
        yield step('commit', '-qm', 'change')
        yield step('status', '--porcelain')
        assert not (r.root / 'outside').exists()
    return scenario


def restore_inside(version, collapsed):
    def scenario(r):
        for path in ('inside/a', 'inside/b', 'outside/c'):
            r.write(path, b'tracked\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        r.write('inside/a', b'changed\n')
        yield step('restore', '.')
        yield step('restore', 'outside/c')
        r.write('inside/b', b'staged\n')
        r.setup('add', 'inside/b')
        yield step('restore', '--staged', '.')
        yield step('checkout', 'HEAD', '--', 'inside/b')
        yield step('ls-files', '-t', '--sparse')
        assert (r.root / 'inside/a').read_bytes() == b'tracked\n'
        assert not (r.root / 'outside').exists()
    return scenario


def reset_outside(version, collapsed, copied):
    def scenario(r):
        # Keep cached mtimes older than the index. Otherwise Git may smudge
        # a replaced leaf's size depending on which second the setup spans.
        for path in ('inside/a', 'outside/b', 'outside/c', 'other/d'):
            os.utime(r.write(path, b'tracked\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        if copied:
            # Replacing a tracked file reproduces a copied template's stale stat.
            for path in ('outside/b', 'outside/c', 'other/d'):
                (r.root / path).unlink()
                os.utime(r.write(path, b'changed\n'), (1577880010,) * 2)
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        r.setup('sparse-checkout', 'set', '--cone', flag, 'inside')
        os.utime(r.write('outside/b', b'changed\n'), (1577880020,) * 2)
        r.write('outside/untracked', b'keep\n')
        yield step('reset', '--hard')
        yield step('ls-files', '--sparse', '-t')
        assert not (r.root / 'outside/b').exists()
        assert (r.root / 'outside/untracked').read_bytes() == b'keep\n'
    return scenario


cases = {
    f'sparse.reset-outside.v{v}.{form}.{state}': reset_outside(v, form == 'collapsed', state == 'copied')
    for v in (2, 4) for form in ('full', 'collapsed') for state in ('copied', 'reappeared')
}
cases.update({
    f'sparse.restore.v{v}.{form}': restore_inside(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})


def checkout_staged(r):
    for path in ('inside/a', 'outside/b', 'outside/c'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('outside/b', b'changed\n')
    r.write('outside/d', b'added\n')
    r.setup('rm', '-q', 'outside/c')
    r.setup('add', 'outside')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    yield step('checkout', 'main')
    yield step('ls-files', '-t')


def reset_blocked_child(r):
    r.write('inside/a', b'keep\n')
    r.write('outside/parent/child', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    r.setup('rm', '--sparse', 'outside/parent/child')
    r.write('outside/parent', b'replacement\n')
    r.setup('add', '--sparse', 'outside/parent')
    yield step('reset', '--hard')
    yield step('ls-files', '-t')


def restore_skipped(r):
    for text in (b'before\n', b'after\n'):
        for path in ('inside/a', 'outside/b', 'outside/c'):
            r.write(path, text)
        r.setup('add', '.')
        r.setup('commit', '-qm', text.decode().strip())
    r.setup('sparse-checkout', 'set', '--no-sparse-index', 'inside')
    assert not (r.root / 'outside').exists()
    yield step('restore', '--source=HEAD^', '--ignore-skip-worktree-bits', '--', 'outside/b')
    assert (r.root / 'outside/b').read_bytes() == b'before\n'
    assert not (r.root / 'outside/c').exists()
    (r.root / 'outside/b').unlink()
    yield step('restore', '--ignore-skip-worktree-bits', '--', 'outside/c')
    assert (r.root / 'outside/c').read_bytes() == b'after\n'
    yield step('ls-files', '-st')


def restore_collapsed_match(r):
    for path in ('inside/a', 'outside/b'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.write('inside/a', b'edited\n')
    yield step('restore', '--source=HEAD', '--ignore-skip-worktree-bits', '--', 'outside', 'inside/a')
    assert (r.root / 'inside/a').read_bytes() == b'base\n'
    assert not (r.root / 'outside').exists()
    yield step('ls-files', '--sparse', '-st')


def restore_source(r):
    for text in (b'before\n', b'after\n'):
        for path in ('inside/a', 'outside/b'):
            r.write(path, text)
        r.setup('add', '.')
        r.setup('commit', '-qm', text.decode().strip())
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('restore', '--source=HEAD^', '--staged', 'inside')
    yield step('ls-files', '--sparse', '-t')
    r.setup('reset', '--hard')
    r.setup('sparse-checkout', 'reapply', '--no-sparse-index')
    yield step('restore', '--source=HEAD^', '--staged', '.')
    yield step('ls-files', '-t')
    assert not (r.root / 'outside/b').exists()
    r.setup('reset', '--hard')
    r.setup('sparse-checkout', 'reapply')
    yield step('checkout', 'HEAD^', '--', '.')
    assert (r.root / 'outside/b').read_bytes() == b'before\n'


def stash_create(collapsed):
    def scenario(r):
        for path in ('inside/a', 'outside/b'):
            r.write(path, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--sparse-index' if collapsed else '--no-sparse-index', 'inside')
        yield step('stash', 'create')
        r.write('inside/a', b'working\n')
        yield step('stash', 'create')
        r.setup('add', 'inside/a')
        r.write('inside/a', b'changed again\n')
        yield step('stash', 'create', 'snapshot')
        yield step('reset', '-q', '--refresh', '--', ':(prefix:0)inside/a')
        yield step('ls-files', '--sparse', '-t')
        assert not (r.root / 'outside/b').exists()
    return scenario


def apply_outside(r):
    for path in ('inside/a', 'outside/b', 'outside/c', 'other/d'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('outside/b', b'changed\n')
    r.setup('commit', '-qam', 'patch')
    patch = r.setup('diff', 'HEAD^', 'HEAD')
    r.setup('reset', '--hard', 'HEAD^')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('apply', data=patch)
    assert not (r.root / 'outside').exists()
    fresh = b'--- a/outside/b\n+++ b/outside/b\n@@ -1 +1 @@\n-base\n+fresh\n'
    yield step('apply', '--cached', data=fresh)
    yield step('ls-files', '-s', '--sparse')
    assert not (r.root / 'outside/b').exists()
    r.setup('reset', '--hard')
    r.setup('sparse-checkout', 'reapply')
    yield step('apply', '--index', data=fresh.replace(b'+fresh', b'+written'))
    assert (r.root / 'outside/b').read_bytes() == b'written\n'
    r.setup('reset', '--hard')
    r.setup('sparse-checkout', 'reapply')
    yield step('apply', '--index', data=patch)
    assert (r.root / 'outside/b').read_bytes() == b'changed\n'
    yield step('reset', '--hard')
    yield step('ls-files', '-t', '--sparse')
    yield step('apply', '--cached', data=patch)
    assert not (r.root / 'outside/b').exists()
    yield step('reset', '--hard')
    yield step('sparse-checkout', 'reapply')
    yield step('apply', '--cached', data=patch)
    yield step('ls-files', '-t', '--sparse')
    assert not (r.root / 'outside/b').exists()


def merge_branches(r):
    for path in ('inside/file', 'outside/file'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'topic')
    r.write('inside/file', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('checkout', '-q', 'main')
    r.write('inside/file', b'main\n')
    r.setup('commit', '-qam', 'main')


def merge_ours(r):
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('merge', '-s', 'ours', 'topic')
    yield step('rev-parse', 'HEAD^{tree}', 'HEAD^2')
    yield step('ls-files', '-t', '--sparse')
    assert not (r.root / 'outside/file').exists()


def merge_outside(r):
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'outside')
    assert not (r.root / 'inside/file').exists()
    yield step('merge', '-s', 'recursive', 'topic')
    yield step('ls-files', '-t', '--stage')
    assert b'<<<<<<< HEAD' in (r.root / 'inside/file').read_bytes()


def merge_continue_outside(r):
    yield from merge_outside(r)
    r.write('inside/file', b'resolved\n')
    yield step('add', '--sparse', 'inside/file')
    yield step('merge', '--continue')
    yield step('rev-parse', 'HEAD^2')
    assert r.setup('show', 'HEAD:inside/file') == b'resolved\n'


def hidden_manifest(r):
    r.write('.gitmodules', b'')
    r.setup('add', '.gitmodules')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--no-cone', '/*', '!/.gitmodules')
    yield step('submodule', 'add', '../missing')
    assert not (r.root / '.gitmodules').exists()
    assert not (r.root / 'missing').exists()


def sparse_delta(r):
    for path in ('in/a', 'out/sub/b', 'other/c'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('out/sub/b', b'changed\n')
    r.write('out/sub/new', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'changed')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    r.write('in/a', b'local\n')
    yield step('diff')
    yield step('diff', '--cached', 'HEAD^')
    yield step('diff-index', '-p', 'HEAD^')
    yield step('ls-files', '--sparse', '-t')


def sparse_cone_change(r):
    for name in ('in/a', 'out/sub/b', 'other/c'):
        r.write(name, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('sparse-checkout', 'set', 'out/sub')
    assert (r.root / 'out/sub/b').is_file() and not (r.root / 'other').exists()
    yield step('sparse-checkout', 'add', 'in')
    yield step('ls-files', '--sparse', '-t')


def cached_sparse_attributes(r):
    r.write('in/a', b'base\n')
    r.write('out/.gitattributes', b'* parent\n')
    r.write('out/sub/.gitattributes', b'b child\n')
    r.write('out/sub/b', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('check-attr', '--cached', 'parent', 'child', '--', 'out/sub/b', 'in/a', 'out/sub/b')
    assert not (r.root / 'out').exists()


def outside_patch(r):
    for path in ('in/a', 'out/b', 'out/keep'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('out/b', b'changed\n')
    r.setup('add', '.')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('reset', '--patch', data=b'y\n')
    assert r.setup('show', ':out/b') == b'base\n'
    assert not (r.root / 'out').exists()
    r.write('out/b', b'changed\n')
    r.setup('add', '--sparse', 'out/b')
    r.setup('commit', '-qm', 'changed')
    r.setup('sparse-checkout', 'reapply')
    yield step('checkout', 'HEAD^', '--patch', data=b'y\n')
    assert not (r.root / 'out').exists()
    assert r.setup('show', ':out/b') == b'changed\n'


def overlay_new_directory(r):
    r.write('in/a', b'base\n')
    r.write('other/x', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'topic')
    r.write('out/b', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'target')
    r.setup('checkout', '-q', 'main')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('checkout', 'topic', '--', '.')
    assert (r.root / 'out/b').read_bytes() == b'new\n'
    assert not (r.root / 'other').exists()
    yield step('ls-files', '-t', '--sparse')


def reset_populated_parent(r):
    r.write('in/a', b'base\n')
    r.write('out/name', b'target\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'file')
    r.setup('sparse-checkout', 'set', '--no-sparse-index', 'in')
    r.setup('rm', '--sparse', 'out/name')
    r.write('out/name/child', b'staged\n')
    r.setup('add', '--sparse', 'out/name/child')
    r.write('out/name/local', b'keep\n')
    yield step('reset', '--hard')
    assert (r.root / 'out/name/local').read_bytes() == b'keep\n'
    assert not (r.root / 'out/name/child').exists()
    assert r.setup('show', ':out/name') == b'target\n'


def sparse_populated(r):
    r.write('in/a', b'base\n')
    r.write('out/b', b'old\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('branch', 'same')
    r.setup('sparse-checkout', 'set', '--no-sparse-index', 'in')
    r.write('out/b', b'staged\n')
    r.setup('add', '--sparse', 'out/b')
    yield step('switch', 'same')
    assert not (r.root / 'out/b').exists()
    assert r.setup('show', ':out/b') == b'staged\n'
    yield step('ls-files', '-t')
    r.write('out/b', b'next\n')
    r.setup('add', '--sparse', 'out/b')
    r.write('out/b', b'local\n')
    yield step('switch', 'main')
    assert (r.root / 'out/b').read_bytes() == b'local\n'
    assert r.setup('show', ':out/b') == b'next\n'
    yield step('ls-files', '-t')


def sparse_present(r):
    r.write('root', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('sub/added', b'present\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'added')
    r.setup('sparse-checkout', 'set', '--no-cone', 'sub')
    r.setup('checkout', '-q', 'HEAD^')
    r.write('sub/added', b'present\n')
    yield step('checkout', '-q', 'main')
    assert (r.root / 'sub/added').read_bytes() == b'present\n'
    yield step('ls-files', '-t')


def resolve_path(r):
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('merge', 'topic')
    yield step('checkout', 'HEAD^', '--', 'inside/file')
    assert (r.root / 'inside/file').read_bytes() == b'base\n'
    yield step('ls-files', '--resolve-undo')


def sparse_patch_source(r):
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('checkout', 'HEAD^', '--patch', data=b'y\n')
    assert (r.root / 'inside/file').read_bytes() == b'base\n'
    yield step('reset', '--patch', data=b'y\n')
    yield step('ls-files', '--sparse', '-s')


def sparse_pull_paths(collapsed, option):
    def scenario(r):
        for path in ('in/keep', 'in/drop', 'out/skip'):
            r.write(path, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('checkout', '-qb', 'topic')
        r.setup('rm', 'in/drop')
        r.write('in/new', b'added\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'change paths')
        r.setup('checkout', '-q', 'main')
        r.setup('sparse-checkout', 'set', '--sparse-index' if collapsed else '--no-sparse-index', 'in')
        yield step('pull', option, '.', 'topic')
        assert (r.root / 'in/new').read_bytes() == b'added\n'
        assert not (r.root / 'in/drop').exists() and not (r.root / 'out').exists()
        yield step('ls-files', '--sparse', '-t')
    return scenario


def divergent_pull(r):
    for name in ('in/local', 'in/remote', 'out/skip'):
        r.write(name, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'topic')
    r.write('in/remote', b'remote\n')
    r.setup('commit', '-qam', 'upstream')
    r.setup('checkout', '-q', 'main')
    r.write('in/local', b'local\n')
    r.setup('commit', '-qam', 'local')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('pull', '--rebase', '.', 'topic')
    assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
    assert (r.root / 'in/remote').read_bytes() == b'remote\n'
    assert (r.root / 'in/local').read_bytes() == b'local\n'
    assert not (r.root / 'out').exists()
    yield step('ls-files', '--sparse', '-t')


def pull_sparse(r):
    merge_branches(r)
    r.setup('reset', '--hard', 'HEAD^')
    r.setup('sparse-checkout', 'set', '--no-cone', '/*', '!/outside/')
    yield step('pull', '--ff-only', '.', 'topic')
    assert (r.root / 'inside/file').read_bytes() == b'topic\n'
    assert not (r.root / 'outside').exists()
    yield step('ls-files', '-t')


def merge_populated_child(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', f'--object-format={r.algo}', f'--ref-format={refs}', 'child')
    r.write('child/keep', b'child\n')
    r.setup('-C', 'child', 'add', 'keep')
    r.setup('-C', 'child', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './child')
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--no-cone', '/*', '!/*/', 'outside')
    assert not (r.root / 'inside/file').exists()
    yield step('merge', 'topic')
    yield step('grep', '-e', 'topic', '--', 'inside/file')
    assert b'<<<<<<< HEAD' in (r.root / 'inside/file').read_bytes()
    assert (r.root / 'child/keep').read_bytes() == b'child\n'
    yield step('merge', '--abort')
    assert (r.root / 'inside/file').read_bytes() == b'main\n'
    yield step('ls-files', '-t')


def merge_inside(r):
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    yield step('merge', 'topic')
    yield step('ls-files', '-t', '--stage')
    assert not (r.root / 'outside/file').exists()
    assert b'<<<<<<< HEAD' in (r.root / 'inside/file').read_bytes()


def merge_collapsed(r):
    merge_branches(r)
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.setup('config', 'pull.twohead', 'ort')
    yield step('merge', 'topic')
    yield step('ls-files', '--sparse', '-s')
    assert b'<<<<<<< HEAD' in (r.root / 'inside/file').read_bytes()
    assert b'UU inside/file' in r.setup('status', '--porcelain')
    r.write('inside/file', b'resolved\n')
    yield step('add', 'inside/file')
    assert len(r.setup('ls-files', '--resolve-undo').splitlines()) == 3
    yield step('ls-files', '--sparse', '-s')
    yield step('write-tree')
    assert not (r.root / 'outside').exists()


def stash_cycle(collapsed):
    def scenario(r):
        for path in ('inside/a', 'outside/b', 'outside/c'):
            r.write(path, b'base\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--sparse-index' if collapsed else '--no-sparse-index', 'inside')
        r.write('inside/a', b'working\n')
        yield step('stash', 'push')
        assert (r.root / 'inside/a').read_bytes() == b'base\n'
        yield step('stash', 'apply')
        assert (r.root / 'inside/a').read_bytes() == b'working\n'
        yield step('reset', '--hard')
        yield step('stash', 'pop')
        assert (r.root / 'inside/a').read_bytes() == b'working\n'
        yield step('ls-files', '--sparse', '-s')
        assert not (r.root / 'outside').exists()
    return scenario


def stash_selected(r):
    for path in ('inside/a', 'inside/b', 'outside/c'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.write('inside/b', b'unrelated\n')
    r.write('inside/a', b'selected\n')
    yield step('stash', 'push', '--', 'inside/a')
    assert (r.root / 'inside/b').read_bytes() == b'unrelated\n'
    yield step('stash', 'pop')
    r.setup('add', 'inside/a')
    yield step('stash', 'push', '--staged', '--', 'inside/a')
    assert (r.root / 'inside/a').read_bytes() == b'base\n'
    yield step('stash', 'pop', '--index')
    yield step('stash', 'push', '--', 'inside/missing')
    assert r.setup('diff', '--cached', '--name-only') == b'inside/a\n'
    assert (r.root / 'inside/b').read_bytes() == b'unrelated\n'
    assert not (r.root / 'outside').exists()


def merge_clean_collapsed(r):
    for path in ('inside/a', 'inside/b', 'outside/c'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'topic')
    r.write('inside/a', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('checkout', '-q', 'main')
    r.write('inside/b', b'main\n')
    r.setup('commit', '-qam', 'main')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    yield step('merge', '-m', 'merged', 'topic')
    yield step('ls-files', '--sparse', '-s')
    assert (r.root / 'inside/a').read_bytes() == b'topic\n'
    assert not (r.root / 'outside').exists()


def reset_staged_tree(r):
    for name in ('inside/a', 'outside/b'):
        os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    os.utime(r.write('inside/a', b'staged\n'), (1577880100,) * 2)
    r.setup('add', 'inside/a')
    yield step('reset', '--', 'inside/a', 'outside/b')
    yield step('ls-files', '--sparse', '-st')
    assert r.setup('show', ':inside/a') == b'base\n'
    assert (r.root/'inside/a').read_bytes() == b'staged\n'


def reset_selection(*paths, changed=False):
    def scenario(r):
        for name in ('inside/a', 'outside/a', 'outside/nested/b', 'other/c'):
            os.utime(r.write(name, name.encode() + b'\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        if changed:
            for name in ('inside/a', 'outside/a', 'outside/nested/b'):
                os.utime(r.write(name, b'new\n'), (1577880100,) * 2)
            r.setup('commit', '-qam', 'update')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
        before = r.setup('ls-files', '--sparse', '-st')
        assert b'\toutside/\n' in before
        yield step('reset', 'HEAD^' if changed else 'HEAD', '--', *paths)
        yield step('ls-files', '--sparse', '-st')
        if not changed:
            assert r.setup('ls-files', '--sparse', '-st') == before
        assert (r.root/'inside/a').read_bytes() == (b'new\n' if changed else b'inside/a\n')
        assert not (r.root/'outside').exists() and not (r.root/'other').exists()
    return scenario


def reset_directory(r):
    for text in (b'before\n', b'after\n'):
        for path in ('inside/a', 'outside/b', 'outside/c'):
            r.write(path, text)
        r.setup('add', '.')
        r.setup('commit', '-qm', text.decode().strip())
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.write('inside/a', b'dirty\n')
    yield step('reset', '--hard', 'HEAD^')
    yield step('ls-files', '--sparse', '-s')
    assert r.setup('write-tree').strip() == r.setup('rev-parse', 'HEAD^{tree}').strip()
    assert (r.root / 'inside/a').read_bytes() == b'before\n'
    yield step('reset', '--hard', 'ORIG_HEAD')
    yield step('ls-files', '--sparse', '-s')
    assert not (r.root / 'outside').exists()


def cleanup_layers(r):
    for name in ('p/keep', 'p/ignored', 'p/protected', 'p/self'):
        r.write(name + '/tracked', b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'p/keep')
    r.write('.git/info/exclude', b'local\n')
    r.write('p/.gitignore', b'!protected/local\n')
    r.write('p/self/.gitignore', b'*\n')
    for name in ('p/ignored', 'p/protected', 'p/self'):
        r.write(name + '/local', b'private\n')
    yield step('sparse-checkout', 'reapply')
    assert (r.root/'p/protected/local').read_bytes() == b'private\n'
    assert not (r.root/'p/ignored').exists() and not (r.root/'p/self').exists()
    assert (r.root/'p/.gitignore').read_bytes() == b'!protected/local\n'


def clean_force(r):
    r.write('outside/tracked', b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
    r.setup('config', 'clean.requireForce', 'true')
    r.write('outside/untracked', b'private\n')
    yield step('-c', 'clean.requireForce=false', 'sparse-checkout', 'clean')
    assert not (r.root/'outside').exists()
    r.write('outside/untracked', b'private\n')
    yield step('sparse-checkout', 'clean', '--force')
    assert not (r.root/'outside').exists()


def cleanup_aliases(clean):
    def scenario(r):
        r.write('keep/file', b'keep\n')
        r.write('out/tracked', b'tracked\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'keep')
        if not clean:
            r.write('.git/info/exclude', b'out/\n')
        local = r.write('out/deep/local', b'private\n')
        outside = r.root / 'keep/local'
        os.link(local, outside)
        os.link(local, r.root / 'out/alias')
        (r.root / 'out/link').symlink_to('../keep/file')
        (r.root / 'out/empty').mkdir()
        if clean:
            yield step('sparse-checkout', 'clean', '-n')
            assert outside.stat().st_nlink == 3
            yield step('sparse-checkout', 'clean', '-f')
        else:
            yield step('sparse-checkout', 'reapply')
        assert not (r.root / 'out').exists()
        assert outside.stat().st_nlink == 1 and outside.read_bytes() == b'private\n'
        assert (r.root / 'keep/file').read_bytes() == b'keep\n'
    return scenario


def sparse_outputs(operation, filtered):
    def scenario(r):
        for name in ('inside/old', 'next/first', 'next/second', 'out/tracked'):
            path = r.write(name, name.encode() + b'\n')
            os.utime(path, (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'inside')
        if filtered:
            r.write('.git/info/attributes', b'next/first filter=view\n')
            r.setup('config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z')
        if operation == 'reapply':
            r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/next/\n')
        if operation in ('set', 'reapply', 'collapse'):
            r.write('.git/info/exclude', b'out/\n')
            r.write('out/local', b'ignored\n')
        args = {'set': ['set', 'next'], 'collapse': ['set', '--sparse-index', 'next'],
                'reapply': ['reapply'], 'add': ['add', 'next'], 'disable': ['disable']}
        with (r.root/'inside/old').open('rb'):
            yield step('sparse-checkout', *args[operation])
        assert (r.root/'inside/old').exists() == (operation in ('add', 'disable'))
        assert not (r.root/'out/local').exists() and not list((r.root/'.git').glob('.fori-stage-*'))
        assert (r.root/'next/first').read_bytes() == (b'NEXT/FIRST\n' if filtered else b'next/first\n')
        assert (r.root/'next/second').read_bytes() == b'next/second\n'
        if filtered:
            assert (r.root/'.git/calls').read_bytes() == b'next/first\n'
        yield step('ls-files', '-t', '--sparse')
    return scenario


def reapply_staged(r):
    r.write('one/a', b'one\n')
    r.write('two/b', b'two\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--no-sparse-index', 'one')
    r.write('one/a', b'changed\n')
    r.setup('add', 'one/a')
    # No skip bits change, but Git still writes the staged trees.
    yield step('sparse-checkout', 'reapply')


cases['sparse.read-shrink.full'] = read_tree_shrink(False)
cases['sparse.read-shrink.collapsed'] = read_tree_shrink(True)
cases['sparse.read-reinclude'] = read_tree_reinclude
cases['sparse.read-reappeared'] = read_tree_reappeared
cases['sparse.checkout-staged'] = checkout_staged
cases['sparse.clean-collapsed'] = clean_collapsed
cases['sparse.quiet-advice'] = quiet_sparse
cases['sparse.clone'] = clone_sparse
cases['sparse.switch-directories'] = switch_directories
cases['sparse.overlay-selected'] = overlay_selected
cases['sparse.forward-collapsed'] = sparse_forward(2, True, False, True)
cases['sparse.forward-collapsed-dirty'] = sparse_forward(2, True, True, True)
cases['sparse.pick-revert'] = replay_sparse(False, False)
cases['sparse.pick-revert-index'] = replay_sparse(False, True)
cases['sparse.rebase'] = replay_sparse(True, False)
cases['sparse.rebase-index'] = replay_sparse(True, True)
cases['sparse.reset-blocked-child'] = reset_blocked_child
cases['sparse.merge-inside'] = merge_inside
cases['sparse.merge-collapsed'] = merge_collapsed
cases['sparse.stash-cycle'] = stash_cycle(False)
cases['sparse.stash-cycle-index'] = stash_cycle(True)
cases['sparse.stash-selected'] = stash_selected
cases['sparse.reset-directory'] = reset_directory
cases['sparse.reset-staged-tree'] = reset_staged_tree


def am_rewind(r):
    for path in ('in/a', 'out/b', 'out/sub/c', 'last/d', 'other/e'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    base = r.setup('rev-parse', 'HEAD')
    r.write('in/a', b'first letter\n')
    r.setup('commit', '-qam', 'first')
    r.setup('rm', '-q', 'out/b')
    r.setup('commit', '-qm', 'second')
    mail = r.setup('format-patch', '-2', '--stdout')
    r.setup('reset', '--hard', '-q', 'HEAD~2')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    peer = r.write('out/b', b'unsaved\n')
    assert r.call(r.git, ('am',), mail)[0] == 128
    assert r.setup('show', 'HEAD:in/a') == b'first letter\n'
    assert (r.root/'.git/rebase-apply').is_dir()
    assert b'S last/\n' in r.setup('ls-files', '--sparse', '-t')
    yield step('am', '--abort')
    assert r.setup('rev-parse', 'HEAD') == base
    assert (r.root/'in/a').read_bytes() == b'in/a\n'
    assert peer.read_bytes() == b'unsaved\n'
    assert not (r.root/'.git/rebase-apply').exists()
    listing = r.setup('ls-files', '--sparse', '-t')
    assert b'H out/b\n' in listing and b'S last/\n' in listing


cases['sparse.am-rewind'] = am_rewind
cases['sparse.reset-leaf'] = reset_selection('outside/a')
cases['sparse.reset-missing'] = reset_selection('outside/missing')
cases['sparse.reset-whole'] = reset_selection('outside/', 'other', 'inside/a')
cases['sparse.reset-star'] = reset_selection('outside/*', 'inside/***')
cases['sparse.reset-subset'] = reset_selection('outside/n*')
cases['sparse.reset-cross'] = reset_selection('*/a')
cases['sparse.reset-magic'] = reset_selection(':(literal)inside/a', changed=True)
cases['sparse.reset-mixed-paths'] = reset_selection('inside/a', 'outside/missing', changed=True)
cases['sparse.reset-early'] = reset_selection('inside/a', 'outside/a', changed=True)
cases['sparse.reset-late'] = reset_selection('inside/a', 'outside', changed=True)
cases['sparse.merge-clean-collapsed'] = merge_clean_collapsed
cases['sparse.merge-ours'] = merge_ours
cases['sparse.merge-outside'] = merge_outside
cases['sparse.merge-populated-child'] = merge_populated_child
cases['sparse.merge-continue-outside'] = merge_continue_outside
cases['sparse.hidden-manifest'] = hidden_manifest
cases['sparse.pull'] = pull_sparse
cases['sparse.pull-paths'] = sparse_pull_paths(False, '--ff-only')
cases['sparse.pull-collapsed'] = sparse_pull_paths(True, '--ff-only')
cases['sparse.pull-rebase'] = sparse_pull_paths(True, '--rebase')
cases['sparse.patch-source'] = sparse_patch_source
cases['sparse.patch-excluded'] = outside_patch
cases['sparse.already-present'] = sparse_present
cases['sparse.populated-switch'] = sparse_populated
cases['sparse.reset-populated-parent'] = reset_populated_parent
cases['sparse.overlay-new-directory'] = overlay_new_directory
cases['sparse.pull-divergent'] = divergent_pull
cases['sparse.resolve-path'] = resolve_path
cases['sparse.delta'] = sparse_delta
cases['sparse.cone-change'] = sparse_cone_change
cases['sparse.cached-attributes'] = cached_sparse_attributes
cases['sparse.racy-source-checkout'] = racy_source_checkout
cases['read-tree.prefix-update'] = read_prefix
cases['read-tree.prefix-filter'] = read_prefix_filter
cases['read-tree.prefix-rules'] = read_prefix_rules
cases['read-tree.prefix-missing-parent'] = read_prefix_missing_parent
cases['sparse.restore-source'] = restore_source
cases['sparse.restore-skipped'] = restore_skipped
cases['sparse.restore-collapsed-match'] = restore_collapsed_match
cases['sparse.stash-create'] = stash_create(False)
cases['sparse.stash-create-index'] = stash_create(True)
cases['sparse.apply-outside'] = apply_outside
cases['sparse.reapply-staged'] = reapply_staged
for operation in ('set', 'collapse', 'reapply', 'add', 'disable'):
    for driver in ('plain', 'filtered'):
        cases[f'sparse.outputs-{operation}-{driver}'] = sparse_outputs(operation, driver == 'filtered')
cases['sparse.clean-aliases'] = cleanup_aliases(True)
cases['sparse.cleanup-layers'] = cleanup_layers
cases['sparse.clean-force'] = clean_force
cases['sparse.reapply-aliases'] = cleanup_aliases(False)
cases.update({f'sparse.add-inside.v{v}': add_inside(v) for v in (2, 4)})
cases.update({f'sparse.status-conversion.v{v}': status_conversion(v) for v in (2, 4)})
cases.update({f'sparse.populated-gitlink.v{v}': populated_gitlink(v) for v in (2, 4)})
cases.update({f'sparse.change-patterns.v{v}': change_patterns(v) for v in (2, 4)})
cases.update({
    f'sparse.read-patterns.v{v}.{form}': read_patterns(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.manual-skip.v{v}.{state}': manually_skipped(v, state == 'dirty')
    for v in (2, 4) for state in ('dirty', 'missing')
})
cases.update({
    f'sparse.staged-conversion.v{v}.{form}': staged_conversion(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.grep-directory.v{v}.{form}': grep_directory(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.rm-patterns.v{v}.{form}': remove_patterns(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.rm-directory.v{v}.{form}': remove_directory(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.checkout-skipped.v{v}.{form}': checkout_skipped(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.checkout-refresh.{mode}.{form}': checkout_refresh(form == 'collapsed', mode)
    for form in ('full', 'collapsed')
    for mode in ('included', 'partial', 'ignore', 'all', 'present', 'unselected', 'expect', 'blocked')
})
cases.update({
    f'sparse.checkout-unmerged.v{v}.{mode}': checkout_unmerged(v, mode)
    for v in (2, 4)
    for mode in ('selected', 'stage', 'all', 'present', 'unselected', 'partial', 'skipped', 'existing', 'many', 'read-only')
})
cases.update({f'split.path.v{v}': shared_path(v) for v in (2, 4)})
cases.update({f'split.merge.v{v}': split_merge(v) for v in (2, 4)})
cases.update({f'split.policy.v{v}': split_policy(v) for v in (2, 4)})
cases.update({f'split.write.v{v}': split_write(v) for v in (2, 4)})
cases.update({f'split.cached.v{v}': cached_split(v) for v in (2, 4)})
cases.update({f'sparse.sibling-refresh.v{v}': sibling_refresh(v) for v in (2, 4)})
cases.update({f'sparse.explicit-outside.v{v}': explicit_outside(v) for v in (2, 4)})
cases.update({f'sparse.explicit-outside-intent.v{v}': explicit_outside(v, intent=True) for v in (2, 4)})
cases.update({f'sparse.index-objects.v{v}': index_objects(v) for v in (2, 4)})
for v in (2, 4):
    for form, collapsed in [('full', False), ('collapsed', True)]:
        cases[f'sparse.intent-outside.v{v}.{form}'] = intent_outside(v, collapsed)
    cases[f'sparse.intent-outside.v{v}.populated'] = intent_outside(v, True, sibling=False)
cases.update({f'sparse.racy-preflight.v{v}': racy_preflight(v) for v in (2, 4)})
cases.update({
    f'sparse.racy-siblings.v{v}.{form}': racy_siblings(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases['sparse.move-force-file'] = move_force(False)
cases['sparse.move-force-link'] = move_force(True)
cases['sparse.move-batch.full'] = move_batch(False)
cases['sparse.move-batch.collapsed'] = move_batch(True)
cases.update({f'sparse.mv.v{v}': move_outside(v) for v in (2, 4)})
cases.update({f'sparse.dirty-move.v{v}': move_dirty(v) for v in (2, 4)})
cases.update({
    f'sparse.linked.v{v}.{form}.{mode}': linked_sparse(v, form, mode == 'detach')
    for v in (2, 4) for form in ('pattern', 'full', 'collapsed') for mode in ('detach', 'branch')
})
cases.update({
    f'sparse.fast-forward.v{v}.{form}.{state}': sparse_forward(v, form == 'cone', state == 'dirty')
    for v in (2, 4) for form in ('cone', 'pattern') for state in ('clean', 'dirty')
})
cases.update({
    f'sparse.stash-blocked.v{v}.{form}': stash_blocked(v, form == 'cone')
    for v in (2, 4) for form in ('cone', 'pattern')
})
cases.update({
    f'sparse.move-outgoing.v{v}.{form}': move_outgoing(v, form)
    for v in (2, 4) for form in ('clean', 'dirty', 'overwrite')
})
cases.update({
    f'sparse.move-directory.v{v}.{form}': move_directory(v, form)
    for v in (2, 4) for form in ('cone', 'pattern', 'incoming')
})
cases.update({
    f'sparse.move.v{v}.{form}': move_sparse(v, form == 'cone')
    for v in (2, 4) for form in ('cone', 'pattern')
})
cases.update({f'sparse.debug.v{v}': debug_flags(v) for v in (2, 4)})
cases.update({f'sparse.materialized.v{v}': materialized(v) for v in (2, 4)})
cases.update({f'split.alternate.v{v}': alternate(v) for v in (2, 4)})
