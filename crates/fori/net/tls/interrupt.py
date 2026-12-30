"""Cut a tiny v2 upload or v0 receive exchange at each publication boundary."""
import hashlib
import os
from pathlib import Path
import shlex
import shutil
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading


def pkt(data):
    return f'{len(data)+4:04x}'.encode() + data


def request(stream):
    data = bytearray()
    while True:
        size = int(stream.read(4), 16)
        if not size:
            return data
        if size > 4:
            data.extend(stream.read(size-4))


def exchange(root, inp, out, transport):
    op, phase = (root / 'case').read_text().split()
    push = op == 'push'
    uris = phase.startswith('uri-')
    bundles = op == 'clone' and transport == 'git'
    oid = (root / 'oid').read_bytes()
    pack = (root / 'pack').read_bytes()
    service = b'git-receive-pack' if push else b'git-upload-pack'
    http = transport in ('http', 'https', 'h2')
    discovery = True
    if http:
        method, path, _ = inp.readline().split()
        if uris and path in (b'/first', b'/second'):
            resource = path[1:].decode()
            content = (root / resource).read_bytes()
            out.write(b'HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: ' + str(len(content)).encode() + b'\r\n\r\n')
            if phase == 'uri-' + resource:
                (root / 'reached').touch()
                content = content[:-6]
            out.write(content)
            return
        assert service in path
        discovery = method == b'GET'
        while inp.readline() not in (b'\r\n', b''):
            pass
    if transport == 'git':
        assert service in inp.read(int(inp.read(4), 16)-4)

    def send(body, cuts):
        if http:
            kind = b'-advertisement' if discovery else b'-result'
            out.write(b'HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-' + service + kind +
                      b'\r\nContent-Length: ' + str(len(body)).encode() + b'\r\n\r\n')
        if phase in cuts:
            (root / 'reached').touch()
            body = body[:cuts[phase]]
        out.write(body)
        out.flush()
        return phase in cuts or http

    if discovery:
        if push:
            advert = pkt(b'0'*40 + b' capabilities^{}\0report-status ofs-delta\n') + b'0000'
            if http:
                advert = pkt(b'# service=' + service + b'\n') + b'0000' + advert
        else:
            features = b'fetch=sideband-all packfile-uris\n' if uris else b'fetch\n'
            advert = pkt(b'version 2\n') + pkt(b'ls-refs\n') + pkt(features)
            advert += (pkt(b'bundle-uri\n') if bundles else b'') + b'0000'
        if send(advert, {'greeting': 2, 'capabilities': -4}):
            return
    data = request(inp)
    if push:
        if http and not data:
            send(b'', {})
            return
        assert b'refs/heads/main' in data
        if phase in ('commands', 'input-pack'):
            if phase == 'input-pack':
                assert inp.read(12).startswith(b'PACK')
            (root / 'reached').touch()
            return
        # Receive the entire tiny SHA-1 pack before acknowledging it. A stream
        # client waits for the report without closing the write half.
        incoming = bytearray(inp.read(32))
        assert incoming.startswith(b'PACK')
        while hashlib.sha1(incoming[:-20]).digest() != incoming[-20:]:
            byte = inp.read(1)
            assert byte and len(incoming) < 4096
            incoming.extend(byte)
        if phase == 'before-status':
            (root / 'reached').touch()
            return
        unpack = pkt(b'unpack ok\n')
        report = unpack + pkt(b'ok refs/heads/main\n') + b'0000'
        send(report, {'unpack': len(unpack), 'report': -6, 'flush': -4, 'complete': len(report)})
        return
    if b'command=ls-refs' in data:
        listing = pkt(oid + b' HEAD symref-target:refs/heads/main\n') + pkt(oid + b' refs/heads/main\n') + b'0000'
        if send(listing, {'ls-refs': -4}):
            return
        data = request(inp)
    if bundles:
        assert b'command=bundle-uri' in data
        if send(pkt(b'bundle.version=1\n') + b'0000', {'bundle-uri': -4}):
            return
        data = request(inp)
    assert b'command=fetch' in data and oid in data
    if b'have ' in data and b'done\n' not in data:
        band = b'\x01' if uris else b''
        ack = pkt(band + b'acknowledgments\n')
        if send(ack + pkt(band + b'NAK\n') + b'0000', {'negotiation': len(ack)+5}):
            return
        assert b'done\n' in request(inp)
    header = pkt(b'packfile\n')
    if uris:
        assert b'packfile-uris ' in data
        header = pkt(b'\x01packfile-uris\n')
        for resource in ('first', 'second'):
            checksum = (root / resource).read_bytes()[-20:].hex().encode()
            header += pkt(b'\x01' + checksum + b' ' + (root / 'origin').read_bytes() + b'/' + resource.encode() + b'\n')
        header += b'0001' + pkt(b'\x01packfile\n')
    response = header + pkt(b'\x01' + pack) + b'0000'
    send(response, {'uri-list': 27, 'uri-complete': len(response), 'section': len(header), 'pack-header': len(header)+17, 'body': len(response)//2,
                    'trailer': -10, 'flush': -4, 'complete': len(response)})


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        exchange(self.server.root, self.rfile, self.wfile, self.server.transport)


