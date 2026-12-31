"""Check SSH receive-pack shutdown using pipe ownership, not elapsed time."""
import json
import os
from pathlib import Path
import select
import shutil
import subprocess as sp
import sys
import tempfile


URL = 'ssh://loopback/receiver'
REF = 'HEAD:refs/heads/main'


def record(event):
    with (Path(os.environ['HOME'])/'peer').open('a') as log:
        print(event, file=log)


def peer(args):
    mode = os.environ['MODE']
    version = os.environ['VERSION']
    service = 'custom' if mode == 'echo' else 'git-receive-pack'
    options = ['-o', 'SendEnv=GIT_PROTOCOL'] if version == '1' else []
    assert args == [*options, 'loopback', service+" '/receiver'"], args
    assert os.environ.get('GIT_PROTOCOL') == ('version=1' if options else None)
    assert not any(k in os.environ for k in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_OBJECT_DIRECTORY'))
    assert Path.cwd() == Path(os.environ['HOME'])/'client'
    receive(mode, version)


def receive(mode, version):
    record('spawn')
    if mode == 'real':
        os.execv(os.environ['SERVER'], ['git', 'receive-pack', str(Path(os.environ['HOME'])/'receiver')])
    tip = os.environ['TIP'].encode()
    fmt = os.environ['FORMAT'].encode()
    row = tip+b' refs/heads/main\0report-status report-status-v2 delete-refs side-band-64k object-format='+fmt+b'\n'
    if mode == 'short':
        sys.stdout.buffer.write(b'0040broken')
        return
    out = sys.stdout.buffer
    if version == '1':
        out.write(b'000eversion 1\n')
    out.write(b'%04x'%(4+len(row))+row+b'0000')
    out.flush()
    record('advertised')
    data = sys.stdin.buffer.read(5)
    assert data == b'0000', data[:5]
    record('flush and stdin EOF')
    if mode == 'echo':
        out.write(b'0000')
        out.flush()
        record('echo')
        return
    # A commandless push has no report. Keep stdout open until its reader closes.
    # The timeout only breaks a deadlock if the client instead waits for a reply.
    poll = select.poll()
    poll.register(out, select.POLLERR | select.POLLHUP)
    if not poll.poll(5000):
        record('blocked waiting for stdout close')
        sys.exit(91)
    record('stdout reader closed')
    if mode == 'late':
        sys.exit(17)


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    ssh = root/'ssh'
    ssh.write_text('#!/bin/sh\nexec "$PYTHON" -B "$DRIVER" --serve "$@"\n')
    ssh.chmod(0o700)
    env = dict(PATH=os.environ['PATH'], HOME=str(root), GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid',
               PYTHON=sys.executable, DRIVER=str(Path(__file__).resolve()), SERVER=str(git),
               GIT_SSH=str(ssh), GIT_SSH_VARIANT='ssh', FORMAT=fmt)

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=15)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'client')
    setup('-C', 'client', 'commit', '--allow-empty', '-qm', 'base')
    setup('clone', '-q', '--bare', 'client', 'receiver')
    setup('-C', 'receiver', 'config', 'receive.autoGC', 'false')
    tip = setup('-C', 'client', 'rev-parse', 'HEAD').strip()
    sub = root/'client/sub'
    sub.mkdir()
    log = root/'peer'
    trace = root/'events'
    packets = root/'packets'

    def run(tool, mode, version='2', *, nested=False, args=(), traced=True):
        for path in (log, trace, packets):
            path.unlink(missing_ok=True)
        settings = dict(env, TIP=tip.decode(), MODE=mode, VERSION=version)
        if traced:
            settings.update(GIT_TRACE2_EVENT=str(trace), GIT_TRACE_PACKET=str(packets))
        result = sp.run([tool, '-c', 'protocol.version='+version, 'push', '-q', *args, URL, REF],
                        cwd=sub if nested else root/'client', env=settings, capture_output=True, timeout=15)
        steps = log.read_text().splitlines()
        expected = ['spawn']
        if mode not in ('real', 'short'):
            expected.extend(['advertised', 'flush and stdin EOF', 'echo' if mode == 'echo' else 'stdout reader closed'])
        assert steps == expected, (tool.name, mode, steps, result.stderr[:160])
        if mode == 'late':
            # The clients classify a late transport failure differently. Neither may succeed.
            assert result.returncode > 0 and not result.stdout, (mode, result.returncode)
        elif mode == 'short':
            assert result.returncode == 128, result.stderr[:160]
        else:
            assert result.returncode == 0 and not result.stdout, (mode, result.returncode, result.stderr[:160])
        if traced:
            rows = [json.loads(line) for line in trace.read_bytes().splitlines()]
            # A receiver can flush its trace before the parent writes its first event.
            parent, = [r['sid'] for r in rows if r['event'] == 'cmd_name' and r['name'] == 'push']
            children = [r for r in rows if r['sid'] == parent and r['event'] in ('child_start', 'child_exit')]
            if mode == 'short' and tool == git:
                # Git dies on the truncated greeting without emitting a child_exit event.
                assert [r['event'] for r in children] == ['child_start'] and children[0]['argv'][0] == str(ssh)
                return result.returncode
            assert [r['event'] for r in children] == ['child_start', 'child_exit'], children
            start, end = children
            assert start['child_id'] == end['child_id'] and start['argv'][0] == str(ssh)
            if mode != 'short':
                assert end['code'] == (17 if mode == 'late' else 0), end
                wire = packets.read_bytes().splitlines()
                sent = [line.split(b'push> ', 1)[1] for line in wire if b'push> ' in line]
                assert sent == [b'0000'], sent
                if mode == 'real':
                    received = [line.split(b'receive-pack< ', 1)[1] for line in wire if b'receive-pack< ' in line]
                    assert received == sent, received
        return result.returncode

    for mode, version, flags, nested in [('guard', '2', [], False), ('guard', '1', [], True),
                                         ('guard', '0', ['--dry-run'], False), ('late', '2', [], False),
                                         ('short', '2', [], False), ('real', '2', [], False)]:
        codes = [run(tool, mode, version, nested=nested, args=flags) for tool in (git, client)]
        if mode == 'late':
            print(fmt, mode, version, flags, 'paired failures child=17 CLI', codes, flush=True)
        else:
            print(fmt, mode, version, flags, 'paired', codes, flush=True)
    if client != git:
        run(client, 'echo', args=['--receive-pack=custom'])
        print(fmt, 'custom echo drained', flush=True)
    for tool in (git, client):
        run(tool, 'guard', traced=False)
    print(fmt, 'untraced flush and close paired', flush=True)
    assert setup('-C', 'receiver', 'rev-parse', 'HEAD').strip() == tip
    # A nonempty push still consumes the actual report and updates the receiver.
    shutil.copytree(root/'receiver', root/'clean')
    setup('-C', 'client', 'commit', '--allow-empty', '-qm', 'update')
    new = setup('-C', 'client', 'rev-parse', 'HEAD').strip()
    for tool in (git, client):
        shutil.rmtree(root/'receiver')
        shutil.copytree(root/'clean', root/'receiver')
        run(tool, 'real', traced=False)
        assert setup('-C', 'receiver', 'rev-parse', 'HEAD').strip() == new
        setup('-C', 'receiver', 'fsck', '--strict')
    print(fmt, 'real update paired', flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        peer(sys.argv[2:])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
