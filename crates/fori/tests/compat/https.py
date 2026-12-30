"""Local TLS checks. Pass the sibling HTTP executable and optionally the CLI."""
import contextlib
import io
import os
from pathlib import Path
import select
import secrets
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace

from scenarios.smart_http import Handler, LoopbackServer, RESOURCE


def certificates(root):
    def openssl(*args):
        subprocess.run(['openssl', *args], cwd=root, check=True, capture_output=True)

    openssl('req', '-new', '-x509', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=Test CA',
            '-addext', 'basicConstraints=critical,CA:TRUE', '-addext', 'subjectKeyIdentifier=hash',
            '-addext', 'keyUsage=critical,keyCertSign,cRLSign', '-keyout', 'ca.key', '-out', 'ca.pem')
    (root / 'db').touch()
    (root / 'serial').write_text('01\n')
    (root / 'ca.conf').write_text('''[ca]
default_ca = issuer
[issuer]
database = db
serial = serial
new_certs_dir = .
certificate = ca.pem
private_key = ca.key
default_md = sha256
default_days = 2
policy = names
[names]
commonName = supplied
[server]
authorityKeyIdentifier = keyid:always
subjectAltName = IP:127.0.0.1,DNS:localhost
extendedKeyUsage = serverAuth
[client]
authorityKeyIdentifier = keyid:always
extendedKeyUsage = clientAuth
''')
    for name in ('valid', 'expired', 'client'):
        openssl('req', '-new', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN='+name,
                '-keyout', name+'.key', '-out', 'request')
        dates = ['-startdate', '200101000000Z', '-enddate', '200102000000Z'] if name == 'expired' else []
        openssl('ca', '-batch', '-notext', '-config', 'ca.conf', '-in', 'request', '-out', name+'.pem',
                '-extensions', 'client' if name == 'client' else 'server', *dates)
    for name, purpose in [('valid', 'sslserver'), ('client', 'sslclient')]:
        openssl('verify', '-x509_strict', '-CAfile', 'ca.pem', '-purpose', purpose, name+'.pem')
    (root / 'roots').mkdir()
    (root / 'roots/ca.pem').write_bytes((root / 'ca.pem').read_bytes())


class Local(Handler):
    def do_POST(self):
        if getattr(self.server, 'truncate', False) and self.path.endswith('/git-upload-pack'):
            output = self.wfile

            def write(data):
                offset = data.find(b'PACK')
                if offset < 0:
                    return output.write(data)
                output.write(data[:offset + 12])
                self.server.cut = True
                self.close_connection = True
                # Close the TCP transport without a TLS shutdown alert.
                os.close(self.connection.detach())
                return offset + 12

            self.wfile = SimpleNamespace(write=write, flush=output.flush)
            try:
                return super().do_POST()
            finally:
                self.wfile = output
        return super().do_POST()

    def do_GET(self):
        self.server.seen.append((self.path, self.headers))
        if getattr(self.server, 'pause', None):
            self.server.pause.set()
            assert self.server.resume.wait(10)
        if self.server.redirect:
            self.send_response(302)
            self.send_header('Location', self.server.redirect+self.path)
            self.send_header('Content-Length', '0')
            self.end_headers()
        else:
            super().do_GET()

    def do_CONNECT(self):
        self.server.seen.append((self.path, self.headers))
        if self.path != f'127.0.0.1:{self.server.target}':
            return self.send_error(403)
        with socket.create_connection(('127.0.0.1', self.server.target)) as peer:
            self.send_response(200)
            self.end_headers()
            self.close_connection = True
            while True:
                ready, _, _ = select.select([peer, self.connection], [], [], 5)
                if not ready:
                    return
                for src in ready:
                    data = src.recv(16384)
                    if not data:
                        return
                    (peer if src is self.connection else self.connection).sendall(data)


class Listener(LoopbackServer):
    attempts = 0

    def get_request(self):
        # Count even a rejected TLS handshake, not just accepted HTTP requests.
        self.attempts += 1
        peer, addr = super().get_request()
        if getattr(self, 'reject_handshake', False):
            with peer:
                peer.settimeout(5)
                self.hello = peer.recv(1)
                peer.sendall(b'HTTP/1.1 400 Bad Request\r\n\r\n')
            raise OSError('not a TLS endpoint')
        return peer, addr


