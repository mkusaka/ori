"""Check read-only HTTP receiver discovery and service changes against Git."""
from http.server import HTTPServer
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import threading

from stateless_http import Peer, pkt


class Receiver(Peer):
    def do_GET(self):
        query = '/repo/info/refs?service=git-'
        assert self.path.startswith(query), self.path
        service = self.path[len(query):]
        self.server.seen.append((service, self.headers.get('Git-Protocol')))
        self.server.service = service
        advert = self.server.adverts[service]
        self.respond('advertisement', pkt(b'# service=git-'+service.encode()+b'\n')+b'0000'+advert)

    def do_POST(self):
        self.server.seen.append(('unexpected POST', self.path))
        self.send_error(405)


def check(root, client, peer):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=os.environ['PATH'], HOME=str(root), GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
    url = 'http://127.0.0.1:%d/repo' % peer.server_port
    upload = 'upload-pack'
    receive = 'receive-pack'
    listing = b'list for-push\n'
    option = b'option object-format true\n'

    def upstream(*args, version='0'):
        return sp.check_output([git, *args], cwd=root, env=dict(env, GIT_PROTOCOL='version='+version))

    def run(tool, version, data, services, bad=False):
        peer.seen = []
        trace = root/'trace'
        trace.unlink(missing_ok=True)
        settings = dict(env, GIT_TRACE_PACKET=str(trace)) if tool != git else env
        result = sp.run([tool, '-c', 'protocol.version='+version, 'remote-http', 'origin', url],
                        input=data+b'\n', env=settings, cwd=root, capture_output=True, timeout=12)
        expected = [(service, 'version='+version if version == '1' or
                     (version == '2' and service == upload) else None) for service in services]
        assert peer.seen == expected, (data, version, peer.seen, expected, result.stderr[:120])
        if bad:
            assert result.returncode != 0 and not result.stdout, (result.returncode, result.stdout[:120])
        else:
            assert result.returncode == 0, (data, result.returncode, result.stderr[:120])
        if tool != git:
            assert b'fixture-private' not in result.stderr
            if trace.exists():
                assert b'fixture-private' not in trace.read_bytes()
        return result.stdout

    def pair(label, version, data, services):
        expected = run(git, version, data, services)
        actual = run(client, version, data, services)
        assert actual == expected, (label, expected[:220], actual[:220])
        print(label, version, 'paired', flush=True)
        return actual

    upstream('init', '-qb', 'main')
    for fmt in ('sha1', 'sha256'):
        repo = root/fmt
        upstream('init', '-qb', 'main', '--object-format='+fmt, repo)
        for populated in (False, True):
            if populated:
                upstream('-C', repo, 'commit', '-qm', 'one', '--allow-empty')
                upstream('-C', repo, 'branch', 'fixture-private')
                upstream('-C', repo, 'tag', '-a', 'release', '-m', 'release')
            for version in ('0', '1', '2'):
                peer.adverts = {
                    service: upstream(service, '--stateless-rpc', '--advertise-refs', repo,
                                      version='1' if version == '1' else '0')
                    for service in (upload, receive)
                }
                label = fmt+('-refs' if populated else '-empty')
                rows = pair(label, version, listing+option+listing, [receive])
                plain, detailed = rows.split(b'ok\n')
                assert detailed == b':object-format '+fmt.encode()+b'\n'+plain, rows
                if not populated:
                    assert plain == b'\n'
                    continue
                assert b' refs/heads/fixture-private\n' in plain and b' refs/tags/release\n' in plain
                assert b' HEAD\n' not in plain and b'^{}' not in plain
                mixed = pair(fmt+'-switch', version, listing+b'list\n'+listing, [receive, upload, receive])
                assert mixed.startswith(plain+b'@refs/heads/main HEAD\n') and mixed.endswith(plain)
                assert b'refs/tags/release^{}\n' in mixed
                fallback = pair(fmt+'-fallback', version, listing+b'stateless-connect git-upload-pack\nlist\n',
                                [receive, upload])
                assert fallback.startswith(plain+b'fallback\n@refs/heads/main HEAD\n')

    oid = b'1'*40
    first = pkt(oid+b' HEAD\0object-format=sha1 symref=refs/alias:refs/heads/main\n')
    names = [b'.have', b'refs/tags/release^{}', b'refs/@', b'refs/a..b', b'refs/name.lock',
             b'refs/heads/main', b'refs/alias', b'refs/one', b'refs/notes/test']
    records = b''.join(pkt(oid+b' '+name+b'\n') for name in names)
    shallow = pkt(b'shallow '+oid+b'\n')
    peer.adverts[receive] = first+records+shallow+b'0000'
    rows = pair('normal-refs', '2', option+listing, [receive])
    assert rows == (b'ok\n:object-format sha1\n'+oid+b' refs/heads/main\n@refs/heads/main refs/alias\n'
                    +oid+b' refs/one\n'+oid+b' refs/notes/test\n\n'), rows
    if client == git:
        return
    sentinel = pkt(b'0'*40+b' capabilities^{}\0object-format=sha1\n')
    ref = pkt(oid+b' refs/heads/fixture-private\n')
    for label, body in [('late-ref', ref+shallow+ref), ('after-empty', sentinel+ref),
                        ('late-empty', ref+sentinel), ('non-null', pkt(oid+b' capabilities^{}\n')),
                        ('version', pkt(b'version 2\n')), ('trailing', ref+b'0000'),
                        ('mixed-format', ref+pkt(b'2'*64+b' refs/heads/main\n')),
                        ('bad-target', pkt(oid+b' HEAD\0symref=HEAD:refs/fixture-private\rtest\n'))]:
        peer.adverts[receive] = body+b'0000'
        run(client, '2', listing, [receive], bad=True)
        print(label, 'refused before output')
    peer.adverts[receive] = ref+b'0000'
    assert run(client, '2', listing, [receive]) == oid+b' refs/heads/fixture-private\n\n'
    for unsupported in (b'push refs/heads/main:refs/heads/main\n', b'stateless-connect git-receive-pack\n',
                        b'list for-push extra\n'):
        run(client, '2', unsupported, [], bad=True)
    print('clean retry, no push or receive RPC')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(('127.0.0.1', 0), Receiver) as peer:
        thread = threading.Thread(target=peer.serve_forever)
        thread.start()
        try:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), peer)
        finally:
            peer.shutdown()
            thread.join()
