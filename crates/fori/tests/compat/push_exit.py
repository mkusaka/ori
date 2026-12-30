"""Check tracking conflicts after a direct receiver has already finished."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import upstream_peer


def trial(upstream, client, kind, case, conflict):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        upstream_peer(r)
        tracking = 'refs/remotes/origin/main'
        peer = '../peer'
        spec = 'main'
        receipt = b'ok refs/heads/main'
        if case == 'same':
            r.setup('send-pack', peer, 'main')
            receipt += b' up to date'
        elif case in ('advance', 'delete'):
            r.setup('push', 'origin', 'main')
            if case == 'advance':
                r.setup('commit', '--allow-empty', '-qm', 'advance')
            else:
                r.setup('-C', peer, 'config', 'receive.denyDeleteCurrent', 'ignore')
                spec = ':main'
        expected = b'' if case == 'delete' else r.setup('rev-parse', 'HEAD')
        rival = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'competing writer')
        # The wrapper runs in the sender. Move its tracking ref after the full
        # report but before the sender can observe the service exit.
        gate = b'#!/bin/sh\nset -e\necho call >>calls\ngit receive-pack "$@"\n'
        if conflict:
            gate += b'git update-ref refs/remotes/origin/main '+rival
        r.write('gate', gate+b'exit 42\n').chmod(0o755)
        code, out, err = r.call(client, ['send-pack', '--remote=origin', '--helper-status',
                                         '--exec=./gate', peer, spec])
        assert (r.root/'calls').read_bytes() == b'call\n'
        assert out == receipt+b'\n', (code, out, err)
        assert code == (128 if conflict else 42), (code, out, err)
        assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/main') == expected
        assert r.setup('for-each-ref', '--format=%(objectname)', tracking) == (rival if conflict else expected)
        r.setup('fsck', '--strict')
        r.setup('-C', peer, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    git, candidate = args.upstream.resolve(), args.fori.resolve()
    for operation in ('create', 'advance', 'same', 'delete'):
        for tool in (git, candidate):
            trial(git, tool, args.kind, operation, False)
        trial(git, candidate, args.kind, operation, True)
        print(args.kind, operation, 'verified both receipts and preserved competing tracking edit')
