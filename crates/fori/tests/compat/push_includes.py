"""Candidate-only checks for revoked --force-if-includes evidence."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from push_signing import configure_key
from run import Repo
from scenarios.nested import recursive_push
from scenarios.transfer import lease_peer, record_push_input


def trial(upstream, client, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        old = lease_peer(r)
        base = r.setup('rev-parse', 'base')
        r.setup('branch', 'topic', 'main' if case == 'ancestor' else 'published')
        flags = ['--force-with-lease=topic', '--force-if-includes']
        specs = ['base:topic']
        edit = 'git update-ref -d refs/heads/topic'
        if case == 'expire':
            edit = 'git reflog expire --expire=all refs/heads/topic'
        elif case == 'reset':
            edit += ' && git branch topic base'
        elif case == 'window':
            # The same final tracking tip now excludes the integrating entry.
            r.setup('branch', '-f', 'topic', 'base')
            edit = '''export GIT_COMMITTER_DATE="1800000000 +0000"
git update-ref refs/remotes/origin/topic base
git update-ref refs/remotes/origin/topic published'''
        elif case == 'delete':
            specs = [':topic']
        elif case == 'advance':
            specs = ['main:topic']
        elif case == 'config':
            flags.pop()
            r.setup('config', 'push.useForceIfIncludes', 'true')
        elif case == 'all':
            flags[0] = '--force-with-lease'
        elif case in ('mixed', 'atomic'):
            specs.append('main:new')
            if case == 'atomic':
                flags.append('--atomic')
        signed = case in ('signer', 'signed-hook', 'no-verify')
        if signed:
            configure_key(r, '.', '../peer', 'key')
            flags.append('--signed')
            if case == 'no-verify':
                flags.append('--no-verify')
            signer = 'true'
            if case != 'signed-hook':
                signer, edit = edit, 'true'
            script = '#!/bin/sh\nset -e\necho sign >>events\n'+signer+'\nexec ssh-keygen "$@"\n'
            r.write('sign', script.encode()).chmod(0o755)
        hook = '#!/bin/sh\nset -e\necho hook >>events\ncat >feed\n'+edit+'\n'
        r.write('.git/hooks/pre-push', hook.encode()).chmod(0o755)
        record_push_input(r)
        r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
        code, out, err = r.call(client, ['push', '--porcelain', '--exec=./receiver', *flags, 'origin', *specs])
        assert code == 128 and not out, (code, out, err)
        assert err == b'fatal: tracking lease lost integration evidence during push\n', err
        assert (r.root/'calls').read_bytes() == b'call\n'
        assert (r.root/'received').read_bytes() == b'0000'
        assert not (r.root/'../peer/input').exists()
        events = [] if case == 'no-verify' else ['hook']
        if signed:
            events.append('sign')
        assert (r.root/'events').read_text().splitlines() == events
        if case != 'no-verify':
            rows = (r.root/'feed').read_bytes().splitlines()
            assert len(rows) == len(specs)
            assert any(row.split()[2:] == [b'refs/heads/topic', old.strip()] for row in rows)
        assert r.setup('-C', '../peer', 'rev-parse', 'topic') == old
        assert r.setup('rev-parse', 'origin/topic') == old
        assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/new')
        assert not r.setup('for-each-ref', 'refs/remotes/origin/new')
        if case == 'drop':
            # An independent invocation needs real evidence, not the old decision.
            assert not r.setup('for-each-ref', 'refs/heads/topic')
            args = ['push', '--no-verify', '--porcelain', *flags, 'origin', *specs]
            code, out, err = r.call(client, args)
            assert code == 1 and b'remote ref updated since checkout' in out, (code, out, err)
            assert not (r.root/'../peer/input').exists()
            r.setup('branch', 'topic', 'main')
            code, out, err = r.call(client, args)
            assert code == 0, (code, out, err)
            assert (r.root/'../peer/input').read_bytes() == old.strip()+b' '+base.strip()+b' refs/heads/topic\n'
            assert r.setup('-C', '../peer', 'rev-parse', 'topic') == base
            assert r.setup('rev-parse', 'origin/topic') == base
        for repo in ('.', '../peer'):
            r.setup('-C', repo, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


def recursive_trial(upstream, client, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        next(recursive_push(r))
        flags = ['--force-with-lease=main', '--force-if-includes']
        flags.append('--recurse-submodules='+('only' if case == 'only' else 'on-demand'))
        if case == 'dry':
            flags.append('--dry-run')
        for repo, peer in (('', '../parent.git'), ('sub/', '../child.git')):
            script = b'#!/bin/sh\nset -e\ncat >feed\n'
            if bool(repo) == (case == 'child'):
                script += b'unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY\n'
                script += b'git '+(b'-C .. ' if repo else b'')+b'reflog expire --expire=all refs/heads/main\n'
            r.write(repo+'.git/hooks/pre-push', script).chmod(0o755)
            r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
        code, out, err = r.call(client, ['push', '--porcelain', *flags, 'origin', 'main'])
        if case in ('dry', 'only'):
            assert code == 0, (out, err)
        else:
            assert code == 128 and not out, (code, out, err)
            assert err.endswith(b'fatal: tracking lease lost integration evidence during push\n'), err
        assert not r.setup('reflog', 'show', 'main')
        assert (r.root/'feed').read_bytes()
        assert (r.root/'sub/feed').exists() == (case != 'parent')
        for repo, peer in (('.', '../parent.git'), ('sub', '../child.git')):
            sent = repo == 'sub' and case in ('child', 'only')
            old = r.setup('-C', repo, 'rev-parse', 'main^')
            new = r.setup('-C', repo, 'rev-parse', 'main')
            assert r.setup('-C', peer, 'rev-parse', 'main') == (new if sent else old)
            assert r.setup('-C', repo, 'rev-parse', 'origin/main') == (new if sent else old)
            received = r.root/peer/'input'
            if sent:
                assert received.read_bytes() == old.strip()+b' '+new.strip()+b' refs/heads/main\n'
            else:
                assert not received.exists()
            r.setup('-C', repo, 'fsck', '--strict')
            r.setup('-C', peer, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    for case in ('drop', 'delete', 'advance', 'expire', 'reset', 'window', 'ancestor', 'config', 'all',
                 'mixed', 'atomic', 'signer', 'signed-hook', 'no-verify'):
        trial(args.upstream.resolve(), args.fori.resolve(), args.kind, case)
        print(args.kind, case, 'revoked integration evidence prevented publication')
    for case in ('parent', 'child', 'dry', 'only'):
        recursive_trial(args.upstream.resolve(), args.fori.resolve(), args.kind, case)
        print(args.kind, case, 'verified recursive publication boundary')
