"""Compare standalone smart HTTP helper framing against a disposable loopback peer."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import select
import subprocess as sp
import sys
import tempfile
import threading


def pkt(data):
    return b'%04x' % (len(data)+4) + data


class Peer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, kind, data):
        self.send_response(200)
        self.send_header('Content-Type', 'application/x-git-'+self.server.service+'-'+kind)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        assert self.path == '/repo/info/refs?service=git-upload-pack'
        self.server.service = 'upload-pack'
        self.respond('advertisement', self.server.advert)

    def do_POST(self):
        assert self.path in ('/repo/git-upload-pack', '/repo/git-upload-archive')
        self.server.service = self.path.split('git-')[-1]
        body = self.rfile.read(int(self.headers['Content-Length']))
        self.server.seen.append(body)
        self.respond('result', self.server.replies[len(self.server.seen)-1])


def check(root, tool, peer):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
    sp.run([git, 'init', '-qb', 'main'], cwd=root, env=env, check=True)
    url = 'http://127.0.0.1:%d/repo' % peer.server_port
    adv = (pkt(b'version 2\n') + pkt(b'ls-refs\n') + pkt(b'fetch=shallow sideband-all\n')
           + pkt(b'server-option\n') + b'0000')
    pack = sp.check_output([git, 'pack-objects', '--stdout'], input=b'', cwd=root, env=env)
    assert pack.startswith(b'PACK')
    listing = pkt(b'command=ls-refs\n') + pkt(b'server-option=fixture-option') + b'0001' + pkt(b'peel\n') + b'0000'
    refs = pkt(b'1'*40+b' refs/heads/main\n') + b'0000'
    fetch = pkt(b'command=fetch') + b'0001'
    want = pkt(b'want '+b'1'*40+b'\n')
    done = want + pkt(b'done\n') + b'0000'
    banded = fetch + pkt(b'sideband-all')
    negotiate = banded + want + pkt(b'have '+b'2'*40+b'\n') + b'0000'
    nak = pkt(b'\x01acknowledgments\n') + pkt(b'\x01NAK\n') + b'0000'
    ready = pkt(b'\x01acknowledgments\n') + pkt(b'\x01ACK '+b'2'*40+b'\n') + pkt(b'\x01ready\n') + b'0001'
    head = pkt(b'\x01packfile\n')
    stream = (pkt(b'\x01P') + pkt(b'\x02fixture-progress\n') + pkt(b'\x01'+pack[1:]) + b'0000')
    archive = pkt(b'argument HEAD') + b'0000'
    ack = pkt(b'ACK\n') + b'0000'

    def run(client, name, rounds, bad=False):
        peer.advert = adv
        peer.seen = []
        peer.replies = [answer for _, answer in rounds]
        is_archive = name.startswith('archive')
        service = b'git-upload-archive' if is_archive else b'git-upload-pack'
        intro = b'\n'+(b'' if is_archive else adv)
        trace = root/(name+'.trace')
        settings = dict(env, GIT_TRACE_PACKET=str(trace)) if client != git else env
        with sp.Popen([client, '-c', 'protocol.version=2', 'remote-http', 'origin', url],
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, cwd=root, env=settings) as proc:
            try:
                # Wait for the helper to switch from line input to the packet stream.
                proc.stdin.write(b'stateless-connect '+service+b'\n')
                proc.stdin.flush()
                received = bytearray()
                while len(received) < len(intro):
                    assert select.select([proc.stdout], [], [], 10)[0], name
                    chunk = os.read(proc.stdout.fileno(), len(intro)-len(received))
                    assert chunk, name
                    received.extend(chunk)
                assert received == intro, name
                output, err = proc.communicate(b''.join(req for req, _ in rounds), timeout=15)
            finally:
                if proc.poll() is None:
                    proc.kill()
        assert peer.seen == [req for req, _ in rounds], (name, peer.seen, err[:120])
        if bad:
            assert proc.returncode != 0 and not output.endswith(b'0002'), (name, proc.returncode, output[-24:])
        else:
            expected = b''.join(body+b'0002' for _, body in rounds)
            assert proc.returncode == 0 and output == expected, (name, proc.returncode, output[:100], err[:120])
        if client != git:
            packets = trace.read_bytes()
            assert b'version 2' in packets, (name, packets[:80])
            for private in (b'fixture-option', b'fixture-progress', b'fixture-fatal', b'fixture-uri', b'\\1P'):
                assert private not in packets and private not in err, (name, private)
        return output

    for name, rounds in [
        ('list', [(listing, refs)]),
        ('plain', [(fetch+done, pkt(b'packfile\n')+stream)]),
        ('banded', [(banded+done, pkt(b'\x02')+head+stream)]),
        ('rounds', [(listing, refs), (negotiate, nak), (negotiate, ready+head+stream)]),
        ('repeat', [(banded+done, head+stream), (listing, refs)]),
        ('archive', [(archive, ack+stream)]),
    ]:
        assert run(git, name, rounds) == run(tool, name, rounds)
        print(name, 'paired', flush=True)
    if tool == git:
        return
    for name, body in [('cut', head+stream[:-1]), ('early-end', head+b'0002'),
                       ('trailing', head+stream+b'0000'), ('bad-band', head+pkt(b'\x04fixture-fatal')+b'0000'),
                       ('delimiter', head+b'0001'+stream), ('archive-bad', ack+pkt(b'\x04bad')+b'0000'),
                       ('archive-cut', ack+stream[:-1]), ('archive-extra', ack+stream+b'0000')]:
        run(tool, name, [(archive if name.startswith('archive') else banded+done, body)], bad=True)
        print(name, 'refused without response-end', flush=True)
    uri = pkt(b'\x01packfile-uris\n') + pkt(b'\x01'+b'1'*40+b' https://example.invalid/fixture-uri\n')
    run(tool, 'uri', [(banded+done, uri+b'0001'+head+stream)])
    run(tool, 'fatal', [(banded+done, head+pkt(b'\x03fixture-fatal')+b'0000')])
    run(tool, 'early', [(banded+done, pkt(b'ERR fixture-fatal\n')+b'0000')])
    run(tool, 'retry', [(listing, refs), (banded+done, head+stream)])
    print('opaque URI and error packets forwarded without tracing; clean retry')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(('127.0.0.1', 0), Peer) as peer:
        thread = threading.Thread(target=peer.serve_forever)
        thread.start()
        try:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), peer)
        finally:
            peer.shutdown()
            thread.join()
