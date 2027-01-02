"""Loopback smart HTTP pairs. Keep CGI, connection and helper costs visible."""
import argparse
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess as sp
import tempfile
import threading
import time
from urllib.parse import urlsplit

import bench
import cases
from loopback_http import ThreadingHTTPServer


class Backend(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path not in ('/info/refs', '/git-upload-pack', '/git-receive-pack'):
            return self.send_error(404)
        if self.headers.get('Transfer-Encoding') == 'chunked':
            data = bytearray()
            while True:
                n = int(self.rfile.readline(80).split(b';')[0], 16)
                data.extend(self.rfile.read(n))
                assert self.rfile.read(2) == b'\r\n'
                if not n:
                    break
        else:
            data = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        env = dict(os.environ, GIT_HTTP_EXPORT_ALL='1', REMOTE_USER='bench',
                   PATH_TRANSLATED=str(self.server.repo)+url.path, REMOTE_ADDR='127.0.0.1',
                   QUERY_STRING=url.query, REQUEST_METHOD=self.command,
                   CONTENT_TYPE=self.headers.get('Content-Type', ''), CONTENT_LENGTH=str(len(data)))
        for name in ('Git-Protocol', 'Content-Encoding'):
            if name in self.headers:
                env['HTTP_'+name.upper().replace('-', '_')] = self.headers[name]
        start = time.monotonic_ns()
        raw = sp.check_output([bench.A, 'http-backend'], input=data, env=env, timeout=90)
        elapsed = time.monotonic_ns() - start
        head, body = raw.split(b'\r\n\r\n', 1)
        headers = dict(line.split(': ', 1) for line in head.decode().split('\r\n'))
        self.server.events.append(dict(port=self.client_address[1], path=url.path, sent=len(data),
                                       received=len(body), backend_ns=elapsed, start=start))
        self.send_response(int(headers.get('Status', '200').split()[0]))
        self.send_header('Content-Type', headers.get('Content-Type', 'text/plain'))
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_POST = do_GET


def trace_start(path):
    # Separate sample: exec to first TCP connect in the actual helper process.
    start = None
    for line in path.read_text().splitlines():
        match = re.match(r'(\d+)\s+(\d+\.\d+)\s+(execve|connect)\((.*)', line)
        if not match:
            continue
        _, timestamp, call, args = match.groups()
        if call == 'execve' and re.search(r'/(?:git-remote-http|fori-http)"', args) and '= 0' in args:
            start = float(timestamp)
        # The async connector can run on a worker thread of the helper.
        if call == 'connect' and 'AF_INET,' in args and start is not None:
            return round((float(timestamp) - start) * 1e6)
    raise ValueError('missing HTTP helper startup in strace')


def profile(args, server, label, peer, reset, command, verify):
    url = f'http://127.0.0.1:{server.server_port}'
    samples = []
    helpers = {}
    server.repo = peer
    for i in range(-1, args.pairs):
        pair = {}
        arms = [('git', bench.A), ('fori', args.b)]
        for name, binary in (arms if i % 2 == 0 else reversed(arms)):
            reset()
            argv = [binary, '-c', 'protocol.version=2', *command(url)]
            if i < 0 and not args.smoke:
                path = args.out / f'{label}-{name}.trace'
                argv = ['strace', '-f', '-ttt', '-s', '256', '-e', 'execve,connect', '-o', path, *argv]
            server.events = []
            start = time.monotonic_ns()
            trace = i < 0 and not args.smoke and name == 'fori'
            sp.run(argv, check=True, timeout=150, stdout=sp.DEVNULL,
                   env=dict(os.environ, FORI_TRACE_RECEIVE='1') if trace else None)
            end = time.monotonic_ns()
            events = server.events
            # None of these fixtures needs a second connection or an auth probe.
            turns = {'fetch-none': 2, 'fetch-little': 3, 'push-one': 2}.get(label)
            if turns is not None and (len(events) != turns or len({e['port'] for e in events}) != 1):
                raise ValueError(f'{label} {name}: expected {turns} requests on one connection: {events}')
            verify(i < 0)
            if i < 0:
                if not args.smoke:
                    helpers[name] = trace_start(path)
                continue
            pair[name] = dict(ns=end-start, first_request_ns=events[0]['start']-start,
                              connections=len({e['port'] for e in events}), trips=len(events),
                              backend_ns=sum(e['backend_ns'] for e in events), events=events)
        if pair:
            samples.append(pair)
    if args.smoke:
        print(label, 'both clients verified')
        return
    ratio = statistics.geometric_mean(s['git']['ns']/s['fori']['ns'] for s in samples)
    result = dict(label=label, helper_exec_to_connect_us=helpers, samples=samples, ratio=ratio)
    (args.out / (label+'.json')).write_text(json.dumps(result))
    print(f'{label}: Git/fori {ratio:.3f}x, helper exec→connect μs {helpers}')
    for name, _ in arms:
        def median(key):
            return statistics.median(s[name][key] for s in samples)
        print(f'  {name}: {median("ns")/1e6:.3f} ms; CGI {median("backend_ns")/1e6:.3f} ms; '
              f'first request {median("first_request_ns")/1e6:.3f} ms; '
              f'connections {median("connections")}, round trips {median("trips")}')


def workloads(args, root, server):
    git = bench.git
    for size in ('small', 'go'):
        repo = bench.fixture(size, root, args.cache)
        lengths = ('uptodate', 'one', '200') if size == 'small' else ('uptodate',)
        for length in lengths:
            os.chdir(repo)
            case = root / (size+'-'+length)
            reset = cases.push_fixture(git, 'push-'+length, case, [])
            peer = case / 'receiver'
            client = Path.cwd()
            tip = git('rev-parse', 'HEAD')
            if length == 'uptodate':
                checkout = case / 'checkout'

                def clean():
                    if checkout.exists():
                        shutil.rmtree(checkout)

                def verify_clone(full):
                    assert git('-C', checkout, 'rev-parse', 'HEAD') == tip
                    if full:
                        git('-C', checkout, 'diff-index', '--exit-code', 'HEAD')
                        git('-C', checkout, 'fsck', '--strict')

                profile(args, server, 'clone-'+size, peer, clean,
                        lambda url: ['clone', '-q', url, checkout], verify_clone)
                clean()
                if size == 'go':
                    continue

            def verify_push(full):
                assert git('-C', peer, 'rev-parse', 'main') == tip
                if full:
                    git('-C', peer, 'fsck', '--strict')

            if length != 'uptodate':
                profile(args, server, 'push-'+length, peer, reset,
                        lambda url: ['push', '-q', url, 'HEAD:refs/heads/main'], verify_push)
            git('config', 'http.uploadpack', 'true')

            def verify_fetch(full):
                assert git('-C', peer, 'rev-parse', 'FETCH_HEAD') == tip
                assert git('-C', peer, 'rev-parse', 'refs/remotes/origin/main') == tip
                if full:
                    git('-C', peer, 'fsck', '--strict')

            def reset_fetch():
                reset()
                git('-C', peer, 'update-ref', 'refs/remotes/origin/main', 'main')

            volume = {'uptodate': 'none', 'one': 'little', '200': 'much'}[length]
            profile(args, server, 'fetch-'+volume, client / '.git', reset_fetch,
                    lambda url: ['-C', peer, 'fetch', '-q', url, 'main:refs/remotes/origin/main'], verify_fetch)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--a', type=Path, required=True)
    parser.add_argument('--b', type=Path, required=True)
    parser.add_argument('--out', type=Path, default=Path('profiles'))
    parser.add_argument('--pairs', type=int, default=20)
    parser.add_argument('--smoke', action='store_true')
    args = parser.parse_args()
    bench.A = args.a.resolve()
    args.b = args.b.resolve()
    args.cache = Path.home() / '.cache/fori-packs'
    args.out = args.out.resolve()
    if args.smoke:
        args.pairs = 0
        bench.TINY = True
    else:
        args.out.mkdir(exist_ok=True, parents=True)
    start = Path.cwd()
    with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(('127.0.0.1', 0), Backend) as server:
        root = Path(directory).resolve()
        bench.environment(root)
        os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1', GIT_TERMINAL_PROMPT='0')
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            workloads(args, root, server)
        finally:
            server.shutdown()
            os.chdir(start)


if __name__ == '__main__':
    main()
