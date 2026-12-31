"""Exercise explicit client identity formats with a server requiring mutual TLS."""
from pathlib import Path
import shutil
import ssl
import subprocess as sp
import sys
import tempfile

from home_paths import backend, prepare, server


class Mutual(backend.Peer):
    def do_GET(self):
        self.server.identities.append(self.connection.getpeercert(binary_form=True))
        super().do_GET()

    do_POST = do_GET


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    cert = keys/'client.pem'
    key = keys/'client.key'
    expected = ssl.PEM_cert_to_DER_cert(cert.read_text())
    combined = keys/'combined.pem'
    combined.write_bytes(cert.read_bytes()+key.read_bytes())
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    identity = ['sslCert='+str(cert), 'sslKey='+str(key)]
    formats = ['sslCertType=PEM', 'sslKeyType=PEM']
    types = {'GIT_SSL_CERT_TYPE': 'PEM', 'GIT_SSL_KEY_TYPE': 'PEM'}
    copy = root/'copy'
    with server(keys, client=True) as mutual, server(keys) as other:
        mutual.RequestHandlerClass = Mutual
        mutual.socket.context.maximum_version = ssl.TLSVersion.TLSv1_2
        url = mutual.url+'/peer.git'
        scope = url+'.'

        def run(tool, label, op, config, *, paths=identity, environment=None, global_config=False,
                fail=False, refused=None):
            backend.events, backend.responses, mutual.identities = [], [], []
            start = mutual.attempts
            env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_ASKPASS=str(ask))
            env.update(environment or {})
            args = [tool]
            for setting in [*paths, *config]:
                if global_config:
                    name, value = setting.split('=', 1)
                    setup('config', '--global', 'http.'+name, value)
                else:
                    args += ['-c', 'http.'+setting]
            if op == 'fetch':
                shutil.copytree(root/'seed', copy)
                setup('-C', 'copy', 'remote', 'set-url', 'origin', url)
                receipt = copy/'.git/FETCH_HEAD'
                receipt.write_bytes(b'previous\n')
                args += ['-C', 'copy', 'fetch', '-q', 'origin']
            elif op == 'clone':
                args += ['clone', '-q', url, 'copy']
            else:
                args += ['ls-remote', url, 'HEAD']
            try:
                p = sp.run(args, cwd=root, env=env, capture_output=True, timeout=15)
            finally:
                (home/'.gitconfig').unlink(missing_ok=True)
            assert not (home/'prompt').exists() and not other.attempts, label
            assert b'PRIVATE KEY' not in p.stdout+p.stderr, label
            failed = fail or refused is not None
            assert p.returncode == (128 if failed else 0), (label, tool.name, p.returncode, p.stderr[:100])
            assert p.stdout == (tip+b'\tHEAD\n' if op == 'list' and not failed else b''), label
            if failed:
                assert not backend.events and not mutual.identities, label
                if refused:
                    assert mutual.attempts == start and refused.lower().encode() in p.stderr.lower(), label
                if op == 'clone':
                    assert not copy.exists(), label
                    return
            else:
                phases = ['get', 'post'] + ([] if op == 'list' else ['post'])
                assert [e[0] for e in backend.events] == phases, label
                assert mutual.identities == [expected]*len(phases), label
                assert not any(e[2] for e in backend.events), label
            if op == 'list':
                return
            ids = setup('-C', 'copy', 'rev-parse', 'HEAD', 'origin/main').splitlines()
            assert ids == [first if op == 'fetch' else tip, first if failed else tip], label
            assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n'), label
            assert not setup('-C', 'copy', 'status', '--porcelain'), label
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            setup('-C', 'copy', 'fsck', '--strict')
            result = None
            if op == 'fetch':
                result = receipt.read_bytes()
                if refused:
                    assert result == b'previous\n', label
                elif not failed:
                    assert result.startswith(tip+b'\t\t'), label
            shutil.rmtree(copy)
            return refs, result

        def pair(label, op, config, **kwargs):
            gold = run(git, label, op, config, **kwargs)
            actual = run(client, label, op, config, **kwargs)
            assert actual == gold, label
            print(label, op, 128 if kwargs.get('fail') else 0, 'paired', flush=True)

        for op in ('list', 'clone', 'fetch'):
            pair('certificate', op, formats[:1])
            pair('key', op, formats[1:])
            pair('unprotected', op, ['sslCertPasswordProtected=false'])
            pair('global', op, formats+['sslCertPasswordProtected=off'], global_config=True)
            pair('combined', op, formats, paths=['sslCert='+str(combined)])
            pair('environment', op, [], paths=[], environment=dict(types, GIT_SSL_CERT=str(cert), GIT_SSL_KEY=str(key)))
            pair('override', op, ['sslCertType=DER', 'sslKeyType=DER'], environment=types)
            pair('scoped', op, ['sslCertType=P12', scope+'sslCertType=PEM', scope+'sslKeyType=PEM',
                                'sslKeyType=DER', other.url+'.sslCertPasswordProtected=true'])
            pair('lowercase', op, ['sslCertType=pem', 'sslKeyType=pem'])
            pair('password-scope', op, ['sslCertPasswordProtected=true', scope+'sslCertPasswordProtected=false'])
            pair('env-cert', op, [], environment={'GIT_SSL_CERT_TYPE': 'PEM'})
            pair('env-key', op, [], environment={'GIT_SSL_KEY_TYPE': 'PEM'})
            if client != git:
                for name, value in [('sslCertType', 'P12'), ('sslKeyType', 'DER'),
                                    ('sslCertPasswordProtected', 'true'), ('sslCertPasswordProtected', 'unsupported')]:
                    run(client, name, op, formats+[scope+name+'='+value], refused=name)
                for name in (*types, 'GIT_SSL_CERT_PASSWORD_PROTECTED'):
                    run(client, name, op, formats, environment={name: '1'}, refused=name)
                run(client, 'other-type', op, ['sslKeyType=DER'], environment={'GIT_SSL_CERT_TYPE': 'PEM'},
                    refused='sslKeyType')
                print(op, 'eight refusals before TCP or prompt', flush=True)
            pair('retry', op, formats)
        pair('no-identity', 'list', formats, paths=[], fail=True)
        pair('no-key', 'clone', formats, paths=identity[:1], fail=True)
        pair('wrong-key', 'list', formats, paths=[identity[0], 'sslKey='+str(keys/'valid.key')], fail=True)
        if client == git:
            return
        # A redirected connection must not present the first origin's client identity.
        with server(keys, redirect=mutual.url) as redirect:
            for env_types in (False, True):
                redirect.seen.clear()
                start = mutual.attempts
                env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_SSL_CERT=str(cert),
                           GIT_SSL_KEY=str(key), GIT_ASKPASS=str(ask))
                args = [client]
                if env_types:
                    env.update(types)
                else:
                    for setting in formats:
                        args += ['-c', 'http.'+setting]
                result = sp.run([*args, 'ls-remote', redirect.url+'/peer.git', 'HEAD'], cwd=root,
                                env=env, capture_output=True, timeout=15)
                assert result.returncode == 128 and not result.stdout and not (home/'prompt').exists()
                assert len(redirect.seen) == 1 and mutual.attempts > start
                assert not backend.events and not mutual.identities
            print('two redirected identities withheld', flush=True)
        pair('direct-retry', 'list', formats)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