@contextlib.contextmanager
def server(root, cert='valid', client=False, redirect=None, target=None):
    with Listener(('127.0.0.1', 0), Local) as http:
        http.redirect, http.target, http.seen = redirect, target, []
        if cert:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(root / (cert+'.pem'), root / (cert+'.key'))
            if client:
                ctx.load_verify_locations(root / 'ca.pem')
                ctx.verify_mode = ssl.CERT_REQUIRED
            http.socket = ctx.wrap_socket(http.socket, server_side=True)
        http.url = ('https' if cert else 'http') + f'://127.0.0.1:{http.server_port}'
        threading.Thread(target=http.serve_forever, args=(0.02,), daemon=True).start()
        try:
            yield http
        finally:
            http.shutdown()


def field(value):
    if not value:
        return bytes(4)
    return struct.pack('>I', len(value)) + value + bytes(4)


def check(helper, root, url, *, ca=b'ca.pem', directory=b'', identity=False, verify=True,
          proxy=None, headers=(), fail=False, service=2, request=None, minimum=12, resolve=None):
    data = struct.pack('>BBBQQQBBB', service, 0, 193 if resolve else 65, 1048320, 0, 0, 0, 0, 0)
    data += b''.join(map(field, [b'', proxy.url.encode() if proxy else b'',
                                 b'Basic test' if proxy else b'', *headers, b'']))
    if resolve:
        data += field(resolve)
    data += bytes([verify, minimum]) + field(ca) + field(directory)
    data += field(b'client.pem' if identity else b'') + field(b'client.key' if identity else b'')
    data += field((url + ('/resource' if service == 2 else '')).encode())
    if request:
        data += field(request)
    result = subprocess.run([helper], input=data, cwd=root, timeout=10, capture_output=True)
    if fail:
        assert result.returncode and not result.stdout, result
        return
    assert result.returncode == 0, result.stderr
    stream = io.BytesIO(result.stdout)
    bodies = []
    for _ in range(2 if request else 1):
        assert stream.read(1) == b'\0'
        body = bytearray()
        while True:
            length, = struct.unpack('>I', stream.read(4))
            if not length:
                break
            chunk = stream.read(length)
            assert len(chunk) == length
            body.extend(chunk)
        bodies.append(bytes(body))
    assert not stream.read()
    if service == 2:
        assert bodies == [RESOURCE]
    return bodies


def snapshot(repo):
    return {p.relative_to(repo): p.read_bytes() if p.is_file() else None for p in repo.rglob('*')}


def failures(root, cli, helper, env, http, url):
    local = root / 'local'
    head = Path('.git/FETCH_HEAD')
    (local / head).write_bytes(b'previous result\n')
    before = snapshot(local)

    def reference_failure(endpoint, environment):
        result = subprocess.run([os.environ['FORI_GIT'], 'ls-remote', endpoint], cwd=root, env=environment,
                                capture_output=True, timeout=15)
        assert result.returncode == 128, (result.returncode, result.stderr)

    def fail(binary, endpoint, environment=env, expected=before):
        proc = subprocess.run([binary, '-C', local, 'fetch', endpoint], env=environment,
                              capture_output=True, timeout=15)
        assert proc.returncode == 128, (proc.returncode, proc.stderr)
        after = snapshot(local)
        assert after == expected, [p for p in expected.keys() | after.keys() if expected.get(p) != after.get(p)]
        return proc.stderr

    isolated = root / 'isolated'
    isolated.mkdir()
    for exe in (cli, helper):
        try:
            os.link(exe, isolated / exe.name)
        except OSError:
            shutil.copy2(exe, isolated / exe.name)
    attempts = http.attempts
    assert b'TLS transport helper' in fail(isolated / cli.name, url)
    assert http.attempts == attempts
    untrusted = env.copy()
    del untrusted['GIT_SSL_CAINFO']
    fail(cli, url, environment=untrusted)
    assert http.attempts > attempts
    reference_failure(url, untrusted)
    with server(root, cert=None) as plain:
        plain.reject_handshake = True
        handshake = url.replace(http.url, plain.url.replace('http:', 'https:'))
        fail(cli, handshake)
        assert plain.hello == b'\x16'
        reference_failure(handshake, env)
    for bad in (url+'\r\nInjected: yes', url+'\nInjected: yes'):
        attempts = http.attempts
        fail(cli, bad)
        assert http.attempts == attempts
    direct = dict(env, NO_PROXY='', no_proxy='')
    for proxy in ('http://127.0.0.1:80/\r\nInjected: yes', 'http://'+'a'*65537):
        fail(cli, url, environment=dict(direct, https_proxy=proxy))
        assert http.attempts == attempts
    http.cut = False
    http.truncate = True
    try:
        # Unlike setup errors, a failed transfer invalidates FETCH_HEAD (fetch::failed_transfer).
        fail(cli, url, expected={**before, head: b''})
        assert http.cut, 'expected a pack transfer'
    finally:
        http.truncate = False
    print('TLS setup failures: missing sibling, certificate, handshake, injection and oversized proxy: 128, unchanged')
    print('Git ls-remote controls: certificate rejection and handshake failure returned 128')
    print('TLS truncated pack: 128, only FETCH_HEAD cleared, no refs or objects published')


