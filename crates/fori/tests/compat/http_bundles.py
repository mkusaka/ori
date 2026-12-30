"""Compare token lists separately: Git retains the downloaded files under random names."""
import argparse
from contextlib import ExitStack
from pathlib import Path
import tempfile

from run import Repo, difference
from scenarios.smart_http import backend, bundle_fresh, bundle_list, bundle_snapshot, bundle_incremental, catalog, peer


cases = {
    'token': bundle_list,
    'snapshot': bundle_snapshot,
    'fresh': lambda r: bundle_fresh(r, True),
    'incomplete': lambda r: bundle_fresh(r, False),
    'present': lambda r: bundle_incremental(r, True),
    'chain': lambda r: bundle_incremental(r, False),
}


def compare(base, git, fori, kind, scenario):
    repos = [Repo(base / name, git, kind) for name in ('git', 'fori')]
    with ExitStack() as stack:
        streams = [scenario(r) for r in repos]
        for stream in streams:
            stack.callback(stream.close)
        steps_for(repos, streams, git, fori, kind)


def steps_for(repos, streams, git, fori, kind):
    downloads = []
    for steps in zip(*streams, strict=True):
        states = []
        for r, tool, (args, data) in zip(repos, (git, fori), steps):
            code, out, err = r.call(tool, args, data)
            expected = b''
            if getattr(r, 'incomplete', False):
                expected = b'warning: failed to fetch objects from bundle URI\n'
                if tool == git:
                    uri = args[2].split('=', 1)[1].encode()
                    expected = (b"warning: file at URI '%s' is not a bundle or bundle list\n"
                                b"warning: failed to fetch objects from bundle URI '%s'\n") % (uri, uri)
            assert (code, out, err) == (0, b'', expected), (tool, args, code, out, err)
            state = r.state()
            if r is repos[0] or fori == git:
                if hasattr(r, 'served'):
                    # An unsuccessful list is removed; the downloaded members still remain.
                    downloads = r.served[1:] if getattr(r, 'incomplete', False) else r.served
                elif r is repos[0]:
                    downloads.extend([r.bundle, r.manifest])
                retained = [k for k in state if k.startswith('copy/.git/objects/bundles/tmp_uri_')]
                assert sorted(state[k][1] for k in retained) == sorted(downloads)
                for key in retained:
                    del state[key]
            states.append(state)
        delta = difference(*states)
        assert not delta, delta
    print(kind, 'token clone and incremental fetch: refs, config, objects, fsck equal;',
          len(downloads), 'retained downloads checked per Git client')


def concurrent(base, git, fori, kind, target):
    r = Repo(base, git, kind)
    peer(r)
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.setup('push', '-q', '../peer/.git', 'main')
    catalog(r, (1, 'base', r.setup('bundle', 'create', '-', 'main')))
    ref = 'refs/bundles/heads/main'
    token = 'fetch.bundleCreationToken'
    uri = 'fetch.bundleURI'
    config = r.base/'copy/.git/config'
    with backend(r) as url:
        code, out, err = r.call(fori, ['clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy'])
        assert (code, out, err) == (0, b'', b'')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        increment = r.setup('bundle', 'create', '-', 'main', '^main~1')
        r.setup('push', '-q', '../peer/.git', 'main')

        original = url + '/bundle-list'
        if target in ('inherited', 'insert'):
            r.setup('-C', '../copy', 'config', '--unset', uri)
            r.env['GIT_CONFIG_GLOBAL'] = str(r.base/'global')
            r.setup('config', '--global', uri, original)
        if target == 'comment':
            line = original.encode() + b' # preserve this URI'
            config.write_bytes(config.read_bytes().replace(original.encode(), line))
        observed = []

        def interfere():
            def edit(*args):
                r.setup('-C', '../copy', 'config', *args)
            if target == 'ref':
                r.setup('-C', '../copy', 'update-ref', ref, 'HEAD~1')
            elif target == 'token':
                edit(token, '99')
            elif target == 'replace':
                edit(uri, url + '/different')
            elif target == 'remove':
                edit('--unset', uri)
            elif target in ('append', 'insert'):
                # The effective URL is unchanged; the direct local series is not.
                edit('--add', uri, original)
            elif target in ('comment', 'inherited'):
                edit('demo.peer', 'retained')
            else:
                raise AssertionError(target)
            observed.append(config.read_bytes())
            return increment

        catalog(r, (2, 'next', interfere))
        fetch = ['-C', '../copy', 'fetch', '-q', '--no-auto-maintenance', 'origin']
        code, out, err = r.call(fori, fetch)
        assert r.downloads == ['bundle-list', 'next.bundle'] and len(observed) == 1
        if target in ('comment', 'inherited'):
            assert (code, out, err) == (0, b'', b'')
            assert r.setup('-C', '../copy', 'config', 'demo.peer') == b'retained\n'
            if target == 'comment':
                assert line in config.read_bytes()
            else:
                assert r.call(git, ['-C', '../copy', 'config', '--local', uri]) == (1, b'', b'')
        else:
            assert code != 0 and not out and err, (target, code, out, err)
            assert config.read_bytes() == observed[0]
            if target == 'ref':
                assert r.setup('-C', '../copy', 'rev-parse', ref) == r.setup('rev-parse', 'main~2')
            elif target != 'token':
                assert b"config changed before updating 'fetch.bundleuri'" in err, err
            assert r.setup('-C', '../copy', 'config', token) == (b'99\n' if target == 'token' else b'1\n')
            assert r.setup('-C', '../copy', 'rev-parse', 'origin/main') == r.setup('rev-parse', 'main~1')
            assert not config.with_name('config.lock').exists()
            r.setup('-C', '../copy', 'fsck', '--strict')
            # Restore the original tracking pair and retry in the same repository.
            r.setup('-C', '../copy', 'config', '--replace-all', uri, original)
            r.setup('-C', '../copy', 'config', token, '1')
            catalog(r, (2, 'next', increment))
            assert r.call(fori, fetch) == (0, b'', b'')
            assert r.downloads == ['bundle-list', 'next.bundle']
        assert r.setup('-C', '../copy', 'config', token) == b'2\n'
        for name in (ref, 'origin/main'):
            assert r.setup('-C', '../copy', 'rev-parse', name) == r.setup('rev-parse', 'main')
        r.setup('-C', '../copy', 'fsck', '--strict')
        print(kind, target, 'concurrent update preserved')


