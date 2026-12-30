"""Exercise local, file and SSH archive publication with disposable peer writers."""
import os
from pathlib import Path
import stat
import subprocess as sp
import sys
import tempfile
import time


def serve():
    root = Path(os.environ['HOME'])
    mode = os.environ['MODE']
    target = root/'caller/out/head.tar'
    (root/'started').touch()
    request = bytearray()
    while True:
        prefix = sys.stdin.buffer.read(4)
        size = int(prefix, 16)
        request.extend(prefix)
        if size == 0:
            break
        assert 4 <= size <= 65520
        request.extend(sys.stdin.buffer.read(size - 4))
    data = sp.check_output([os.environ['SERVER'], 'upload-archive', root/'source'], input=request,
                           env=dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1'), timeout=10)
    assert data.startswith(b'0008ACK\n0000') and data.endswith(b'0000')
    out = sys.stdout.buffer
    out.write(data[:-4])
    out.flush()
    if mode == 'cut':
        return
    if mode == 'fatal':
        out.write(b'0009\x03bad\n')
        return
    if mode == 'replace':
        peer = root/'peer'
        peer.write_bytes(b'peer')
        peer.replace(target)
    elif mode == 'remove':
        target.unlink()
    elif mode == 'move':
        target.parent.rename(root/'moved')
        target.parent.mkdir()
        target.write_bytes(b'peer')
    elif mode in ('create', 'edit'):
        target.write_bytes(b'peer')
    elif mode == 'draft':
        # Do not send the last flush until the payload has reached the open draft.
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            drafts = list(target.parent.glob('tmp_fori_*'))
            if len(drafts) == 1 and drafts[0].stat().st_size == int(os.environ['SIZE']):
                with drafts[0].open('r+b') as file:
                    file.write(b'peer')
                break
            time.sleep(0.01)
        else:
            raise AssertionError('missing archive draft')
    out.write(b'0000')
    if mode == 'trailing':
        out.write(b'extra')
    out.flush()
    if mode == 'late':
        sys.exit(7)


def check(root, client):
    git = os.environ['FORI_GIT']
    service = root/'service'
    service.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve\n')
    service.chmod(0o700)
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', SERVER=git, DRIVER=str(Path(__file__).resolve()),
               GIT_SSH_COMMAND=str(service), GIT_SSH_VARIANT='ssh')

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    setup('init', '-qb', 'main', 'source')
    setup('init', '-qb', 'main', 'caller')
    (root/'source/file').write_bytes(b'archive data\n')
    setup('-C', 'source', 'add', 'file')
    setup('-C', 'source', 'commit', '-qm', 'one')
    expected = setup('-C', 'source', 'archive', 'HEAD')
    env['SIZE'] = str(len(expected))
    target = root/'caller/out/head.tar'
    target.parent.mkdir()
    started = root/'started'

    def invoke(tool, remote, mode, output='out/head.tar'):
        started.unlink(missing_ok=True)
        service_args = [] if remote.startswith('alias:') else ['--exec=' + str(service)]
        return sp.run([tool, '-C', 'caller', 'archive', '--remote='+remote, *service_args, '-o', output, 'HEAD'],
                      env=dict(env, MODE=mode), cwd=root, capture_output=True, timeout=15)

    cases = {'local': '../source', 'file': (root/'source').as_uri(), 'ssh': 'alias:project'}
    for label, remote in cases.items():
        for existing in (False, True):
            for tool in (git, client):
                target.unlink(missing_ok=True)
                if existing:
                    target.write_bytes(b'keep')
                    target.chmod(0o640)
                result = invoke(tool, remote, 'ok')
                assert result.returncode == 0 and not result.stdout and started.exists(), (label, result.stderr[:180])
                assert target.read_bytes() == expected and list(target.parent.iterdir()) == [target]
                if existing:
                    assert stat.S_IMODE(target.stat().st_mode) == 0o640
        print(label, 'new and existing paired', flush=True)
    # Use the real upload-archive to distinguish the selected repository from a local namesake.
    gitdir = root/'caller/.git'
    for kind in ('branches', 'remotes'):
        (gitdir/kind).mkdir(exist_ok=True)
    (gitdir/'remotes/old').write_text('URL: ../source\nURL: ../missing\n')
    (gitdir/'branches/branch').write_text((root/'source').as_uri()+'#main\n')
    for alias in ('old', 'branch', 'named'):
        setup('init', '-qb', 'empty', 'caller/'+alias)
    setup('-C', 'caller', 'remote', 'add', 'named', '../source')
    setup('-C', 'caller', 'remote', 'set-url', '--push', 'named', '../missing')
    setup('-C', 'caller', 'worktree', 'add', '--orphan', '-b', 'topic', '../linked')
    server_env = dict(env, PATH=setup('--exec-path').decode().strip()+':'+env['PATH'])
    for context in ('caller', 'linked'):
        for alias in ('old', 'branch', 'named'):
            for tool in (git, client):
                result = sp.run([tool, '-C', context, 'archive', '--remote='+alias, 'HEAD'], env=server_env,
                                cwd=root, capture_output=True, timeout=15)
                assert result.returncode == 0 and result.stdout == expected, (context, alias, result.stderr[:190])
            print(context, alias, 'repository selection paired', flush=True)
    if client == Path(git).resolve():
        return
    for label, remote in cases.items():
        for existing in (False, True):
            modes = ['cut', 'fatal', 'late', 'trailing', 'draft'] + (['edit', 'replace', 'remove', 'move'] if existing else ['create'])
            for mode in modes:
                target.unlink(missing_ok=True)
                if existing:
                    target.write_bytes(b'keep')
                result = invoke(client, remote, mode)
                assert result.returncode == (1 if mode == 'fatal' else 128) and not result.stdout and started.exists(), (label, mode, result.returncode)
                actual = target.read_bytes() if target.exists() else None
                wanted = b'keep' if existing else None
                if mode in ('create', 'edit', 'replace', 'move'):
                    wanted = b'peer'
                elif mode == 'remove':
                    wanted = None
                assert actual == wanted, (label, mode, existing, actual and actual[:12])
                if mode == 'move':
                    moved = root/'moved'
                    assert (moved/'head.tar').read_bytes() == b'keep'
                    target.unlink()
                    target.parent.rmdir()
                    moved.rename(target.parent)
                    # The pinned directory moved. Never unlink by the old pathname.
                    for draft in target.parent.glob('tmp_fori_*'):
                        assert draft.read_bytes() == expected
                        draft.unlink()
                if mode == 'draft':
                    draft, = target.parent.glob('tmp_fori_*')
                    assert draft.read_bytes() == b'peer' + expected[4:]
                    draft.unlink()
                assert not list(target.parent.glob('tmp_fori_*'))
                retry = invoke(client, remote, 'ok')
                assert retry.returncode == 0 and target.read_bytes() == expected, (mode, retry.stderr[:160])
        print(label, '15 failures and retries passed', flush=True)
    target.unlink()
    for kind in ('symlink', 'hardlink', 'fifo', 'metadata'):
        name = 'out/head.tar'
        if kind == 'symlink':
            target.symlink_to(root/'source/file')
        elif kind == 'hardlink':
            os.link(root/'source/file', target)
        elif kind == 'fifo':
            os.mkfifo(target)
        else:
            name = '.git/HEAD'
        result = invoke(client, '../source', 'ok', name)
        assert result.returncode != 0 and not started.exists(), kind
        assert (root/'source/file').read_bytes() == b'archive data\n'
        target.unlink(missing_ok=True)
    assert setup('-C', 'caller', 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    print('symlink, hardlink, FIFO and metadata refused before launch')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve()
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
