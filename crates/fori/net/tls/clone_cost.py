"""CI-only paired HTTPS clone costs. The backend buffers its response before sending."""
import filecmp
import json
import os
from pathlib import Path
import resource
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import time

base = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(base / 'bench'), str(base / 'tests/compat')]
from http_profile import Backend, ThreadingHTTPServer, bench
from https import certificates


class Timed(Backend):
    def do_GET(self):
        super().do_GET()
        self.server.events[-1]['end'] = time.monotonic_ns()

    do_POST = do_GET


def sample(server, binary, dest):
    server.events = []
    url = f'https://127.0.0.1:{server.server_port}'
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    start = time.monotonic_ns()
    with subprocess.Popen([binary, '-c', 'protocol.version=2', 'clone', '-q', url, dest]) as child:
        _, status, cpu = os.wait4(child.pid, 0)
        end = time.monotonic_ns()
        child.returncode = os.waitstatus_to_exitcode(status)
        assert child.returncode == 0, child.returncode
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    events = server.events
    assert events and all('end' in e for e in events)
    backend = sum(e['backend_ns'] for e in events)
    send = sum(e['end'] - e['start'] for e in events) - backend
    return dict(wall_s=(end-start)/1e9, user_s=cpu.ru_utime, sys_s=cpu.ru_stime,
                backend_cpu_s=after.ru_utime+after.ru_stime-before.ru_utime-before.ru_stime-cpu.ru_utime-cpu.ru_stime,
                backend_wall_s=backend/1e9, tls_send_wall_s=send/1e9, tail_s=(end-events[-1]['end'])/1e9,
                requests=len(events), connections=len({e['port'] for e in events}),
                response_bytes=sum(e['received'] for e in events))


def run(root, cli, size, pairs):
    bench.A = Path(os.environ['FORI_GIT']).resolve()
    bench.environment(root)
    certificates(root)
    os.environ.update(GIT_SSL_CAINFO=str(root/'ca.pem'), NO_PROXY='*', no_proxy='*', GIT_TERMINAL_PROMPT='0')
    peer = root / 'peer'
    bench.git('init', '-q', '-b', 'main', peer)
    with (peer / 'payload').open('wb') as payload:
        for _ in range(size):
            payload.write(os.urandom(1_000_000))
    bench.git('-C', peer, 'add', 'payload')
    bench.git('-C', peer, 'commit', '-qm', 'payload')
    bench.git('-C', peer, 'repack', '-ad')
    oid = bench.git('-C', peer, 'rev-parse', 'HEAD')
    with ThreadingHTTPServer(('127.0.0.1', 0), Timed) as server:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(root/'valid.pem', root/'valid.key')
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.repo = peer / '.git'
        threading.Thread(target=server.serve_forever, daemon=True).start()
        dest = root / 'copy'
        try:
            for i in range(pairs):
                arms = [('git', bench.A), ('fori', cli)]
                for name, binary in (arms if i % 2 == 0 else reversed(arms)):
                    row = sample(server, binary, dest)
                    assert bench.git('-C', dest, 'rev-parse', 'HEAD') == oid
                    assert filecmp.cmp(peer/'payload', dest/'payload', shallow=False)
                    print(json.dumps(dict(pair=i+1, client=name, **row)), flush=True)
                    shutil.rmtree(dest)
        finally:
            server.shutdown()


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        run(Path(tmp), Path(sys.argv[1]).resolve(), 200, 5)
