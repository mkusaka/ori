"""Use the installed upstream server, never upstream as a client substitute."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from socketserver import TCPServer
import subprocess
import tempfile
import threading
from urllib.parse import urlsplit

from . import seed, step


class LoopbackServer(ThreadingHTTPServer):
    def server_bind(self):
        # Keep HTTP's address fields without waiting for reverse DNS on the test runner.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def payload(self):
        if self.headers.get('Transfer-Encoding') != 'chunked':
            return self.rfile.read(int(self.headers.get('Content-Length', '0')))
        data = bytearray()
        while True:
            size = int(self.rfile.readline(80).split(b';')[0], 16)
            data.extend(self.rfile.read(size))
            assert self.rfile.read(2) == b'\r\n'
            if not size:
                return bytes(data)

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path == '/resource':
            self.send_response(200)
            self.send_header('Content-Length', str(len(RESOURCE)))
            self.end_headers()
            self.wfile.write(RESOURCE)
            return
        prefix, _, suffix = url.path.partition('/peer.git/')
        r = self.server.roots.get(prefix)
        if r and hasattr(r, 'catalog') and (suffix == 'bundle-list' or suffix.endswith('.bundle')):
            r.downloads.append(suffix)
            if suffix not in r.catalog:
                return self.send_error(404)
            body = r.catalog[suffix]
            if callable(body):
                body = body()
            r.served.append(body)
            self.send_response(200)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if r and suffix == 'bundle-list' and getattr(r, 'token', None):
            body = (f'[bundle]\n version = 1\n mode = all\n heuristic = creationToken\n'
                    f'[bundle "seed"]\n uri = seed.bundle\n creationToken = {r.token}\n').encode()
            r.manifest = body
            self.send_response(200)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if r and suffix == 'seed.bundle' and getattr(r, 'bundle', None):
            self.send_response(200)
            self.send_header('Content-Length', str(len(r.bundle)))
            self.end_headers()
            self.wfile.write(r.bundle)
            return
        if r and suffix == 'alias/info/refs' and getattr(r, 'redirect', False):
            self.send_response(301)
            self.send_header('Location', self.path.replace('/alias/info/refs', '/info/refs'))
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if not r or suffix not in ('info/refs', 'git-upload-pack', 'git-receive-pack', 'git-upload-archive'):
            return self.send_error(404)
        data = self.payload()
        if suffix == 'git-upload-pack' and hasattr(r, 'requests'):
            r.requests.append(data)
        scheme, token = ('Bearer', 'fixture-token') if getattr(r, 'bearer', False) else ('Basic', 'dXNlcjpwYXNz')
        if getattr(r, 'auth', None) in ('all', self.command) and self.headers.get('Authorization') != scheme+' '+token:
            self.send_response(401)
            self.send_header('WWW-Authenticate', scheme+' realm="test"')
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        if hasattr(r, 'archive_calls'):
            r.archive_calls.append((self.command, suffix, url.query, self.headers.get('Content-Type')))
        if getattr(r, 'cookies', False) and 'session=known' not in self.headers.get('Cookie', ''):
            return self.send_error(403)
        if getattr(r, 'extra', False) and self.headers.get('X-Example') != 'yes':
            return self.send_error(403)
        if suffix == 'git-receive-pack' and getattr(r, 'omit_report', False):
            body = b'0013\x01000eunpack ok\n0009\x0100000000'
            self.send_response(200)
            self.send_header('Content-Type', 'application/x-git-receive-pack-result')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        env = dict(r.env, GIT_PROJECT_ROOT=str(r.base), GIT_HTTP_EXPORT_ALL='1',
                   PATH_INFO='/peer/.git/'+suffix, REQUEST_METHOD=self.command,
                   QUERY_STRING=url.query, CONTENT_TYPE=self.headers.get('Content-Type', ''),
                   CONTENT_LENGTH=str(len(data)), REMOTE_ADDR='127.0.0.1', REMOTE_USER='test')
        for name in ('Git-Protocol', 'Content-Encoding'):
            if name in self.headers:
                env['HTTP_'+name.upper().replace('-', '_')] = self.headers[name]
        result = subprocess.run([r.git, 'http-backend'], env=env, cwd=r.base,
                                input=data, capture_output=True, timeout=15)
        raw, body = result.stdout.split(b'\r\n\r\n', 1)
        headers = dict(line.split(': ', 1) for line in raw.decode().split('\r\n'))
        if suffix == 'git-upload-archive' and getattr(r, 'archive_fault', None):
            body = r.archive_fault(body)
        if getattr(r, 'thin', None) and suffix == 'git-upload-pack' and b'000dpackfile\n' in body:
            prefix, section, _ = body.partition(b'000dpackfile\n')
            body = prefix + section + f'{len(r.thin)+5:04x}'.encode() + b'\x01' + r.thin + b'0000'
            r.thin = None
        if getattr(r, 'break_ready', False) and suffix == 'git-upload-pack' and b'ready\n0001' in body:
            r.broke_ready = True
            body = body.replace(b'ready\n0001', b'ready\n0000', 1)
        if getattr(r, 'bad_head', False) and suffix == 'git-upload-pack':
            body = body.replace(b'symref-target:refs/heads/main', b'symref-target:refs/heads/ma*n')
            body = body.replace(b' refs/heads/other\n', b' refs/heads/oth*r\n')
        self.send_response(int(headers.get('Status', '200').split()[0]))
        self.send_header('Content-Type', headers.get('Content-Type', 'text/plain'))
        if getattr(r, 'cookies', False):
            self.send_header('Set-Cookie', 'second=one; Path=/')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_POST = do_GET


# The two generators in a comparison share a port. Only serve registered
# fixture paths, not arbitrary filesystem paths from incoming requests.
_local = threading.local()


@contextmanager
def backend(r):
    server = getattr(_local, 'server', None)
    if server is None:
        server = _local.server = LoopbackServer(('127.0.0.1', 0), Handler)
        server.roots = {}
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
    server.roots[str(r.base)] = r
    try:
        yield f'http://127.0.0.1:{server.server_port}{r.base}/peer.git'
    finally:
        del server.roots[str(r.base)]
        if not server.roots:
            server.shutdown()
            server.server_close()
            del _local.server


def peer(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    template = r.write('../templates/description', b'http test\n').parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('clone', '-q', '--bare', '.', '../peer/.git')
    r.setup('-C', '../peer/.git', 'config', '--remove-section', 'remote.origin')
    r.setup('-C', '../peer/.git', 'config', 'http.receivepack', 'true')


def archive(r, mode):
    peer(r)
    r.archive_calls = []
    with backend(r) as url:
        if mode == 'zip':
            r.auth = 'all'
            ask = r.write('../ask', b'#!/bin/sh\necho pass\n')
            ask.chmod(0o755)
            r.env['GIT_ASKPASS'] = str(ask)
            protected = url.replace('http://', 'http://user@')
            yield step('archive', '--remote='+protected, '--output=remote.zip', 'HEAD')
            assert (r.cwd/'remote.zip').read_bytes() == r.setup('archive', '--format=zip', 'HEAD')
        elif mode == 'error':
            yield step('archive', '--remote='+url, 'unknown')
        else:
            r.redirect = True
            # Exercise compressed request handling after discovery rebases the service URL.
            yield step('archive', '--remote='+url+'/alias', '--prefix='+'export/'*160, 'HEAD', '--', 'a')
        assert r.archive_calls == [('GET', 'info/refs', 'service=git-upload-pack', None),
                                   ('POST', 'git-upload-archive', '', 'application/x-git-upload-archive-request')]


def smart(r):
    peer(r)
    with backend(r) as url:
        for version in ('0', '1', '2'):
            yield step('-c', 'protocol.version='+version, 'ls-remote', '--symref', url)
        yield step('clone', '-q', url, '../copy')
        assert r.setup('-C', '../copy', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        r.write('a', b'second\n')
        r.setup('commit', '-qam', 'next')
        yield step('push', '-v', '-v', url, 'main')
        yield step('-C', '../copy', 'fetch', '-q', 'origin')
        assert r.setup('-C', '../copy', 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')


def small_stack(r):
    """The HTTP helper works under a stack limit well below the 128 KiB Git's test suite allows."""
    peer(r)
    # An alias shell asks for the client it was started by, not whichever git is on PATH.
    low = '!f() { g=$(ps -o command= -p $PPID); ulimit -s 80 && "${g%% *}" "$@"; }; f'
    with backend(r) as url:
        yield step('-c', 'alias.low='+low, 'low', 'remote-http', url, data=b'list\n\n')


