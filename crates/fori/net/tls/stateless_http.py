"""Compare standalone smart HTTP helper framing against a disposable loopback peer."""
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import select
import subprocess as sp
import sys
import tempfile
import threading

from loopback import HTTPServer


def pkt(data):
    return b'%04x' % (len(data)+4) + data


class Peer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, kind, data):
        self.send_response(200)
        self.send_header('Content-Type', 'application/x-git-'+self.server.service+'-'+kind)
        if kind == 'advertisement' and getattr(self.server, 'redirects', 0):
            self.send_header('Set-Cookie', 'route=fixture; Path=/repo')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == '/alias/info/refs?service=git-upload-pack':
            self.server.redirects += 1
            self.send_response(301)
            self.send_header('Location', '/repo/info/refs?service=git-upload-pack')
            self.end_headers()
            return
        assert self.path == '/repo/info/refs?service=git-upload-pack'
        self.server.service = 'upload-pack'
        self.server.discoveries += 1
        self.server.protocol = self.headers.get('Git-Protocol')
        self.respond('advertisement', self.server.advert)

    def do_POST(self):
        assert self.path in ('/repo/git-upload-pack', '/repo/git-upload-archive')
        self.server.service = self.path.split('git-')[-1]
        if self.server.redirects:
            assert self.headers.get('Cookie') == 'route=fixture'
        self.server.posts.append((self.path, self.headers.get('Content-Type'), self.headers.get('Accept')))
        body = self.rfile.read(int(self.headers['Content-Length']))
        self.server.seen.append(body)
        self.respond('result', self.server.replies[len(self.server.seen)-1])


