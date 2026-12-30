"""Offline smart HTTP failure contracts. Replay only a disposable loopback fixture."""
import argparse
import gzip
from http.server import BaseHTTPRequestHandler
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
from urllib.parse import urlsplit
import zlib

from run import Repo
from scenarios import seed
from scenarios.smart_http import LoopbackServer


def wire(body, media, extra=b'', delta=0):
    return (b'HTTP/1.1 200 OK\r\nContent-Type: '+media+b'\r\n'+extra+
            b'Content-Length: '+str(len(body)+delta).encode()+b'\r\nConnection: close\r\n\r\n'+body)


class Peer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        try:
            self.respond()
        except (ConnectionResetError, BrokenPipeError):
            pass

    do_POST = do_GET

    def respond(self):
        s = self.server
        case = s.case
        size = int(self.headers.get('Content-Length', '0'))
        data = self.rfile.read(size)
        # A connection reset may cause one retry of the idempotent GET.
        step = 0 if self.command == 'GET' else case['requests']
        case['requests'] += 1
        if case['name'] == 'record':
            url = urlsplit(self.path)
            env = dict(s.repo.env, PATH_TRANSLATED=str(s.remote)+url.path,
                       GIT_HTTP_EXPORT_ALL='1', REQUEST_METHOD=self.command,
                       HTTP_GIT_PROTOCOL=self.headers.get('Git-Protocol', ''),
                       QUERY_STRING=url.query, CONTENT_LENGTH=str(size),
                       CONTENT_TYPE=self.headers.get('Content-Type', ''),
                       REMOTE_ADDR='127.0.0.1')
            response = subprocess.check_output([s.repo.git, 'http-backend'], input=data,
                                               cwd=s.repo.cwd, env=env, timeout=10)
            headers, body = response.split(b'\r\n\r\n', 1)
            media = dict(line.split(b': ', 1) for line in headers.split(b'\r\n'))[b'Content-Type']
            s.replies.append((body, media))
        if case['name'] == 'redirect':
            self.wfile.write(b'HTTP/1.1 302 Found\r\nLocation: '+self.path.encode()+
                             b'\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
            return
        body, media = s.replies[step]
        raw = wire(body, media)
        if step != case['step']:
            self.wfile.write(raw)
            return
        mode = case['name']
        if mode == 'cut':
            raw = raw[:case['cut']]
        elif mode == 'endless-header':
            self.wfile.write(b'HTTP/1.1 200 OK\r\nX-Value: ')
            for _ in range(512):
                self.wfile.write(b'x'*4096)
            return
        elif mode == 'many-headers':
            raw = wire(body, media, b'X-Count: x\r\n'*1000)
        elif mode == 'short-length':
            raw = wire(body, media, delta=-1)
        elif mode == 'long-length':
            raw = wire(body, media, delta=1)
        elif mode == 'conflicting-length':
            raw = wire(body, media, b'Content-Length: 7\r\n')
        elif mode == 'truncated-gzip':
            raw = wire(gzip.compress(body)[:-1], media, b'Content-Encoding: gzip\r\n')
        elif mode == 'expanded-gzip':
            raw = wire(s.compressed, media, b'Content-Encoding: gzip\r\n')
        elif mode in ('slow-headers', 'slow-body'):
            prefix, rest = raw.split(b'\r\n\r\n', 1) if mode == 'slow-body' else (b'', raw)
            if prefix:
                self.wfile.write(prefix+b'\r\n\r\n')
            for byte in rest[:16]:
                self.wfile.write(bytes([byte]))
                if case['done'].wait(0.2):
                    break
            return
        self.wfile.write(raw)


def snapshot(root):
    # Include packed refs, logs, reftable, FETCH_HEAD and any leftover locks.
    return {str(p.relative_to(root)): p.read_bytes() for p in root.rglob('*')
            if p.is_file() and 'objects' not in p.relative_to(root).parts}


def check(repo, server, client, exhaustive):
    seed(repo)
    repo.setup('clone', '-q', '.', '../remote')
    repo.setup('-C', '../remote', 'commit', '--allow-empty', '-qm', 'next')
    server.remote = repo.base / 'remote/.git'
    repo.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    repo.write('.git/FETCH_HEAD', b'previous fetch\n')
    server.repo = repo
    server.replies = []
    # Valid capability lines put the limit on decoded bytes, not on an
    # incorrect pkt-line prefix. Never construct the expanded body in RAM.
    compressor = zlib.compressobj(wbits=31)
    line = b'fff0x='+b'a'*65513+b'\n'
    assert len(line) == 65520
    server.compressed = (compressor.compress(b'000eversion 2\n')+
                         b''.join(compressor.compress(line) for _ in range(1025))+compressor.flush())
    url = f'http://127.0.0.1:{server.server_port}'
    args = [client, '-c', 'protocol.version=2', '-c', 'http.lowSpeedLimit=128',
            '-c', 'http.lowSpeedTime=1', 'fetch', '-q', '--no-tags', url,
            'main:refs/remotes/origin/main']
    original = repo.base / 'original'
    shutil.copytree(repo.cwd, original)
    before = snapshot(repo.cwd / '.git')
    errors = {}

    def run(name, step=-1, cut=None, append=False):
        server.case = case = dict(name=name, step=step, cut=cut, requests=0, done=threading.Event())
        try:
            cmd = [*args, '--append'] if append else args
            result = subprocess.run(cmd, cwd=repo.cwd, env=repo.env, capture_output=True, timeout=8)
        finally:
            case['done'].set()
        if name in ('record', 'replay'):
            assert not result.returncode, result.stderr
            assert repo.setup('rev-parse', 'origin/main') == repo.setup('-C', '../remote', 'rev-parse', 'HEAD')
            shutil.rmtree(repo.cwd)
            shutil.copytree(original, repo.cwd)
            return
        detail = (name, step, cut, result.returncode, result.stderr[:250])
        assert 0 < result.returncode <= 128, detail
        assert not result.stdout and 0 < len(result.stderr) < 8192, detail
        if name == 'expanded-gzip':
            assert b'HTTP metadata too large' in result.stderr, detail
        if name.startswith('slow-'):
            assert b'timed out' in result.stderr, detail
        assert b'panicked' not in result.stderr and b'fatal:' in result.stderr, detail
        assert step < case['requests'] <= 22, detail
        if name in ('many-headers', 'conflicting-length', 'endless-header'):
            assert case['requests'] == step+1, detail
        after = snapshot(repo.cwd / '.git')
        # Git truncates the report on a wire failure, not on preflight or
        # --append. No failure may write a new tip, log entry or lock.
        if not append and after.get('FETCH_HEAD') == b'':
            repo.write('.git/FETCH_HEAD', before['FETCH_HEAD'])
            after['FETCH_HEAD'] = before['FETCH_HEAD']
        changed = [k for k in after.keys() | before.keys() if after.get(k) != before.get(k)]
        assert not changed, (detail, changed)
        message = next((line for line in result.stderr.splitlines() if b'Broken pipe' not in line), b'')
        assert message, detail
        errors.setdefault(name, message[:140].decode(errors='replace'))

    run('record')
    assert len(server.replies) >= 3
    run('replay')
    run('redirect')
    run('redirect', append=True)
    run('long-length', len(server.replies)-1, append=True)
    run('expanded-gzip', 0)
    run('slow-headers', 0)
    run('slow-body', len(server.replies)-1)
    count = 0
    for step, (body, media) in enumerate(server.replies):
        for mode in ('endless-header', 'many-headers', 'short-length', 'long-length',
                     'conflicting-length', 'truncated-gzip'):
            run(mode, step)
        raw = wire(body, media)
        start = len(raw) - len(body)
        cuts = range(len(raw)) if exhaustive else sorted({0, 1, start-1, start, start+1, len(raw)-1})
        for cut in cuts:
            run('cut', step, cut)
            count += 1
    run('replay')
    repo.setup('fsck', '--strict')
    print('responses:', len(server.replies), 'cuts:', count, 'refs, logs and --append FETCH_HEAD unchanged; fsck OK')
    for name, error in errors.items():
        print(name, error)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--kind', default='sha1-files')
    parser.add_argument('--every-byte', action='store_true')
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp, LoopbackServer(('127.0.0.1', 0), Peer) as server:
        repo = Repo(Path(tmp), options.upstream.resolve(), options.kind)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            check(repo, server, options.fori.resolve(), options.every_byte)
        finally:
            server.shutdown()
