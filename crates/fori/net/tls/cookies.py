"""Compare cookie expiry and deletion across two smart HTTP sessions."""
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading

from loopback import ThreadingHTTPServer


class Peer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        seen.append(self.headers.get('Cookie'))
        self.send_response(200)
        if len(seen) == 1:
            self.send_header('Set-Cookie', 'sid=' + fresh + '; Path=/; ' + attributes)
        self.send_header('Content-Type', 'application/x-git-upload-pack-advertisement')
        self.end_headers()
        self.wfile.write(b'001e# service=git-upload-pack\n00000000')


if __name__ == '__main__':
    clients = [os.environ['FORI_GIT'], Path(sys.argv[1]).resolve()]
    past = 'Expires=Thu, 01 Jan 1970 00:00:00 GMT'
    future = 'Expires=Thu, 01 Jan 2099 00:00:00 GMT'
    cases = {
        'epoch-delete': (past, False),
        'expired': ('Expires=Wed, 09 Jun 2021 10:18:14 GMT', False),
        'legacy-expired': ('Expires=Wed, 09-Jun-2021 10:18:14 GMT', False),
        'rfc850': ('Expires=Sunday, 06-Nov-94 08:49:37 GMT', False),
        'asctime': ('Expires=Sun Nov  6 08:49:37 1994', False),
        'no-weekday': ('Expires=06 Nov 1994 08:49:37 GMT', False),
        'lowercase-zone': ('Expires=Sun, 06 Nov 1994 08:49:37 gmt', False),
        'default-zone': ('Expires=Sun, 06 Nov 1994 08:49:37', False),
        'utc': ('Expires=Sun, 06 Nov 1994 08:49:37 UTC', False),
        'short-year': ('Expires=Tue, 01-Jan-69 00:00:00 GMT', True),
        'future': (future, True),
        'positive-age-first': ('Max-Age=600; ' + past, True),
        'positive-age-last': (past + '; Max-Age=600', True),
        'delete-first': ('Max-Age=0; ' + future, False),
        'delete-last': (future + '; Max-Age=0', False),
    }
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Peer) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f'http://127.0.0.1:{server.server_port}/repo'
        env = dict(PATH=os.environ['PATH'], HOME=tmp, LC_ALL='C', GIT_CONFIG_NOSYSTEM='1')
        jar = Path(tmp) / 'jar'
        old, fresh = secrets.token_hex(16), secrets.token_hex(16)
        for label, (attributes, retain) in cases.items():
            for index, client in enumerate(clients):
                jar.write_text('127.0.0.1\tFALSE\t/\tFALSE\t0\tsid\t' + old + '\n')
                seen = []
                for _ in range(2):
                    r = subprocess.run([client, '-c', 'protocol.version=0', '-c', 'http.cookieFile=jar',
                                        '-c', 'http.saveCookies=true', 'ls-remote', url],
                                       env=env, cwd=tmp, capture_output=True, timeout=10)
                    assert r.returncode == 0 and not r.stdout, (label, index, r.returncode)
                    assert all(v.encode() not in r.stderr for v in (old, fresh))
                assert seen == ['sid=' + old, 'sid=' + fresh if retain else None], (label, index, 'replay')
                data = jar.read_text()
                assert old not in data and (fresh in data) == retain, (label, index, 'persistence')
                if retain:
                    row, = [line for line in data.splitlines() if fresh in line]
                    assert int(row.split('\t')[4]) > 0, (label, index, 'session-only')
                assert not (jar.parent / 'jar.lock').exists()
            print(label, 'paired', flush=True)
        server.shutdown()
