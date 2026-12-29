"""Check HTTPS failures without logging the credentials offered to either peer."""
import base64
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import Local, certificates, server


def reject(self):
    self.server.seen.append(bool(self.headers.get('Authorization')))
    self.send_response(401)
    self.send_header('WWW-Authenticate', 'Basic realm="test"')
    self.send_header('Content-Length', '0')
    self.end_headers()


def check(label, endpoint, cause, **settings):
    for name, exe in [('Git', git), ('fori', cli)]:
        env = dict(base, **settings)
        if label == 'untrusted':
            del env['GIT_SSL_CAINFO']
        if name == 'fori':
            env.update(GIT_TRACE_CURL='1', GIT_TRACE_REDACT='0')
        result = subprocess.run([exe, 'clone', endpoint.url + '/src', 'copy'], cwd=root, env=env,
                                capture_output=True, timeout=12)
        output = result.stdout + result.stderr
        assert secret.encode() not in output and encoded not in output
        lines = [line for line in result.stderr.splitlines() if line.startswith((b'Error:', b'fatal:', b'error:'))]
        print(name, label, result.returncode, b' '.join(lines)[:215], flush=True)
        assert result.returncode == 128 and not (root / 'copy').exists()
        diagnostic = b' '.join(lines).lower()
        assert cause in diagnostic, (name, label)
        if label == 'proxy':
            assert b'403' in diagnostic and (name == 'Git' or b'proxy' in diagnostic)
        if label == 'refused' and name == 'fori':
            assert b'proxy' in diagnostic
        if label == 'expired':
            assert b'expired' in diagnostic


if __name__ == '__main__':
    git = os.environ['FORI_GIT']
    cli = Path(sys.argv[1]).resolve()
    secret = secrets.token_hex(20)
    encoded = base64.b64encode(('test:' + secret).encode())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        certificates(root)
        ask = root / 'ask'
        ask.write_text('#!/bin/sh\ncase "$1" in *Username*) echo test;; *) echo "$ANSWER";; esac\n')
        ask.chmod(0o700)
        base = dict(PATH=os.environ['PATH'], HOME=tmp, LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
                    GIT_SSL_CAINFO=str(root / 'ca.pem'), GIT_ASKPASS=str(ask), ANSWER=secret)
        Local.do_GET = reject
        with server(root) as http, server(root, cert='expired') as expired, server(root, cert=None) as proxy:
            with socket.socket() as unavailable:
                unavailable.bind(('127.0.0.1', 0))
                cases = {
                    'auth': (http, b'authenticat', {}),
                    'expired': (expired, b'certific', {}),
                    'untrusted': (http, b'certific', {}),
                    'proxy': (http, b'connect', {'https_proxy': proxy.url}),
                    'refused': (http, b'connect', {'https_proxy': f'http://127.0.0.1:{unavailable.getsockname()[1]}'}),
                }
                for label, (endpoint, cause, settings) in cases.items():
                    check(label, endpoint, cause, **settings)
                    if label == 'auth':
                        assert any(http.seen)
                    if label == 'proxy':
                        assert proxy.seen
