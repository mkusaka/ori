"""Compare raw v2 command headers with an upload-pack that limits its offer."""
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def packet(body):
    return b'%04x' % (len(body)+4) + body


def response(data, fault):
    assert data.startswith(packet(b'\x01packfile\n')), data[:16]
    if fault == 'plain':
        return packet(b'packfile\n') + data[len(packet(b'\x01packfile\n')):]
    if fault == 'uri':
        return packet(b'\x01packfile-uris\n') + b'0001' + data
    if fault == 'fatal':
        return packet(b'\x03stop\n') + data
    if fault == 'band':
        return packet(b'\x04unexpected') + data
    if fault == 'cut':
        return data[:7]
    if fault == 'keepalive':
        return packet(b'\x02') + packet(b'\x02progress\n') + data
    return data


def service():
    source = sys.argv[1]
    env = dict(os.environ, GIT_PROTOCOL='version=2')
    mode = env['OFFER']

    def upload(data, *args):
        return sp.check_output([env['PEER'], 'upload-pack', '--stateless-rpc', *args, source],
                               env=env, input=data, timeout=12)

    adv = upload(b'', '--advertise-refs')
    assert b'version 2\n' in adv
    output = sys.stdout.buffer
    while adv != b'0000':
        n = int(adv[:4], 16)
        row, adv = adv[:n], adv[n:]
        if mode == 'minimal' and row[4:].startswith((b'agent=', b'object-format=', b'session-id=')):
            continue
        output.write(row)
    output.write(b'0000')
    output.flush()
    stream = sys.stdin.buffer
    while True:
        request = bytearray()
        header = []
        args = []
        arguments = False
        while True:
            size = stream.read(4)
            if not size and not request:
                return
            n = int(size, 16)
            request.extend(size)
            if n == 0:
                break
            if n == 1:
                arguments = True
                continue
            data = stream.read(n-4)
            request.extend(data)
            (args if arguments else header).append(data.decode('ascii'))
        if not header:
            return
        with open(env['CAPTURE'], 'a') as log:
            print(json.dumps(header), file=log)
        if mode == 'minimal' and any(h.startswith(('agent=', 'object-format=', 'session-id=')) for h in header):
            sys.exit(3)
        data = upload(request)
        if mode in ('banded', 'plain') and header[0].rstrip() == 'command=fetch':
            with open(env['CAPTURE']+'.args', 'a') as log:
                print(json.dumps(args), file=log)
            if mode == 'banded' and env.get('FAULT'):
                data = response(data, env['FAULT'])
                Path(env['CAPTURE']+'.injected').write_text(env['FAULT'])
        output.write(data)
        output.flush()
        if env.get('FAULT') == 'cut' and header[0].rstrip() == 'command=fetch':
            return


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    helper = root/'capture'
    helper.write_text('#!'+sys.executable+'\n'+Path(__file__).read_text())
    helper.chmod(0o700)
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               PEER=str(git), GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE).strip()

    def run(tool, case, mode, dest, fault=''):
        capture = root/(dest+fault+'.jsonl')
        args = [tool, '-c', 'protocol.version=2']
        if case == 'sid':
            args.extend(['-c', 'transfer.advertiseSID=true'])
        if case == 'bundle':
            args.extend(['-c', 'transfer.bundleURI=true'])
        if case == 'list':
            args.extend(['ls-remote', '--heads'])
        elif case == 'deepen':
            setup('clone', '-q', '--depth=1', (root/source).as_uri(), dest)
            args.extend(['-C', dest, 'fetch', '-q', '--deepen=1'])
        else:
            args.extend(['clone', '-q', '--bare'])
        if case == 'depth':
            args.append('--depth=1')
        if case == 'filter':
            args.append('--filter=blob:none')
        args.append('--upload-pack='+str(helper))
        if case in ('options', 'list', 'sid'):
            args.extend(['--server-option=one', '--server-option=two=2'])
        args.append('origin' if case == 'deepen' else (root/source).as_uri())
        if case not in ('list', 'deepen'):
            args.append(dest)
        result = sp.run(args, env=dict(env, CAPTURE=str(capture), OFFER=mode, FAULT=fault), cwd=root,
                        timeout=25, capture_output=True)
        rows = [json.loads(line) for line in capture.read_text().splitlines()]
        if mode in ('banded', 'plain'):
            requests = Path(str(capture)+'.args').read_text().splitlines()
            assert len(requests) == 1, requests
            fields = json.loads(requests[0])
            assert fields.count('sideband-all') == int(mode == 'banded'), (dest, fields)
            assert not any(field.startswith('packfile-uris') for field in fields), fields
            if fault:
                assert Path(str(capture)+'.injected').read_text() == fault
            if fault and fault != 'keepalive':
                assert result.returncode == 128 and not (root/dest).exists(), (fault, result)
                return
            # Compare option bytes exactly; duplicate wants are a separate planner decision.
            first = next(i for i, field in enumerate(fields) if field.startswith('want '))
            assert fields[first] == 'want '+tip.decode()+'\n', fields
            if case == 'deepen':
                # A ready response to the first have can finish without done.
                assert fields[first+1] == 'have '+tip.decode()+'\n', fields
            else:
                assert fields[-1] == 'done\n', fields
            rows.append(fields[:first])
        assert result.returncode == 0, (dest, rows, result.stderr[:250])
        for row in rows:
            for i, value in enumerate(row):
                if value.startswith('agent='):
                    assert value.startswith('agent=git/' if tool == git else 'agent=fori/'), value
                    row[i] = 'agent'
                if value.startswith('session-id='):
                    assert len(value) > len('session-id=')
                    row[i] = 'session-id'
        if case != 'list':
            assert setup('-C', dest, 'rev-parse', 'HEAD') == tip
            setup('-C', dest, 'fsck', '--strict')
            if case == 'deepen':
                assert setup('-C', dest, 'rev-list', '--count', 'HEAD') == b'2'
                assert (root/dest/'.git/shallow').read_bytes() == parent+b'\n'
            if case == 'depth':
                assert (root/dest/'shallow').read_bytes() == tip+b'\n'
            if case == 'filter':
                ids = setup('-C', dest, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)')
                assert blob not in ids.splitlines()
        return rows, result.stdout

    for fmt in ('sha1', 'sha256'):
        source = 'src-'+fmt
        setup('init', '-qb', 'main', '--object-format='+fmt, source)
        setup('-C', source, 'commit', '--allow-empty', '-qm', 'tip')
        setup('-C', source, 'config', 'uploadpack.advertiseBundleURIs', 'true')
        setup('-C', source, 'config', 'transfer.advertiseSID', 'true')
        tip = setup('-C', source, 'rev-parse', 'HEAD')
        for mode in (['minimal', 'full'] if fmt == 'sha1' else ['full']):
            for case in ('list', 'clone', 'options', 'sid', 'bundle'):
                name = '-'.join([fmt, mode, case])
                want = run(git, case, mode, 'git-'+name)
                got = run(client, case, mode, name)
                assert got == want, (name, got, want)
                print(name, 'paired', got[0], flush=True)
        setup('-C', source, 'commit', '--allow-empty', '-qm', 'parent')
        parent = setup('-C', source, 'rev-parse', 'HEAD')
        (root/source/'file').write_text('filtered content\n')
        setup('-C', source, 'add', 'file')
        setup('-C', source, 'commit', '-qm', 'child')
        tip = setup('-C', source, 'rev-parse', 'HEAD')
        blob = setup('-C', source, 'rev-parse', 'HEAD:file')
        setup('-C', source, 'config', 'uploadpack.allowFilter', 'true')
        for mode in ('plain', 'banded'):
            setup('-C', source, 'config', 'uploadpack.allowSidebandAll', str(mode == 'banded'))
            for case in ('clone', 'depth', 'filter', 'deepen'):
                name = '-'.join([fmt, mode, case])
                want = run(git, case, mode, 'git-'+name)
                got = run(client, case, mode, name)
                assert got == want, (name, got, want)
                print(name, 'paired', got[0][-1], flush=True)
        if client != git and fmt == 'sha1':
            run(client, 'clone', 'banded', 'live', 'keepalive')
            print('banded keepalive and progress passed')
            for fault in ('plain', 'uri', 'fatal', 'band', 'cut'):
                name = 'retry-'+fault
                run(client, 'clone', 'banded', name, fault)
                run(client, 'clone', 'banded', name)
                print(fault, 'refused, clean retry', flush=True)


if __name__ == '__main__':
    if Path(sys.argv[0]).name == 'capture':
        service()
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