def fallback(root, git, tool, peer, url, env):
    preamble = pkt(b'# service=git-upload-pack\n') + b'0000'
    requests = [b'stateless-connect git-upload-'+service+b'\n' for service in (b'pack', b'archive')]

    def run(client, advert, data, bad=False, protocol='2'):
        peer.advert = advert
        peer.seen = []
        peer.replies = []
        peer.discoveries = 0
        trace = root/'legacy.trace'
        trace.unlink(missing_ok=True)
        settings = dict(env, GIT_TRACE_PACKET=str(trace)) if client != git else env
        result = sp.run([client, '-c', 'protocol.version='+protocol, 'remote-http', 'origin', url], input=data,
                        cwd=root, env=settings, capture_output=True, timeout=15)
        assert not peer.seen and peer.discoveries == 1, (peer.seen, peer.discoveries)
        assert peer.protocol == (None if protocol == '0' else 'version='+protocol), peer.protocol
        if bad:
            assert result.returncode and not result.stdout, (result.returncode, result.stdout[:64])
        else:
            assert result.returncode == 0, (result.returncode, result.stderr[:120])
        if client != git:
            assert b'fixture-private' not in result.stderr
            if trace.exists():
                assert b'fixture-private' not in trace.read_bytes()
        return result.stdout

    def upstream(*args, **settings):
        return sp.check_output([git, *args], cwd=root, env=dict(env, **settings))

    for data, status, answer in [(b'option object-format\n', 0, b'ok\n'),
                                 (b'option object-format true\noption x-fixture true\n', 0, b'ok\nunsupported\n'),
                                 (b'option object-format false\n', 128, b'')]:
        peer.discoveries = 0
        peer.seen = []
        for client in (git, tool):
            result = sp.run([client, 'remote-http', 'origin', url], input=data+b'\n', cwd=root, env=env,
                            capture_output=True, timeout=15)
            assert (result.returncode, result.stdout) == (status, answer), (result.returncode, result.stdout)
            assert not peer.discoveries and not peer.seen
        print('option', data.splitlines()[-1], 'paired')

    for fmt in ('sha1', 'sha256'):
        repo = root/fmt
        upstream('init', '-qb', 'main', '--object-format='+fmt, repo)
        for populated in (False, True):
            if populated:
                upstream('-C', repo, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                         'commit', '-qm', 'base', '--allow-empty')
                upstream('-C', repo, 'branch', 'fixture-private')
                upstream('-C', repo, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                         'tag', '-a', 'release', '-m', 'release')
            for version in ('0', '1'):
                advert = preamble + upstream('upload-pack', '--stateless-rpc', '--advertise-refs', repo,
                                             GIT_PROTOCOL='version='+version)
                option = b'option object-format true\n'
                lines = b'list\n'+option+b'list\n\n'
                expected = run(git, advert, lines, protocol=version)
                plain, formatted = expected.split(b'ok\n')
                assert formatted.startswith(b':object-format ') and formatted.split(b'\n', 1)[1] == plain
                if populated:
                    assert plain.startswith(b'@refs/heads/main HEAD\n') and b' refs/tags/release^{}\n' in plain
                    assert formatted.startswith(b':object-format '+fmt.encode()+b'\n')
                else:
                    assert plain == b'\n'
                assert run(tool, advert, lines, protocol=version) == expected
                print('list', fmt, version, 'refs' if populated else 'empty', 'paired')
                for request in requests:
                    data = request+option+b'list\nlist\n\n'
                    expected = b'fallback\nok\n'+formatted*2
                    assert run(git, advert, data) == expected
                    assert run(tool, advert, data) == expected
                    assert run(tool, advert, data, protocol=version) == run(git, advert, data, protocol=version)
                    print('cached', fmt, version, 'refs' if populated else 'empty', request.split()[-1], 'paired')
                    expected = run(git, advert, request+b'\n')
                    assert expected == b'fallback\n', expected
                    assert run(tool, advert, request+b'\n') == expected
                    if tool != git:
                        # The helper still speaks lines and advertises only its own implemented commands.
                        caps = b'fallback\nstateless-connect\nget\noption\nobject-format\n\n'
                        assert run(tool, advert, request+b'capabilities\n\n') == caps
                    print('legacy', fmt, version, 'refs' if populated else 'empty', request.split()[-1], 'paired')
    # Direct archive has no helper command loop to fall back to.
    for client in (git, tool):
        peer.discoveries = 0
        peer.seen = []
        result = sp.run([client, 'archive', '--remote='+url, '--output=legacy.tar', 'HEAD'],
                        cwd=root, env=env, capture_output=True, timeout=15)
        assert result.returncode == 128 and not result.stdout, (result.returncode, result.stderr[:100])
        assert not peer.seen and peer.discoveries == 1
        if client != git:
            assert not (root/'legacy.tar').exists()
        else:
            (root/'legacy.tar').unlink(missing_ok=True)
    print('legacy direct archive refusal paired')
    v2 = pkt(b'version 2\n') + pkt(b'ls-refs\n') + b'0000'
    for client in (git, tool):
        assert run(client, v2, b'option object-format true\nlist\nlist\n\n') == b'ok\n\n\n'
    print('capabilities-only list paired')
    first = pkt(b'1'*40+b' HEAD\0multi_ack\n')
    sentinel = pkt(b'0'*40+b' capabilities^{}\n')
    row = pkt(b'1'*40+b' refs/heads/fixture-private\n')
    shallow = pkt(b'shallow '+b'1'*40+b'\n')
    for label, body in [('after-shallow', first+shallow+row), ('late-sentinel', first+sentinel),
                        ('after-sentinel', sentinel+row), ('non-null-sentinel', pkt(b'1'*40+b' capabilities^{}\n'))]:
        for client in (git, tool):
            run(client, preamble+body+b'0000', b'list\n\n', bad=True)
        if tool != git:
            for request in requests:
                run(tool, preamble+body+b'0000', request+b'\n', bad=True)
        print('legacy', label, 'list refusal paired')
    if tool == git:
        return
    for label, body in [('cut', first[:-1]), ('no-flush', first), ('delimiter', first+b'0001'),
                        ('end', first+b'0002'), ('extra', first+b'00000000'),
                        ('error', pkt(b'ERR fixture-private\n')+b'0000'),
                        ('version', pkt(b'version 3\n')+b'0000'),
                        ('mixed', first+pkt(b'2'*64+b' refs/heads/other\n')+b'0000')]:
        for request in requests:
            run(tool, preamble+body, request+b'\n', bad=True)
        run(tool, preamble+body, b'list\n\n', bad=True)
        print('legacy', label, 'both refused without fallback')
    for body in [pkt(b'1'*40+b' HEAD\0object-format=sha256\n'),
                 pkt(b'1'*40+b' refs/heads/fixture-private\nextra'),
                 first+pkt(b'1'*40+b' refs/heads/main\0multi_ack\n')]:
        run(tool, preamble+body+b'0000', b'list\n\n', bad=True)
    print('invalid lists refused before output')
    for request in requests:
        assert run(tool, preamble+first+b'0000', request+b'\n') == b'fallback\n'
    print('legacy retry passed')


