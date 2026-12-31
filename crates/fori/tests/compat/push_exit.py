"""Check tracking conflicts and invalid reports after receiver publication."""
import argparse
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios import cases as scenarios
from scenarios.transfer import filter_receive_report, late_receiver, record_push_input, upstream_peer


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


def tracking_config(upstream, candidate, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        upstream_peer(r)
        peer = '../peer'
        spec = 'main:topic'
        if case in ('delete', 'advance', 'same', 'send-delete', 'lease'):
            r.setup('push', '-q', 'origin', spec)
            if case.endswith('delete'):
                spec = ':topic'
            elif case != 'same':
                r.setup('commit', '--allow-empty', '-qm', 'next')
        if case == 'mapping':
            r.setup('config', 'remote.origin.fetch', '+refs/heads/topic:refs/remotes/origin/custom')
        record_push_input(r)
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\n').chmod(0o755)
        r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unexpected\nexit 1\n').chmod(0o755)
        r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>phases\ncat >/dev/null\n').chmod(0o755)
        send = case.startswith('send')
        args = (['send-pack', '--helper-status', '--remote=origin'] if send else
                ['push', '--porcelain', '--no-verify'])
        args.append('--exec=./receiver')
        if case in ('atomic', 'lease', 'upstream'):
            args.append({'atomic': '--atomic', 'lease': '--force-with-lease', 'upstream': '-u'}[case])
        args.append(peer if send else 'origin')
        if case in ('mixed', 'atomic', 'send-mixed'):
            args.append('main:refs/other/free')
        args.append(spec)
        event = {'unrelated': 'custom', 'ref': 'reference-transaction', 'send-ref': 'reference-transaction'}.get(case, 'pre-push')
        name = 'pre-commit' if case == 'collision' else 'nested.reader'
        setting = 'hook.'+name+'.event'
        r.setup('config', setting, event)
        if case == 'reenabled':
            r.setup('config', 'hook.'+name+'.enabled', 'false')
            r.setup('config', '--add', 'hook.'+name+'.enabled', 'true')
        local = r.setup('for-each-ref')
        remote = r.setup('-C', peer, 'for-each-ref')
        config = (r.root/'.git/config').read_bytes()
        code, out, err = r.call(candidate, args)
        reason = b'collides with a known event' if case == 'collision' else b'hook.nested.reader.command'
        assert code == 128 and not out and reason in err, (case, code, out, err)
        assert (r.root/'calls').read_bytes() == b'call\n' and (r.root/'received').read_bytes() == b'0000'
        assert not (r.root/peer/'input').exists() and not (r.root/'phases').exists()
        assert (r.root/'.git/config').read_bytes() == config and not (r.root/'unexpected').exists()
        assert r.setup('for-each-ref') == local and r.setup('-C', peer, 'for-each-ref') == remote
        assert not list(r.base.rglob('*.lock'))

        # Only a fresh invocation after a repair may publish the selected rows.
        r.setup('config', '--unset-all', setting)
        code, out, err = r.call(candidate, args)
        assert code == 0 and not (r.root/'unexpected').exists(), (code, out, err)
        assert (r.root/'calls').read_bytes() == b'call\ncall\n'
        assert (r.root/peer/'input').exists() == (case != 'same')
        tip = b'' if case.endswith('delete') else r.setup('rev-parse', 'HEAD')
        local_name = 'custom' if case == 'mapping' else 'topic'
        for repo, ref in ((peer, 'refs/heads/topic'), ('.', 'refs/remotes/origin/'+local_name)):
            assert r.setup('-C', repo, 'for-each-ref', '--format=%(objectname)', ref) == tip
            r.setup('-C', repo, 'fsck', '--strict')
        if case in ('mixed', 'atomic', 'send-mixed'):
            assert r.setup('-C', peer, 'rev-parse', 'refs/other/free') == tip
        if case != 'same':
            assert b'committed' in (r.root/'phases').read_bytes().splitlines()
        assert not list(r.base.rglob('*.lock'))


def current_receipts(git, candidate, kind):
    count = 0
    for name in scenarios:
        if not name.startswith(('push.current-receipt-', 'push.destination-error-')):
            continue
        results = []
        for tool in (git, candidate):
            with TemporaryDirectory() as directory:
                r = Repo(Path(directory), git, kind)
                steps = scenarios[name](r)
                args, data = next(steps)
                results.append(r.call(tool, args, data))
                assert next(steps, None) is None
                assert not list(r.base.rglob('*.lock'))
        expected, actual = results
        assert expected == actual, (name, expected, actual)
        code, out, err = actual
        if name.startswith('push.destination-error-'):
            assert code == 128 and not out and err.startswith(b'fatal:'), (name, actual)
            assert b'Pushing to ' not in err
        elif name.endswith('-veto'):
            assert code == 128 and b'veto' in err and b'Done' not in out, (name, actual)
            if 'porcelain' in name:
                assert b'[up to date]' in out, actual
        else:
            assert code == 0, (name, actual)
        if code or 'mixed' in name or 'quiet' in name or 'porcelain' in name:
            assert b'Everything up-to-date' not in err, (name, actual)
        else:
            assert err.endswith(b'Everything up-to-date\n'), (name, actual)
            assert err.count(b'Everything up-to-date') == (2 if 'urls' in name else 1)
        count += 1
    assert count == 28, count
    print(kind, count, 'exact push completion and destination checks')

    # Final bytes alone cannot prove the summary was withheld during the transaction.
    for tool in (git, candidate):
        with TemporaryDirectory() as directory:
            r = Repo(Path(directory), git, kind)
            upstream_peer(r)
            r.setup('send-pack', '../peer', 'main')
            r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
cat >/dev/null
if grep -q 'Everything up-to-date' progress; then touch premature; fi
echo "$1" >>phases
''').chmod(0o755)
            progress = r.root/'progress'
            with progress.open('wb') as err:
                result = subprocess.run([tool, 'push', 'origin', 'main'], cwd=r.root, env=r.env,
                                        stdout=subprocess.PIPE, stderr=err, timeout=30)
            assert result.returncode == 0 and not result.stdout, progress.read_bytes()
            assert (r.root/'phases').read_bytes().splitlines() == [b'preparing', b'prepared', b'committed']
            assert not (r.root/'premature').exists()
            assert progress.read_bytes() == b'Everything up-to-date\n'
            assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'main')
    print(kind, 'withheld completion through committed tracking hook')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--tracking-config', action='store_true')
    mode.add_argument('--current-receipts', action='store_true')
    args = parser.parse_args()
    git, candidate = args.upstream.resolve(), args.fori.resolve()
    if args.current_receipts:
        current_receipts(git, candidate, args.kind)
        raise SystemExit(0)
    if args.tracking_config:
        for case in ('missing', 'ref', 'unrelated', 'collision', 'reenabled', 'advance', 'delete', 'same',
                     'lease', 'upstream', 'mapping', 'mixed', 'atomic', 'send', 'send-ref', 'send-delete', 'send-mixed'):
            tracking_config(git, candidate, args.kind, case)
            print(args.kind, case, 'validated hook configuration before tracking push')
        raise SystemExit(0)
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
