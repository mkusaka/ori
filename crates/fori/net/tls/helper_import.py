"""Compare unmapped snapshot imports and the two wire probes around listing."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
    tip = (root/'tip').read_text().strip()
    with (root/'calls').open('a') as log:
        def read():
            line = sys.stdin.readline()
            if not line:
                sys.exit(0)
            print(line.rstrip('\n'), file=log, flush=True)
            return line.rstrip('\n')

        assert read() == 'capabilities'
        if mode not in ('plain', 'quiet', 'options', 'optional'):
            print('stateless-connect' if mode == 'rpc' else 'connect')
        if mode not in ('plain', 'quiet'):
            print('option')
        if mode == 'mapping':
            print('refspec refs/heads/*:refs/private/*')
        print('import\n', flush=True)
        probes = 0
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith('option '):
                print('unsupported' if mode in ('decline', 'optional') else 'ok', flush=True)
            elif cmd.endswith('connect git-upload-pack'):
                probes += 1
                print('' if probes == 2 and mode == 'switch' else 'fallback', flush=True)
            elif cmd == 'list':
                branch = 'refs/heads/main'
                value = tip if mode in ('known', 'reverse', 'options') else '?'
                if mode == 'mismatch':
                    value = '1'*40
                if mode == 'null':
                    value = '0'*40
                rows = [value+' '+branch, '@'+branch+' HEAD']
                if mode == 'reverse':
                    rows.reverse()
                if mode == 'another':
                    rows.append('? refs/heads/other')
                if mode == 'duplicate':
                    rows.append(rows[0])
                if mode == 'unborn':
                    rows[1] = '@refs/heads/other HEAD'
                if mode == 'format':
                    rows.insert(0, ':object-format sha256')
                print(*rows, '', sep='\n', flush=True)
            elif cmd == 'import refs/heads/main':
                # Git may request the same ref for both HEAD and its target in one batch.
                end = read()
                if end == cmd:
                    end = read()
                if mode == 'another':
                    assert end == 'import refs/heads/other'
                    end = read()
                assert not end
                stream = (root/'stream').read_bytes()
                if mode == 'cut':
                    stream = stream.removesuffix(b'done\n')
                if mode == 'extra':
                    stream = stream.removesuffix(b'done\n') + b'reset refs/heads/other\nfrom :2\n\ndone\n'
                sys.stdout.buffer.write(stream)
                sys.stdout.buffer.flush()
                if mode == 'late':
                    sys.exit(7)
                read()
                return
            else:
                raise AssertionError(cmd)


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               DRIVER=str(Path(__file__).resolve()), GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
    helper = root/'git-remote-snapshot'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', 'source')
    (root/'source/data').write_bytes(b'snapshot\n')
    setup('-C', 'source', 'add', 'data')
    setup('-C', 'source', 'commit', '-qm', 'first')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD')
    (root/'tip').write_bytes(tip)
    (root/'stream').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', 'main'))

    def invoke(tool, mode, flags=(), *, listing=False):
        log.write_bytes(b'')
        cmd = ['ls-remote', 'snapshot::'+mode] if listing else ['clone', *flags, 'snapshot::'+mode, 'copy']
        result = sp.run([tool, '-c', 'protocol.snapshot.allow=always', *cmd], cwd=root, env=env,
                        capture_output=True, timeout=15)
        return result, log.read_text().splitlines()

    def pair(mode, flags=(), *, listing=False):
        results = []
        for tool in (git, client):
            result, calls = invoke(tool, mode, flags, listing=listing)
            assert result.returncode == 0, (mode, tool.name, result.stderr[:200], calls)
            assert calls.count('capabilities') == calls.count('list') == 1, calls
            if listing:
                assert not any(c.startswith('import ') for c in calls)
            else:
                requests = calls.count('import refs/heads/main')
                assert requests in ((1, 2) if tool == git else (1,)), calls
                if requests == 2:
                    i = calls.index('import refs/heads/main')
                    assert calls[i+1] == calls[i]
                    calls.pop(i)
                assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip
                assert setup('-C', 'copy', 'rev-parse', 'origin/main') == tip
                assert setup('-C', 'copy', 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
                assert (root/'copy/data').read_bytes() == b'snapshot\n'
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(root/'copy')
            results.append((result.stdout, [c for c in calls if c]))
        assert results[0] == results[1], (mode, results)
        print(mode, flags, 'list' if listing else 'clone', 'paired', results[0][1], flush=True)

    def failures():
        for mode in ('mapping', 'switch', 'decline', 'another', 'duplicate', 'unborn', 'format', 'null',
                     'mismatch', 'cut', 'late', 'extra'):
            result, calls = invoke(client, mode, ['-v'] if mode == 'decline' else [])
            assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.stderr[:170], calls)
            assert calls.count('capabilities') == 1
            sent = mode in ('mapping', 'another', 'mismatch', 'cut', 'late', 'extra')
            assert calls.count('import refs/heads/main') == int(sent), (mode, calls)
            assert calls.count('import refs/heads/other') == int(mode == 'another'), (mode, calls)
            if mode in ('mapping', 'another', 'mismatch', 'extra'):
                assert b'imported refs do not match' in result.stderr, result.stderr
        print('twelve failed sessions without publication or replay', flush=True)
        setup('init', '-qb', 'start', 'reader')
        setup('-C', 'reader', 'commit', '-q', '--allow-empty', '-m', 'unrelated')
        before = setup('-C', 'reader', 'show-ref', '--head')
        for mode in ('switch', 'mismatch', 'late', 'extra', 'known'):
            log.write_bytes(b'')
            result = sp.run([client, '-c', 'protocol.snapshot.allow=always', '-C', 'reader', 'fetch',
                             'snapshot::'+mode, 'main:refs/heads/copy'], cwd=root, env=env,
                            capture_output=True, timeout=15)
            calls = log.read_text().splitlines()
            assert calls.count('capabilities') == 1 and calls.count('import refs/heads/main') == (mode != 'switch')
            if mode != 'known':
                assert result.returncode != 0 and setup('-C', 'reader', 'show-ref', '--head') == before, mode
                missing = sp.run([git, '-C', 'reader', 'cat-file', '-e', tip.strip()], cwd=root, env=env,
                                 capture_output=True, timeout=10)
                assert missing.returncode != 0, mode
            else:
                assert result.returncode == 0 and setup('-C', 'reader', 'rev-parse', 'copy') == tip
                assert not setup('-C', 'reader', 'for-each-ref', 'refs/heads/main')
                setup('-C', 'reader', 'fsck', '--strict')
        print('failed fetches preserved refs and objects; clean retry passed', flush=True)

    pair('plain')
    pair('fallback')
    pair('known')
    pair('reverse')
    pair('rpc')
    pair('options', ['-v', '--no-progress'])
    pair('quiet', ['-q'])
    pair('optional', ['-q'])
    pair('fallback', ['-4', '-q'])
    pair('fallback', listing=True)
    pair('known', listing=True)
    if client != git:
        failures()
        pair('known')
    dest = 'main:refs/heads/copy'
    for mode, flags, specs in [('fallback', ['--no-tags'], [dest]), ('fallback', [], [dest]),
                               ('known', [], [dest]), ('rpc', [], [dest]), ('fallback', [], []),
                               ('fallback', [], ['main'])]:
        sessions = []
        for tool in (git, client):
            setup('init', '-qb', 'start', 'empty')
            setup('-C', 'empty', 'config', 'remote.up.url', 'snapshot::'+mode)
            setup('-C', 'empty', 'config', 'remote.up.fetch', 'refs/heads/main:refs/heads/copy')
            log.write_bytes(b'')
            result = sp.run([tool, '-c', 'protocol.snapshot.allow=always', '-C', 'empty', 'fetch',
                             *flags, 'up', *specs], cwd=root, env=env,
                            capture_output=True, timeout=15)
            calls = log.read_text().splitlines()
            assert result.returncode == 0, (mode, tool.name, result.stderr[:180], calls)
            assert calls.count('capabilities') == calls.count('list') == 1, calls
            # Git requests both the explicit source and the opportunistic tracking mapping.
            duplicate = tool == git and specs == ['main']
            assert calls.count('import refs/heads/main') == (2 if duplicate else 1), calls
            if duplicate:
                pos = calls.index('import refs/heads/main')
                assert calls[pos+1] == calls[pos]
                calls.pop(pos)
            assert 'option cloning true' not in calls
            assert ('option followtags true' in calls) == (not flags and specs != ['main']), (flags, specs, calls)
            assert setup('-C', 'empty', 'rev-parse', 'refs/heads/copy') == tip
            assert (root/'empty/.git/FETCH_HEAD').read_bytes().startswith(tip.strip()+b'\t')
            setup('-C', 'empty', 'fsck', '--strict')
            refs = setup('-C', 'empty', 'for-each-ref', '--format=%(refname)').splitlines()
            if tool != git:
                assert refs == [b'refs/heads/copy'], refs
            print(tool.name, mode, flags, 'fetch refs', refs, flush=True)
            sessions.append([c for c in calls if c])
            shutil.rmtree(root/'empty')
        assert sessions[0] == sessions[1], sessions
        print(mode, flags, specs, 'fetch paired', sessions[0], flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
