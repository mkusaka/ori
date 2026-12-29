"""Paired loopback TLS, proxy and HTTP config checks; print only observations, not headers."""
import base64
import os
from pathlib import Path
import secrets
import shutil
import ssl
import subprocess
import sys
import tempfile
import time

import pressure as backend
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import certificates, server


class Origin(backend.Peer):
    def do_GET(self):
        if delay:
            time.sleep(2.3)
            return
        headers.append(self.headers)
        super().do_GET()

    do_POST = do_GET


def check(label, config=(), env=None, endpoint=None, expected=0, via=False, header=None, framing=None):
    global headers, delay
    endpoint = endpoint or origin
    delay = label == '40-speed-timeout'
    address = endpoint.url
    results = []
    for exe in (backend.git, cli):
        headers, proxy.seen, backend.events, backend.responses = [], [], [], []
        args = [exe]
        for setting in config:
            args.extend(['-c', 'http.' + setting])
        if framing:
            shutil.rmtree(root / 'sink.git', ignore_errors=True)
            backend.setup('init', '--bare', '-q', 'sink.git')
            backend.setup('-C', 'sink.git', 'config', 'http.receivepack', 'true')
            args += ['-C', 'src', 'push', '-q', address + '/sink.git', 'HEAD:refs/heads/new']
        else:
            args += ['ls-remote', address + '/peer.git', 'HEAD']
        r = subprocess.run(args, cwd=root, env=dict(backend.base, **(env or {})), capture_output=True, timeout=12)
        assert all(v not in r.stdout + r.stderr for v in (password.encode(), token, cookie.encode())), label
        assert all('Proxy-Authorization' not in h for h in headers), label
        assert all('Authorization' not in h and 'Cookie' not in h for _, h in proxy.seen), label
        if via == 'auth':
            assert any(h.get('Proxy-Authorization') == 'Basic ' + token.decode() for _, h in proxy.seen), label
        observed = None
        if header:
            observed = bool(headers) and all(h.get_all(header[0], []) == header[1] for h in headers)
        if framing and not r.returncode:
            observed = ('chunked' if headers[-1].get('Transfer-Encoding') else 'fixed') == framing
            assert backend.setup('-C', 'sink.git', 'rev-parse', 'refs/heads/new') == tip
        if not framing and not r.returncode:
            assert r.stdout == tip + b'\tHEAD\n', label
        results.append((r.returncode, bool(proxy.seen), observed))
    print(label, *results, flush=True)
    if results != [(expected, bool(via), True if header or framing else None)] * 2:
        failures.append(label)


