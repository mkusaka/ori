"""Compare small receive-pack authentication, proxy and redirect exchanges."""
import base64
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading
from urllib.parse import urlsplit

from loopback import ThreadingHTTPServer


class Server(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        auth = self.headers.get('Authorization')
        kind = 'probe' if body == b'0000' else 'update' if body else 'GET'
        events.append((kind, bool(auth)))
        if mode == 'proxy':
            assert url.hostname == 'example.invalid'
        if mode == 'redirect' and self.headers['Host'].startswith('127.'):
            self.send_response(302)
            self.send_header('Location', f'http://localhost:{self.server.server_port}{self.path}')
            self.end_headers()
            return
        if mode == 'redirect' and (auth or self.headers.get('Cookie')):
            events.append(('leak', True))
            self.send_error(403)
            return
        if (mode == 'protected' and body and auth != expected) or (mode == 'reject' and kind == 'update'):
            self.send_response(401)
            self.send_header('WWW-Authenticate', 'Basic realm="push"')
            self.end_headers()
            return
        env = dict(base, GIT_PROJECT_ROOT=str(root), GIT_HTTP_EXPORT_ALL='1', PATH_INFO=url.path,
                   REQUEST_METHOD=self.command, QUERY_STRING=url.query, CONTENT_LENGTH=str(len(body)),
                   CONTENT_TYPE=self.headers.get('Content-Type', ''), REMOTE_ADDR='127.0.0.1')
        output = subprocess.check_output([git, 'http-backend'], input=body, env=env, stderr=subprocess.PIPE)
        headers, data = output.split(b'\r\n\r\n', 1)
        self.send_response(200)
        if name == 'fori' and mode == 'protected':
            self.send_header('Authentication-Info', 'nextnonce=' + password)
        for line in headers.split(b'\r\n'):
            key, value = line.decode().split(': ', 1)
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(data)

    do_POST = do_GET


def run(exe, *args):
    env = base if exe == git else dict(base, GIT_TRACE_CURL='1', GIT_TRACE_REDACT='0')
    result = subprocess.run([exe, *args], env=env, cwd=root, capture_output=True, timeout=15)
    if exe != git and mode == 'protected':
        assert b'Basic <redacted>' in result.stderr
        assert b'Send data: <redacted>' in result.stderr and b'Recv data: <redacted>' in result.stderr
    assert all(s.encode() not in result.stdout + result.stderr for s in (password, expected))
    return result


def setup(*args):
    result = run(git, *args)
    assert result.returncode == 0
    return result.stdout.strip()


if __name__ == '__main__':
    git = Path(os.environ['FORI_GIT']).resolve()
    cli = Path(sys.argv[1]).resolve()
    password = secrets.token_hex(16)
    expected = 'Basic ' + base64.b64encode(('test:' + password).encode()).decode()
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Server) as server:
        root = Path(tmp)
        ask = root / 'ask'
        ask.write_text('#!/bin/sh\ncase "$1" in *Username*) echo test;; *) echo "$ANSWER";; esac\n')
        ask.chmod(0o700)
        base = dict(PATH=os.environ['PATH'], HOME=tmp, LC_ALL='C', GIT_CONFIG_NOSYSTEM='1', ANSWER=password,
                    GIT_ASKPASS=str(ask), GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                    GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
        setup('init', '-q', '-b', 'main')
        setup('commit', '--allow-empty', '-qm', 'A')
        setup('commit', '--allow-empty', '-qm', 'B')
        setup('branch', 'B')
        b = setup('rev-parse', 'HEAD')
        setup('reset', '--hard', 'HEAD~')
        a = setup('rev-parse', 'HEAD')
        address = f'http://127.0.0.1:{server.server_port}'
        setup('remote', 'add', 'origin', address + '/peer.git')
        threading.Thread(target=server.serve_forever, daemon=True).start()
        baseline = {}
        for name, exe in [('Git', git), ('Git-self' if cli == git else 'fori', cli)]:
            setup('clone', '-q', '--bare', '.', name + '.git')
            (root / (name + '.git')).rename(root / 'peer.git')
            setup('-C', 'peer.git', 'config', 'http.receivepack', 'true')
            for mode in ('proxy', 'redirect', 'reject', 'protected'):
                events = []
                if mode == 'proxy':
                    args = ['-c', 'http.proxy=' + address, 'ls-remote', 'http://example.invalid/peer.git']
                elif mode == 'redirect':
                    args = ['-c', 'http.extraHeader=Authorization: Basic placeholder', 'ls-remote', 'origin']
                else:
                    args = ['push', 'origin', 'B:refs/heads/main', 'HEAD:refs/heads/next']
                result = run(exe, *args)
                print(name, mode, result.returncode, events, flush=True)
                assert events and not any(k == 'leak' for k, _ in events)
                if name == 'Git':
                    baseline[mode] = result.returncode, events
                elif name == 'Git-self':
                    assert (result.returncode, events) == baseline[mode]
                if mode == 'redirect':
                    assert events == [('GET', True), ('GET', False)]
                if mode == 'reject':
                    assert result.returncode and setup('-C', 'peer.git', 'rev-parse', 'main') == a
                    if name == 'fori':
                        assert sum(k == 'update' for k, _ in events) == 1
                else:
                    assert not result.returncode
                if mode == 'protected':
                    assert setup('-C', 'peer.git', 'rev-parse', 'main', 'next') == b + b'\n' + a
                    if name == 'fori':
                        assert [v for k, v in events if k == 'update'] == [True]
            (root / 'peer.git').rename(root / (name + '.git'))
        server.shutdown()