def snapshot(path):
    return {p.relative_to(path): p.read_bytes() for p in path.rglob('*') if p.is_file() and p.name != 'FETCH_HEAD'}


def check(cli, root, transport):
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
    from https import certificates
    env = dict(PATH=os.environ['PATH'], HOME=str(root), GIT_CONFIG_NOSYSTEM='1', NO_PROXY='*', no_proxy='*',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid')

    def setup(*args, data=None):
        return subprocess.check_output([os.environ['FORI_GIT'], *args], cwd=root, env=env, timeout=10, input=data)

    setup('init', '-q', '-b', 'main', 'peer')
    (root / 'peer/file').write_bytes(b'content')
    setup('-C', 'peer', 'add', 'file')
    setup('-C', 'peer', 'commit', '-qm', 'one')
    oid = setup('-C', 'peer', 'rev-parse', 'HEAD').strip()
    (root / 'oid').write_bytes(oid)
    (root / 'pack').write_bytes(setup('-C', 'peer', 'pack-objects', '--stdout', '--all'))
    setup('init', '-q', '-b', 'main', 'empty')
    setup('-C', 'empty', 'commit', '--allow-empty', '-qm', 'local')
    blobs = []
    for resource in ('first', 'second'):
        blob = setup('-C', 'peer', 'hash-object', '-w', '--stdin', data=resource.encode())
        blobs.append(blob.strip())
        (root / resource).write_bytes(setup('-C', 'peer', 'pack-objects', '--stdout', data=blob))
    with socketserver.TCPServer(('127.0.0.1', 0), Handler) as server:
        server.root, server.transport = root, transport
        bridge = None
        if transport in ('https', 'h2'):
            certificates(root)
            env['GIT_SSL_CAINFO'] = str(root / 'ca.pem')
        if transport == 'https':
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(root / 'valid.pem', root / 'valid.key')
            server.socket = ctx.wrap_socket(server.socket, server_side=True)
        if transport == 'ssh':
            env.update(GIT_SSH_COMMAND=shlex.join([sys.executable, '-B', str(Path(__file__).resolve()), 'serve', str(root)]),
                       GIT_SSH_VARIANT='ssh')
        scheme, port = transport, server.server_address[1]
        if transport == 'h2':
            bridge = subprocess.Popen(['node', Path(__file__).resolve().with_name('reset.cjs'), str(port)],
                                      cwd=root, stdout=subprocess.PIPE)
            scheme, port = 'https', int(bridge.stdout.readline())
            env.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.version', GIT_CONFIG_VALUE_0='HTTP/2')
        url = f'{scheme}://127.0.0.1:{port}/peer'
        (root / 'origin').write_bytes(url.removesuffix('/peer').encode())
        for repo in ('peer', 'empty'):
            setup('-C', repo, 'remote', 'add', 'origin', url)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for op, args, repo in [('clone', ['clone', url, 'copy'], 'copy'),
                                   ('fetch', ['-C', 'empty', 'fetch', 'origin'], 'empty'),
                                   ('push', ['-C', 'peer', 'push', 'origin', 'main'], 'peer')]:
                phases = ['greeting', 'capabilities']
                phases += ['commands', 'input-pack', 'before-status', 'unpack', 'report'] if op == 'push' else [
                    'ls-refs', 'section', 'pack-header', 'body', 'trailer']
                if op == 'clone' and transport == 'git':
                    args = ['-c', 'transfer.bundleURI=true', *args]
                    phases.insert(3, 'bundle-uri')
                if op == 'fetch':
                    # Equal-sized URI packs trigger geometric repacking. Join it before removing the fixture.
                    args = ['-c', 'maintenance.autoDetach=false', *args]
                    phases.insert(3, 'negotiation')
                phases.append('flush')
                if op != 'push' and scheme in ('http', 'https'):
                    args = ['-c', 'fetch.uriprotocols=' + scheme, *args]
                    phases += ['uri-list', 'uri-first', 'uri-second', 'uri-complete']
                else:
                    phases.append('complete')
                if transport in ('https', 'h2') and op != 'clone':
                    shutil.copytree(root / repo, root / (repo + '-start'))
                for phase in phases:
                    (root / 'case').write_text(op + ' ' + phase)
                    marker = root / 'reached'
                    marker.unlink(missing_ok=True)
                    before = snapshot(root / repo)
                    result = subprocess.run([cli, *args], cwd=root, env=env, capture_output=True, timeout=12)
                    def failure(reason, process=result):
                        # This fixture uses only disposable repositories and unauthenticated loopback peers.
                        stderr = process.stderr.replace(os.fsencode(root), b'<fixture>')[-1024:]
                        return transport, op, phase, reason, process.returncode, stderr

                    assert marker.exists(), failure('not reached')
                    if phase in ('complete', 'uri-complete'):
                        assert result.returncode == 0, failure('control')
                        assert setup('-C', repo, 'rev-parse', 'refs/remotes/origin/main').strip() == oid
                        if phase == 'uri-complete':
                            for blob in blobs:
                                assert setup('-C', repo, 'cat-file', '-t', blob).strip() == b'blob'
                    else:
                        if bridge:
                            assert (root / 'resets').read_text().splitlines().count(op + ' ' + phase) == 1
                            assert result.stderr and result.returncode == 128, (op, phase, result.returncode)
                            if phase in ('body', 'report'):
                                print('h2 reset', op, phase, result.returncode, result.stderr.splitlines()[-1][:145])
                        assert result.returncode > 0, failure('interruption')
                        after = snapshot(root / repo)
                        changed = sorted(str(p) for p in before.keys() | after.keys() if before.get(p) != after.get(p))
                        assert not changed, (failure('repository changed'), changed[:12])
                        if op == 'clone':
                            assert not (root / repo).exists()
                        elif op == 'fetch':
                            head = root / 'empty/.git/FETCH_HEAD'
                            assert not head.exists() or not head.read_bytes()
                        if transport in ('https', 'h2'):
                            # Reconnect against the failed operation's actual directory, not a fresh fixture.
                            complete = 'uri-complete' if phase.startswith('uri-') else 'complete'
                            (root / 'case').write_text(op + ' ' + complete)
                            retry = subprocess.run([cli, *args], cwd=root, env=env, capture_output=True, timeout=12)
                            assert retry.returncode == 0, failure('retry', retry)
                            assert setup('-C', repo, 'rev-parse', 'refs/remotes/origin/main').strip() == oid
                            if complete == 'uri-complete':
                                for blob in blobs:
                                    assert setup('-C', repo, 'cat-file', '-t', blob).strip() == b'blob'
                            assert not list((root / repo / '.git').rglob('tmp_fori_*')), failure('temporary file', retry)
                            assert not list((root / repo / '.git').rglob('*.lock')), failure('lock', retry)
                            shutil.rmtree(root / repo)
                            if op != 'clone':
                                shutil.copytree(root / (repo + '-start'), root / repo)
                print(transport, op, 'clean refusals:', ','.join(phases[:-1]), 'control passed', flush=True)
        finally:
            if bridge:
                bridge.terminate()
                bridge.wait(timeout=5)
            server.shutdown()
            thread.join()


if __name__ == '__main__':
    if sys.argv[1] == 'serve':
        exchange(Path(sys.argv[2]), sys.stdin.buffer, sys.stdout.buffer, 'ssh')
    else:
        for scheme in sys.argv[2:] or ('http', 'https', 'ssh', 'git'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(sys.argv[1]).resolve(), Path(tmp), scheme)
