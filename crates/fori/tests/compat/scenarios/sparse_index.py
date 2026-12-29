"""Physical index form as observed through client commands."""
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


cases = {f'split.path.v{v}': shared_path(v) for v in (2, 4)}
cases.update({f'sparse.mv.v{v}': move_outside(v) for v in (2, 4)})
cases.update({f'sparse.debug.v{v}': debug_flags(v) for v in (2, 4)})
cases.update({f'sparse.materialized.v{v}': materialized(v) for v in (2, 4)})
cases.update({f'split.alternate.v{v}': alternate(v) for v in (2, 4)})
