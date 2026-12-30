"""Compare raw v2 command headers with an upload-pack that limits its offer."""
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def packet(body):
    return b'%04x' % (len(body)+4) + body


PROGRESS = {
    'keepalive': [b'', b'progress\n'],
    'empty': [b'', b''],
    'split': [b'first ', b'', b'part', b'\nsecond\n'],
    'boundary': [b'cross ', b'section\n'],
    'marker': [b'at delimiter'],
    'updates': [b'one\rtwo\r\n\n'],
    'control': [b'warning: a\x07b\x1b[2K\n'],
    'colour': [b'warning: activity\n'],
    'allowed': [b'cursor \x1b[2K\n'],
    'pack-split': [b'first ', b'line\nsecond\n'],
    'pack-updates': [b'one\rtwo', b'\r\n'],
    'pack-blank': [b'', b'\n'],
    'pack-control': [b'warning: a\x07b\x1b[2K\n'],
    'pack-allowed': [b'cursor \x1b[2K\n'],
    'pack-colour': [b'warning: activity\n'],
    'pack-end': [b'last line'],
    'pack-packets-only': [b'packet trace\n'],
    'pack-binary-only': [b'binary trace\n'],
}


def pack_response(data, fault):
    header = packet(b'\x01packfile\n')
    assert data.startswith(header)
    data = data[len(header):]
    raw = bytearray()
    while data != b'0000':
        n = int(data[:4], 16)
        assert n >= 5 and data[4] == 1
        raw.extend(data[5:n])
        data = data[n:]
    assert raw.startswith(b'PACK') and len(raw) < 65515
    Path(os.environ['CAPTURE']+'.sent').write_bytes(raw)
    if fault == 'pack-invalid':
        return header + packet(b'\x01invalid-private-body') + b'0000'
    if fault == 'pack-unknown':
        return header + packet(b'\x04invalid-private-body') + b'0000'
    if fault == 'pack-wrong-prefix':
        return (header + packet(b'\x01PAC') + packet(b'\x01Xinvalid-private-body')
                + packet(b'\x01'+raw) + b'0000')
    if fault == 'pack-partial-fatal':
        return (header + packet(b'\x01PA') + packet(b'\x02before failure')
                + packet(b'\x03private-failure') + b'0000')
    if fault == 'pack-fatal':
        return header + packet(b'\x01'+raw) + packet(b'\x02before failure\n') + packet(b'\x03private-failure') + b'0000'
    if fault == 'pack-private':
        parts = [b'location https:/', b'/private.invalid/path\nnormal\n']
    elif fault == 'pack-overflow':
        parts = [b'x'*40000, b'y'*40000+b'discard\nnormal\n']
    else:
        parts = PROGRESS[fault]
    # Interleave primary bytes with diagnostics, including the signature itself.
    first, rest = parts[0], parts[1:]
    return (header + packet(b'\x01P') + packet(b'\x02'+first) + packet(b'\x01A') + packet(b'\x02')
            + packet(b'\x01CK') + packet(b'\x01'+raw[4:])
            + b''.join(packet(b'\x02'+part) for part in rest) + b'0000')


def response(data, fault):
    if fault.startswith('pack-'):
        return pack_response(data, fault)
    if fault in ('boundary', 'marker'):
        header = packet(b'\x01shallow-info\n')
        assert data.startswith(header), data[:24]
        parts = PROGRESS[fault]
        return packet(b'\x02'+parts[0]) + header + b''.join(packet(b'\x02'+p) for p in parts[1:]) + data[len(header):]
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
    if fault in PROGRESS:
        return b''.join(packet(b'\x02'+part) for part in PROGRESS[fault]) + data
    if fault == 'private':
        return packet(b'\x02location https:/') + packet(b'\x02/private.invalid/path\nnormal\n') + data
    if fault == 'overflow':
        return packet(b'\x02'+b'x'*40000)*2 + packet(b'\x02discard\nnormal\n') + data
    if fault == 'message-fatal':
        return packet(b'\x02before failure\n') + packet(b'\x03private-failure\n') + data
    return data


