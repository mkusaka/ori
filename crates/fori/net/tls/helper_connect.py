"""Compare native helper mode selection, including an explicit connect fallback."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
    with (root/'requests').open('a') as log:
        def read():
            line = input()
            print(line, file=log, flush=True)
            return line

        assert read() == 'capabilities'
        print('connect')
        if mode != 'only':
            print('option')
        if mode not in ('only', 'none'):
            print('fetch\npush')
        print(flush=True)
        listed = False
        while cmd := read():
            if cmd.startswith('option '):
                print('unsupported' if mode == 'decline' else 'ok', flush=True)
            elif cmd.startswith('connect '):
                assert cmd in ('connect git-upload-pack', 'connect git-receive-pack')
                if mode == 'greeting':
                    # One write: a buffered connect reader must preserve the first packet.
                    row = (root/'tip').read_bytes().strip() + b' refs/heads/main\0multi_ack\n'
                    sys.stdout.buffer.write(b'\n%04x' % (len(row) + 4) + row + b'0000')
                    sys.stdout.buffer.flush()
                    assert sys.stdin.buffer.read(4) == b'0000'
                    return
                if mode in ('wire', 'only'):
                    print(flush=True)
                    service = cmd.split()[1]
                    os.execlp(service, service, root/'source')
                if mode == 'cut':
                    return
                if mode == 'invalid':
                    print('fallback please', flush=True)
                elif mode == 'trailing':
                    print('fallback\nextra', flush=True)
                elif mode == 'switch' and listed:
                    print(flush=True)
                else:
                    print('fallback', flush=True)
            elif cmd in ('list', 'list for-push'):
                listed = True
                if cmd == 'list':
                    print('@refs/heads/main HEAD')
                    print((root/'tip').read_text().strip(), 'refs/heads/main')
                print(flush=True)
            elif cmd.startswith('fetch '):
                while read():
                    pass
                if mode != 'missing':
                    shutil.copytree(root/'source/.git/objects', Path(os.environ['GIT_DIR'])/'objects', dirs_exist_ok=True)
                print(flush=True)
            elif cmd.startswith('push '):
                assert cmd.endswith(':refs/heads/new') and not read()
                if mode == 'lost':
                    return
                print('ok refs/heads/new\n', flush=True)
            else:
                raise AssertionError(cmd)


def check(root, client):
    git = os.environ['FORI_GIT']
    env = dict(HOME=str(root), PATH=str(root) + ':' + os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()))
    helper = root/'git-remote-sample'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'requests'

    def setup(*args):
        return sp.check_output([git, *args], env=env, cwd=root, stderr=sp.PIPE, timeout=10)

    env['PATH'] = str(root) + ':' + setup('--exec-path').decode().strip() + ':' + os.environ['PATH']
    setup('init', '-qb', 'main', 'source')
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'initial')
    tip = setup('-C', 'source', 'rev-parse', 'HEAD')
    (root/'tip').write_bytes(tip)

    def invoke(exe, *args):
        log.write_text('')
        result = sp.run([exe, '-c', 'protocol.sample.allow=always', *args], cwd=root, env=env,
                        capture_output=True, timeout=12)
        return result, log.read_text().splitlines()

    cases = {
        'list': ['ls-remote', '--symref', 'sample::batch'],
        'clone': ['clone', '-v', '--no-progress', 'sample::batch', 'copy'],
        'fetch': ['-C', 'empty', 'fetch', '-q', 'sample::batch', 'main:refs/heads/copy'],
        'push': ['-C', 'source', 'push', '-q', 'sample::batch', 'main:refs/heads/new'],
        'wire': ['clone', '-v', '--no-progress', 'sample::wire', 'copy'],
        'only': ['clone', '-v', '--no-progress', 'sample::only', 'copy'],
        'greeting': ['ls-remote', 'sample::greeting'],
        'push-preview': ['-C', 'source', 'push', '-q', '--dry-run', 'sample::batch', 'main:refs/heads/new'],
    }
    for label, args in cases.items():
        results = []
        for exe in (git, client):
            if label == 'fetch':
                setup('init', '-qb', 'start', 'empty')
            result, lines = invoke(exe, *args)
            assert result.returncode == 0, (label, result.stderr[:200], lines)
            results.append(result.stdout)
            push = label.startswith('push')
            connect = 'connect git-receive-pack' if push else 'connect git-upload-pack'
            assert lines.count('capabilities') == 1 and lines[0] == 'capabilities'
            if label != 'only':
                verbosity = 0 if push or label == 'fetch' else 2 if label in ('clone', 'wire') else 1
                assert lines[1:3] == ['option progress false', f'option verbosity {verbosity}'], lines
                assert lines.index(connect) > 2 and lines.count('option progress false') == 1
            if label in ('wire', 'only', 'greeting'):
                assert lines[-1] == connect and 'list' not in lines, lines
            else:
                listing = 'list for-push' if push else 'list'
                assert lines.count(listing) == 1 and lines.index(connect) < lines.index(listing), lines
                actions = [row for row in lines if row.startswith(('fetch ', 'push '))]
                if label == 'push-preview' and Path(exe).resolve() == Path(git).resolve():
                    # Git delegates preview to the helper. Native preview must never send an update.
                    assert len(actions) == 1 and lines.index('option dry-run true') < lines.index(actions[0]), lines
                elif label in ('list', 'push-preview'):
                    assert not actions, lines
                else:
                    probes = [i for i, row in enumerate(lines) if row == connect]
                    assert len(probes) == 2 and lines.index(listing) < probes[1] < lines.index(actions[0]), lines
                    if push:
                        assert len(actions) == 1 and actions[0].endswith(':refs/heads/new'), lines
                    else:
                        # Git can repeat the same request for HEAD; compare the actual want set.
                        assert set(actions) == {'fetch ' + tip.strip().decode() + ' refs/heads/main'}, lines
            if label in ('clone', 'wire', 'only'):
                assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(root/'copy')
            if label == 'fetch':
                assert setup('-C', 'empty', 'rev-parse', 'copy') == tip
                setup('-C', 'empty', 'fsck', '--strict')
                shutil.rmtree(root/'empty')
        assert results[0] == results[1], label
        if label in ('list', 'greeting'):
            assert tip.strip() + b'\trefs/heads/main\n' in results[0]
        print(label, 'paired', flush=True)

    # transport_get selects scheme::address after reading remote.<name>.vcs.
    other = root/'git-remote-other'
    other.write_text('#!/bin/sh\necho unexpected >>"$HOME/requests"\nexit 1\n')
    other.chmod(0o700)
    common = ['-c', 'remote.named.vcs=other', '-c', 'protocol.other.allow=always']
    for label, flags in [
        ('explicit', ['-c', 'remote.named.url=sample::wire']),
        ('rewritten', ['-c', 'remote.named.url=short:wire', '-c', 'url.sample::.insteadOf=short:']),
    ]:
        for exe in (git, client):
            result, lines = invoke(exe, *common, *flags, 'ls-remote', 'named', 'refs/heads/main')
            assert result.returncode == 0 and result.stdout == tip.rstrip()+b'\trefs/heads/main\n', (
                label, result.stderr[:160], lines)
            assert lines == ['capabilities', 'option progress false', 'option verbosity 1',
                             'connect git-upload-pack'], lines
        print(label, 'helper precedence paired', flush=True)
    # remove_ext_force strips through a doubled first colon even without a scheme.
    routed = root/'git-remote-routed'
    routed.write_text('#!/bin/sh\nprintf "%s\\n" "$1" "$2" >"$HOME/address"\nexec git-remote-sample "$1" wire\n')
    routed.chmod(0o700)
    for address, expected in [('path/name::file', 'file'), ('a_b::one::two', 'one::two'),
                              ('ssh://[::1]/repo', 'ssh://[::1]/repo'), ('host:one::two', 'host:one::two')]:
        for exe in (git, client):
            recorded = root/'address'
            recorded.unlink(missing_ok=True)
            result, lines = invoke(exe, '-c', 'remote.named.vcs=routed', '-c', 'protocol.routed.allow=always',
                                   '-c', 'remote.named.url='+address, 'ls-remote', 'named', 'refs/heads/main')
            assert result.returncode == 0 and result.stdout == tip.rstrip()+b'\trefs/heads/main\n', (
                address, result.stderr[:160], lines)
            actual = recorded.read_text().splitlines()
            assert actual == ['named', expected], (address, expected, actual)
        print(address, 'configured helper paired', flush=True)
    if client != Path(git).resolve():
        for address in ('sample::wire', 'sample::-bad', 'sample::', 'other+invalid::wire', 'ext::false'):
            result, lines = invoke(client, *common, '-c', 'protocol.sample.allow=never',
                                   '-c', 'remote.named.url='+address, 'ls-remote', 'named')
            assert result.returncode == 128 and not lines and not result.stdout, (address, lines)
        for address in ('path/name::', 'path/name::-flag', 'path/name::bad\nvalue'):
            result, lines = invoke(client, *common, '-c', 'remote.named.url='+address, 'ls-remote', 'named')
            assert result.returncode == 128 and not lines and not result.stdout, (address, lines)
            assert b'remote helper name or address' in result.stderr, result.stderr[:160]
        print('explicit invalid and denied helpers and unsafe stripped addresses refused before launch', flush=True)
    for mode in ('wire', 'batch'):
        for flags, family in [(['-4'], 'ipv4'), (['--ipv4', '-6'], 'ipv6')]:
            for exe in (git, client):
                result, lines = invoke(exe, 'clone', '-q', *flags, 'sample::'+mode, 'copy')
                assert result.returncode == 0, (mode, family, result.stderr[:160], lines)
                assert lines[:5] == ['capabilities', 'option progress false', 'option verbosity 0',
                                     'option family '+family, 'connect git-upload-pack'], lines
                assert sum(line.startswith('option family ') for line in lines) == 1, lines
                assert ('list' in lines) == (mode == 'batch'), lines
                assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(root/'copy')
            print(mode, family, 'paired', flush=True)

    if Path(git).resolve() == client:
        return
    for mode in ('only', 'decline'):
        result, lines = invoke(client, 'clone', '-6', 'sample::'+mode, 'bad')
        assert result.returncode == 128 and not (root/'bad').exists(), (mode, result.returncode, lines)
        assert not any(row.startswith(('connect ', 'list', 'fetch ')) for row in lines), lines
        assert ('option family ipv6' in lines) == (mode == 'decline'), lines
    print('missing or declined family refused before connect', flush=True)
    for mode in ('cut', 'invalid', 'trailing', 'none', 'decline', 'switch', 'missing'):
        result, lines = invoke(client, 'clone', '--progress', 'sample::'+mode, 'bad')
        assert result.returncode == 128 and not (root/'bad').exists(), (mode, result.returncode, lines)
        assert lines.count('capabilities') == 1
        assert ('list' in lines) == (mode in ('switch', 'missing')), lines
        assert any(row.startswith('fetch ') for row in lines) == (mode == 'missing'), lines
    setup('init', '-qb', 'start', 'clean')
    for mode in ('switch', 'missing'):
        result, lines = invoke(client, '-C', 'clean', 'fetch', 'sample::'+mode, 'main:refs/heads/copy')
        assert result.returncode == 128 and not setup('-C', 'clean', 'for-each-ref'), lines
        assert lines.count('connect git-upload-pack') == 2, lines
        assert not list((root/'clean/.git').rglob('*.lock'))
    for mode in ('cut', 'invalid', 'none', 'switch'):
        result, lines = invoke(client, '-C', 'source', 'push', 'sample::'+mode, 'main:refs/heads/new')
        assert result.returncode != 0 and not any(row.startswith('push ') for row in lines), lines
        assert lines.count('capabilities') == 1 and ('list for-push' in lines) == (mode == 'switch'), lines
    result, lines = invoke(client, '-C', 'source', 'push', 'sample::lost', 'main:refs/heads/new')
    assert result.returncode != 0 and sum(row.startswith('push ') for row in lines) == 1, lines
    assert lines.count('capabilities') == 1 and lines.count('connect git-receive-pack') == 2, lines
    assert setup('-C', 'source', 'rev-parse', 'HEAD') == tip
    setup('-C', 'source', 'fsck', '--strict')
    print('seven clone, two fetch, four push refusals and lost status without replay passed')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