def moved_download(base, git, fori, kind, target):
    r = Repo(base, git, kind)
    peer(r)
    r.setup('branch', 'other')
    bundle = r.setup('bundle', 'create', '-', 'main')
    catalog(r, (1, 'base', bundle))
    scratch = base/'scratch'
    scratch.mkdir()
    r.env['TMPDIR'] = str(scratch)
    name = 'bundle-list' if target == 'manifest' else 'base.bundle'
    original = r.catalog[name]
    replacement = (original.replace(b'creationToken = 1', b'creationToken = 99') if target == 'manifest'
                   else r.setup('bundle', 'create', '-', 'other'))
    assert replacement != original
    moved = base/'moved'
    paths = []

    def swap():
        # The client has opened the output but the HTTP response has not started.
        path, = scratch.glob('tmp_fori_*')
        path.rename(moved)
        path.write_bytes(replacement)
        paths.append(path)
        return original

    r.catalog[name] = swap
    with backend(r) as url:
        result = r.call(fori, ['clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy'])
        assert len(paths) == 1 and paths[0].read_bytes() == replacement
        warning = b"warning: unable to remove '%s': file was replaced; leaving it in place\n" % bytes(paths[0])
        assert result == (0, b'', warning), result
        assert r.downloads == ['bundle-list', 'base.bundle']
        assert moved.read_bytes() == original
        token = r.setup('-C', '../copy', 'config', 'fetch.bundleCreationToken')
        names = r.setup('-C', '../copy', 'for-each-ref', '--format=%(refname)', 'refs/bundles/')
        assert (token, names) == (b'1\n', b'refs/bundles/heads/main\n'), (target, token, names)
        r.setup('-C', '../copy', 'fsck', '--strict')
        print(kind, target, 'original download used, replacement untouched')


def local_resources(base, git, fori, kind):
    r = Repo(base, git, kind)
    peer(r)
    full = r.setup('bundle', 'create', '-', 'main')
    filtered = r.setup('bundle', 'create', '-', '--filter=blob:none', 'main')
    seed = base/'seed.bundle'
    args = ['-c', 'protocol.file.allow=always', 'clone', '-q', '--bundle-uri='+seed.as_uri(),
            r.root.as_uri(), '../copy']
    for payload, reason in [(filtered, b'cannot clone from filtered bundle'),
                            (full.split(b'\n\n', 1)[0] + b'\n', b'incomplete or oversized bundle header'),
                            (b'# v2 git bundle\nbad\n\n', b'invalid bundle header')]:
        seed.write_bytes(payload)
        code, out, err = r.call(fori, args)
        assert code == 128 and not out and reason in err, (code, out, err)
        assert not (base/'copy').exists()
    seed.write_bytes(full)
    assert r.call(fori, args) == (0, b'', b'')
    assert r.setup('-C', '../copy', 'rev-parse', 'refs/bundles/heads/main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../copy', 'fsck', '--strict')
    print(kind, 'filtered, truncated and malformed resources refused; valid local retry passed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        for name, scenario in cases.items():
            print(name, end=': ', flush=True)
            compare(Path(directory)/name, args.upstream.resolve(), args.fori.resolve(), args.kind, scenario)
        if args.upstream.resolve() != args.fori.resolve():
            for target in ('ref', 'token', 'replace', 'remove', 'append', 'insert', 'inherited', 'comment'):
                concurrent(Path(directory)/target, args.upstream.resolve(), args.fori.resolve(), args.kind, target)
            for target in ('manifest', 'member'):
                moved_download(Path(directory)/target, args.upstream.resolve(), args.fori.resolve(), args.kind, target)
            local_resources(Path(directory)/'local', args.upstream.resolve(), args.fori.resolve(), args.kind)
