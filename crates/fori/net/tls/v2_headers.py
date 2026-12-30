"""Compare raw v2 command headers with an upload-pack that limits its offer."""
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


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
            if not arguments:
                header.append(data.decode('ascii'))
        if not header:
            return
        with open(env['CAPTURE'], 'a') as log:
            print(json.dumps(header), file=log)
        if mode == 'minimal' and any(h.startswith(('agent=', 'object-format=', 'session-id=')) for h in header):
            sys.exit(3)
        output.write(upload(request))
        output.flush()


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

    def run(tool, case, mode, dest):
        capture = root/(dest+'.jsonl')
        args = [tool, '-c', 'protocol.version=2']
        if case == 'sid':
            args.extend(['-c', 'transfer.advertiseSID=true'])
        if case == 'bundle':
            args.extend(['-c', 'transfer.bundleURI=true'])
        if case == 'list':
            args.extend(['ls-remote', '--heads'])
        else:
            args.extend(['clone', '-q', '--bare'])
        args.append('--upload-pack='+str(helper))
        if case in ('options', 'list', 'sid'):
            args.extend(['--server-option=one', '--server-option=two=2'])
        args.append((root/source).as_uri())
        if case != 'list':
            args.append(dest)
        result = sp.run(args, env=dict(env, CAPTURE=str(capture), OFFER=mode), cwd=root,
                        timeout=25, capture_output=True)
        rows = [json.loads(line) for line in capture.read_text().splitlines()]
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


if __name__ == '__main__':
    if Path(sys.argv[0]).name == 'capture':
        service()
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
