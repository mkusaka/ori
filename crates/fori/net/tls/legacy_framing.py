"""Exercise old upload-pack framing using a capability-limited Git server."""
import hashlib
from http.server import BaseHTTPRequestHandler
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import threading


def restrict(first, framing):
    head, caps = first[4:].rstrip(b'\n').split(b'\0')
    words = caps.split()
    assert b'side-band' in words and b'side-band-64k' in words
    if framing != 'both':
        words.remove(b'side-band-64k')
    if framing == 'raw':
        words.remove(b'side-band')
    body = head + b'\0' + b' '.join(words) + b'\n'
    return b'%04x' % (len(body)+4) + body


def fragmented(pack, split):
    # Reframe only the first data packet. Keep the original payload and flush.
    end = int(pack[:4], 16)
    assert pack[4:9] == b'\x01PACK' and end > 9

    def pkt(data):
        return b'%04x' % (len(data)+4) + data

    return (pkt(pack[4:5+split]) + pkt(b'\x02checking ') + pkt(b'\x02')
            + pkt(b'\x01'+pack[5+split:end]) + pack[end:-4] + pkt(b'\x02objects\n') + b'0000')


def serve():
    env = os.environ.copy()
    env.pop('GIT_TRACE_PACKFILE', None)
    env['GIT_TRACE_PACKET'] = env['SERVER_TRACE']
    peer = sp.Popen([env['PEER_GIT'], 'upload-pack', sys.argv[1]], env=env, stdout=sp.PIPE)
    output = sys.stdout.buffer
    framing = env['FRAMING']
    fault = env['FAULT']

    def packet():
        size = peer.stdout.read(4)
        return size + peer.stdout.read(max(0, int(size, 16)-4))

    first = packet()
    if first[4:].startswith(b'version '):
        output.write(first)
        first = packet()
    output.write(restrict(first, framing))
    while True:
        row = packet()
        output.write(row)
        if row == b'0000':
            break
    output.flush()
    split = int(env['SPLIT'])
    if not fault and not split:
        while chunk := peer.stdout.read1(4096):
            output.write(chunk)
            output.flush()
    else:
        # Initial full clone only; no shallow or have negotiation in these controls.
        ack = packet()
        assert ack[4:] == b'NAK\n', ack
        output.write(ack)
        pack = peer.stdout.read()
        if framing == 'raw':
            assert pack.startswith(b'PACK')
            if fault == 'cut':
                pack = pack[:-1]
            elif fault == 'extra':
                pack += b'0000'
            elif fault == 'banded':
                pack = b'0009\x01PACK0000'
            elif fault == 'corrupt':
                pack = pack[:-1] + bytes([pack[-1] ^ 1])
        else:
            assert pack.endswith(b'0000')
            if split:
                pack = fragmented(pack, split)
            elif fault == 'cut':
                pack = pack[:-4]
            elif fault == 'oversize':
                pack = b'03e9\x02' + b'x'*996 + pack
            elif fault == 'fatal':
                pack = pack[:-4] + b'0009\x03stop0000'
            elif fault == 'raw':
                pack = b'PACK' + pack
        output.write(pack)
    output.flush()
    assert peer.wait(timeout=10) == 0
    if fault == 'late':
        sys.exit(7)


