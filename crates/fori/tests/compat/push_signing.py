"""Check real recursive push certificates separately from byte-identical fixture snapshots."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.nested import recursive_push


def configure_key(r, repo, peer, key):
    code, _, err = r.call('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-C', 'fixture', '-f', '../'+key])
    assert code == 0, err
    r.write(peer+'/signers', b'fixture '+(r.base/(key+'.pub')).read_bytes())
    r.setup('-C', peer, 'config', 'gpg.ssh.allowedSignersFile', 'signers')
    r.setup('-C', peer, 'config', 'receive.certNonceSeed', key)
    r.setup('-C', repo, 'config', 'gpg.format', 'ssh')
    r.setup('-C', repo, 'config', 'user.signingKey', ('../' if repo == '.' else '../../')+key)
    r.setup('-C', repo, 'config', 'gpg.ssh.program', './sign')


def check_certificate(r, peer, url, old, new):
    command = old+b' '+new+b' refs/heads/main\n'
    assert (r.root/peer/'input').read_bytes() == command
    body = (r.root/peer/'certificate').read_bytes()
    headers, commands = body.split(b'\n\n', 1)
    assert b'pushee '+url in headers.splitlines()
    assert headers.splitlines()[-1] == b'push-option review'
    assert commands.split(b'-----BEGIN SSH SIGNATURE-----', 1)[0] == command


def trial(upstream, client, kind, mode, invalidate=False, sign_child=False):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        next(recursive_push(r))
        parent, child = '../parent.git', '../child.git'
        old = r.setup('rev-parse', 'HEAD^').strip()
        new = r.setup('rev-parse', 'HEAD').strip()
        required = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
        if mode == 'check':
            r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')

        # The key, timestamps, and receiver nonce differ on every invocation.
        configure_key(r, '.', parent, 'parent-key')
        if sign_child:
            configure_key(r, 'sub', child, 'child-key')
            r.setup('-C', 'sub', 'config', 'push.gpgSign', 'true')
            r.write('sub/sign', b'#!/bin/sh\necho child >>../calls\nexec ssh-keygen "$@"\n').chmod(0o755)
        for peer in (parent, child):
            r.setup('-C', peer, 'config', 'receive.advertisePushOptions', 'true')
            r.write(peer+'/hooks/pre-receive', b'''#!/bin/sh
set -e
cat >>input
test "$GIT_PUSH_OPTION_COUNT:$GIT_PUSH_OPTION_0" = 1:review
if test -n "$GIT_PUSH_CERT"; then
    test "$GIT_PUSH_CERT_STATUS:$GIT_PUSH_CERT_NONCE_STATUS" = G:OK
    git cat-file blob "$GIT_PUSH_CERT" >certificate
fi
''').chmod(0o755)
        signer = b'#!/bin/sh\nset -e\necho sign >>calls\nssh-keygen "$@"\n'
        if invalidate:
            signer += b'''unset GIT_DIR GIT_WORK_TREE GIT_OBJECT_DIRECTORY GIT_INDEX_FILE
git -C sub update-ref refs/remotes/origin/main HEAD^
'''
        r.write('sign', signer).chmod(0o755)
        code, out, err = r.call(client, ['push', '--signed', '--recurse-submodules='+mode,
                                        '-o', 'review', 'origin', 'HEAD:main'])
        calls = b'child\n' if sign_child else b''
        if mode != 'only':
            calls += b'sign\n'
        assert (r.root/'calls').read_bytes() == calls, (code, out, err)
        assert r.setup('-C', child, 'rev-parse', 'main').strip() == required
        if sign_child:
            previous = r.setup('-C', 'sub', 'rev-parse', 'HEAD^').strip()
            check_certificate(r, child, b'../../child.git', previous, required)
        else:
            assert not (r.base/'child.git/certificate').exists()
        assert (r.base/'child.git/input').exists() == (mode != 'check')
        tip = old if invalidate or mode == 'only' else new
        assert r.setup('-C', parent, 'rev-parse', 'main').strip() == tip, (code, out, err)
        assert r.setup('rev-parse', 'origin/main').strip() == tip
        if invalidate:
            assert code != 0 and b'found on any remote' in err, (code, out, err)
            assert not (r.base/'parent.git/input').exists()
            assert r.setup('-C', 'sub', 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'HEAD^')
        else:
            assert code == 0, (out, err)
            assert r.setup('-C', 'sub', 'rev-parse', 'origin/main').strip() == required
            if mode == 'only':
                assert not (r.base/'parent.git/input').exists()
                assert not (r.base/'parent.git/certificate').exists()
            else:
                check_certificate(r, parent, b'../parent.git', old, new)
        for repo in ('.', 'sub', parent, child):
            r.setup('-C', repo, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


def change_after_preview(upstream, client, kind, change):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        next(recursive_push(r))
        child = '../child.git'
        r.setup('-C', child, 'config', 'receive.certNonceSeed', 'child')
        r.setup('-C', 'sub', 'config', 'push.gpgSign', 'true')
        r.setup('-C', 'sub', 'config', 'user.signingKey', 'fixture')
        r.setup('-C', 'sub', 'config', 'gpg.program', './original')
        for name in ('original', 'replacement'):
            r.write('sub/'+name, b'#!/bin/sh\ntouch ../invoked\nexit 1\n').chmod(0o755)
        edit = {
            'policy': 'git -C sub config push.gpgSign false',
            'provider': 'git -C sub config gpg.program ./replacement',
            'capability': 'git -C ../child.git config --unset receive.certNonceSeed',
        }[change]
        r.write('.git/hooks/pre-push', f'''#!/bin/sh
set -e
cat >/dev/null
unset GIT_DIR GIT_WORK_TREE GIT_OBJECT_DIRECTORY GIT_INDEX_FILE
{edit}
touch edited
'''.encode()).chmod(0o755)
        code, out, err = r.call(client, ['push', '--recurse-submodules=on-demand', 'origin', 'HEAD:main'])
        assert (r.root/'edited').exists() and not (r.root/'invoked').exists(), (code, out, err)
        expected = b'does not support --signed' if change == 'capability' else b'submodule changed during push'
        assert code == 128 and expected in err, (code, out, err)
        for repo, peer in (('.', '../parent.git'), ('sub', child)):
            old = r.setup('-C', repo, 'rev-parse', 'HEAD^')
            assert r.setup('-C', repo, 'rev-parse', 'origin/main') == old
            assert r.setup('-C', peer, 'rev-parse', 'main') == old
            r.setup('-C', peer, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    git, candidate = args.upstream.resolve(), args.fori.resolve()
    for recursion in ('check', 'on-demand'):
        for tool in (git, candidate):
            trial(git, tool, args.kind, recursion)
        trial(git, candidate, args.kind, recursion, invalidate=True)
        print(args.kind, recursion, 'verified both signatures and blocked stale coverage')
    for recursion in ('on-demand', 'only'):
        for tool in (git, candidate):
            trial(git, tool, args.kind, recursion, sign_child=True)
        print(args.kind, recursion, 'verified independent child key, nonce, command and options')
    trial(git, candidate, args.kind, 'on-demand', invalidate=True, sign_child=True)
    print(args.kind, 'blocked stale coverage after a signed child update')
    for change in ('policy', 'provider', 'capability'):
        change_after_preview(git, candidate, args.kind, change)
        print(args.kind, 'blocked changed child', change)
