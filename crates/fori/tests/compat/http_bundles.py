"""Compare token lists separately: Git retains the downloaded files under random names."""
import argparse
from contextlib import ExitStack
from pathlib import Path
import tempfile

from run import Repo, difference
from scenarios.smart_http import bundle_list


def compare(base, git, fori, kind):
    repos = [Repo(base / name, git, kind) for name in ('git', 'fori')]
    with ExitStack() as stack:
        streams = [bundle_list(r) for r in repos]
        for stream in streams:
            stack.callback(stream.close)
        steps_for(repos, streams, git, fori, kind)


def steps_for(repos, streams, git, fori, kind):
    downloads = []
    for steps in zip(*streams, strict=True):
        states = []
        for r, tool, (args, data) in zip(repos, (git, fori), steps):
            code, out, err = r.call(tool, args, data)
            assert (code, out, err) == (0, b'', b''), (tool, args, code, out, err)
            state = r.state()
            if r is repos[0]:
                downloads.extend([r.bundle, r.manifest])
                retained = [k for k in state if k.startswith('copy/.git/objects/bundles/tmp_uri_')]
                assert sorted(state[k][1] for k in retained) == sorted(downloads)
                for key in retained:
                    del state[key]
            states.append(state)
        delta = difference(*states)
        assert not delta, delta
    print(kind, 'token clone and incremental fetch: refs, config, objects, fsck equal;',
          len(downloads), 'retained downloads in Git only')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        compare(Path(directory), args.upstream.resolve(), args.fori.resolve(), args.kind)
