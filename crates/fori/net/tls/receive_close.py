"""Verify local and explicitly named receive-pack pipe ownership and child status."""
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from ssh_push import REF, URL, peer, receive, record


SERVICE = 'git-receive-pack'
EXPLICIT = '--receive-pack='+SERVICE


def serve(args):
    if os.environ['TRANSPORT'] == 'ssh':
        peer(args)
        return
    assert args == [os.environ['EXPECTED']], args
    assert os.environ.get('GIT_PROTOCOL') == ('version=1' if os.environ['VERSION'] == '1' else None)
    assert not any(name in os.environ for name in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_OBJECT_DIRECTORY'))
    assert Path.cwd() == Path(os.environ['HOME'])/'client'
    if os.environ['MODE'] == 'applied':
        record('spawn')
        sp.run([os.environ['SERVER'], 'receive-pack', *args], check=True, timeout=12)
        record('receiver succeeded')
        sys.exit(17)
    receive(os.environ['MODE'], os.environ['VERSION'])


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    tools = root/'bin'
    tools.mkdir()
    for name in (SERVICE, 'custom', 'ssh'):
        script = tools/name
        script.write_text('#!/bin/sh\nexec "$PYTHON" -B "$DRIVER" --serve "$@"\n')
        script.chmod(0o700)
    # The fixture takes over GIT_EXEC_PATH, so keep the receiver's Git children pinned too.
    env = dict(PATH=str(git.parent)+os.pathsep+os.environ['PATH'], HOME=str(root), GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid',
               PYTHON=sys.executable, DRIVER=str(Path(__file__).resolve()), SERVER=str(git),
               GIT_SSH=str(tools/'ssh'), GIT_SSH_VARIANT='ssh', FORMAT=fmt)

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=15)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'client')
    setup('-C', 'client', 'commit', '--allow-empty', '-qm', 'base')
    setup('clone', '-q', '--bare', 'client', 'receiver')
    setup('-C', 'receiver', 'config', 'receive.autoGC', 'false')
    tip = setup('-C', 'client', 'rev-parse', 'HEAD').strip()
    sub = root/'client/nested'
    sub.mkdir()
    log = root/'peer'
    trace = root/'events'
    packets = root/'packets'
    targets = {'path': '../receiver', 'file': (root/'receiver').as_uri(), 'ssh': URL}

    def run(tool, transport, mode, flags, *, version='2', plumbing=False, nested=False, configured=False):
        for receipt in (log, trace, packets):
            receipt.unlink(missing_ok=True)
        expected = '../receiver' if transport == 'path' else str(root/'receiver')
        settings = dict(env, GIT_EXEC_PATH=str(tools), GIT_TRACE2_EVENT=str(trace), GIT_TRACE_PACKET=str(packets),
                        EXPECTED=expected, TRANSPORT=transport, TIP=tip.decode(), MODE=mode, VERSION=version)
        target = targets[transport]
        options = ['-c', 'protocol.version='+version]
        if configured:
            options.extend(['-c', 'remote.test.url='+target, '-c', 'remote.test.receivepack='+SERVICE])
            target = 'test'
        command = 'send-pack' if plumbing else 'push'
        result = sp.run([tool, *options, command, '-q', *flags, target, REF], env=settings,
                        cwd=sub if nested else root/'client', capture_output=True, timeout=15)
        assert log.exists(), (tool.name, transport, mode, result.stderr[:160])
        steps = log.read_text().splitlines()
        if mode == 'applied':
            assert steps == ['spawn', 'receiver succeeded'], steps
        elif mode in ('real', 'short'):
            assert steps == ['spawn'], steps
        else:
            last = 'echo' if mode == 'echo' else 'stdout reader closed'
            assert steps == ['spawn', 'advertised', 'flush and stdin EOF', last], (tool.name, transport, steps)
        if mode == 'short':
            assert result.returncode == 128, result.stderr[:180]
            return result.returncode
        rows = [json.loads(line) for line in trace.read_bytes().splitlines()]
        parent, = [r['sid'] for r in rows if r['event'] == 'cmd_name' and r['name'] == command]
        children = [r for r in rows if r['sid'] == parent and r['event'] in ('child_start', 'child_exit')]
        if mode in ('real', 'applied'):
            # Git also starts pack-objects for a nonempty push.
            receiver, = [r for r in children if r['event'] == 'child_start' and SERVICE in ' '.join(r['argv'])]
            children = [r for r in children if r['child_id'] == receiver['child_id']]
        assert [r['event'] for r in children] == ['child_start', 'child_exit'], children
        start, end = children
        failed = mode in ('late', 'applied')
        assert start['child_id'] == end['child_id'] and end['code'] == (17 if failed else 0), end
        if failed:
            assert result.returncode > 0, result.returncode
            if plumbing:
                assert result.returncode == 17, result.returncode
        else:
            assert result.returncode == 0, (transport, mode, result.stderr[:180])
        assert not result.stdout
        if mode not in ('real', 'applied'):
            # Git's send-pack labels client packets 'git', not 'send-pack'.
            sent = [line.split(b'> ', 1)[1] for line in packets.read_bytes().splitlines() if b'> ' in line]
            assert sent == [b'0000'], sent
        return result.returncode

    def pair(transport, mode, *flags, **options):
        codes = [run(tool, transport, mode, flags, **options) for tool in (git, client)]
        if mode == 'late':
            print(fmt, transport, options, 'paired failures child=17 CLI', codes, flush=True)
        else:
            assert codes[0] == codes[1]
            print(fmt, transport, mode, flags, options, 'paired', flush=True)

    for transport in ('path', 'file'):
        pair(transport, 'guard')
        pair(transport, 'guard', EXPLICIT, version='1', nested=True)
        pair(transport, 'guard', '--dry-run', version='0')
        pair(transport, 'guard', configured=True)
        pair(transport, 'guard', plumbing=True)
        pair(transport, 'late')
        pair(transport, 'late', EXPLICIT, plumbing=True)
        pair(transport, 'short')
        if client != git:
            # A path with the standard basename is still a user-selected program.
            for program in ('custom', '../bin/'+SERVICE):
                run(client, transport, 'echo', ['--receive-pack='+program])
                print(fmt, transport, program, 'custom echo drained', flush=True)
    pair('ssh', 'guard', EXPLICIT)
    pair('ssh', 'guard', configured=True)
    pair('ssh', 'guard', EXPLICIT, plumbing=True)
    pair('ssh', 'late', EXPLICIT)
    assert setup('-C', 'receiver', 'rev-parse', 'HEAD').strip() == tip
    # Compare actual updates with fresh receivers, not just commandless fixture exits.
    shutil.copytree(root/'receiver', root/'clean')
    setup('-C', 'client', 'commit', '--allow-empty', '-qm', 'update')
    new = setup('-C', 'client', 'rev-parse', 'HEAD').strip()
    for transport in targets:
        for mode in (['real'] if transport == 'ssh' else ['real', 'applied']):
            codes = []
            for tool in (git, client):
                shutil.rmtree(root/'receiver')
                shutil.copytree(root/'clean', root/'receiver')
                codes.append(run(tool, transport, mode, [EXPLICIT]))
                assert setup('-C', 'receiver', 'rev-parse', 'HEAD').strip() == new
                setup('-C', 'receiver', 'fsck', '--strict')
                if mode == 'applied':
                    # Failure after the report does not imply rollback or authorize automatic replay.
                    run(tool, transport, 'real', [EXPLICIT])
                    assert setup('-C', 'receiver', 'rev-parse', 'HEAD').strip() == new
            if mode == 'applied':
                print(fmt, transport, 'paired committed failures child=17 CLI', codes, 'retry clean', flush=True)
            else:
                print(fmt, transport, 'real update paired', flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2:])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