def credentials(root, cli, env, http, url):
    token = secrets.token_hex(16)
    trace = root / 'curl.trace'
    event = root / 'trace.event'
    private = dict(env, GIT_TRACE_CURL=str(trace), GIT_TRACE_REDACT='0', GIT_TRACE2_EVENT=str(event),
                   GIT_CONFIG_COUNT='2', GIT_CONFIG_KEY_0='http.extraHeader',
                   GIT_CONFIG_VALUE_0='Authorization: Bearer '+token, GIT_CONFIG_KEY_1='http.extraHeader',
                   GIT_CONFIG_VALUE_1='X-Private: '+token)
    http.pause, http.resume = threading.Event(), threading.Event()
    with subprocess.Popen([cli, 'ls-remote', url, 'HEAD'], cwd=root, env=private,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            assert http.pause.wait(10)
            pid = child.pid
            for name in ('fori-http', 'fori-tls'):
                pid = int(subprocess.check_output(['pgrep', '-P', str(pid), '-x', name]))
                argv = subprocess.check_output(['ps', '-ww', '-o', 'command=', '-p', str(pid)])
                assert token.encode() not in argv and url.encode() not in argv
        finally:
            http.resume.set()
            http.pause = None
        out, err = child.communicate(timeout=10)
        assert child.returncode == 0 and b'HEAD' in out
    assert http.seen[-1][1]['Authorization'] == 'Bearer '+token
    assert b'<redacted>' in trace.read_bytes()
    assert token.encode() not in trace.read_bytes()+event.read_bytes()+out+err
    with server(root, redirect=http.url.replace('127.0.0.1', 'localhost')) as redirect:
        source = url.replace(http.url, redirect.url)
        proc = subprocess.run([cli, 'ls-remote', source, 'HEAD'], cwd=root, env=private,
                              capture_output=True, timeout=10)
        assert proc.returncode == 0 and b'HEAD' in proc.stdout
        assert redirect.seen[-1][1]['Authorization'] == 'Bearer '+token
        assert 'Authorization' not in http.seen[-1][1] and 'X-Private' not in http.seen[-1][1]
        assert token.encode() not in trace.read_bytes()+event.read_bytes()+proc.stdout+proc.stderr
    print('TLS credentials: authenticated origin only; helper arguments, curl trace, event log and output clean')


def scoped_verify(root, cli, env, http, url):
    untrusted = env.copy()
    del untrusted['GIT_SSL_CAINFO']

    def probe(scope, target, status):
        result = subprocess.run([cli, '-c', 'http.'+scope+'.sslVerify=false', 'ls-remote', target, 'HEAD'],
                                cwd=root, env=untrusted, capture_output=True, timeout=10)
        assert result.returncode == status, result.stderr
        assert (b'HEAD' in result.stdout) == (status == 0)

    probe(http.url, url, 0)
    subprocess.run([cli, 'ls-remote', '--exit-code', url, 'HEAD'], cwd=root,
                   env=dict(untrusted, GIT_SSL_NO_VERIFY='0'), capture_output=True, timeout=10, check=True)
    with server(root, redirect=http.url) as redirect:
        probe(redirect.url, url, 128)
        attempts, accepted = http.attempts, len(http.seen)
        probe(redirect.url, url.replace(http.url, redirect.url), 128)
        assert redirect.seen and http.attempts > attempts and len(http.seen) == accepted
    with server(root, cert=None) as plain, server(root, redirect=plain.url) as downgrade:
        probe(downgrade.url, url.replace(http.url, downgrade.url), 128)
        assert downgrade.seen and not plain.attempts
    with server(root, redirect='file:///not-a-repository') as other:
        probe(other.url, url.replace(http.url, other.url), 128)
        assert other.seen
    print('TLS policy: scoped opt-out not inherited by redirects, downgrade and non-HTTP scheme refused')


def backend(root, http, helper, cli):
    git = os.environ['FORI_GIT']
    env = dict(os.environ, HOME=str(root), GIT_CONFIG_NOSYSTEM='1', NO_PROXY='*', no_proxy='*',
               GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_EMAIL='test@example.invalid')
    peer = root / 'peer'
    def setup(*args):
        return subprocess.check_output([git, '-C', peer, *args], env=env, timeout=10).strip()
    peer.mkdir()
    setup('init', '-q', '-b', 'main')
    setup('config', 'http.receivepack', 'true')
    setup('commit', '--allow-empty', '-qm', 'first')
    oid = setup('rev-parse', 'HEAD')
    http.roots = {str(root): SimpleNamespace(git=git, base=root, env=env)}
    url = http.url + str(root) + '/peer.git'
    want = b'want '+oid+b' side-band-64k\n'
    req = b'%04x' % (len(want)+4) + want + b'00000009done\n'
    adv, pack = check(helper, root, url, service=0, request=req)
    assert oid in adv and b'PACK' in pack
    update = b'0'*40 + b' ' + oid + b' refs/heads/copy\0report-status\n'
    empty = subprocess.check_output([git, '-C', peer, 'pack-objects', '--stdout'], input=b'', env=env, timeout=10)
    req = b'%04x' % (len(update)+4) + update + b'0000' + empty
    _, report = check(helper, root, url, service=1, request=req)
    assert b'ok refs/heads/copy' in report and setup('rev-parse', 'copy') == oid, report
    print('TLS http-backend: upload-pack and receive-pack passed')
    if cli:
        def run(*args):
            subprocess.run([cli, *args], cwd=root, env=env, check=True, timeout=15)
        for setting in ('sslBackend', 'sslCertType', 'sslKeyType', 'sslCertPasswordProtected', 'sslCipherList',
                        'sslTry', 'pinnedPubkey', 'schannelCheckRevoke', 'schannelUseSSLCAInfo', 'proxySSLKey',
                        'proxySSLCAInfo', 'proxySSLCert', 'proxySSLCertPasswordProtected', 'sslVersion',
                        'GIT_SSL_CERT_TYPE', 'GIT_SSL_CIPHER_LIST', 'GIT_PROXY_SSL_KEY'):
            count = http.attempts
            if setting.startswith('GIT_'):
                opts, refused = [], dict(env, **{setting: 'unsupported'})
            else:
                opts, refused = ['-c', 'http.'+setting+'=unsupported'], env
            proc = subprocess.run([cli, *opts, 'clone', url, 'refused'],
                                  cwd=root, env=refused, capture_output=True, timeout=10)
            assert proc.returncode == 128 and setting.lower().encode() in proc.stderr.lower(), proc.stderr
            assert not (root / 'refused').exists() and http.attempts == count
        print('TLS unsupported settings: 17 named refusals before TCP or clone destination creation')
        run('-c', 'http.sslCAInfo=missing', '-c', f'http.{url}.sslCAInfo={root / "ca.pem"}',
            '-c', 'http.sslVersion=tlsv1.2', 'clone', '-q', url, 'local')
        env['GIT_SSL_CAINFO'] = str(root / 'ca.pem')
        credentials(root, cli, env, http, url)
        scoped_verify(root, cli, env, http, url)
        with server(root, cert=None, redirect=http.url) as upgrade:
            run('ls-remote', '--exit-code', url.replace(http.url, upgrade.url), 'HEAD')
        with server(root, client=True) as mutual:
            mutual.roots = http.roots
            mutual_url = url.replace(http.url, mutual.url)
            run('-c', 'http.sslCert=client.pem', '-c', 'http.sslKey=client.key',
                'ls-remote', '--exit-code', mutual_url, 'HEAD')
            client_env = dict(env, GIT_SSL_CERT='client.pem', GIT_SSL_KEY='client.key', GIT_SSL_CAPATH='roots')
            del client_env['GIT_SSL_CAINFO']
            subprocess.run([cli, 'ls-remote', '--exit-code', mutual_url, 'HEAD'], cwd=root, env=client_env,
                           capture_output=True, check=True, timeout=10)
        with server(root, cert=None, target=http.server_port) as proxy:
            via = dict(env, no_proxy='', NO_PROXY='', https_proxy=proxy.url)
            subprocess.run([cli, 'ls-remote', url, 'HEAD'], cwd=root, env=via, check=True, capture_output=True, timeout=10)
            assert proxy.seen[0][0] == f'127.0.0.1:{http.server_port}'
            subprocess.run([cli, '-c', 'http.proxy='+proxy.url, 'ls-remote', '--exit-code', url, 'HEAD'],
                           cwd=root, env=dict(via, https_proxy='http://127.0.0.1:1'), check=True,
                           capture_output=True, timeout=10)
            assert len(proxy.seen) >= 2
        resource = http.url+'/resource'
        subprocess.run([cli, 'remote-http', resource], cwd=root, env=env, check=True, capture_output=True,
                       input=f'get {resource} downloaded\n\n'.encode(), timeout=10)
        assert (root / 'downloaded').read_bytes() == RESOURCE
        print('TLS CLI: upgrade, mutual TLS (settings and environment), CONNECT, remote-http get passed')
        setup('commit', '--allow-empty', '-qm', 'second')
        failures(root, cli, helper, env, http, url)
        run('-C', 'local', 'fetch', '-q', 'origin')
        tip = subprocess.check_output([git, '-C', root / 'local', 'rev-parse', 'origin/main'], env=env).strip()
        assert setup('rev-parse', 'main') == tip and tip != oid
        run('-C', 'local', 'commit', '--allow-empty', '-qm', 'new object')
        run('-C', 'local', 'push', '-q', 'origin', 'refs/heads/main:refs/heads/pushed')
        pushed = subprocess.check_output([git, '-C', root / 'local', 'rev-parse', 'HEAD'], env=env).strip()
        assert setup('rev-parse', 'pushed') == pushed and pushed not in (tip, oid)
        print('TLS CLI: clone, ls-remote, fetch and push passed')


def main(helper, cli=None):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        certificates(root)
        with server(root) as http:
            check(helper, root, http.url)
            check(helper, root, http.url, ca=b'', directory=b'roots')
            attempts = http.attempts
            check(helper, root, http.url, ca=b'missing.pem', fail=True)
            assert http.attempts == attempts
            check(helper, root, http.url, ca=b'', fail=True)
            assert http.attempts > attempts
            check(helper, root, http.url, ca=b'', verify=False)
            check(helper, root, http.url.replace('127.0.0.1', 'wrong.invalid'), resolve=b'127.0.0.1', fail=True)
            check(helper, root, http.url, minimum=13)
            with server(root, cert=None, redirect=http.url) as redirect:
                check(helper, root, redirect.url, headers=[b'Authorization: Basic test', b'Cookie: scoped'])
                assert 'Authorization' in redirect.seen[0][1]
                assert 'Authorization' not in http.seen[-1][1] and 'Cookie' not in http.seen[-1][1]
            with server(root, cert=None, target=http.server_port) as proxy:
                check(helper, root, http.url, proxy=proxy)
                assert proxy.seen[0][1]['Proxy-Authorization'] == 'Basic test'
                assert 'Proxy-Authorization' not in http.seen[-1][1] and http.seen[-1][0] == '/resource'
            print('TLS: CA file/directory, system rejection, opt-out, hostname, redirect and CONNECT passed')
            backend(root, http, helper, cli)
        with server(root, cert='expired') as expired:
            check(helper, root, expired.url, fail=True)
        with server(root, client=True) as mutual:
            check(helper, root, mutual.url, fail=True)
            check(helper, root, mutual.url, identity=True)
            with server(root, redirect=mutual.url) as redirect:
                check(helper, root, redirect.url, identity=True, fail=True)
        print('TLS: expired and client certificate checks passed')


if __name__ == '__main__':
    main(*(Path(arg).resolve() for arg in sys.argv[1:]))
