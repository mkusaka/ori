"""Compare smart HTTP clone address selection through discovery and pack transfer."""
from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
from types import SimpleNamespace
from urllib.parse import urlsplit

from http_family import certificates, listen, server
from https import Local


class Peer(Local):
    def end_headers(self):
        # Announce the close so discovery and each POST require a fresh connection.
        if not self.server.keep:
            self.send_header('Connection', 'close')
        super().end_headers()

    def do_GET(self):
        self.server.events.append((self.command, self.headers['Host'], urlsplit(self.path).path))
        super().do_GET()

    def do_POST(self):
        self.server.events.append((self.command, self.headers['Host'], urlsplit(self.path).path))
        if self.server.fail_post:
            self.send_error(403)
        else:
            super().do_POST()


def check(root, tool):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
    certificates(root)

    def setup(cwd, *args):
        return sp.run([git, *args], cwd=cwd, env=env, check=True, capture_output=True, timeout=10).stdout.strip()

    for name in ('v4', 'v6'):
        base = root/name
        base.mkdir()
        setup(base, 'init', '-qb', 'main', 'peer')
        repo = base/'peer'
        (repo/'family').write_text(name)
        setup(repo, 'add', 'family')
        setup(repo, '-c', 'user.name=Fixture', '-c', 'user.email=test@example.invalid', 'commit', '-qm', name)

    listeners = []

    @contextmanager
    def endpoint(name, secure=False, port=0):
        with listen(root, secure, name == 'v6', port) as peer:
            peer.RequestHandlerClass = Peer
            peer.name = name
            peer.roots = {'': SimpleNamespace(base=root/name, env=env, git=git)}
            peer.redirect = None
            peer.fail_post = False
            peer.keep = False
            peer.seen = []
            peer.base = ('https' if secure else 'http')+f'://localhost:{peer.server_port}'
            peer.url = peer.base+'/peer.git'
            listeners.append(peer)
            try:
                yield peer
            finally:
                listeners.remove(peer)

    def run(client, label, flags, url, expected, config=(), status=0, redirect=None, proxy=None, seed=None):
        for peer in listeners:
            peer.events.clear()
            peer.cut = False
        if proxy:
            proxy.seen.clear()
        dest = root/'result'
        cmd = [client, '-c', 'http.sslCAInfo='+str(root/'ca.pem')]
        for value in config:
            cmd.extend(['-c', value])
        p = sp.run([*cmd, 'clone', '-q', *flags, url, dest], cwd=root, env=env, capture_output=True, timeout=16)
        assert (p.returncode, p.stdout) == (status, b''), (label, client.name, p.returncode, p.stderr[:240])
        for peer in listeners:
            if peer is seed:
                assert peer.events == [('GET', urlsplit(seed.url).netloc, '/peer.git/seed.bundle')], peer.events
            elif peer is redirect:
                assert peer.events == [('GET', urlsplit(url).netloc, '/peer.git/info/refs')], (label, peer.events)
            elif peer is not expected:
                assert not peer.events, (label, peer.name, peer.events)
        if proxy:
            assert bool(proxy.seen) == bool(expected), (label, len(proxy.seen))
        if not expected:
            assert not dest.exists(), (label, list(dest.iterdir()))
            return
        host = urlsplit(expected.url if redirect else url).netloc
        events = expected.events
        assert events[0] == ('GET', host, '/peer.git/info/refs'), (label, events)
        assert events[1:] and all(e == ('POST', host, '/peer.git/git-upload-pack') for e in events[1:]), (label, events)
        if status:
            if getattr(expected, 'truncate', False):
                assert expected.cut and len(events) == 3, (label, events)
            assert not dest.exists(), label
            return
        if seed:
            assert setup(dest, 'rev-parse', 'refs/bundles/heads/main') == setup(dest, 'rev-parse', 'HEAD')
        assert (dest/'family').read_text() == expected.name
        assert setup(dest, 'rev-parse', 'HEAD') == setup(root/expected.name/'peer', 'rev-parse', 'HEAD')
        assert setup(dest, 'config', 'remote.origin.url') == url.encode()
        assert setup(dest, 'symbolic-ref', 'HEAD') == b'refs/heads/main'
        assert setup(dest, 'status', '--porcelain') == b''
        setup(dest, 'fsck', '--strict')
        shutil.rmtree(dest)

    def pair(label, *args, **kwargs):
        for client in (git, tool):
            run(client, label, *args, **kwargs)
        print(label, 'paired', flush=True)

    for secure in (False, True):
        scheme = 'https' if secure else 'http'
        with endpoint('v4', secure) as four, endpoint('v6', secure, four.server_port) as six:
            for label, flags, expected in [('four', ['-4'], four), ('six', ['--ipv6'], six),
                                           ('last', ['-6', '--ipv4'], four), ('cluster', ['-46'], six)]:
                pair(scheme+'-'+label, flags, four.url, expected)
            for version, expected in [(0, four), (1, six)]:
                pair(scheme+'-v'+str(version), ['-'+expected.name[1]], four.url, expected,
                     ['protocol.version='+str(version)])
            pair(scheme+'-literal', ['-6'], four.url.replace('localhost', '127.0.0.1'), four)
            with endpoint('v4', secure) as entry:
                entry.redirect = four.base
                pair(scheme+'-redirect', ['-6'], entry.url.replace('localhost', '127.0.0.1'), six, redirect=entry)
        with endpoint('v4', secure) as four:
            pair(scheme+'-default-v4', [], four.url, four)
            pair(scheme+'-reject', ['-6'], four.url, None, status=128)
            four.fail_post = True
            pair(scheme+'-post-failure', ['-4'], four.url, four, status=128)
            four.fail_post = False
            pair(scheme+'-retry', ['-4'], four.url, four)
            four.keep = True
            four.truncate = True
            pair(scheme+'-cut-pack', ['-4'], four.url, four, status=128)
            four.truncate = False
            pair(scheme+'-persistent-retry', ['-4'], four.url, four)
            four.keep = False
            mapped = four.url.replace('localhost', 'route.invalid')
            route = [f'http.curloptResolve=route.invalid:{four.server_port}:127.0.0.1']
            if secure:
                pair('verify-name', ['-4'], mapped, None, route, 128)
                with server(root, cert=None, target=four.server_port) as proxy:
                    via = [f'http.proxy=http://localhost:{proxy.server_port}']
                    literal = four.url.replace('localhost', '127.0.0.1')
                    pair('connect-reject', ['-6'], literal, None, via, 128, proxy=proxy)
                    pair('connect', ['-4'], literal, four, via, proxy=proxy)
            else:
                pair('mapped-reject', ['-6'], mapped, None, route, 128)
                pair('mapped', ['-4'], mapped, four, route)
                via = ['http.proxy='+four.base]
                origin = 'http://route.invalid:8765/peer.git'
                pair('proxy-reject', ['-6'], origin, None, via, 128)
                pair('proxy', ['-4'], origin, four, via)
                pair('noneg', ['--no-ipv4'], four.url, None, status=129)
                pair('policy', ['-4'], four.url, None, ['protocol.http.allow=never'], 128)
                if tool != git:
                    run(tool, 'custom', ['-4', '--upload-pack=other'], four.url, None, status=128)
                    print('custom HTTP service refused before contact')
        with endpoint('v6', secure) as six, endpoint('v4', secure) as seed:
            # Git runs a separate helper without the transport's family for bundle URI GETs.
            bundle = root/'seed.bundle'
            setup(root/'v6/peer', 'bundle', 'create', bundle, 'refs/heads/main')
            seed.roots[''].bundle = bundle.read_bytes()
            pair(scheme+'-bundle', ['-6', '--bundle-uri='+seed.url+'/seed.bundle'], six.url, six, seed=seed)
            bundle.unlink()
            pair(scheme+'-default-v6', [], six.url, six)
            pair(scheme+'-reject-v4', ['-4'], six.url, None, status=128)
            pair(scheme+'-retry-v6', ['-6'], six.url, six)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        check(Path(directory).resolve(), Path(sys.argv[1]).resolve())