def check(root, tool, peer):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
    sp.run([git, 'init', '-qb', 'main'], cwd=root, env=env, check=True)
    url = 'http://127.0.0.1:%d/repo' % peer.server_port
    fallback(root, git, tool, peer, url, env)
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
        peer.discoveries = 0
        peer.redirects = 0
        peer.posts = []
        peer.seen = []
        peer.replies = [answer for _, answer in rounds]
        is_archive = name.startswith('archive')
        service = b'git-upload-archive' if is_archive else b'git-upload-pack'
        cached = 'cached' in name
        redirected = 'redirect' in name
        target = url.replace('/repo', '/alias') if redirected else url
        prefix = b'list\noption object-format true\nlist\n' if cached else b''
        intro = (b'\nok\n\n' if cached else b'')+b'\n'+(b'' if is_archive else adv)
        trace = root/(name+'.trace')
        settings = dict(env, GIT_TRACE_PACKET=str(trace)) if client != git else env
        options = ['-c', 'http.cookieFile=routes'] if redirected else []
        if redirected:
            (root/'routes').write_bytes(b'')
        with sp.Popen([client, '-c', 'protocol.version=2', *options, 'remote-http', 'origin', target],
                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, cwd=root, env=settings) as proc:
            try:
                # Wait for the helper to switch from line input to the packet stream.
                proc.stdin.write(prefix+b'stateless-connect '+service+b'\n')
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
        assert peer.discoveries == 1 and peer.redirects == int(redirected), (name, peer.discoveries, peer.redirects)
        assert peer.seen == [req for req, _ in rounds], (name, peer.seen, err[:120])
        media = 'application/x-'+service.decode()
        assert peer.posts == [('/repo/'+service.decode(), media+'-request', media+'-result')]*len(rounds), peer.posts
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
        ('cached-empty', []),
        ('cached-list', [(listing, refs)]),
        ('cached-rounds', [(listing, refs), (negotiate, nak), (negotiate, ready+head+stream)]),
        ('archive-cached', [(archive, ack+stream)]),
        ('cached-redirect', [(listing, refs)]),
        ('archive-cached-redirect', [(archive, ack+stream)]),
    ]:
        assert run(git, name, rounds) == run(tool, name, rounds)
        print(name, 'paired', flush=True)
    if tool == git:
        return
    peer.redirects = 0
    # No v2 greeting or acceptance line may escape before a complete HTTP entity.
    for broken in [adv[:-1], adv+b'0000', adv[:-4]+b'0002', adv[:-4]+pkt(b'bad key\n')+b'0000']:
        peer.advert = broken
        for request in (b'list', b'stateless-connect git-upload-pack', b'stateless-connect git-upload-archive'):
            peer.discoveries = 0
            peer.seen = []
            result = sp.run([tool, 'remote-http', 'origin', url], input=request+b'\n', env=env, cwd=root,
                            capture_output=True, timeout=15)
            assert peer.discoveries == 1 and not peer.seen, request
            assert result.returncode and not result.stdout, (request, result.stdout[:80])
    print('incomplete or malformed discoveries refused before acceptance')

    # Service 4 is private IPC: one selector, not a prefix of a Git packet or another service number.
    peer.advert = adv
    address = url.encode()
    header = bytes([4, 2, 0]) + (1 << 20).to_bytes(8, 'big') + bytes(16+3+16)
    header += len(address).to_bytes(4, 'big')+address+bytes(4)
    framed = len(listing).to_bytes(4, 'big')+listing+bytes(4)
    for suffix in (b'', b'\x01', b'\x02', b'\x04', b'\xff', b'\x00', b'\x03', b'\x03\x00\x00',
                   b'\x81'+framed, b'\x82'+framed, b'\x84'+framed, b'\x80', b'\x83',
                   b'\x30'+framed, b'\x40'+framed, b'\x11'+framed, b'\xa1'+framed):
        peer.discoveries = 0
        peer.seen = []
        result = sp.run([tool.with_name('fori-http')], input=header+suffix, capture_output=True,
                        env=env, cwd=root, timeout=15)
        assert peer.discoveries == 1 and not peer.seen and result.stdout.startswith(b'\0'), suffix
        assert (result.returncode == 0) == (not suffix), (suffix, result.returncode, result.stderr[:80])
    print('discovery EOF accepted; invalid selectors and truncated requests refused without POST')

    # A list is not the end of the worker session. Propagate late persistence errors
    # before reporting success or starting a different service.
    jar = root/'jar'
    lock = root/'jar.lock'
    jar.write_bytes(b'# existing\n')
    command = [tool, '-c', 'http.cookieFile=jar', '-c', 'http.saveCookies=true', 'remote-http', 'origin', url]
    for end in (b'', b'\n', b'list for-push\n', b'get '+url.encode()+b' file\n'):
        peer.discoveries = 0
        lock.write_bytes(b'peer')
        result = sp.run(command, input=b'list\n'+end, capture_output=True, env=env, cwd=root, timeout=15)
        assert result.returncode != 0 and result.stdout == b'\n', (end, result.returncode, result.stderr[:80])
        assert peer.discoveries == 1 and not peer.seen and not (root/'file').exists()
        assert jar.read_bytes() == b'# existing\n' and lock.read_bytes() == b'peer'
        lock.unlink()
    result = sp.run(command, input=b'list\n\n', capture_output=True, env=env, cwd=root, timeout=15)
    assert result.returncode == 0 and jar.read_bytes().startswith(b'# Netscape') and not lock.exists()
    print('four pending worker failures preserved peer lock; save retry passed')
    for name, body in [('cut', head+stream[:-1]), ('early-end', head+b'0002'),
                       ('trailing', head+stream+b'0000'), ('bad-band', head+pkt(b'\x04fixture-fatal')+b'0000'),
                       ('delimiter', head+b'0001'+stream), ('archive-bad', ack+pkt(b'\x04bad')+b'0000'),
                       ('archive-cut', ack+stream[:-1]), ('archive-extra', ack+stream+b'0000'),
                       ('cached-cut', head+stream[:-1]), ('archive-cached-cut', ack+stream[:-1])]:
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
