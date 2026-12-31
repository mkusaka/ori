"""Compare proxy exclusions with a rejecting proxy and real smart HTTP origins."""
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from home_paths import backend, prepare, server


class Reject(backend.Peer):
    def do_GET(self):
        self.server.seen.append((self.command, self.path))
        self.send_error(403)

    do_CONNECT = do_GET


class Redirect(backend.Peer):
    def do_GET(self):
        self.server.seen.append(self.path)
        self.send_response(302)
        self.send_header('Location', self.server.redirect+'/peer.git/info/refs?service=git-upload-pack')
        self.send_header('Content-Length', '0')
        self.end_headers()


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    with server(keys, cert=None) as proxy, server(keys, cert=None) as plain, server(keys) as secure:
        proxy.RequestHandlerClass = Reject
        plain.RequestHandlerClass = secure.RequestHandlerClass = backend.Peer
        base = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_ASKPASS=str(ask))

        def run(tool, label, origin, op, exclusion, direct, *, proxy_key='http.proxy', host='127.0.0.1',
                upper=None, prompt=False):
            backend.events, backend.responses = [], []
            proxy.seen.clear()
            start = origin.attempts
            address = origin.url.replace('127.0.0.1', host)
            url = address+'/peer.git'
            env = base.copy()
            if exclusion is not None:
                env['no_proxy'] = exclusion
            if upper is not None:
                env['NO_PROXY'] = upper
            route = proxy.url.replace('://', '://fixture@') if prompt else proxy.url
            args = [tool]
            if proxy_key in ('http_proxy', 'https_proxy', 'ALL_PROXY'):
                env[proxy_key] = route
            else:
                args += ['-c', proxy_key+'='+route]
            if op == 'fetch':
                shutil.copytree(root/'seed', copy)
                setup('-C', 'copy', 'remote', 'set-url', 'origin', url)
                args += ['-C', 'copy', 'fetch', '-q', 'origin']
            elif op == 'clone':
                args += ['clone', '-q', url, 'copy']
            else:
                args += ['ls-remote', url, 'HEAD']
            p = sp.run(args, cwd=root, env=env, capture_output=True, timeout=15)
            assert not (home/'prompt').exists(), label
            assert p.returncode == (0 if direct else 128), (label, tool.name, p.returncode, proxy.seen)
            assert p.stdout == (tip+b'\tHEAD\n' if direct and op == 'list' else b''), label
            if direct:
                assert not proxy.seen and origin.attempts > start, label
                assert [e[0] for e in backend.events] == ['get', 'post'] + (['post'] if op != 'list' else []), label
            else:
                assert origin.attempts == start and not backend.events, label
                request = (('CONNECT', address.split('://')[1]) if origin is secure else
                           ('GET', url+'/info/refs?service=git-upload-pack'))
                assert proxy.seen == [request], (label, proxy.seen)
            if op == 'list':
                return
            if not direct and op == 'clone':
                assert not copy.exists(), label
                return
            ids = setup('-C', copy, 'rev-parse', 'HEAD', 'origin/main').splitlines()
            assert ids == [first if op == 'fetch' else tip, tip if direct else first], label
            assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n'), label
            assert not setup('-C', copy, 'status', '--porcelain'), label
            refs = setup('-C', copy, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            setup('-C', copy, 'fsck', '--strict')
            receipt = (copy/'.git/FETCH_HEAD').read_bytes() if op == 'fetch' and direct else None
            shutil.rmtree(copy)
            return refs, receipt

        def pair(label, origin, op, exclusion, direct, **kwargs):
            gold = run(git, label, origin, op, exclusion, direct, **kwargs)
            actual = run(client, label, origin, op, exclusion, direct, **kwargs)
            assert gold == actual, label
            print(label, op, 'direct' if direct else 'proxy', 'paired', flush=True)

        for op in ('list', 'clone', 'fetch'):
            pair('network', plain, op, '127.0.0.0/8', True)
            pair('last-bit', secure, op, 'localhost, 127.0.0.0/31', True)
            pair('other-network', secure, op, '127.0.0.2/31', False)
            pair('single', plain, op, None, True, upper='127.0.0.1/32', proxy_key='http_proxy')
            pair('override', secure, op, '127.0.0.0/8', True, upper='other', proxy_key='https_proxy')
            pair('not-domain', plain, op, '0.0.1', False)
            pair('mixed-star', plain, op, 'other,*', False)
            pair('wildcard', secure, op, '*', True, proxy_key='ALL_PROXY')
        pair('named', secure, 'fetch', '127.0.0.0/24', True, proxy_key='remote.origin.proxy')
        pair('hostname', plain, 'list', '127.0.0.0/8', False, host='localhost')
        pair('domain', plain, 'list', '.LOCALHOST', True, host='localhost')
        pair('absolute', plain, 'list', 'localhost.', True, host='localhost')
        with server(keys, cert=None, redirect=plain.url) as entry:
            entry.RequestHandlerClass = Redirect
            named = entry.url.replace('127.0.0.1', 'localhost')
            for label, source, route, prefix in [('redirect', entry.url, proxy.url, ''),
                                                  ('proxy-redirect', named, entry.url, named)]:
                for tool in (git, client):
                    entry.seen.clear()
                    proxy.seen.clear()
                    backend.events = []
                    p = sp.run([tool, '-c', 'http.proxy='+route, 'ls-remote', source+'/peer.git', 'HEAD'],
                               cwd=root, env=dict(base, NO_PROXY='127.0.0.0/8'), capture_output=True, timeout=15)
                    assert p.returncode == 0 and p.stdout == tip+b'\tHEAD\n'
                    assert entry.seen == [prefix+'/peer.git/info/refs?service=git-upload-pack'] and not proxy.seen
                    assert [e[0] for e in backend.events] == ['get', 'post']
                print(label, 'list direct paired', flush=True)
        destination = plain.url.replace('127.0.0.1', 'localhost')
        with server(keys, cert=None, redirect=destination) as entry:
            entry.RequestHandlerClass = Redirect
            start = plain.attempts
            for tool in (git, client):
                entry.seen.clear()
                proxy.seen.clear()
                p = sp.run([tool, '-c', 'http.proxy='+proxy.url, 'ls-remote', entry.url+'/peer.git'], cwd=root,
                           env=dict(base, no_proxy='127.0.0.0/8'), capture_output=True, timeout=15)
                assert p.returncode == 128 and not p.stdout
                assert len(entry.seen) == 1 and plain.attempts == start
                assert proxy.seen == [('GET', destination+'/peer.git/info/refs?service=git-upload-pack')]
            print('redirect-denied list proxy paired', flush=True)
            if client == git:
                return
            run(client, 'unused-login', secure, 'list', '127.0.0.0/8', True, prompt=True)
            print('bypassed proxy did not prompt', flush=True)
            entry.seen.clear()
            route = proxy.url.replace('://', '://fixture@')
            p = sp.run([client, '-c', 'http.proxy='+route, 'ls-remote', entry.url+'/peer.git'], cwd=root,
                       env=dict(base, no_proxy='127.0.0.0/8'), capture_output=True, timeout=15)
            assert p.returncode == 128 and not p.stdout and b'proxy bypass policy' in p.stderr, p.stderr[:150]
            assert len(entry.seen) == 1 and plain.attempts == start and not proxy.seen
            assert not (home/'prompt').exists()
        print('unavailable proxy route refused before second hop', flush=True)
        pair('retry', secure, 'fetch', '127.0.0.0/8', True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
