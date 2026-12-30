"""Small loopback smart HTTP exchanges. Count bytes and connections, not timings."""
import base64
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

from loopback import ThreadingHTTPServer


class Peer(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def request_body(self):
        if self.headers.get('Transfer-Encoding') != 'chunked':
            return self.rfile.read(int(self.headers.get('Content-Length', 0)))
        data = bytearray()
        while True:
            n = int(self.rfile.readline(), 16)
            data.extend(self.rfile.read(n))
            assert self.rfile.read(2) == b'\r\n'
            if not n:
                return bytes(data)

    def do_GET(self):
        url = urlsplit(self.path)
        data = self.request_body()
        phase = 'get' if self.command == 'GET' else 'probe' if data == b'0000' else 'post'
        auth = bool(self.headers.get('Authorization'))
        events.append((phase, self.client_address[1], auth, len(data), self.headers.get('Transfer-Encoding')))
        code = None
        if mode == 'redirect' and url.path.startswith('/old/'):
            code = 302
        if mode == 'expire' and (not auth or phase == 'post' and b'command=fetch' in data):
            code = 401
        if mode in ('429', '503', 'persistent') and (len(events) == 1 or mode == 'persistent'):
            code = 503 if mode == 'persistent' else int(mode)
        if mode in ('post429', 'post503') and b'command=fetch' in data and len(events) == 3:
            code = int(mode[4:])
        if mode == 'reject' and phase == 'post':
            code = 503
        if code:
            self.send_response(code)
            if code == 302:
                self.send_header('Location', self.path.removeprefix('/old'))
            elif code == 401:
                self.send_header('WWW-Authenticate', 'Basic realm="test"')
            else:
                self.send_header('Retry-After', '0')
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        env = dict(base, GIT_PROJECT_ROOT=str(root), GIT_HTTP_EXPORT_ALL='1', PATH_INFO=url.path,
                   REQUEST_METHOD=self.command, QUERY_STRING=url.query, CONTENT_LENGTH=str(len(data)),
                   CONTENT_TYPE=self.headers.get('Content-Type', ''), REMOTE_ADDR='127.0.0.1',
                   HTTP_GIT_PROTOCOL=self.headers.get('Git-Protocol', ''))
        raw = subprocess.check_output([git, 'http-backend'], input=data, env=env, stderr=subprocess.PIPE)
        headers, content = raw.split(b'\r\n\r\n', 1)
        responses.append(len(content))
        self.send_response(200)
        for header in headers.split(b'\r\n'):
            k, v = header.decode().split(': ', 1)
            self.send_header(k, v)
        if mode in ('slow', 'chunked'):
            self.send_header('Transfer-Encoding', 'chunked')
            self.end_headers()
            for i in range(0, len(content), 4093):
                block = content[i:i + 4093]
                if mode == 'slow':
                    time.sleep(0.01)
                self.wfile.write(b'%x\r\n' % len(block) + block + b'\r\n')
            self.wfile.write(b'0\r\n\r\n')
        else:
            self.send_header('Content-Length', str(len(content)))
            self.end_headers()
            self.wfile.write(content)

    do_POST = do_GET


def setup(*args):
    return subprocess.check_output([git, *args], cwd=root, env=base, stderr=subprocess.PIPE).strip()


if __name__ == '__main__':
    git = Path(os.environ['FORI_GIT']).resolve()
    cli = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Peer) as server:
        root = Path(tmp)
        password = secrets.token_hex(16)
        ask = root / 'ask'
        ask.write_text('#!/bin/sh\ncase "$1" in *Username*) echo test;; *) echo "$ANSWER";; esac\n')
        ask.chmod(0o700)
        base = dict(PATH=os.environ['PATH'], HOME=tmp, LC_ALL='C', GIT_CONFIG_NOSYSTEM='1', ANSWER=password,
                    GIT_ASKPASS=str(ask), GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                    GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid', TMPDIR=tmp)
        setup('init', '-q', '-b', 'main', 'src')
        (root / 'src/payload').write_bytes(os.urandom(98304))
        setup('-C', 'src', 'add', 'payload')
        setup('-C', 'src', 'commit', '-qm', 'payload')
        tip = setup('-C', 'src', 'rev-parse', 'HEAD')
        setup('clone', '--bare', '-q', 'src', 'peer.git')
        address = f'http://127.0.0.1:{server.server_port}'
        threading.Thread(target=server.serve_forever, daemon=True).start()
        cases = {
            'slow': 0,
            'chunked': 0,
            '429': 0,
            '503': 0,
            'post429': 0,
            'post503': 0,
            'fetch': 0,
            'persistent': 128,
            'redirect': 0,
            'expire': 128,
            'reuse': 0,
            'proxy': 0,
            'push': 0,
            'reject': 128,
        }
        for mode, expected in cases.items():
            for name, exe in [('Git', git), ('Git-self' if cli == git else 'fori', cli)]:
                if mode == 'reject' and name == 'Git':
                    continue
                events = []
                responses = []
                opts = ['-c', 'http.maxRetries=1', '-c', 'http.retryAfter=0', '-c', 'http.retryStatusCodes=429,503']
                url = address + ('/old' if mode == 'redirect' else '') + '/peer.git'
                if mode == 'proxy':
                    opts += ['-c', 'http.proxy=' + address]
                    url = 'http://example.invalid/peer.git'
                pushing = mode in ('push', 'reject')
                if pushing:
                    if (root / 'sink.git').exists():
                        shutil.rmtree(root / 'sink.git')
                    setup('init', '-q', '--bare', 'sink.git')
                    setup('-C', 'sink.git', 'config', 'http.receivepack', 'true')
                    args = ['-C', 'src', '-c', 'http.postBuffer=65536', 'push', address + '/sink.git', 'HEAD:refs/heads/new']
                elif mode == 'fetch':
                    setup('init', '-q', '-b', 'start', 'copy')
                    args = ['-C', 'copy', 'fetch', '-q', url, 'main:refs/heads/new']
                else:
                    args = ['clone', '-q', url, 'copy']
                before = set(root.iterdir())
                r = subprocess.run([exe, *opts, *args], cwd=root, env=base, capture_output=True, timeout=20)
                assert password.encode() not in r.stderr + r.stdout
                assert base64.b64encode(('test:' + password).encode()) not in r.stderr + r.stdout
                counts = [e[0] for e in events]
                print(name, mode, r.returncode, counts, 'connections', len({e[1] for e in events}),
                      'max request/response bytes', max((e[3] for e in events), default=0), max(responses, default=0),
                      r.stderr[:135] if r.returncode else '', flush=True)
                # Git reports a rejected HTTP push as 1; the native transport reports 128.
                status = 1 if mode == 'reject' and exe == git else expected
                assert r.returncode == status and events
                if mode in ('429', '503', 'persistent'):
                    assert counts.count('get') == 2
                if mode in ('post429', 'post503'):
                    assert counts == ['get', 'post', 'post', 'post'] and events[2][3] == events[3][3]
                if mode in ('persistent', 'reject'):
                    assert b'503' in r.stderr
                if mode == 'expire':
                    assert b'401' in r.stderr or b'Authentication failed' in r.stderr
                    assert any(e[2] and e[0] == 'post' for e in events)
                if mode == 'reuse':
                    assert len({e[1] for e in events}) == 1 and counts == ['get', 'post', 'post']
                if pushing:
                    assert counts.count('post') == 1 and events[-1][3] > 65536 and events[-1][4] == 'chunked'
                    assert setup('-C', 'sink.git', 'for-each-ref', '--format=%(objectname)') == (b'' if expected else tip)
                    assert not list((root / 'sink.git').rglob('*.lock'))
                elif mode == 'fetch':
                    assert setup('-C', 'copy', 'rev-parse', 'new') == tip and max(responses) > 65536
                    setup('-C', 'copy', 'fsck', '--strict')
                    assert not list((root / 'copy').rglob('*.lock'))
                elif not expected:
                    assert (root / 'copy/payload').read_bytes() == (root / 'src/payload').read_bytes()
                    assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip
                    shutil.rmtree(root / 'copy')
                assert set(root.iterdir()) == before
                if mode == 'fetch':
                    shutil.rmtree(root / 'copy')
        server.shutdown()
        print('verified payloads, refs, retry bounds, one update per push and clean destinations')
