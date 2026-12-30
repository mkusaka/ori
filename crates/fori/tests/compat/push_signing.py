"""Check real recursive push certificates separately from byte-identical fixture snapshots."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.nested import recursive_push


def trial(upstream, client, kind, mode, invalidate=False):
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
        code, _, err = r.call('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-C', 'fixture', '-f', '../key'])
        assert code == 0, err
        r.write(parent+'/signers', b'fixture '+(r.base/'key.pub').read_bytes())
        r.setup('-C', parent, 'config', 'gpg.ssh.allowedSignersFile', 'signers')
        r.setup('-C', parent, 'config', 'receive.certNonceSeed', 'fixture')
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
        r.setup('config', 'gpg.format', 'ssh')
        r.setup('config', 'user.signingKey', '../key')
        r.setup('config', 'gpg.ssh.program', './sign')
        signer = b'#!/bin/sh\nset -e\necho sign >>calls\nssh-keygen "$@"\n'
        if invalidate:
            signer += b'''unset GIT_DIR GIT_WORK_TREE GIT_OBJECT_DIRECTORY GIT_INDEX_FILE
git -C sub update-ref refs/remotes/origin/main HEAD^
'''
        r.write('sign', signer).chmod(0o755)
        code, out, err = r.call(client, ['push', '--signed', '--recurse-submodules='+mode,
                                        '-o', 'review', 'origin', 'HEAD:main'])
        assert (r.root/'calls').read_bytes() == b'sign\n'
        assert r.setup('-C', child, 'rev-parse', 'main').strip() == required
        assert not (r.base/'child.git/certificate').exists()
        assert (r.base/'child.git/input').exists() == (mode == 'on-demand')
        tip = old if invalidate else new
        assert r.setup('-C', parent, 'rev-parse', 'main').strip() == tip, (code, out, err)
        assert r.setup('rev-parse', 'origin/main').strip() == tip
        if invalidate:
            assert code != 0 and b'found on any remote' in err, (code, out, err)
            assert not (r.base/'parent.git/input').exists()
            assert r.setup('-C', 'sub', 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'HEAD^')
        else:
            assert code == 0, (out, err)
            command = old+b' '+new+b' refs/heads/main\n'
            assert (r.base/'parent.git/input').read_bytes() == command
            body = (r.base/'parent.git/certificate').read_bytes()
            headers, commands = body.split(b'\n\n', 1)
            assert b'pushee ../parent.git' in headers.splitlines()
            assert headers.splitlines()[-1] == b'push-option review'
            assert commands.split(b'-----BEGIN SSH SIGNATURE-----', 1)[0] == command
        for repo in ('.', 'sub', parent, child):
            r.setup('-C', repo, 'fsck', '--strict')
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
