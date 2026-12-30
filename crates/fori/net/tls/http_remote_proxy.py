"""Compare named HTTP helper routing with disposable origins and proxies."""
import base64
from contextlib import ExitStack
import os
from pathlib import Path
import secrets
import select
import subprocess as sp
import sys
import tempfile
from urllib.parse import urlsplit

from http_family import ADV, REQUEST, Origin, certificates, listen, server
from stateless_http import pkt


class Peer(Origin):
    def do_GET(self):
        url = urlsplit(self.path)
        self.server.events.append((self.command, self.path, self.headers))
        if self.command == 'POST':
            assert self.rfile.read(int(self.headers['Content-Length'])) == REQUEST
            self.answer(b'0000', 'application/x-git-upload-pack-result')
        elif url.path == '/resource':
            self.answer(b'fixture', 'application/octet-stream')
        elif url.query == 'service=git-receive-pack':
            self.answer(pkt(b'# service=git-receive-pack\n')+b'00000000', 'application/x-git-receive-pack-advertisement')
        else:
            self.answer(ADV, 'application/x-git-upload-pack-advertisement')

    do_POST = do_GET


def check(root, tool):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C', GIT_TERMINAL_PROMPT='0')
    sp.run([git, 'init', '-qb', 'main'], cwd=root, env=env, check=True)
    certificates(root)
    receipt = root/'prompt'
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    env['GIT_ASKPASS'] = str(ask)
    token = secrets.token_hex(16)
    encoded = base64.b64encode(('fixture:'+token).encode()).decode()
    with ExitStack() as stack:
        origin, other, selected, secure = [stack.enter_context(listen(root, tls)) for tls in (False, False, False, True)]
        peers = (origin, other, selected, secure)
        for peer in peers:
            peer.RequestHandlerClass = Peer
        tunnel = stack.enter_context(server(root, cert=None, target=secure.server_port))
        base, fallback, route, encrypted = [f'http://127.0.0.1:{p.server_port}' for p in peers]
        encrypted = encrypted.replace('http:', 'https:')
        url = base+'/repo'
        remote = 'remote.Team.one.proxy'
        method = remote+'AuthMethod'
        scoped = 'http.'+url+'.proxy'
        auth = route.replace('://', '://fixture:'+token+'@')
        ask_route = fallback.replace('://', '://fixture@')

        def run(client, label, config, expected, *, extra=None, endpoint=url, mode='list', login=False, connect=False):
            for peer in peers:
                peer.events.clear()
            tunnel.seen.clear()
            settings = dict(env, **(extra or {}), GIT_CONFIG_COUNT=str(len(config)))
            for i, (key, value) in enumerate(config):
                settings['GIT_CONFIG_KEY_'+str(i)] = key
                settings['GIT_CONFIG_VALUE_'+str(i)] = value
            command = [client, '-c', 'http.sslCAInfo=ca.pem', 'remote-http', 'Team.one', endpoint]
            data, answer = b'list\nlist\n\n', b'\n\n'
            if mode == 'receive':
                data, answer = b'list for-push\n\n', b'\n'
            if mode == 'get':
                data, answer = b'get '+endpoint.encode()+b' saved\n\n', b'\n'
            if mode == 'capabilities':
                data = b'capabilities\n\n'
            if mode == 'rpc':
                with sp.Popen(command, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, cwd=root, env=settings) as proc:
                    try:
                        proc.stdin.write(b'list\nstateless-connect git-upload-pack\n')
                        proc.stdin.flush()
                        intro = b'\n\n'+ADV
                        received = bytearray()
                        while len(received) < len(intro):
                            assert select.select([proc.stdout], [], [], 10)[0], label
                            part = os.read(proc.stdout.fileno(), len(intro)-len(received))
                            assert part, label
                            received.extend(part)
                        assert received == intro, label
                        out, err = proc.communicate(REQUEST, timeout=12)
                    finally:
                        if proc.poll() is None:
                            proc.kill()
                    answer = b'00000002'
            else:
                proc = sp.run(command, cwd=root, env=settings, input=data, capture_output=True, timeout=12)
                out, err = proc.stdout, proc.stderr
            assert all(v.encode() not in out+err for v in (token, encoded)), label
            assert not receipt.exists(), (label, 'unexpected proxy prompt')
            assert len(tunnel.seen) == int(connect), (label, 'CONNECT count')
            for _, headers in tunnel.seen:
                assert headers.get('Proxy-Authorization') == ('Basic '+encoded if login else None), label
                assert 'Authorization' not in headers, label
            for peer in peers:
                if peer != expected:
                    assert not peer.events, (label, 'unexpected route')
            if expected is None:
                if mode == 'capabilities':
                    assert proc.returncode == 0 and b'stateless-connect\n' in out, label
                else:
                    assert proc.returncode != 0 and not out and not (root/'saved').exists(), label
                return
            assert proc.returncode == 0 and out == answer, (label, client.name, proc.returncode, out[:50])
            assert [m for m, _, _ in expected.events] == (['GET', 'POST'] if mode == 'rpc' else ['GET']), label
            for _, path, headers in expected.events:
                assert headers['Host'] == urlsplit(endpoint).netloc, label
                assert bool(urlsplit(path).scheme) == (expected in (selected, other)), label
                assert headers.get('Proxy-Authorization') == ('Basic '+encoded if login and not connect else None), label
                assert 'Authorization' not in headers, label
            if mode == 'get':
                assert (root/'saved').read_bytes() == b'fixture'
                (root/'saved').unlink()

        def pair(label, config, expected, **kwargs):
            for client in (git, tool):
                run(client, label, config, expected, **kwargs)
            print(label, 'paired', flush=True)

        pair('named', [(remote, route)], selected)
        pair('scoped', [(remote, route), (scoped, fallback)], selected)
        pair('override-invalid', [('http.proxy', fallback+'/bad'), (remote, route)], selected)
        pair('last', [(remote, fallback), (remote, route)], selected)
        pair('empty', [(remote, ''), (scoped, fallback)], origin, extra={'http_proxy': route})
        pair('last-empty', [(remote, route), (remote, '')], origin)
        pair('case', [('remote.team.one.proxy', route), ('http.proxy', fallback)], other)
        pair('exact', [('remote.Team.proxy', route), ('remote.Team.one.two.proxy', route)], origin)
        pair('environment', [(remote, route)], selected, extra={'http_proxy': fallback})
        pair('bypass', [(remote, route)], origin, extra={'no_proxy': '127.0.0.1'})
        pair('bare-host', [(remote, route.removeprefix('http://'))], selected)
        pair('basic', [(remote, auth), (method, 'basic')], selected, login=True)
        pair('method-precedence', [(method, 'basic'), ('http.proxyAuthMethod', 'digest'), (remote, auth)],
             selected, login=True)
        pair('method-only', [(method, 'basic'), (scoped, auth)], selected, login=True)
        pair('rpc', [(remote, auth), (method, 'basic')], selected, login=True, mode='rpc')
        pair('receive', [(remote, route)], selected, mode='receive')
        pair('resource', [(remote, route)], selected, endpoint=base+'/resource', mode='get')
        pair('unused-login', [('http.proxy', ask_route), (remote, route)], selected)
        pair('unused-login-empty', [('http.proxy', ask_route), (remote, '')], origin)
        pair('tunnel', [(remote, tunnel.url)], secure, endpoint=encrypted+'/repo', connect=True)
        pair('tunnel-basic', [(remote, tunnel.url.replace('://', '://fixture:'+token+'@')), (method, 'basic')],
             secure, endpoint=encrypted+'/repo', connect=True, login=True, mode='rpc')
        pair('tunnel-empty', [('http.proxy', tunnel.url), (remote, '')], secure, endpoint=encrypted+'/repo')
        sp.run([git, 'config', '--local', remote, fallback], cwd=root, env=env, check=True)
        pair('local', [], other)
        pair('local-overridden', [(remote, route)], selected)
        pair('local-cleared', [(remote, '')], origin)
        sp.run([git, 'config', '--local', '--unset', remote], cwd=root, env=env, check=True)
        if tool == git:
            return
        run(tool, 'lazy', [(remote, ask_route)], None, mode='capabilities')
        run(tool, 'bypass-login', [(remote, ask_route)], origin, extra={'NO_PROXY': '*'})
        run(tool, 'trace', [(remote, auth)], selected, login=True, extra={'GIT_TRACE_CURL': '1'})
        for label, config in [('method', [(remote, route), (method, 'digest')]),
                              ('scheme', [(remote, 'https://127.0.0.1')]),
                              ('path', [(remote, auth+'/bad')]),
                              ('deny', [(remote, ask_route), ('protocol.http.allow', 'never')])]:
            run(tool, label, config, None, endpoint=base+'/resource', mode='get')
        run(tool, 'environment-method', [(remote, route), (method, 'basic')], None,
            extra={'GIT_HTTP_PROXY_AUTHMETHOD': 'digest'})
        config_path = root/'.git/config'
        original = config_path.read_bytes()
        for field in (b'proxy', b'proxyAuthMethod'):
            config_path.write_bytes(original+b'\n[remote "Team.one"]\n\t'+field+b'\n')
            run(tool, 'missing-value', [], None, endpoint=base+'/resource', mode='get')
        config_path.write_bytes(original)
        run(tool, 'retry', [(remote, route)], selected, endpoint=base+'/resource', mode='get')
        print('lazy login, bypass, trace, pre-contact refusals and retry passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
