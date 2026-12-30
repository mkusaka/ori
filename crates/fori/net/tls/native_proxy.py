"""Compare command-level HTTP routes with distinct origin, proxy and fallback listeners."""
import base64
from contextlib import ExitStack
import os
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile
from types import SimpleNamespace
from urllib.parse import urlsplit

from http_family import certificates, listen, server
from scenarios.smart_http import Handler


class Peer(Handler):
    def do_GET(self):
        self.server.events.append((self.command, self.path, self.headers))
        if self.server.reject:
            self.send_error(403)
        else:
            super().do_GET()

    do_POST = do_GET

    def payload(self):
        body = super().payload()
        if self.path.endswith('/git-receive-pack') and body and body != b'0000':
            self.server.updates += 1
        return body


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C', GIT_TERMINAL_PROMPT='0')
    certificates(root)

    def setup(*args):
        return sp.run([git, *args], cwd=root, env=env, check=True, capture_output=True, timeout=15).stdout.strip()

    setup('init', '-qb', 'main', 'peer')
    (root/'peer/data').write_bytes(b'contents')
    setup('-C', 'peer', 'add', 'data')
    setup('-C', 'peer', '-c', 'user.name=Fixture', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'first')
    setup('-C', 'peer', 'config', 'uploadpack.allowFilter', 'true')
    setup('-C', 'peer', 'config', 'uploadpack.allowAnySHA1InWant', 'true')
    setup('-C', 'peer', 'config', 'http.receivepack', 'true')
    tip = setup('-C', 'peer', 'rev-parse', 'HEAD')
    setup('clone', '-q', '--no-local', 'peer', 'sender')
    setup('-C', 'sender', 'remote', 'remove', 'origin')
    secret = secrets.token_hex(16)
    encoded = base64.b64encode(('fixture:'+secret).encode())
    with ExitStack() as stack:
        direct, selected, fallback, secure = peers = [stack.enter_context(listen(root, tls))
                                                      for tls in (False, False, False, True)]
        tunnel = stack.enter_context(server(root, cert=None, target=secure.server_port))
        for peer in peers:
            peer.RequestHandlerClass = Peer
            peer.roots = {'': SimpleNamespace(base=root, env=env, git=git)}
            peer.reject = False
        base, route, other, encrypted = [f'http://127.0.0.1:{p.server_port}' for p in peers]
        url = base+'/peer.git'
        tls = encrypted.replace('http:', 'https:')+'/peer.git'
        key = 'remote.Team.one.proxy'
        auth = route.replace('://', '://fixture:'+secret+'@')
        scoped = 'http.'+url+'.proxy='
        for name, proxy in [('Team.one', route), ('second', other), ('clear', '')]:
            setup('-C', 'sender', 'remote', 'add', name, url)
            setup('-C', 'sender', 'config', 'remote.'+name+'.proxy', proxy)

        def run(tool, label, expected, config=(), *, mode='clone', name='Team.one', flags=(), endpoint=url,
                extra=None, login=False, failed=False, connect=False):
            for peer in peers:
                peer.events.clear()
                peer.updates = 0
            tunnel.seen.clear()
            cmd = [tool, '-c', 'http.sslCAInfo='+str(root/'ca.pem')]
            for setting in config:
                cmd.extend(['-c', setting])
            copy = root/'copy'
            push = mode in ('preview', 'push', 'send-pack')
            target = 'refs/heads/delivery'
            if mode == 'clone':
                cmd.extend(['clone', '-q', *flags])
                if name:
                    cmd.extend(['-o', name])
                cmd.extend([endpoint, copy])
            elif mode == 'fetch':
                setup('init', '-qb', 'empty', 'copy')
                setup('-C', 'copy', 'remote', 'add', name, endpoint)
                setup('-C', 'copy', 'config', key, route)
                cmd.extend(['-C', copy, 'fetch', '-q', name])
            elif mode == 'list':
                cmd.extend(['-C', 'sender', 'ls-remote', name or endpoint, 'refs/heads/main'])
            elif push:
                assert not setup('-C', 'peer', 'for-each-ref', target)
                cmd.extend(['-C', 'sender', 'send-pack' if mode == 'send-pack' else 'push', *flags])
                if mode == 'preview':
                    cmd.append('--dry-run')
                cmd.extend([name or endpoint, 'main:'+target])
            else:
                raise AssertionError(mode)
            p = sp.run(cmd, cwd=root, env=dict(env, **(extra or {})), capture_output=True, timeout=20)
            assert secret.encode() not in p.stderr+p.stdout and encoded not in p.stderr+p.stdout, label
            assert (p.returncode != 0) == failed, (label, tool.name, p.returncode, p.stderr[:170])
            assert bool(tunnel.seen) == connect, label
            for peer in peers:
                if peer is not expected:
                    assert not peer.events, (label, tool.name, 'wrong listener', peer.server_port)
            if expected:
                events = expected.events
                service = 'git-receive-pack' if push else 'git-upload-pack'
                assert events and events[0][0] == 'GET', (label, 'missing discovery')
                for method, path, headers in events:
                    prefix = base if expected in (selected, fallback) else ''
                    suffix = 'info/refs?service='+service if method == 'GET' else service
                    assert path == prefix+'/peer.git/'+suffix, (label, method, path)
                    assert headers['Host'] == urlsplit(endpoint).netloc, label
                    assert headers['Proxy-Authorization'] == ('Basic '+encoded.decode() if login else None), label
                    assert not headers['Authorization'], label
                if mode == 'preview' or failed:
                    assert all(row[0] == 'GET' for row in events), label
                else:
                    assert any(row[0] == 'POST' for row in events), label
                if '--filter=blob:none' in flags:
                    assert sum(row[0] == 'GET' for row in events) >= 2, label
            if push:
                assert sum(peer.updates for peer in peers) == int(mode == 'push' and not failed), label
                result = setup('-C', 'peer', 'for-each-ref', '--format=%(objectname)', target)
                assert result == (tip if mode == 'push' and not failed else b''), label
                if result:
                    setup('-C', 'peer', 'update-ref', '-d', target, tip)
                setup('-C', 'peer', 'fsck', '--strict')
            elif failed:
                assert not copy.exists(), label
            elif mode == 'list':
                assert p.stdout == tip+b'\trefs/heads/main\n', label
            else:
                ref = 'HEAD' if mode == 'clone' else 'refs/remotes/'+name+'/main'
                assert setup('-C', copy, 'rev-parse', ref) == tip
                if mode == 'clone':
                    assert (copy/'data').read_bytes() == b'contents'
                    if '-c' in flags:
                        assert setup('-C', copy, 'config', key) == route.encode()
                setup('-C', copy, 'fsck', '--strict')
                shutil.rmtree(copy)

        def pair(label, *args, **kwargs):
            for tool in (git, client):
                run(tool, label, *args, **kwargs)
            print(label, 'paired', flush=True)

        named = key+'='+route
        pair('named', selected, [named])
        pair('origin', selected, ['remote.origin.proxy='+route], name=None)
        pair('default-name', selected, ['clone.defaultRemoteName=Team.one', named], name=None)
        pair('persist', selected, flags=['-c', named])
        pair('filtered-reconnect', selected, [named], flags=['--filter=blob:none'])
        pair('case', fallback, ['remote.team.one.proxy='+route, 'http.proxy='+other])
        pair('last', selected, [key+'='+other, named])
        pair('scoped', selected, [named, scoped+other])
        pair('environment', selected, [named], extra={'http_proxy': other})
        pair('empty', direct, [key+'=', scoped+other], extra={'http_proxy': route})
        pair('bypass', direct, [named], extra={'no_proxy': '127.0.0.1'})
        pair('invalid-default', selected, ['http.proxy='+other+'/bad', named])
        pair('basic', selected, [key+'='+auth, key+'AuthMethod=basic'], login=True)
        pair('connect', secure, [key+'='+tunnel.url], endpoint=tls, connect=True)
        pair('fetch', selected, mode='fetch')
        for mode in ('list', 'preview', 'push'):
            for name, peer in [('Team.one', selected), ('second', fallback), ('clear', direct), (None, direct)]:
                default = route if name == 'second' else other
                pair(mode+'-'+(name or 'anonymous'), peer, ['http.proxy='+default] if name else [], mode=mode, name=name)
        pair('push-invalid-default', selected, ['http.proxy='+other+'/bad'], mode='push')
        pair('push-basic', selected, [key+'='+auth, key+'AuthMethod=basic'], mode='push', login=True)
        if client == git:
            return
        for mode in ('clone', 'list', 'preview', 'push'):
            run(client, mode+'-invalid', None, [key+'='+route+'/bad'], mode=mode, failed=True)
            run(client, mode+'-method', None, [named, key+'AuthMethod=digest'], mode=mode, failed=True)
        run(client, 'send-pack-http', None, mode='send-pack', name=None, failed=True)
        run(client, 'custom-receiver', None, mode='push', flags=['--receive-pack=other'], failed=True)
        run(client, 'local-credentials', None, flags=['-c', key+'='+auth], failed=True)
        run(client, 'bundle-preflight', None, [key+'='+route+'/bad'],
            flags=['--bundle-uri='+url+'/seed.bundle'], failed=True)
        selected.reject = True
        run(client, 'proxy-down', selected, [named], failed=True)
        selected.reject = False
        run(client, 'retry', selected, [named])
        print('invalid routes, persisted credentials and fallback refused; clean retry passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
