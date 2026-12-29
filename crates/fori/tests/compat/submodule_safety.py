"""Rejected manifests, symlinks and nested locks cannot change registrations."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile
from run import KINDS


def manifest(name='second', path='nested/sub', url='https://example.org/b', extra=''):
    return (f'[submodule "first"]\npath=first\nurl=https://example.org/a\n'
            f'[submodule "{name}"]\npath={path}\nurl={url}\n{extra}\n').encode()


def recorded_unchanged(config, before, child, child_before, gitfile, saved):
    return (config.read_bytes() == before and child.read_bytes() == child_before
            and gitfile.read_bytes() == saved)


def check(kind, git, fori):
    algo, refs = kind.split('-')
    with tempfile.TemporaryDirectory(prefix='modules-') as tmp:
        base = Path(tmp).resolve()
        root, other = base / 'root', base / 'outside'
        root.mkdir()
        other.mkdir()
        env = dict(HOME=tmp, GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_NOSYSTEM='1',
                   GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='t@example.org',
                   GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='t@example.org',
                   LC_ALL='C', PATH=os.environ['PATH'])

        def setup(*args):
            return subprocess.check_output([git, *args], cwd=root, env=env, timeout=10).strip()

        flags = ['-q', '--object-format=' + algo, '--ref-format=' + refs]
        setup('init', *flags)
        setup('-c', 'maintenance.auto=false', 'commit', '-qm', 'base', '--allow-empty')
        oid = setup('rev-parse', 'HEAD').decode()
        for name in ['first', 'nested/sub']:
            setup('update-index', '--add', '--cacheinfo', '160000,' + oid + ',' + name)
        setup('config', 'submodule.active', '.')
        config, file = root / '.git/config', root / '.gitmodules'
        before = config.read_bytes()
        count = 0

        def reject(*args):
            nonlocal count
            original = file.read_bytes()
            p = subprocess.run([fori, 'submodule', *args], cwd=root, env=env, capture_output=True, timeout=10)
            assert p.returncode in (1, 128) and not p.stdout, (kind, args, p)
            assert b'panic' not in p.stderr and b'not supported by fori yet' not in p.stderr, p
            assert file.read_bytes() == original and config.read_bytes() == before
            assert not (root / '.gitmodules.lock').exists() and not (root / '.git/config.lock').exists()
            assert not (root / '.git/modules').exists() and not list(root.rglob('ran'))
            assert not (other / 'ran').exists()
            count += 1

        def reject_all():
            reject('init')
            reject('sync', '--recursive')
            reject('summary', '--cached')
            reject('update', '--no-fetch', 'nested/sub')
            reject('update', '--remote', '--no-fetch', 'nested/sub')
            reject('deinit', '--force', '--all')
            reject('absorbgitdirs')
            reject('set-branch', '-b', 'main', 'nested/sub')
            reject('set-url', 'nested/sub', 'https://example.org/new')
            reject('foreach', 'touch ran')

        for data in [manifest(name='../outside'), manifest(path='../outside'), manifest(path='.git/config'),
                     manifest(url='-option'), manifest(url='https://example.org/%0ainvalid'),
                     manifest(extra='update = !touch ../outside/ran'), manifest(extra='url=duplicate'),
                     manifest(extra='path=first'), manifest(name='first'), manifest(extra='branch=\x00')]:
            file.write_bytes(data)
            reject_all()
        file.unlink()
        outside = other / 'file'
        outside.write_bytes(manifest())
        file.symlink_to(outside)
        reject_all()
        file.unlink()
        file.write_bytes(manifest())
        nested = root / 'nested'
        nested.symlink_to(other)
        reject_all()
        reject('add', 'https://example.org/c', 'nested/sub')
        nested.unlink()
        reject('add', '--name', '../outside', 'https://example.org/c', 'first')
        setup('init', *flags, 'first')
        child = root / 'first/.git/config'
        original = child.read_bytes()
        held = child.with_name('config.lock')
        held.write_bytes(b'held')
        reject('sync', '--recursive')
        reject('set-url', 'first', 'https://example.org/changed')
        reject('absorbgitdirs', 'first')
        assert held.read_bytes() == b'held' and child.read_bytes() == original
        held.unlink()
        child.unlink()
        child.symlink_to(outside)
        reject('sync')
        reject('absorbgitdirs', 'first')
        assert child.is_symlink() and outside.read_bytes() == manifest() and list(other.iterdir()) == [outside]
        child.unlink()
        child.write_bytes(original)
        tracked = root / 'first/tracked'
        tracked.write_bytes(b'base\n')
        setup('-C', 'first', 'add', 'tracked')
        setup('-C', 'first', '-c', 'maintenance.auto=false', 'commit', '-qm', 'base')
        setup('add', '.gitmodules', 'first')
        setup('submodule', 'absorbgitdirs', 'first')
        gitfile = root / 'first/.git'
        saved = gitfile.read_bytes()
        config_path = root / '.git/modules/first/config'
        saved_config = config_path.read_bytes()
        before = config.read_bytes()
        for obstacle in ['modified', 'staged', 'untracked', 'symlink', 'locked']:
            extra = root / 'first/new'
            lock = config_path.with_name('config.lock')
            if obstacle in ('modified', 'staged'):
                tracked.write_bytes(b'local\n')
                if obstacle == 'staged':
                    setup('-C', 'first', 'add', 'tracked')
            elif obstacle == 'untracked':
                extra.write_bytes(b'keep')
            elif obstacle == 'symlink':
                tracked.unlink()
                tracked.symlink_to(outside)
            else:
                lock.write_bytes(b'held')
            content = tracked.read_bytes()
            watched = [root / '.git', config_path.parent, tracked.parent]
            times = [d.stat().st_mtime_ns for d in watched]
            p = subprocess.run([fori, 'submodule', 'deinit', 'first'], cwd=root, env=env,
                               capture_output=True, timeout=10)
            assert p.returncode and not p.stdout and b'panic' not in p.stderr, (kind, obstacle, p)
            assert recorded_unchanged(config, before, config_path, saved_config, gitfile, saved)
            if b'not supported by fori yet' in p.stderr:
                assert times == [d.stat().st_mtime_ns for d in watched], (kind, obstacle, p)
            assert tracked.read_bytes() == content and outside.read_bytes() == manifest()
            if obstacle == 'locked':
                assert lock.read_bytes() == b'held'
                lock.unlink()
            if obstacle == 'untracked':
                assert extra.read_bytes() == b'keep'
                extra.unlink()
            assert not lock.exists() and not config.with_name('config.lock').exists()
            tracked.unlink()
            tracked.write_bytes(b'base\n')
            setup('-C', 'first', 'add', 'tracked')
            count += 1
        count += sibling_rejection(root, setup, flags, env, kind, fori)
        count += clone_rejections(root, other, setup, flags, env, kind, fori)
        print(kind, count, 'rejections without publication', flush=True)


def sibling_rejection(root, setup, flags, env, kind, fori):
    """The second dirty checkout must not expose the first child's download."""
    parent = root / 'siblings'
    source = root / 'shared-source'
    setup('init', *flags, '-b', 'main', str(source))
    setup('init', *flags, str(parent))
    def commit(text):
        (source / 'value').write_text(text)
        setup('-C', str(source), 'add', 'value')
        setup('-C', str(source), '-c', 'maintenance.auto=false', 'commit', '-qm', text.strip())
    commit('base\n')
    for name in ('a', 'b'):
        setup('-C', str(parent), '-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', str(source), name)
    commit('new\n')
    (parent / 'b/value').write_text('local\n')
    def snapshot():
        return {p.relative_to(parent): p.read_bytes() if p.is_file() else None for p in parent.rglob('*')}
    before = snapshot()
    p = subprocess.run([fori, '-c', 'protocol.file.allow=always', 'submodule', 'update', '--remote'],
                       cwd=parent, env=env, capture_output=True, timeout=30)
    assert p.returncode and not p.stdout and b'panic' not in p.stderr, (kind, p)
    assert snapshot() == before, (kind, p)
    return 1


