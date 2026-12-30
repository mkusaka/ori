"""Compare archive helper negotiation and verify output publication on failure."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time


def serve(alias, mode):
    root = Path(os.environ['HOME'])
    git = os.environ['SERVER']
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    with (root/'requests').open('ab') as log:
        def read():
            line = inp.readline()
            log.write(line)
            log.flush()
            return line

        log.write(alias.encode() + b'\n')
        assert read() == b'capabilities\n'
        if mode == 'parent':
            (root/'out').rename(root/'moved')
            (root/'out').mkdir()
        if mode in ('wire', 'both'):
            out.write(b'connect\n')
        if mode != 'wire':
            out.write(b'stateless-connect\n')
        out.write(b'option\nfetch\n\n')
        out.flush()
        cmd = read()
        while cmd.startswith(b'option '):
            out.write(b'ok\n')
            out.flush()
            cmd = read()
        if not cmd.strip():
            return
        assert cmd in (b'connect git-upload-archive\n', b'stateless-connect git-upload-archive\n'), cmd
        if mode == 'fallback':
            out.write(b'fallback\n')
            return
        out.write(b'\n')
        out.flush()
        request = bytearray()
        while True:
            prefix = inp.read(4)
            assert len(prefix) == 4
            size = int(prefix, 16)
            request.extend(prefix)
            if size == 0:
                break
            assert 4 <= size <= 65520
            row = inp.read(size - 4)
            assert row.startswith(b'argument ')
            request.extend(row)
            log.write(row)
        log.flush()
        env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
        reply = sp.check_output([git, 'upload-archive', root/'source'], input=request, env=env, timeout=10)
        assert reply.startswith(b'0008ACK\n0000') and reply.endswith(b'0000')
        if mode == 'edit':
            # Hold back the last flush until the entire payload is on disk.
            out.write(reply[:-4])
            out.flush()
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                drafts = list(root.glob('tmp_fori_*'))
                if len(drafts) == 1 and drafts[0].stat().st_size == int(os.environ['ARCHIVE_SIZE']):
                    with drafts[0].open('r+b') as draft:
                        draft.write(b'peer')
                    break
                time.sleep(0.01)
            else:
                raise AssertionError('missing archive draft')
            reply = b'0000'
        if mode == 'race':
            (root/'saved.tar').write_bytes(b'peer')
        if mode == 'bad-ack':
            reply = b'0008BAD\n' + reply[8:]
        if mode == 'cut':
            reply = reply[:-4]
        out.write(reply)
        if cmd.startswith(b'stateless-') and mode != 'no-end':
            out.write(b'0001' if mode == 'bad-end' else b'0002')
        if mode == 'extra':
            out.write(b'0000')
        out.flush()
        if mode == 'late':
            sys.exit(7)


def check(root, client):
    git = os.environ['FORI_GIT']
    env = dict(HOME=str(root), PATH=str(root) + ':' + os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), SERVER=git)
    helper = root/'git-remote-sample'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$1" "$2"\n')
    helper.chmod(0o700)
    log = root/'requests'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    def invoke(exe, remote, *args, version=2, grant=True, config=()):
        log.write_bytes(b'')
        allow = ['-c', 'protocol.sample.allow=always'] if grant else []
        for field in config:
            allow.extend(['-c', field])
        result = sp.run([exe, *allow, '-c', f'protocol.version={version}', '-C', 'caller', 'archive',
                         '--remote=' + remote, *args], cwd=root, env=env, capture_output=True, timeout=15)
        return result, log.read_text().splitlines()

    setup('init', '-qb', 'main', 'source')
    (root/'source/file').write_bytes(b'archive sample\n')
    setup('-C', 'source', 'add', 'file')
    setup('-C', 'source', 'commit', '-qm', 'first')
    setup('init', '-qb', 'start', 'caller')
    setup('-C', 'caller', 'remote', 'add', 'up', 'sample::rpc')
    expected = setup('-C', 'source', 'archive', 'HEAD')
    saved = root/'saved.tar'
    cases = {
        'wire': ('sample::wire', ['HEAD'], 2),
        'legacy': ('sample::wire', ['--prefix=x/', 'HEAD', '--', 'file'], 0),
        'both': ('sample::both', ['--format=zip', 'HEAD'], 2),
        'rpc': ('sample::rpc', ['HEAD'], 2),
        'named': ('up', ['--exec=git-upload-archive', 'HEAD'], 2),
        'file': ('up', ['--output=../saved.tar', 'HEAD'], 2),
        'zip': ('up', ['-o', '../saved.zip', 'HEAD'], 2),
        'tgz': ('up', ['-o', '../saved.tgz', 'HEAD'], 2),
        'tar.gz': ('up', ['-o', '../saved.tar.gz', 'HEAD'], 2),
        'override': ('up', ['--format=zip', '-o', '../saved.tar', 'HEAD'], 2),
        'virtual': ('sample::rpc', ['--add-virtual-file=extra:hello', 'HEAD'], 2),
        'fallback': ('sample::fallback', ['HEAD'], 2),
        'v1': ('sample::rpc', ['HEAD'], 1),
    }
    for label, (remote, args, version) in cases.items():
        results = []
        for exe in (git, client):
            result, lines = invoke(exe, remote, *args, version=version)
            assert result.returncode == (128 if label in ('fallback', 'v1') else 0), (label, result.stderr[:220])
            assert lines[:4] == [remote, 'capabilities', 'option progress false', 'option verbosity 1'], lines
            if label != 'v1':
                method = 'connect' if label in ('wire', 'legacy', 'both') else 'stateless-connect'
                assert lines[4] == method + ' git-upload-archive', lines
            if label in ('zip', 'tgz', 'tar.gz', 'file', 'override'):
                target = saved if label in ('file', 'override') else root/('saved.' + label)
                data = target.read_bytes()
                target.unlink()
                assert not result.stdout
            else:
                data = result.stdout
            if label in ('wire', 'rpc', 'named', 'file'):
                assert data == expected
            results.append((data, lines))
        assert results[0] == results[1], (label, results[0][1], results[1][1])
        print(label, 'paired', len(results[0][0]), flush=True)

    # A same-named local repository must not win over a legacy remote or a configured helper.
    metadata = root/'caller/.git'
    for kind in ('branches', 'remotes'):
        (metadata/kind).mkdir(exist_ok=True)
    (metadata/'remotes/old').write_text('URL: sample::wire\nURL: sample::fallback\n')
    (metadata/'branches/topic').write_text('sample::rpc#main\n')
    (metadata/'remotes/short').write_text('URL: seed:wire\n')
    for name in ('old', 'topic', 'short', 'rpc'):
        setup('init', '-qb', 'empty', 'caller/'+name)
    routes = [
        ('configured', 'alias', 'wire', ['remote.alias.url=wire', 'remote.alias.vcs=sample']),
        ('no-url', 'rpc', 'rpc', ['remote.rpc.vcs=sample']),
        ('explicit', 'up', 'rpc', ['remote.up.vcs=unused']),
        ('reset', 'up', 'wire', ['remote.up.url=', 'remote.up.url=sample::wire']),
        ('legacy', 'old', 'wire', []),
        ('branch', 'topic', 'rpc', []),
        ('rewrite', 'short', 'wire', ['url.sample::.insteadOf=seed:']),
        ('override', 'old', 'rpc', ['remote.old.url=sample::rpc']),
    ]
    for label, alias, mode, config in routes:
        for exe in (git, client):
            result, lines = invoke(exe, alias, 'HEAD', config=config)
            assert result.returncode == 0 and result.stdout == expected, (label, result.stderr[:160], lines[:6])
            method = 'connect' if mode == 'wire' else 'stateless-connect'
            assert lines[:5] == [alias, 'capabilities', 'option progress false', 'option verbosity 1',
                                 method+' git-upload-archive'], (label, lines)
        print('route-'+label, 'paired', flush=True)
    if client == Path(git).resolve():
        return
    output = '--output=../saved.tar'
    setup('-C', 'caller', 'config', 'remote.local.vcs', 'sample')
    setup('-C', 'caller', 'config', 'remote.local.url', 'sample::wire')
    (metadata/'remotes/reset').write_text('URL: sample::wire\nURL: \n')
    for alias, grant, config, diagnostic in [
        ('local', True, [], b'protected configuration'),
        ('up', False, ['remote.up.vcs=sample'], b'permission'),
        ('up', True, ['remote.up.vcs=sample', 'protocol.sample.allow=never'], b'explicit protocol permission'),
        ('reset', True, [], b'without a remaining URL'),
    ]:
        result, lines = invoke(client, alias, output, 'HEAD', grant=grant, config=config)
        assert result.returncode == 128 and diagnostic in result.stderr, (alias, result.stderr[:160])
        assert not lines and not result.stdout and not saved.exists(), alias
    print('unprotected, ungranted, denied and reset archive routes refused before contact', flush=True)
    before = set(root.iterdir())
    for mode in ('bad-ack', 'cut', 'no-end', 'bad-end', 'extra', 'late', 'fallback'):
        result, lines = invoke(client, 'sample::'+mode, output, 'HEAD')
        assert result.returncode != 0 and not result.stdout and not saved.exists(), (mode, lines)
        assert lines.count('stateless-connect git-upload-archive') == 1 and 'list' not in lines
        assert set(root.iterdir()) == before, mode
    (root/'out').mkdir()
    result, lines = invoke(client, 'sample::parent', '--output=../out/saved.tar', 'HEAD')
    assert result.returncode != 0 and b'output directory changed' in result.stderr, result
    for directory in ('out', 'moved'):
        (root/directory).rmdir()
    env['ARCHIVE_SIZE'] = str(len(expected))
    result, lines = invoke(client, 'sample::edit', output, 'HEAD')
    drafts = list(root.glob('tmp_fori_*'))
    assert result.returncode != 0 and not saved.exists(), (result.returncode, saved.read_bytes()[:8] if saved.exists() else None)
    assert len(drafts) == 1 and drafts[0].read_bytes() == b'peer' + expected[4:]
    drafts[0].unlink()
    del env['ARCHIVE_SIZE']
    result, lines = invoke(client, 'sample::race', output, 'HEAD')
    assert result.returncode != 0 and saved.read_bytes() == b'peer' and lines.count('capabilities') == 1
    result, lines = invoke(client, 'up', output, 'HEAD')
    assert result.returncode != 0 and not lines and saved.read_bytes() == b'peer'
    saved.unlink()
    saved.symlink_to('absent')
    result, lines = invoke(client, 'up', output, 'HEAD')
    assert result.returncode != 0 and not lines and saved.is_symlink() and not (root/'absent').exists()
    saved.unlink()
    setup('-C', 'caller', 'config', 'protocol.sample.allow', 'always')
    result, lines = invoke(client, 'up', output, 'HEAD', grant=False)
    assert result.returncode == 128 and not lines and not saved.exists()
    for arg in ('--exec=other', '--add-file=file', 'bad\nargument'):
        result, lines = invoke(client, 'up', output, arg, 'HEAD')
        assert result.returncode != 0 and not lines and not saved.exists(), (arg, lines)
    trace = root/'trace'
    env.update(GIT_TRACE_PACKET=str(trace), GIT_TRACE_REDACT='0')
    result, lines = invoke(client, 'up', output, 'HEAD')
    assert result.returncode == 0 and saved.read_bytes() == expected and not result.stdout
    if trace.exists():
        packets = trace.read_bytes()
        assert b'argument HEAD' not in packets and b'ustar' not in packets and b'archive sample' not in packets
        trace.unlink()
    assert set(root.iterdir()) == before | {saved}
    print('seven failed sessions, draft edit, competing creation, six preflight refusals and clean retry passed')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(*sys.argv[2:])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
