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


def move_sparse(version, cone):
    def scenario(r):
        for path in ('inside/a', 'inside/c', 'outside/b', 'outside/c'):
            r.write(path, path.encode() + b'\n')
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
            yield step('mv', '--sparse', 'inside/a', 'outside/c')
            assert (r.root / 'outside/moved').read_bytes() == b'changed\n'
        yield step('ls-files', '-t')
        yield step('status', '--porcelain')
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


def explicit_outside(version):
    def scenario(r):
        for name in ('inside/a', 'outside/b', 'outside/sub/c', 'other/d'):
            os.utime(r.write(name, b'base\n'), (1577880000,) * 2)
        r.setup('add', '.')
        r.setup('commit', '-qm', 'base')
        r.setup('update-index', f'--index-version={version}')
        r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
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
        r.write('.git/info/sparse-checkout', b'/*\n!/*/\n/inside/**\n')
        yield step('read-tree', '-mu', 'HEAD')
        yield step('ls-files', '-t')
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
    f'sparse.rm-directory.v{v}.{form}': remove_directory(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({
    f'sparse.checkout-skipped.v{v}.{form}': checkout_skipped(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({f'split.path.v{v}': shared_path(v) for v in (2, 4)})
cases.update({f'split.merge.v{v}': split_merge(v) for v in (2, 4)})
cases.update({f'split.policy.v{v}': split_policy(v) for v in (2, 4)})
cases.update({f'split.write.v{v}': split_write(v) for v in (2, 4)})
cases.update({f'split.cached.v{v}': cached_split(v) for v in (2, 4)})
cases.update({f'sparse.sibling-refresh.v{v}': sibling_refresh(v) for v in (2, 4)})
cases.update({f'sparse.explicit-outside.v{v}': explicit_outside(v) for v in (2, 4)})
for v in (2, 4):
    for form, collapsed in [('full', False), ('collapsed', True)]:
        cases[f'sparse.intent-outside.v{v}.{form}'] = intent_outside(v, collapsed)
    cases[f'sparse.intent-outside.v{v}.populated'] = intent_outside(v, True, sibling=False)
cases.update({f'sparse.racy-preflight.v{v}': racy_preflight(v) for v in (2, 4)})
cases.update({
    f'sparse.racy-siblings.v{v}.{form}': racy_siblings(v, form == 'collapsed')
    for v in (2, 4) for form in ('full', 'collapsed')
})
cases.update({f'sparse.mv.v{v}': move_outside(v) for v in (2, 4)})
cases.update({f'sparse.dirty-move.v{v}': move_dirty(v) for v in (2, 4)})
cases.update({
    f'sparse.move.v{v}.{form}': move_sparse(v, form == 'cone')
    for v in (2, 4) for form in ('cone', 'pattern')
})
cases.update({f'sparse.debug.v{v}': debug_flags(v) for v in (2, 4)})
cases.update({f'sparse.materialized.v{v}': materialized(v) for v in (2, 4)})
cases.update({f'split.alternate.v{v}': alternate(v) for v in (2, 4)})