def clone_rejections(root, outside, setup, flags, env, kind, fori):
    """Preflight even descendants before registering the first child."""
    setup('init', *flags, 'source')
    setup('init', *flags, 'parent')
    parent = root / 'parent'
    source = root / 'source'
    marker = outside / 'ran'
    (source / 'tracked').write_text('child\n')
    setup('-C', 'source', 'add', 'tracked')
    setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qm', 'child')
    oid = setup('-C', 'source', 'rev-parse', 'HEAD').decode()
    setup('-C', 'parent', 'update-index', '--add', '--cacheinfo', '160000', oid, 'nested/sub')
    file = parent / '.gitmodules'
    config = parent / '.git/config'
    before = config.read_bytes()
    count = 0

    def rejected(*args):
        nonlocal count
        original = file.read_bytes()
        dirs = [outside, parent, parent / '.git']
        times = [d.stat().st_mtime_ns for d in dirs]
        p = subprocess.run([fori, *args], cwd=parent, env=env, capture_output=True, timeout=15)
        assert p.returncode and not p.stdout and b'panic' not in p.stderr, (kind, args, p)
        assert times == [d.stat().st_mtime_ns for d in dirs], (kind, args, p)
        assert config.read_bytes() == before and file.read_bytes() == original
        assert not marker.exists() and not list(parent.rglob('*.lock'))
        assert not (parent / 'nested/sub').exists() and not (parent / '.git/modules/child').exists()
        count += 1

    def write(url):
        file.write_text(f'[submodule "child"]\n path = nested/sub\n url = {url}\n')

    update = ['submodule', 'update', '--init', '--recursive']
    permit = ['-c', 'protocol.file.allow=always']
    write(source)
    rejected(*update)
    rejected(*permit, 'submodule', 'add', '--name', '../outside', source, 'nested/sub')
    rejected(*permit, 'submodule', 'add', source, '../outside/new')
    for branch in ('../outside', '-invalid', 'missing'):
        rejected(*permit, 'submodule', 'add', '--branch', branch, source, 'another')
    rejected(*permit, *update, '--jobs', '-1')
    # A plain directory inside a repository must not inherit the outer source.
    empty = source / 'not-a-repository'
    empty.mkdir()
    write(empty)
    rejected(*permit, *update)
    for url in (f'ext::touch {marker}', f'!touch {marker}', '-bad', 'ssh://example.invalid/x'):
        write(url)
        rejected(*permit, *update)
    write(source)
    for path in (parent / 'nested', parent / '.git/modules'):
        path.symlink_to(outside)
        rejected(*permit, *update)
        rejected(*permit, 'submodule', 'add', '--name', 'child', source, 'nested/sub')
        rejected(*permit, 'submodule--helper', 'clone', '--name', 'child', '--path', 'nested/sub', '--url', source)
        path.unlink()
    rejected(*permit, 'submodule--helper', 'clone', '--name', '../outside', '--path', 'nested/sub', '--url', source)
    rejected(*permit, 'submodule--helper', 'clone', '--name', 'child', '--path', '../outside', '--url', source)
    (source / '.gitmodules').write_text(f'[submodule "bad"]\n path = bad\n url = ../bad\n update = !touch {marker}\n')
    setup('-C', 'source', 'add', '.gitmodules')
    setup('-C', 'source', 'update-index', '--add', '--cacheinfo', '160000', oid, 'bad')
    setup('-C', 'source', '-c', 'maintenance.auto=false', 'commit', '-qm', 'bad nested update')
    oid = setup('-C', 'source', 'rev-parse', 'HEAD').decode()
    setup('-C', 'parent', 'update-index', '--add', '--cacheinfo', '160000', oid, 'nested/sub')
    rejected(*permit, *update)
    rejected(*permit, 'submodule', 'add', '--name', 'child', source, 'nested/sub')
    # A failed second inspection must not publish the clean first child.
    first = setup('-C', 'source', 'rev-parse', 'HEAD^').decode()
    setup('-C', 'parent', 'update-index', '--add', '--cacheinfo', '160000', first, 'another')
    with file.open('a') as f:
        f.write(f'[submodule "first"]\n path = another\n url = {source}\n')
    rejected(*permit, *update, '--jobs=2')
    assert not (parent / 'another').exists() and not (parent / '.git/modules/first').exists()
    return count


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', choices=KINDS, action='append')
    args = parser.parse_args()
    for k in args.kind or KINDS:
        check(k, args.upstream.resolve(), args.fori.resolve())
