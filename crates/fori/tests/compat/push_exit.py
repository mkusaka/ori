"""Check tracking conflicts and invalid reports after receiver publication."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import filter_receive_report, late_receiver, upstream_peer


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


def invalid_report(upstream, candidate, kind, case, packet):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        upstream_peer(r)
        peer = '../peer'
        branches = ['main']
        if case == 'partial':
            # Advertise keep before main, so a valid row precedes the invalid one.
            r.setup('send-pack', peer, 'main:keep')
            branches.insert(0, 'keep')
        if case == 'batch':
            branches.append('other')
        r.setup('push', 'origin', 'main')
        r.setup('commit', '--allow-empty', '-qm', 'advance')
        if case == 'same':
            r.setup('send-pack', peer, 'main:keep')
            branches.insert(0, 'keep')
        head = r.setup('rev-parse', 'HEAD')
        tracking = r.setup('for-each-ref', 'refs/remotes/')
        filter_receive_report(r, packet)
        gate = late_receiver(r, 42)
        if case == 'push':
            args = ['push', '--porcelain', gate, 'origin']
        else:
            args = ['send-pack', '--helper-status', '--remote=origin', gate, peer]
        code, out, err = r.call(candidate, [*args, *('main:'+name for name in branches)])
        assert (r.root/'calls').read_bytes() == b'call\n'
        sent = ['main'] if case == 'same' else branches
        assert (r.root/peer/'verdict-input').read_text().splitlines() == ['refs/heads/'+name for name in sent]
        assert b'fixture-token' not in out+err
        if case == 'single':
            assert code == 255 and out == b'error refs/heads/main expecting report\n', (code, out, err)
            assert b'invalid ref status from remote' in err
        else:
            assert code == 128 and not out, (code, out, err)
        assert r.setup('for-each-ref', 'refs/remotes/') == tracking
        for name in branches:
            assert r.setup('-C', peer, 'rev-parse', name) == head
        for repo in ('.', peer):
            r.setup('-C', repo, 'fsck', '--strict')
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
    for label, reply in (
        ('single', b'fixture-token %ref'),
        ('partial', b'fixture-token %ref'),
        ('batch', b'fixture-token %ref'),
        ('same', b'fixture-token %ref'),
        ('push', b'fixture-token %ref'),
        ('wrong-ref', b'fixture-token refs/heads/elsewhere'),
        ('message', b'fixture-token %ref extra'),
        ('option', b'option %ref'),
        ('control', b'fixture-token\t %ref'),
        ('no-name', b'fixture-token'),
    ):
        invalid_report(git, candidate, args.kind, label, reply)
        print(args.kind, label, 'kept tracking unchanged after publication')