RESOURCE = b'fixture bytes\x00\n'


def get_resource(r):
    seed(r)
    with backend(r) as base:
        url = 'http://'+urlsplit(base).netloc+'/resource'
        yield step('remote-http', url, data=f'get {url} received\n\n'.encode())
        assert (r.cwd / 'received').read_bytes() == RESOURCE


def progress(r, version):
    peer(r)
    with backend(r) as url:
        for enabled in (False, True):
            flag = '--progress' if enabled else '--no-progress'
            dest = '../shown' if enabled else '../hidden'
            r.requests = []
            yield step('-c', 'protocol.version='+version, 'clone', flag, url, dest)
            wants = [body for body in r.requests if b'want ' in body]
            assert len(wants) == 1 and (b'no-progress' in wants[0]) == (not enabled)
            assert r.setup('-C', dest, 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
            r.setup('-C', dest, 'fsck', '--strict')


def direct(r):
    peer(r)
    with backend(r) as url:
        yield step('clone', '-q', url, '../copy')
        r.setup('commit', '--allow-empty', '-qm', 'one more')
        r.setup('push', '-q', '../peer/.git', 'main')
        tip = r.setup('rev-parse', 'HEAD').strip().decode()
        r.requests = []
        yield step('-C', '../copy', '-c', 'protocol.version=2', 'fetch', '-q', '--no-tags', 'origin', tip)
        assert r.requests and all(b'command=fetch' in data for data in r.requests)
        assert r.setup('-C', '../copy', 'rev-parse', 'FETCH_HEAD').strip().decode() == tip


def bundles(r):
    peer(r)
    r.setup('bundle', 'create', '../seed.bundle', 'main')
    r.bundle = (r.base / 'seed.bundle').read_bytes()
    with backend(r) as url:
        yield step('clone', '-q', '--bundle-uri='+url+'/seed.bundle', url, '../copy')
        tip = r.setup('rev-parse', 'main')
        for name in ('HEAD', 'refs/bundles/heads/main', 'origin/main'):
            assert r.setup('-C', '../copy', 'rev-parse', name) == tip
        r.setup('-C', '../copy', 'fsck', '--strict')


def advertised_bundle(r):
    peer(r)
    r.setup('bundle', 'create', '../seed.bundle', 'main')
    r.bundle = (r.base / 'seed.bundle').read_bytes()
    with backend(r) as url:
        for key, value in [('uploadpack.advertiseBundleURIs', 'true'), ('bundle.version', '1'),
                           ('bundle.mode', 'all'), ('bundle.seed.uri', url+'/seed.bundle')]:
            r.setup('-C', '../peer/.git', 'config', key, value)
        yield step('-c', 'transfer.bundleURI=true', 'clone', '-q', url, '../copy')
        assert r.setup('-C', '../copy', 'rev-parse', 'refs/bundles/heads/main') == r.setup('rev-parse', 'HEAD')
        r.setup('-C', '../copy', 'fsck', '--strict')


def bundle_list(r):
    peer(r)
    r.setup('bundle', 'create', '../seed.bundle', 'main')
    r.bundle = (r.base / 'seed.bundle').read_bytes()
    r.token = 1
    with backend(r) as url:
        yield step('clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy')
        assert r.setup('-C', '../copy', 'config', 'fetch.bundleCreationToken') == b'1\n'
        r.setup('commit', '-q', '--allow-empty', '-m', 'incremental')
        r.setup('bundle', 'create', '../second.bundle', 'main', '^main~1')
        r.bundle = (r.base / 'second.bundle').read_bytes()
        r.token = 2
        r.setup('push', '-q', '../peer/.git', 'main')
        yield step('-C', '../copy', 'fetch', '-q', '--no-auto-maintenance', 'origin')
        assert r.setup('-C', '../copy', 'config', 'fetch.bundleCreationToken') == b'2\n'
        for name in ('refs/bundles/heads/main', 'origin/main'):
            assert r.setup('-C', '../copy', 'rev-parse', name) == r.setup('rev-parse', 'main')
        r.setup('-C', '../copy', 'fsck', '--strict')


def catalog(r, *items):
    r.downloads = []
    r.catalog = {}
    r.served = getattr(r, 'served', [])
    lines = ['[bundle]', 'version = 1', 'mode = all', 'heuristic = creationToken']
    for token, name, data in items:
        lines.extend([f'[bundle "{name}"]', f'uri = {name}.bundle', f'creationToken = {token}'])
        if data is not None:
            r.catalog[name+'.bundle'] = data
    r.catalog['bundle-list'] = ('\n'.join(lines)+'\n').encode()


def bundle_snapshot(r):
    peer(r)
    r.setup('branch', 'obsolete')
    old = r.setup('bundle', 'create', '-', 'obsolete')
    latest = r.setup('bundle', 'create', '-', 'main')
    catalog(r, (2, 'latest', latest), (1, 'old', old))
    with backend(r) as url:
        yield step('clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy')
        assert r.downloads == ['bundle-list', 'latest.bundle'], r.downloads
        assert r.setup('-C', '../copy', 'config', 'fetch.bundleCreationToken') == b'2\n'
        assert r.setup('-C', '../copy', 'for-each-ref', '--format=%(refname)', 'refs/bundles/') == b'refs/bundles/heads/main\n'
        r.setup('-C', '../copy', 'fsck', '--strict')


def bundle_fresh(r, complete):
    peer(r)
    r.incomplete = not complete
    base = r.setup('bundle', 'create', '-', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'middle')
    middle = r.setup('bundle', 'create', '-', 'main', '^main~1')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    latest = r.setup('bundle', 'create', '-', 'main', '^main~1')
    r.setup('push', '-q', '../peer/.git', 'main')
    items = [(1, 'base', base), (3, 'latest', latest)]
    if complete:
        items.append((2, 'middle', middle))
    catalog(r, *items)
    with backend(r) as url:
        yield step('clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy')
        expected = ['bundle-list', 'latest.bundle'] + (['middle.bundle'] if complete else [])
        assert r.downloads == expected + ['base.bundle'], r.downloads
        if complete:
            assert r.setup('-C', '../copy', 'config', 'fetch.bundleCreationToken') == b'3\n'
        else:
            for key in ('fetch.bundleCreationToken', 'fetch.bundleURI'):
                assert r.call(r.git, ['-C', '../copy', 'config', key]) == (1, b'', b'')
        assert r.setup('-C', '../copy', 'rev-parse', 'refs/bundles/heads/main') == r.setup(
            'rev-parse', 'main' if complete else 'main~2')
        assert r.setup('-C', '../copy', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'main')
        r.setup('-C', '../copy', 'fsck', '--strict')


def bundle_incremental(r, present):
    peer(r)
    base = r.setup('bundle', 'create', '-', 'main')
    catalog(r, (1, 'base', base))
    with backend(r) as url:
        yield step('clone', '-q', '--bundle-uri='+url+'/bundle-list', url, '../copy')
        assert r.downloads == ['bundle-list', 'base.bundle']
        r.setup('commit', '--allow-empty', '-qm', 'middle')
        middle = r.setup('bundle', 'create', '-', 'main', '^main~1')
        if present:
            r.setup('push', '-q', '../peer/.git', 'main')
            yield step('-C', '../copy', 'fetch', '-q', '--no-auto-maintenance', 'origin')
            assert r.downloads == ['bundle-list', 'base.bundle', 'bundle-list']
        r.setup('commit', '--allow-empty', '-qm', 'tip')
        latest = r.setup('bundle', 'create', '-', 'main', '^main~1')
        r.setup('push', '-q', '../peer/.git', 'main')
        catalog(r, (2, 'middle', middle), (1, 'base', base), (3, 'latest', latest))
        yield step('-C', '../copy', 'fetch', '-q', '--no-auto-maintenance', 'origin')
        expected = ['bundle-list', 'latest.bundle'] + ([] if present else ['middle.bundle'])
        assert r.downloads == expected, r.downloads
        assert r.setup('-C', '../copy', 'config', 'fetch.bundleCreationToken') == b'3\n'
        for name in ('refs/bundles/heads/main', 'origin/main'):
            assert r.setup('-C', '../copy', 'rev-parse', name) == r.setup('rev-parse', 'main')
        r.downloads.clear()
        yield step('-C', '../copy', 'fetch', '-q', '--no-auto-maintenance', 'origin')
        assert r.downloads == ['bundle-list']
        r.setup('-C', '../copy', 'fsck', '--strict')


def redirected(r):
    peer(r)
    r.redirect = True
    with backend(r) as url:
        for version in ('0', '1'):
            dst = '../legacy'+version
            opts = ('-c', 'protocol.version='+version, '-c', 'http.followRedirects=initial')
            yield step(*opts, 'clone', '-q', url+'/alias', dst)
            assert r.setup('-C', dst, 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
            r.setup('commit', '--allow-empty', '-qm', 'next'+version)
            r.auth = 'POST'
            login = url.replace('http://', 'http://user:pass@')
            yield step(*opts, '-c', 'http.postBuffer=65536', 'push', '-q', login, 'main')
            r.auth = None
            assert r.setup('-C', '../peer/.git', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
            yield step('-C', dst, *opts, 'fetch', '-q', 'origin')
            assert r.setup('-C', dst, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')


def bearer(r):
    peer(r)
    r.auth = 'all'
    r.bearer = True
    helper = ('credential.helper=!f() { test "$1" != get || '
              'printf "capability[]=authtype\\nauthtype=Bearer\\ncredential=fixture-token\\n"; }; f')
    with backend(r) as url:
        yield step('-c', helper, 'clone', '-q', url, '../protected')
        assert r.setup('-C', '../protected', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        assert b'fixture-token' not in (r.base / 'protected/.git/config').read_bytes()


def login(r):
    peer(r)
    script = r.write('../ask', b'''#!/bin/sh
case "$1" in
Username*) echo user ;;
Password*) echo pass ;;
*) exit 1 ;;
esac
''')
    script.chmod(0o755)
    r.env['GIT_ASKPASS'] = str(script)
    with backend(r) as url:
        r.auth = 'all'
        yield step('ls-remote', url.replace('http://', 'http://user@'))
        yield step('clone', '-q', url, '../protected')
        assert r.setup('-C', '../protected', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        r.auth = 'POST'
        r.extra = True
        yield step('-c', 'http.'+url+'.extraHeader=X-Example: yes', 'ls-remote', url)
        r.extra = False
        yield step('-c', 'credential.helper=!f() { test "$1" != get || printf "username=user\\npassword=pass\\n"; }; f',
                   'ls-remote', url)
        r.setup('commit', '--allow-empty', '-qm', 'authenticated update')
        yield step('push', '-q', url, 'main')
        assert r.setup('-C', '../peer/.git', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def cookies(r):
    peer(r)
    r.cookies = True
    with backend(r) as url, tempfile.TemporaryDirectory() as home:
        jar = Path(home)/'cookies'
        original = '127.0.0.1\tFALSE\t/\tFALSE\t0\tsession\tknown'
        jar.write_text(original+'\n')
        r.env.update(GIT_CONFIG_COUNT='2', GIT_CONFIG_KEY_0='http.cookieFile', GIT_CONFIG_VALUE_0=str(jar),
                     GIT_CONFIG_KEY_1='http.saveCookies', GIT_CONFIG_VALUE_1='true')
        yield step('ls-remote', url)
        rows = sorted(line for line in jar.read_text().splitlines() if line and not line.startswith('#'))
        assert rows == sorted([original, '127.0.0.1\tFALSE\t/\tFALSE\t0\tsecond\tone']), rows


def shallow(r):
    peer(r)
    r.setup('commit', '--allow-empty', '-qm', 'another')
    r.setup('push', '-q', '../peer/.git', 'main')
    with backend(r) as url:
        for version in ('0', '1', '2'):
            dst = '../depth'+version
            yield step('-c', 'protocol.version='+version, 'clone', '-q', '--depth=1', url, dst)
            assert r.setup('-C', dst, 'rev-list', '--count', 'HEAD') == b'1\n'
            yield step('-C', dst, '-c', 'protocol.version='+version, 'fetch', '-q', '--unshallow')
            assert r.setup('-C', dst, 'rev-list', '--count', 'HEAD') == b'2\n'

        # A shallow peer's advertised root is not the requested boundary.
        # Fill a legacy negotiation batch so the server can ACK ready.
        r.write('../peer/.git/shallow', r.setup('rev-parse', 'HEAD^'))
        for i in range(16):
            tip = r.setup('commit-tree', 'HEAD^{tree}', '-m', str(i)).strip().decode()
            r.setup('update-ref', 'refs/heads/topic'+str(i), tip)
        r.setup('push', '-q', '../peer/.git', '--all')
        r.setup('-c', 'protocol.version=0', 'clone', '-q', url, '../batch')
        yield step('-C', '../batch', '-c', 'protocol.version=0', 'fetch', '-q', '--depth=1')
        assert r.setup('-C', '../batch', 'rev-list', '--count', 'HEAD') == b'1\n'


def filtered_peer(r):
    peer(r)
    r.setup('-C', '../peer/.git', 'config', 'uploadpack.allowfilter', 'true')
    r.setup('-C', '../peer/.git', 'config', 'uploadpack.allowanysha1inwant', 'true')
    r.requests = []


def optional_tag(r):
    filtered_peer(r)
    r.setup('tag', '-am', 'optional', 'annotated')
    r.setup('tag', 'light')
    r.setup('push', '-q', '../peer/.git', '--tags')
    # The server can omit an optional annotated tag despite include-tag.
    r.thin = r.setup('pack-objects', '--stdout', '--revs', data=b'HEAD\n')
    with backend(r) as url:
        yield step('-c', 'protocol.version=2', 'clone', '-q', '--single-branch', url, '../copy')
        wants = [req for req in r.requests if b'want ' in req]
        assert r.thin is None and len(wants) == 1 and b'include-tag' in wants[0]
        assert r.setup('-C', '../copy', 'tag', '--list') == b'light\n'
        r.setup('-C', '../copy', 'fsck', '--strict')


def checkout_tree(r):
    filtered_peer(r)
    tip = r.setup('rev-parse', 'HEAD')
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip()
    r.thin = r.setup('pack-objects', '--stdout', data=tip)
    with backend(r) as url:
        yield step('-c', 'protocol.version=2', 'clone', '-q', '--filter=blob:none', url, '../copy')
        assert r.thin is None and sum(b'want ' + tree in req for req in r.requests) == 1
        assert r.setup('-C', '../copy', 'rev-parse', 'HEAD') == tip
        assert (r.base/'copy/a').read_bytes() == b'first\n'
        r.setup('--no-lazy-fetch', '-C', '../copy', 'fsck', '--strict')


def tagged_blob(r, *flags):
    filtered_peer(r)
    blob = r.setup('hash-object', '-w', '--stdin', data=b'outside checkout\n').strip()
    r.setup('tag', '-a', '-m', 'message', 'payload', blob)
    r.setup('push', '-q', '../peer/.git', 'payload')
    # Omit the tagged blob even though it is not reachable from a tree.
    objects = ['HEAD', 'payload']
    if flags:
        objects.append('HEAD^{tree}')
    r.thin = r.setup('pack-objects', '--stdout', data=r.setup('rev-parse', *objects))
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip()
    dest = '../copy/.git' if '--bare' in flags else '../copy'
    with backend(r) as url:
        yield step('-c', 'protocol.version=2', 'clone', '-q', *flags, '--filter=blob:none', url, dest)
        assert r.thin is None and sum(b'want ' + blob in req for req in r.requests) == 1
        assert sum(b'want ' + tree in req for req in r.requests) == (not flags)
        assert r.setup('--no-lazy-fetch', '-C', dest, 'rev-parse', 'payload^{blob}').strip() == blob
        assert r.setup('--no-lazy-fetch', '-C', dest, 'cat-file', 'blob', blob) == b'outside checkout\n'
        if flags:
            assert not (r.base/'copy/a').exists()
        else:
            assert (r.base/'copy/a').read_bytes() == b'first\n'
        r.setup('--no-lazy-fetch', '-C', dest, 'fsck', '--strict')


def filtered_delta(r):
    filtered_peer(r)
    original = b'base line\n' * 100
    r.write('data', original)
    r.setup('add', 'data')
    r.setup('commit', '-qm', 'base')
    r.setup('push', '-q', '../peer/.git', 'main')
    base = r.setup('rev-parse', 'HEAD:data').strip()
    with backend(r) as url:
        r.setup('clone', '-q', '--no-checkout', '--filter=blob:none', url, '../copy')
        # Compare the repaired pack byte-for-byte without compressor-specific matches.
        r.setup('-C', '../copy', 'config', 'core.compression', '0')
        # The two temporary URLs compress differently in clone reflogs. Keep both
        # stacks on the compacting side of the threshold and compare every record.
        r.setup('-C', '../copy', 'config', 'reftable.geometricFactor', '4')
        r.write('data', original + b'new line\n')
        r.setup('commit', '-qam', 'next')
        r.setup('push', '-q', '../peer/.git', 'main')
        r.thin = r.setup('pack-objects', '--thin', '--stdout', '--revs', data=b'HEAD\n^HEAD^\n')
        assert bytes.fromhex(base.decode()) in r.thin
        r.requests = []
        yield step('-C', '../copy', '-c', 'protocol.version=2', 'fetch', '-q', 'origin')
        assert r.thin is None and sum(b'want ' + base in req for req in r.requests) == 1
        assert r.setup('-C', '../copy', 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
        assert r.setup('--no-lazy-fetch', '-C', '../copy', 'cat-file', 'blob', 'origin/main:data') == original + b'new line\n'


def filtered_reference(r, version, limit=100):
    peer(r)
    r.setup('clone', '-q', '--no-hardlinks', '.', '../cache')
    cached = r.setup('rev-parse', 'HEAD').strip()
    r.write('a', b'updated\n')
    r.setup('commit', '-qam', 'update')
    tip = r.setup('rev-parse', 'HEAD').strip()
    blob = r.setup('rev-parse', 'HEAD:a').strip()
    r.setup('push', '-q', '../peer/.git', 'main')
    r.setup('-C', '../peer/.git', 'config', 'uploadpack.allowFilter', 'true')
    r.setup('-C', '../peer/.git', 'config', 'uploadpack.allowAnySHA1InWant', 'true')
    with backend(r) as url:
        r.requests = []
        yield step('-c', 'protocol.version=' + version, '-c', 'pack.compression=0', '-c',
                   'fetch.unpackLimit=' + str(limit), 'clone', '-q', '--filter=blob:none',
                   '--reference=../cache', url, '../copy')
        bodies = [body for body in r.requests if b'want ' in body]
        assert any(b'want ' + tip in body and b'have ' + cached in body and b'filter blob:none' in body
                   for body in bodies)
        assert b'want ' + blob in bodies[-1] and all(b'want ' + cached not in body for body in bodies)
        assert (r.base/'copy/a').read_bytes() == b'updated\n'
        markers = [path.read_bytes() for path in (r.base/'copy/.git/objects/pack').glob('*.promisor')]
        assert len(markers) == 3
        expected = [b'']
        if version == '0':
            expected.append(tip + b' refs/heads/main\n' if limit in (1, 2) else b'')
            expected.append(blob + b' ' + blob + b'\n' if limit == 1 else b'')
        else:
            expected.extend([b'', tip + b' HEAD\n' + tip + b' refs/heads/main\n'])
        assert sorted(markers) == sorted(expected), markers
        r.setup('-C', '../copy', 'fsck', '--full', '--strict')


def combined_boundaries(r, version):
    peer(r)
    for i in range(1, 5):
        r.env['GIT_COMMITTER_DATE'] = f'{1800000000 + i} +0000'
        r.setup('commit', '--allow-empty', '-qm', str(i))
        r.setup('tag', 'v' + str(i))
    r.setup('push', '-q', '--tags', '../peer/.git', 'main')
    with backend(r) as url:
        r.requests = []
        yield step('-c', 'protocol.version=' + version, 'clone', '-q', '--shallow-exclude=v2',
                   '--shallow-since=1800000003 +0000', '--shallow-exclude=v1', url, '../limited')
        wants = [body for body in r.requests if b'want ' in body]
        assert wants
        for body in wants:
            # Legacy want capabilities also contain the words deepen-since and deepen-not.
            assert body.count(b'001bdeepen-since 18000000030011deepen-not v20011deepen-not v1') == 1
            assert body.count(b'0011deepen-not ') == 2
        assert (r.base/'limited/.git/shallow').read_bytes() == r.setup('rev-parse', 'v3')
        assert r.setup('-C', '../limited', 'rev-list', '--count', 'HEAD') == b'2\n'
        r.setup('-C', '../limited', 'fsck', '--strict')


def revisions(r):
    peer(r)
    for i in range(1, 4):
        r.env['GIT_COMMITTER_DATE'] = f'{1800000000 + i} +0000'
        r.setup('commit', '--allow-empty', '-qm', str(i))
        r.setup('tag', 'v'+str(i))
    r.setup('push', '-q', '--tags', '../peer/.git', 'main')
    with backend(r) as url:
        for version, flag, first, second in [('0', '--shallow-exclude', 'v2', 'v1'),
                                              ('2', '--shallow-since', '1800000003 +0000', '1800000002 +0000')]:
            dst = '../shallow'+version
            protocol = 'protocol.version='+version
            yield step('-c', protocol, 'clone', '-q', flag, first, url, dst)
            assert r.setup('-C', dst, 'rev-list', '--count', 'HEAD') == b'1\n'
            yield step('-C', dst, '-c', protocol, 'fetch', '-q', flag+'='+second, 'origin')
            assert r.setup('-C', dst, 'rev-list', '--count', 'HEAD') == b'2\n'


def metadata(r):
    peer(r)
    r.setup('-C', '../peer/.git', 'config', 'transfer.advertiseObjectInfo', 'true')
    oid = r.setup('-C', '../peer/.git', 'hash-object', '-w', '--stdin', data=b'only on server').strip()
    with backend(r) as url:
        r.setup('remote', 'add', 'metadata', url)
        query = b'remote-object-info metadata ' + oid + b' ' + b'0' * len(oid)
        yield step('cat-file', '--batch-command', data=query + b'\ninfo ' + oid + b'\n')


def reports(r):
    peer(r)
    with backend(r) as url:
        r.omit_report = True
        yield step('push', '--porcelain', url, 'HEAD:refs/tags/unreported')
        assert not r.setup('-C', '../peer/.git', 'tag', '-l', 'unreported')
        r.auth = 'all'
        private = url.replace('http://', 'http://user:pass@')
        yield step('fetch', '-q', private, 'main:refs/remotes/test/main')
        log = r.setup('reflog', 'show', 'refs/remotes/test/main')
        assert b'user:pass' not in log and b'127.0.0.1' in log


def ready(r):
    peer(r)
    with backend(r) as url:
        yield step('clone', '-q', url, '../copy')
        before = r.setup('-C', '../copy', 'rev-parse', 'origin/main')
        r.setup('commit', '--allow-empty', '-qm', 'second')
        r.setup('push', '-q', '../peer/.git', 'main')
        r.write('../copy/.git/FETCH_HEAD', b'')
        r.break_ready = True
        yield step('-C', '../copy', '-c', 'protocol.version=2', 'fetch', 'origin')
        assert getattr(r, 'broke_ready', False), 'skipped final acknowledgment round'
        assert r.setup('-C', '../copy', 'rev-parse', 'origin/main') == before


def bad_refs(r):
    peer(r)
    r.setup('-C', '../peer/.git', 'branch', 'other')
    r.bad_head = True
    with backend(r) as url:
        yield step('clone', '-q', url, '../copy')
        assert r.setup('-C', '../copy', 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert b'oth' not in r.setup('-C', '../copy', 'branch', '-r')


cases = {'http.smart': smart, 'http.small-stack': small_stack, 'http.login': login, 'http.cookies': cookies, 'http.shallow': shallow, 'http.revisions': revisions,
         'http.cache-filter': lambda r: filtered_reference(r, '2'),
         'http.cache-filter-legacy': lambda r: filtered_reference(r, '0'),
         'http.cache-filter-keep': lambda r: filtered_reference(r, '0', 1),
         'http.cache-filter-zero': lambda r: filtered_reference(r, '0', 0),
         'http.cache-filter-threshold': lambda r: filtered_reference(r, '0', 2),
         'http.boundaries': lambda r: combined_boundaries(r, '2'),
         'http.boundaries-legacy': lambda r: combined_boundaries(r, '0'),
         'http.progress': lambda r: progress(r, '2'),
         'http.progress-legacy': lambda r: progress(r, '0'),
         'http.archive-zip': lambda r: archive(r, 'zip'),
         'http.archive-redirect': lambda r: archive(r, 'redirect'),
         'http.archive-error': lambda r: archive(r, 'error'),
         'http.optional-tag': optional_tag,
         'http.checkout-tree': checkout_tree,
         'http.tagged-blob': tagged_blob,
         'http.tagged-bare': lambda r: tagged_blob(r, '--bare'),
         'http.tagged-no-checkout': lambda r: tagged_blob(r, '--no-checkout'),
         'http.filtered-delta': filtered_delta,
         'http.reports': reports, 'http.bad-refs': bad_refs, 'http.metadata': metadata, 'http.ready': ready,
         'http.redirected': redirected, 'http.bundles': bundles, 'http.direct': direct, 'http.bearer': bearer, 'http.advertised': advertised_bundle, 'http.get': get_resource}
