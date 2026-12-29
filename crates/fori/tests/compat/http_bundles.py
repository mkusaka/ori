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
    with backend(r) as url:
        code, out, err = r.call(fori, ['clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy'])
        assert (code, out, err) == (0, b'', b'')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        increment = r.setup('bundle', 'create', '-', 'main', '^main~1')
        r.setup('push', '-q', '../peer/.git', 'main')

        def interfere():
            if target == 'ref':
                r.setup('-C', '../copy', 'update-ref', ref, 'HEAD~1')
            else:
                r.setup('-C', '../copy', 'config', token, '99')
            return increment

        catalog(r, (2, 'next', interfere))
        code, out, err = r.call(fori, ['-C', '../copy', 'fetch', '-q', '--no-auto-maintenance', 'origin'])
        assert code != 0 and not out and err, (code, out, err)
        assert r.downloads == ['bundle-list', 'next.bundle']
        if target == 'ref':
            assert r.setup('-C', '../copy', 'rev-parse', ref) == r.setup('rev-parse', 'main~2')
        assert r.setup('-C', '../copy', 'config', token) == (b'1\n' if target == 'ref' else b'99\n')
        assert r.setup('-C', '../copy', 'rev-parse', 'origin/main') == r.setup('rev-parse', 'main~1')
        r.setup('-C', '../copy', 'fsck', '--strict')
        print(kind, target, 'concurrent update preserved')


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
            for target in ('ref', 'token'):
                concurrent(Path(directory)/target, args.upstream.resolve(), args.fori.resolve(), args.kind, target)
