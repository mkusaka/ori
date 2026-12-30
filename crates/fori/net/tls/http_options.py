"""Compare remote-http option replies and POST diagnostics with the actual wire encoding."""
import gzip
from http.server import HTTPServer
import os
from pathlib import Path
import select
import subprocess as sp
import sys
import tempfile
import threading

from stateless_http import Peer, pkt


class Upload(Peer):
    def do_POST(self):
        service = self.path.removeprefix('/repo/')
        assert service in ('git-upload-pack', 'git-upload-archive')
        if self.headers.get('Transfer-Encoding') == 'chunked':
            body = bytearray()
            while True:
                size = int(self.rfile.readline(100), 16)
                body.extend(self.rfile.read(size))
                assert self.rfile.read(2) == b'\r\n'
                if not size:
                    break
            detail = 'chunked'
        else:
            encoded = self.rfile.read(int(self.headers['Content-Length']))
            if self.headers.get('Content-Encoding') == 'gzip':
                body = gzip.decompress(encoded)
                detail = f'gzip {len(body)} to {len(encoded)} bytes'
            else:
                body = encoded
                detail = f'{len(body)} bytes'
        self.server.service = service.removeprefix('git-')
        self.server.posts.append((service, bytes(body), detail))
        self.respond('result', b'' if body == b'0000' else self.server.answer)


def check(root, tool, peer):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
    sp.run([git, 'init', '-qb', 'main'], cwd=root, env=env, check=True)
    url = f'http://127.0.0.1:{peer.server_port}/repo'
    peer.advert = pkt(b'version 2\n')+pkt(b'ls-refs\n')+pkt(b'server-option\n')+b'0000'
    peer.discoveries = 0
    peer.posts = []
    for name, values in [('progress', [None, 'true', 'false', '', '0', 'yes', 'True', 'false extra']),
                         ('verbosity', [None, '', '0', '1', '2', '-1', '+3', ' 2', '02', '2 ', '2x', 'false']),
                         ('unknown', ['true'])]:
        for value in values:
            line = 'option '+name+('' if value is None else ' '+value)
            replies = []
            for client in (git, tool):
                result = sp.run([client, 'remote-http', 'origin', url], cwd=root, env=env, capture_output=True,
                                input=line.encode()+b'\noption object-format true\n\n', timeout=10, check=True)
                assert not result.stderr and result.stdout.endswith(b'ok\n'), line
                replies.append(result.stdout)
            assert replies[0] == replies[1], (line, replies)
            assert not peer.discoveries and not peer.posts
            print(repr(line), replies[0].splitlines()[0], 'paired', flush=True)

    def request(size):
        start = pkt(b'command=ls-refs')
        option = b'server-option=fixture-private'
        body = start+pkt(option.ljust(size-len(start)-12, b'x'))+b'00010000'
        assert len(body) == size
        return body

    def run(client, label, options, verbose, sizes, archive=False, small=False):
        service = 'git-upload-archive' if archive else 'git-upload-pack'
        peer.discoveries = 0
        peer.posts = []
        if archive:
            requests = [pkt(b'argument HEAD')+b'0000']
            peer.answer = pkt(b'ACK\n')+b'0000'+pkt(b'\x01fixture-private')+b'0000'
        elif label.startswith('progress-'):
            fetch = pkt(b'command=fetch')+b'0001'
            if label.endswith('off'):
                fetch += pkt(b'no-progress')
            requests = [fetch+pkt(b'want '+b'1'*40+b'\n')+pkt(b'done\n')+b'0000']
            peer.answer = pkt(b'packfile\n')+pkt(b'\x02fixture-private\n')+pkt(b'\x01PACK')+b'0000'
        else:
            requests = [request(size) for size in sizes]
            peer.answer = pkt(b'1'*40+b' refs/heads/main\n')+b'0000'
        config = ['-c', 'http.postBuffer=65536'] if small else []
        command = [client, '-c', 'protocol.version=2', *config, 'remote-http', 'origin', url]
        lines = b''.join(line+b'\n' for line, _ in options)+b'stateless-connect '+service.encode()+b'\n'
        intro = b''.join(reply+b'\n' for _, reply in options)+b'\n'+(b'' if archive else peer.advert)
        with sp.Popen(command, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, cwd=root, env=env) as proc:
            try:
                proc.stdin.write(lines)
                proc.stdin.flush()
                received = bytearray()
                while len(received) < len(intro):
                    assert select.select([proc.stdout], [], [], 10)[0], label
                    part = os.read(proc.stdout.fileno(), len(intro)-len(received))
                    assert part, label
                    received.extend(part)
                assert received == intro, (label, received)
                out, err = proc.communicate(b''.join(requests), timeout=15)
            finally:
                if proc.poll() is None:
                    proc.kill()
        assert proc.returncode == 0 and out == (peer.answer+b'0002')*len(requests), (label, proc.returncode, err[:120])
        assert peer.discoveries == 1 and all(path == service for path, _, _ in peer.posts)
        actual = [(body, detail) for _, body, detail in peer.posts if body != b'0000']
        assert [body for body, _ in actual] == requests, label
        if small:
            assert [body for _, body, _ in peer.posts[::2]] == [b'0000']*len(requests)
        assert len(peer.posts) == len(requests)*(2 if small else 1), (label, len(peer.posts))
        expected = b''
        for body, detail in actual:
            mode = 'chunked' if small else 'gzip' if len(body) > 1024 else str(len(body))
            assert detail.startswith(mode), (label, detail)
            if verbose:
                expected += f'POST {service} ({detail})\n'.encode()
        assert err == expected, (label, err[:140], expected)
        return out

    high = (b'option verbosity 2', b'ok')
    low = (b'option verbosity 0', b'ok')
    listing = (b'list', b'')
    progress = (b'option progress false', b'ok')
    bad = (b'option verbosity 2x', b'error invalid value')
    for label, options, verbose, sizes in [
        ('before', [high, progress], True, [96]),
        ('after', [listing, high], True, [96, 128]),
        ('disable', [high, listing, low], False, [96, 1025]),
        ('enable', [low, listing, high, bad], True, [1024, 1025, 2048]),
        ('negative', [(b'option verbosity -1', b'ok')], False, [96]),
        ('progress-off', [progress, high], True, []),
        ('progress-on', [listing, (b'option progress true', b'ok')], False, []),
        ('archive', [listing, high, progress], True, []),
        ('chunked', [listing, high], True, [96, 128]),
    ]:
        args = label, options, verbose, sizes, label == 'archive', label == 'chunked'
        assert run(git, *args) == run(tool, *args)
        print(label, 'paired', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(('127.0.0.1', 0), Upload) as peer:
        threading.Thread(target=peer.serve_forever, daemon=True).start()
        try:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), peer)
        finally:
            peer.shutdown()
