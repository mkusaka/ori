"""Loopback only. CI: net.py --release --mib 128 --pairs 20.

To compare externally supplied TLS clients, pass --tls 1.2 or 1.3 and
--client label=/path/to/executable. Clients get URL and DER root certificate
and print the byte count. Run on each architecture; keep the raw JSON lines.
"""

import argparse
from http.server import BaseHTTPRequestHandler
import json
import os
import platform
import resource
import ssl
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from loopback_http import HTTPServer

ROOT = Path(__file__).resolve().parents[1]
BLOCK = bytes(range(256)) * 256


class Body(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Length', str(self.server.length))
        self.send_header('Connection', 'close')
        self.end_headers()
        for _ in range(self.server.length // len(BLOCK)):
            self.wfile.write(BLOCK)


def build(release):
    cmd = ['cargo']
    if os.getenv('FORI_TOOLCHAIN'):
        cmd.append('+' + os.environ['FORI_TOOLCHAIN'])
    cmd += ['build', '--locked', '-p', 'fori-net', '-j2', '--example', 'download', '--message-format=json']
    if release:
        cmd.append('--release')
    output = subprocess.check_output(cmd, cwd=ROOT)
    for item in map(json.loads, output.splitlines()):
        if item.get('executable') and item['target']['name'] == 'download':
            return item['executable']
    raise RuntimeError('missing download example')


def tls_setup(directory, version, server):
    def openssl(*args):
        subprocess.run(['openssl', *args], cwd=directory, check=True, stdout=subprocess.DEVNULL)

    opts = ['-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes']
    openssl('req', '-x509', *opts, '-days', '1', '-subj', '/CN=Trial', '-keyout', 'ca.key',
            '-out', 'ca.pem', '-addext', 'basicConstraints=critical,CA:TRUE',
            '-addext', 'keyUsage=critical,keyCertSign', '-addext', 'subjectKeyIdentifier=hash')
    openssl('req', '-new', *opts, '-subj', '/CN=localhost', '-keyout', 'key', '-out', 'csr')
    (directory / 'ext').write_text('subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n'
                                   'authorityKeyIdentifier=keyid:always\n')
    openssl('x509', '-req', '-in', 'csr', '-CA', 'ca.pem', '-CAkey', 'ca.key', '-CAcreateserial',
            '-days', '1', '-extfile', 'ext', '-out', 'cert')
    openssl('x509', '-in', 'ca.pem', '-outform', 'DER', '-out', 'ca.der')
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ctx.maximum_version = getattr(ssl.TLSVersion, 'TLSv' + version.replace('.', '_'))
    ctx.load_cert_chain(directory / 'cert', directory / 'key')
    ctx.set_alpn_protocols(['http/1.1'])
    server.socket = ctx.wrap_socket(server.socket, server_side=True)


def measure(cmd, length):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.perf_counter()
    result = subprocess.check_output(cmd, timeout=125)
    elapsed = time.perf_counter() - start
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if int(result.strip()) != length:
        raise RuntimeError('short body')
    return dict(wall=elapsed, user=after.ru_utime-before.ru_utime, system=after.ru_stime-before.ru_stime)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--release', action='store_true')
    p.add_argument('--mib', type=int, default=8)
    p.add_argument('--pairs', type=int, default=1)
    p.add_argument('--client', action='append', default=[])
    p.add_argument('--tls', choices=['1.2', '1.3'])
    args = p.parse_args()
    if min(args.mib, args.pairs) < 1 or (args.tls and not args.client):
        p.error('positive counts required; TLS requires an external client')
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(('127.0.0.1', 0), Body) as server:
        server.length = args.mib * 1024**2
        directory = Path(tmp)
        url = ('https' if args.tls else 'http') + '://127.0.0.1:%d/body' % server.server_port
        curl = ['curl', '-q', '--noproxy', '*', '--http1.1', '-fsS', '-o', os.devnull, '-w', '%{size_download}', url]
        clients = {'curl': curl}
        if args.tls:
            tls_setup(directory, args.tls, server)
            curl.extend(['--cacert', str(directory / 'ca.pem')])
        else:
            clients['fori'] = [build(args.release), url]
        for value in args.client:
            name, path = value.split('=', 1)
            clients[name] = [path, url] + ([str(directory / 'ca.der')] if args.tls else [])
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for i in range(args.pairs):
                order = list(clients) if i % 2 == 0 else list(reversed(clients))
                for name in order:
                    cmd = clients[name]
                    print(json.dumps(dict(client=name, pair=i, arch=platform.machine(), tls=args.tls,
                                         bytes=server.length, exe_bytes=None if name == 'curl' else Path(cmd[0]).stat().st_size,
                                         **measure(cmd, server.length))), flush=True)
        finally:
            server.shutdown()


if __name__ == '__main__':
    main()
