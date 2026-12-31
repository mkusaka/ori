"""Compare smart HTTP discovery through a proxy that redirects to a direct origin."""
import base64
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile
from urllib.parse import urlsplit

from home_paths import backend, prepare, server
from proxy_bypass import Redirect


class Proxy(Redirect):
    def do_GET(self):
        self.server.headers_seen.append(self.headers)
        if self.path.startswith(self.server.final):
            self.server.seen.append(self.path)
            backend.Peer.do_GET(self)
        else:
            super().do_GET()

    do_POST = do_GET


class Direct(backend.Peer):
    def do_GET(self):
        self.server.seen.append((self.command, self.path, self.headers))
        if self.server.retire:
            self.close_connection = True
        super().do_GET()

    do_POST = do_GET

    def end_headers(self):
        if self.server.retire:
            self.send_header('Connection', 'close')
        super().end_headers()


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    token = secrets.token_hex(16)
    encoded = base64.b64encode(('fixture:'+token).encode()).decode()
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    with server(keys, cert=None) as proxy, server(keys, cert=None) as plain, server(keys) as secure:
        proxy.RequestHandlerClass = Proxy
        plain.RequestHandlerClass = secure.RequestHandlerClass = Direct
        source = proxy.url.replace('127.0.0.1', 'localhost')+'/peer.git'
        route = proxy.url.replace('://', '://fixture:'+token+'@')
        proxy.final = plain.url.replace('127.0.0.1', 'localhost')+'/peer.git'

        def run(tool, label, target, op, *, retire=False, fail=False, trust=True, family=False, named=False,
                environment=False, extra=False):
            proxy.redirect = target.url
            target.retire = retire
            proxy.seen, proxy.headers_seen, target.seen = [], [], []
            backend.events, backend.responses = [], []
            start = target.attempts
            env = dict(backend.base, no_proxy='127.0.0.0/8', GIT_ASKPASS=str(ask))
            if trust:
                env['GIT_SSL_CAINFO'] = str(keys/'ca.pem')
            args = [tool, '-c', 'http.proxyAuthMethod=basic']
            if environment:
                env['http_proxy'] = route
            else:
                setting = 'remote.origin.proxy' if named else 'http.proxy'
                args += ['-c', setting+'='+route]
            if extra:
                args += ['-c', 'http.extraHeader=X-Origin: first']
            if fail:
                args += ['-c', 'http.followRedirects=false']
            flags = ['-4'] if family else []
            if op == 'list':
                args += ['ls-remote', source, 'HEAD']
            elif op == 'clone':
                args += ['clone', '-q', *flags, source, 'copy']
            else:
                shutil.copytree(root/'seed', copy)
                setup('-C', copy, 'remote', 'set-url', 'origin', source)
                args += ['-C', copy, 'fetch', '-q', *flags, 'origin']
            p = sp.run(args, cwd=root, env=env, capture_output=True, timeout=20)
            assert all(value.encode() not in p.stdout+p.stderr for value in (token, encoded)), label
            assert not (home/'prompt').exists(), label
            success = not fail and trust
            assert p.returncode == (0 if success else 128), (label, tool.name, p.returncode)
            assert p.stdout == (tip+b'\tHEAD\n' if op == 'list' and success else b''), label
            assert proxy.seen == [source+'/info/refs?service=git-upload-pack'], label
            headers, = proxy.headers_seen
            assert headers['Host'] == urlsplit(source).netloc, label
            assert headers['Proxy-Authorization'] == 'Basic '+encoded and not headers['Authorization'], label
            assert headers['X-Origin'] == ('first' if extra else None), label
            if success:
                phases = ['get', 'post'] + ([] if op == 'list' else ['post'])
                assert [event[0] for event in backend.events] == phases, label
                assert len({event[1] for event in backend.events}) == (len(phases) if retire else 1), label
                assert len(target.seen) == len(phases), label
                for verb, path, headers in target.seen:
                    assert path == ('/peer.git/info/refs?service=git-upload-pack' if verb == 'GET'
                                    else '/peer.git/git-upload-pack'), label
                    assert headers['Host'] == urlsplit(target.url).netloc, label
                    assert not headers['Proxy-Authorization'] and not headers['Authorization'], label
                    assert not headers['X-Origin'], label
            else:
                assert not backend.events and not target.seen, label
                assert (target.attempts > start) == (not trust), label
            if op == 'list':
                return
            if op == 'clone' and not success:
                assert not copy.exists(), label
                return
            ids = setup('-C', copy, 'rev-parse', 'HEAD', 'origin/main').splitlines()
            assert ids == [first if op == 'fetch' else tip, tip if success else first], label
            assert setup('-C', copy, 'config', 'remote.origin.url') == source.encode(), label
            assert token.encode() not in (copy/'.git/config').read_bytes(), label
            assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n'), label
            assert not setup('-C', copy, 'status', '--porcelain'), label
            refs = setup('-C', copy, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            setup('-C', copy, 'fsck', '--strict')
            receipt = (copy/'.git/FETCH_HEAD').read_bytes() if op == 'fetch' and success else None
            shutil.rmtree(copy)
            return refs, receipt

        def pair(label, target, op, **kwargs):
            gold = run(git, label, target, op, **kwargs)
            actual = run(client, label, target, op, **kwargs)
            assert actual == gold, label
            print(label, op, 'paired', flush=True)

        for op in ('list', 'clone', 'fetch'):
            pair('plain', plain, op)
            pair('tls', secure, op)
            pair('close', plain, op, retire=True)
            pair('tls-close', secure, op, retire=True)
            pair('environment', plain, op, environment=True)
            pair('disabled', plain, op, fail=True)
            pair('untrusted', secure, op, trust=False)
            if op != 'list':
                pair('named', secure, op, named=True)
                pair('family', plain, op, family=True)
            if client != git:
                run(client, 'scoped', secure, op, extra=True)
                print(op, 'original header withheld', flush=True)
            pair('retry', secure, op)

        # A direct intermediate hop must not disable the configured proxy for a third origin.
        with server(keys, cert=None, redirect=proxy.final.removesuffix('/peer.git')) as middle:
            proxy.redirect = middle.url
            discovery = '/info/refs?service=git-upload-pack'
            for tool in (git, client):
                proxy.seen, proxy.headers_seen, middle.seen = [], [], []
                backend.events, backend.responses = [], []
                start = plain.attempts
                p = sp.run([tool, '-c', 'http.proxy='+route, '-c', 'http.proxyAuthMethod=basic',
                            'ls-remote', source, 'HEAD'], cwd=root, capture_output=True, timeout=15,
                           env=dict(backend.base, NO_PROXY='127.0.0.1'))
                assert p.returncode == 0 and p.stdout == tip+b'\tHEAD\n'
                assert token.encode() not in p.stderr and encoded.encode() not in p.stderr
                assert plain.attempts == start and len(middle.seen) == 1
                path, headers = middle.seen[0]
                assert path == '/peer.git'+discovery and not headers['Proxy-Authorization']
                assert proxy.seen == [source+discovery, proxy.final+discovery, proxy.final+'/git-upload-pack']
                assert all(h['Proxy-Authorization'] == 'Basic '+encoded for h in proxy.headers_seen)
                assert [e[0] for e in backend.events] == ['get', 'post']
            print('proxy-direct-proxy list paired', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