def service():
    source = sys.argv[1]
    env = dict(os.environ, GIT_PROTOCOL='version=2')
    env.pop('GIT_TRACE_PACKET', None)
    env.pop('GIT_TRACE_PACKFILE', None)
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
        if fault in ('colour', 'pack-colour'):
            args.extend(['-c', 'color.remote=always'])
        if fault in ('allowed', 'pack-allowed'):
            args.extend(['-c', 'sideband.allowControlCharacters=erase'])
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
        child = dict(env, CAPTURE=str(capture), OFFER=mode, FAULT=fault)
        trace = root/(dest+'.packets')
        pack_control = fault.startswith('pack-') and tool != git
        if fault in ('private', 'overflow', 'message-fatal') or (pack_control and fault != 'pack-binary-only'):
            child['GIT_TRACE_PACKET'] = str(trace)
        complete = fault in PROGRESS or fault in ('pack-private', 'pack-overflow')
        if pack_control and complete and fault != 'pack-packets-only':
            child['GIT_TRACE_PACKFILE'] = str(root/(dest+'.pack'))
        result = sp.run(args, env=child, cwd=root, timeout=25, capture_output=True)
        if 'GIT_TRACE_PACKET' in child:
            packets = trace.read_bytes()
            assert b'command=fetch' in packets
            assert not any(value in packets for value in (b'private.invalid', b'private-failure', b'discard',
                                                          b'invalid-private-body', b'x'*100))
            if pack_control:
                # No partial prefixes or false markers, even if a rejected body later contains PACK.
                assert b'\\1P' not in packets
                assert packets.count(b'PACK ...') == int(complete or fault == 'pack-fatal'), (fault, len(packets))
        if 'GIT_TRACE_PACKFILE' in child:
            assert Path(child['GIT_TRACE_PACKFILE']).read_bytes() == Path(str(capture)+'.sent').read_bytes()
        rows = [json.loads(line) for line in capture.read_text().splitlines()]
        if mode in ('banded', 'plain'):
            requests = Path(str(capture)+'.args').read_text().splitlines()
            assert len(requests) == 1, requests
            fields = json.loads(requests[0])
            assert fields.count('sideband-all') == int(mode == 'banded'), (dest, fields)
            assert not any(field.startswith('packfile-uris') for field in fields), fields
            if fault:
                assert Path(str(capture)+'.injected').read_text() == fault
            if fault in ('private', 'overflow', 'pack-private', 'pack-overflow'):
                assert result.stderr == b'remote: <redacted>        \nremote: normal        \n', result.stderr[:100]
            elif fault and fault not in PROGRESS:
                assert result.returncode == 128 and not (root/dest).exists(), (fault, result)
                if fault in ('message-fatal', 'pack-fatal'):
                    assert result.stderr.startswith(b'remote: before failure        \n')
                    assert b'private-failure' not in result.stderr
                if fault == 'pack-partial-fatal':
                    assert result.stderr.startswith(b'remote: before failure\n')
                    assert b'private-failure' not in result.stderr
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
        return rows, result.stdout, result.stderr if fault in PROGRESS else b''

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
        if fmt == 'sha1':
            for fault in PROGRESS:
                case = 'depth' if fault in ('boundary', 'marker') else 'clone'
                want = run(git, case, 'banded', 'git-live-'+fault, fault)
                got = run(client, case, 'banded', 'live-'+fault, fault)
                assert got == want, (fault, got, want)
                print('progress', fault, 'paired', repr(got[-1]), flush=True)
        if client != git and fmt == 'sha1':
            for fault in ('private', 'overflow', 'pack-private', 'pack-overflow'):
                run(client, 'clone', 'banded', 'live-'+fault, fault)
                print(fault, 'redacted, next line intact')
            for fault in ('plain', 'uri', 'fatal', 'band', 'cut', 'message-fatal',
                          'pack-invalid', 'pack-unknown', 'pack-wrong-prefix', 'pack-partial-fatal', 'pack-fatal'):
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
