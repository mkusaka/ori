"""Use the installed upstream server, never upstream as a client substitute."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import subprocess
import threading
from urllib.parse import urlsplit

from . import seed, step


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
        prefix, _, suffix = url.path.partition('/peer.git/')
        r = self.server.roots.get(prefix)
        if not r or suffix not in ('info/refs', 'git-upload-pack', 'git-receive-pack'):
            return self.send_error(404)
        data = self.payload()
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
        self.send_response(int(headers.get('Status', '200').split()[0]))
        self.send_header('Content-Type', headers.get('Content-Type', 'text/plain'))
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
        server = _local.server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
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


def smart(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    template = r.write('../templates/description', b'http test\n').parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    r.setup('clone', '-q', '--bare', '.', '../peer/.git')
    r.setup('-C', '../peer/.git', 'config', '--remove-section', 'remote.origin')
    r.setup('-C', '../peer/.git', 'config', 'http.receivepack', 'true')
    with backend(r) as url:
        for version in ('0', '1', '2'):
            yield step('-c', 'protocol.version='+version, 'ls-remote', '--symref', url)
        yield step('clone', '-q', url, '../copy')
        assert r.setup('-C', '../copy', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        r.write('a', b'second\n')
        r.setup('commit', '-qam', 'next')
        yield step('push', '-q', url, 'main')
        yield step('-C', '../copy', 'fetch', '-q', 'origin')
        assert r.setup('-C', '../copy', 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')


cases = {'http.smart': smart}
