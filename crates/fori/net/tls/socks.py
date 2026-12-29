"""Run with the CLI path. A single SOCKS4 grant must serve a full TLS clone."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import Local, certificates


class Retry(Local):
    def do_GET(self):
        if self.server.seen:
            return super().do_GET()
        self.server.seen.append((self.path, self.headers))
        self.send_response(429)
        self.send_header('Retry-After', '0')
        self.send_header('Content-Length', '3')
        self.end_headers()
        self.wfile.write(b'err')

    do_POST = Local.do_GET


def check(cli, root):
    certificates(root)
    git = os.environ['FORI_GIT']
    env = dict(os.environ, HOME=str(root), GIT_CONFIG_NOSYSTEM='1', NO_PROXY='', no_proxy='',
               GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_EMAIL='test@example.invalid', GIT_SSL_CAINFO=str(root / 'ca.pem'))

    def setup(*args):
        return subprocess.check_output([git, *args], cwd=root, env=env, timeout=10)

    setup('init', '-q', '-b', 'main', 'peer')
    setup('-C', 'peer', 'commit', '--allow-empty', '-qm', 'first')
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(root / 'valid.pem', root / 'valid.key')
    with ThreadPoolExecutor(1) as pool, socket.socket(socket.AF_UNIX) as proxy:
        peer = SimpleNamespace(git=git, base=root, env=env, requests=[])
        http = SimpleNamespace(roots={str(root): peer}, seen=[], redirect=None)
        path = str(root / 'proxy%')
        proxy.bind(path)
        proxy.listen()
        proxy.settimeout(10)

        def grant():
            with proxy.accept()[0] as client:
                client.settimeout(10)
                expected = struct.pack('!BBH4sB', 4, 1, 443, socket.inet_aton('127.0.0.1'), 0)
                assert client.makefile('rb').read(9) == expected
                client.sendall(b'\0Z' + bytes(6))
                with ctx.wrap_socket(client, server_side=True) as tls:
                    try:
                        Retry(tls, ('127.0.0.1', 0), http)
                    except BrokenPipeError:
                        if len(http.seen) != 6:
                            raise

        session = pool.submit(grant)
        url = 'https://localhost' + str(root) + '/peer.git'
        result = subprocess.run([cli, '-c', 'http.maxRetries=1', '-c', 'http.postBuffer=65520',
                                 '-c', 'http.curloptResolve=localhost:443:127.0.0.1',
                                 '-c', 'http.proxy=socks4://localhost'+path.replace('%', '%25'), 'clone', '-q', url, 'copy'],
                                cwd=root, env=dict(env, GIT_TRACE2_EVENT=str(root / 'trace')), capture_output=True, timeout=8)
        assert not result.returncode and b'waiting' not in result.stderr, result.stderr
        assert '"key":"http/429-retry-after","value":"0"' in (root / 'trace').read_text()
        session.result(timeout=10)
        assert len(http.seen) == 6 and peer.requests[::2] == [b'0000', b'0000']
        assert setup('-C', 'copy', 'rev-parse', 'HEAD') == setup('-C', 'peer', 'rev-parse', 'HEAD')
        print('SOCKS4: one TLS session, discovery with zero-delay retry, probes, ls-refs and fetch passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(sys.argv[1]).resolve(), Path(tmp))