def check(root, client):
    # The upload service runs from a standalone copy of this file.
    from loopback import HTTPServer

    git = Path(os.environ['FORI_GIT']).resolve()
    service = root/'limited'
    service.write_text('#!'+sys.executable+'\n'+Path(__file__).read_text())
    service.chmod(0o700)
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', GIT_NO_LAZY_FETCH='1', LC_ALL='C',
               PEER_GIT=str(git), GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')

    def run(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10).strip()

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'config', 'uploadpack.allowFilter', 'true')
    for i in range(3):
        (root/'src/file').write_bytes(os.urandom(4096))
        run('-C', 'src', 'add', 'file')
        run('-C', 'src', 'commit', '-qm', str(i))
        if i == 0:
            run('clone', '-q', '--no-local', 'src', 'seed')
    url = (root/'src').as_uri()
    tip = run('-C', 'src', 'rev-parse', 'HEAD')

    class Remote(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def respond(self, kind, data):
            self.send_response(200)
            self.send_header('Content-Type', 'application/x-git-upload-pack-'+kind)
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            adv = run('upload-pack', '--stateless-rpc', '--advertise-refs', 'src')
            end = int(adv[:4], 16)
            self.respond('advertisement', b'001e# service=git-upload-pack\n0000'+restrict(adv[:end], self.server.mode)+adv[end:])

        def do_POST(self):
            data = self.rfile.read(int(self.headers['Content-Length']))
            result = sp.check_output([git, 'upload-pack', '--stateless-rpc', 'src'], cwd=root,
                                     input=data, env=dict(env, GIT_TRACE_PACKET=str(self.server.trace)), timeout=10)
            self.respond('result', result)

    def transfer(tool, dest, framing, case, fault='', http=None, split=0):
        trace = root/(dest+'.trace'+fault)
        pack = root/(dest+'.pack'+fault)
        version = '1' if case == 'incremental' else '0'
        args = [tool, '-c', 'protocol.version='+version]
        remote = url
        if http:
            http.mode, http.trace = framing, trace
            remote = 'http://127.0.0.1:%d/src' % http.server_port
        upload = [] if http else ['--upload-pack='+str(service)]
        if case == 'incremental':
            run('clone', '-q', '--no-local', 'seed', dest)
            args.extend(['-C', dest, 'fetch', '-q', *upload, remote, 'main:refs/heads/copy'])
        else:
            flags = {'clone': [], 'depth': ['--depth=2'], 'filter': ['--filter=blob:none']}[case]
            args.extend(['clone', '-q', '--bare', *upload, *flags, remote, dest])
        child = dict(env, FRAMING=framing, FAULT=fault, SERVER_TRACE=str(trace),
                     GIT_TRACE_PACKFILE=str(pack), SPLIT=str(split))
        if split and tool != git:
            child['GIT_TRACE_PACKET'] = str(root/(dest+'.packets'))
        p = sp.run(args, cwd=root, env=child, capture_output=True, timeout=15)
        assert p.returncode == (128 if fault else 0), (dest, fault, p.returncode, p.stderr[:180])
        wants = [line.split(b'upload-pack< want ')[1].split()[1:] for line in trace.read_bytes().splitlines()
                 if b'upload-pack< want ' in line]
        expected = {'both': [b'side-band-64k'], 'small': [b'side-band'], 'raw': []}[framing]
        assert wants and [w for w in wants[0] if w.startswith(b'side-band')] == expected, wants
        if fault:
            assert not (root/dest).exists()
            return
        assert run('-C', dest, 'rev-parse', 'copy' if case == 'incremental' else 'HEAD') == tip
        ids = run('-C', dest, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines()
        if case != 'filter':
            run('-C', dest, 'fsck', '--strict')
        if split:
            assert p.stderr == b'remote: checking objects        \n', p.stderr[:100]
            if tool != git:
                packets = Path(child['GIT_TRACE_PACKET']).read_bytes()
                assert packets.count(b'PACK ...') == 1, (dest, len(packets))
                assert b'checking ' not in packets
        if tool != git:
            data = pack.read_bytes()
            assert data.startswith(b'PACK') and len(data) > (1000 if case != 'filter' else 12)
            assert hashlib.sha1(data[:-20]).digest() == data[-20:]
        boundary = (root/dest/'shallow').read_bytes() if case == 'depth' else None
        return sorted(ids), boundary

    for framing in ('both', 'small', 'raw'):
        for case in ('clone', 'depth', 'filter', 'incremental'):
            name = framing+'-'+case
            assert transfer(git, 'git-'+name, framing, case) == transfer(client, name, framing, case)
            print(name, 'paired', flush=True)
    for framing in ('both', 'small'):
        for split in (1, 2, 3):
            name = f'{framing}-split-{split}'
            oracle = transfer(git, 'git-'+name, framing, 'clone', split=split)
            assert transfer(client, name, framing, 'clone', split=split) == oracle
            print(name, 'paired', flush=True)
    with HTTPServer(('127.0.0.1', 0), Remote) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            for framing in ('small', 'raw'):
                for case in ('clone', 'incremental'):
                    name = 'http-'+framing+'-'+case
                    oracle = transfer(git, 'git-'+name, framing, case, http=server)
                    assert transfer(client, name, framing, case, http=server) == oracle
                    print(name, 'paired', flush=True)
        finally:
            server.shutdown()
            thread.join()
    if client == git:
        return
    for framing, faults in [('raw', ('cut', 'extra', 'banded', 'corrupt', 'late')),
                            ('small', ('cut', 'oversize', 'fatal', 'raw', 'late'))]:
        for fault in faults:
            name = framing+'-'+fault
            transfer(client, name, framing, 'clone', fault)
            transfer(client, name, framing, 'clone')
            print(name, 'refused, clean retry', flush=True)


if __name__ == '__main__':
    if Path(sys.argv[0]).name == 'limited':
        serve()
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
