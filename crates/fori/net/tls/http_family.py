"""Compare HTTP helper address selection using only loopback listeners."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import select
import socket
import ssl
import subprocess as sp
import sys
import tempfile
import threading

from loopback import ThreadingHTTPServer
from stateless_http import pkt
sys.path.insert(0, str(Path(__file__).resolve().parents[2]/'tests/compat'))
from https import certificates, server


ADV = pkt(b'version 2\n')+pkt(b'ls-refs\n')+b'0000'
REQUEST = pkt(b'command=ls-refs')+b'00010000'


class Origin(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def answer(self, body, media):
        self.send_response(200)
        self.send_header('Content-Type', media)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.server.events.append((self.path, self.headers['Host']))
        if self.path.startswith('/alias/'):
            self.send_response(301)
            self.send_header('Location', self.server.redirect+self.path.replace('/alias/', '/repo/'))
            self.send_header('Content-Length', '0')
            self.end_headers()
        elif self.path == '/resource':
            self.answer(b'resource', 'application/octet-stream')
        else:
            self.answer(ADV, 'application/x-git-upload-pack-advertisement')

    def do_POST(self):
        self.server.events.append((self.path, self.headers['Host']))
        assert self.rfile.read(int(self.headers['Content-Length'])) == REQUEST
        self.answer(b'0000', 'application/x-git-upload-pack-result')


class IPv6(ThreadingHTTPServer):
    address_family = socket.AF_INET6


@contextmanager
def listen(root, secure=False, v6=False, port=0):
    with (IPv6 if v6 else ThreadingHTTPServer)(('::1' if v6 else '127.0.0.1', port), Origin) as peer:
        if secure:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(root/'valid.pem', root/'valid.key')
            peer.socket = ctx.wrap_socket(peer.socket, server_side=True)
        peer.events = []
        threading.Thread(target=peer.serve_forever, args=(0.02,), daemon=True).start()
        try:
            yield peer
        finally:
            peer.shutdown()


def check(root, tool):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
    sp.run([git, 'init', '-qb', 'main'], cwd=root, env=env, check=True)
    certificates(root)

    def pair(label, peer, url, family, ok, config=(), resource=False, proxy=None, redirected=None):
        for client in (git, tool):
            peer.events.clear()
            if proxy:
                proxy.seen.clear()
            command = [client, '-c', 'http.sslCAInfo=ca.pem']
            for setting in config:
                command.extend(['-c', setting])
            lines = b''.join(b'option family '+item.encode()+b'\n' for item in family)
            replies = b''.join(b'ok\n' if item in ('all', 'ipv4', 'ipv6') else b'error invalid value\n' for item in family)
            lines += b'get '+url.encode()+b' output\n' if resource else b'list\n'
            p = sp.run([*command, 'remote-http', 'origin', url], input=lines+b'\n', cwd=root, env=env,
                       capture_output=True, timeout=12)
            assert (p.returncode, p.stdout) == (0 if ok else 128, replies+(b'\n' if ok else b'')), (
                label, client.name, p.returncode, p.stdout, p.stderr[:140])
            assert len(peer.events) == int(ok), (label, peer.events)
            if ok:
                assert peer.events[0][1] == (redirected or url).split('/')[2], (label, peer.events)
            if proxy:
                assert len(proxy.seen) == int(ok), label
            if resource:
                path = root/'output'
                if ok:
                    assert path.read_bytes() == b'resource'
                    path.unlink()
                else:
                    assert not path.exists()
        print(label, 'paired', flush=True)

    for scheme in ('http', 'https'):
        with listen(root, scheme == 'https') as peer:
            port = peer.server_port
            url = f'{scheme}://localhost:{port}/repo'
            pair(scheme+'-ipv4', peer, url, ['ipv4'], True)
            pair(scheme+'-ipv6', peer, url, ['ipv6'], False)
            pair(scheme+'-reset', peer, url, ['ipv6', 'all'], True)
            pair(scheme+'-bad', peer, url, ['ipv6', 'bad'], False)
            pair(scheme+'-literal', peer, url.replace('localhost', '127.0.0.1'), ['ipv6'], True)
            if scheme == 'http':
                mapped = url.replace('localhost', 'route.invalid')
                route = [f'http.curloptResolve=route.invalid:{port}:127.0.0.1']
                pair('mapped', peer, mapped, ['ipv4'], True, route)
                pair('mapped-reject', peer, mapped, ['ipv6'], False, route)
                addr = [f'http.proxy=http://localhost:{port}']
                pair('forward', peer, 'http://route.invalid:8765/repo', ['ipv4'], True, addr)
                pair('forward-reject', peer, 'http://route.invalid:8765/repo', ['ipv6'], False, addr)
                pair('get', peer, url.replace('/repo', '/resource'), ['ipv4'], True, resource=True)
                with listen(root) as entry:
                    entry.redirect = f'http://localhost:{port}'
                    alias = f'http://127.0.0.1:{entry.server_port}/alias'
                    for choice, ok in [('ipv4', True), ('ipv6', False)]:
                        entry.events.clear()
                        pair('redirect-'+choice, peer, alias, [choice], ok, redirected=url)
                        assert len(entry.events) == 2
            else:
                pair('tls-name', peer, url.replace('localhost', 'route.invalid'), ['ipv4'], False,
                     [f'http.curloptResolve=route.invalid:{port}:127.0.0.1'])
                with server(root, cert=None, target=port) as proxy:
                    via = [f'http.proxy=http://localhost:{proxy.server_port}']
                    literal = url.replace('localhost', '127.0.0.1')
                    pair('connect', peer, literal, ['ipv4'], True, via, proxy=proxy)
                    pair('connect-reject', peer, literal, ['ipv6'], False, via, proxy=proxy)

    with listen(root, secure=True, v6=True) as peer:
        url = f'https://localhost:{peer.server_port}/repo'
        pair('tls-v6', peer, url, ['ipv6'], True)
        pair('tls-v6-reject', peer, url, ['ipv4'], False)

    with listen(root) as first, listen(root, v6=True, port=first.server_port) as second:
        url = f'http://localhost:{first.server_port}/repo'
        for client in (git, tool):
            first.events.clear()
            second.events.clear()
            with sp.Popen([client, 'remote-http', 'origin', url], cwd=root, env=env, stdin=sp.PIPE,
                          stdout=sp.PIPE, stderr=sp.PIPE) as proc:
                try:
                    proc.stdin.write(b'option family ipv4\nlist\noption family ipv6\nstateless-connect git-upload-pack\n')
                    proc.stdin.flush()
                    intro = b'ok\n\nok\n\n'+ADV
                    received = bytearray()
                    while len(received) < len(intro):
                        assert select.select([proc.stdout], [], [], 10)[0]
                        chunk = os.read(proc.stdout.fileno(), len(intro)-len(received))
                        assert chunk
                        received.extend(chunk)
                    assert received == intro, received
                    output, err = proc.communicate(REQUEST, timeout=12)
                finally:
                    if proc.poll() is None:
                        proc.kill()
            assert proc.returncode == 0 and output == b'00000002', (output, err[:100])
            assert [p for p, _ in first.events] == ['/repo/info/refs?service=git-upload-pack'], first.events
            assert [p for p, _ in second.events] == ['/repo/git-upload-pack'], second.events
        print('switch before POST paired')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