if __name__ == '__main__':
    backend.git, cli = os.environ['FORI_GIT'], Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        root = backend.root = Path(tmp)
        backend.mode = 'normal'
        backend.base = dict(PATH=os.environ['PATH'], HOME=tmp, LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
                            GIT_TERMINAL_PROMPT='0', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                            GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
        certificates(root)
        subprocess.run(['openssl', 'rehash', 'roots'], cwd=root, check=True, capture_output=True)
        backend.setup('init', '-q', '-b', 'main', 'src')
        (root / 'src/payload').write_bytes(os.urandom(98304))
        backend.setup('-C', 'src', 'add', 'payload')
        backend.setup('-C', 'src', 'commit', '-qm', 'payload')
        tip = backend.setup('-C', 'src', 'rev-parse', 'HEAD')
        backend.setup('clone', '--bare', '-q', 'src', 'peer.git')
        cookie, password = secrets.token_hex(12), secrets.token_hex(16)
        token = base64.b64encode(('test:' + password).encode())
        (root / 'jar').write_text('# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/peer.git\tTRUE\t0\tsid\t' + cookie + '\n')
        failures = []
        with server(root) as origin, server(root, client=True) as mutual, server(root, cert=None, target=origin.server_port) as proxy:
            origin.RequestHandlerClass = mutual.RequestHandlerClass = Origin
            mutual.socket.context.maximum_version = ssl.TLSVersion.TLSv1_2
            url = origin.url
            ca = 'sslCAInfo=' + str(root / 'ca.pem')
            path = 'sslCAPath=' + str(root / 'roots')
            cert, key = 'sslCert=' + str(root / 'client.pem'), 'sslKey=' + str(root / 'client.key')
            route = 'proxy=' + proxy.url
            auth = proxy.url.replace('://', '://test:' + password + '@')
            check('01-ca-file', [ca])
            check('02-ca-dir', [path])
            check('03-env-file', env={'GIT_SSL_CAINFO': ca.split('=')[1]})
            check('04-env-dir', env={'GIT_SSL_CAPATH': path.split('=')[1]})
            check('05-untrusted', expected=128)
            check('06-client', [ca, cert, key], endpoint=mutual)
            check('07-client-required', [ca], endpoint=mutual, expected=128)
            check('08-env-client', [ca], {'GIT_SSL_CERT': str(root / 'client.pem'), 'GIT_SSL_KEY': str(root / 'client.key')}, mutual)
            check('09-host', [url + '.sslVerify=false'])
            check('10-other-host', ['https://localhost.sslVerify=false'], expected=128)
            check('11-other-port', [mutual.url + '.sslVerify=false'], expected=128)
            check('12-path', [url + '/peer.git.sslVerify=false', 'sslVerify=true'])
            check('13-boundary', [url + '/peer.sslVerify=false'], expected=128)
            check('14-narrow', ['sslVerify=false', url + '.sslVerify=true'], expected=128)
            check('15-scoped-ca', [url + '.' + ca, 'sslCAInfo=absent'])
            check('16-tls12', [ca, 'sslVersion=tlsv1.2'])
            check('17-env-tls12', [ca], {'GIT_SSL_VERSION': 'tlsv1.2'})
            check('18-h1', [ca, 'version=HTTP/1.1'])
            check('19-h2-fallback', [ca, 'version=HTTP/2'])
            check('20-connect', [ca, route], via=True)
            check('21-basic', [ca, 'proxyAuthMethod=basic'], {'https_proxy': auth}, via='auth')
            check('22-env', [ca], {'HTTPS_PROXY': proxy.url}, via=True)
            check('23-all', [ca], {'all_proxy': proxy.url}, via=True)
            check('24-bypass', [ca, route], {'no_proxy': 'localhost,127.0.0.1'})
            check('25-bypass-all', [ca], {'NO_PROXY': '*', 'https_proxy': proxy.url})
            check('26-other', [ca, route], {'no_proxy': 'localhost'}, via=True)
            check('27-disable', [ca, 'proxy='], {'https_proxy': proxy.url})
            check('28-host-route', [ca, url + '.' + route, 'proxy='], via=True)
            check('29-header', [ca, 'extraHeader=X-Office: west'], header=('X-Office', ['west']))
            check('30-repeat', [ca, 'extraHeader=X-Office: a', 'extraHeader=X-Office: b'], header=('X-Office', ['a', 'b']))
            check('31-reset', [ca, 'extraHeader=X-Office: a', 'extraHeader='], header=('X-Office', []))
            check('32-cookie', [ca, 'cookieFile=jar'], header=('Cookie', ['sid=' + cookie]))
            check('33-agent', [ca, 'userAgent=office/1'], header=('User-Agent', ['office/1']))
            check('34-agent-env', [ca, 'userAgent=office/1'], {'GIT_HTTP_USER_AGENT': 'office/2'}, header=('User-Agent', ['office/2']))
            check('35-agent-scope', [ca, url + '.userAgent=west', 'userAgent=east'], header=('User-Agent', ['west']))
            check('36-small-buffer', [ca, 'postBuffer=65536'], framing='chunked')
            check('37-large-buffer', [ca, 'postBuffer=1m'], framing='fixed')
            check('38-speed', [ca, 'lowSpeedLimit=1', 'lowSpeedTime=5'])
            check('39-speed-env', [ca], {'GIT_HTTP_LOW_SPEED_LIMIT': '1024', 'GIT_HTTP_LOW_SPEED_TIME': '10'})
            check('40-speed-timeout', [ca, 'lowSpeedLimit=4096', 'lowSpeedTime=1'], expected=128)
        assert not failures, failures
