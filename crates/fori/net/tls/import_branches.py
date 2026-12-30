"""Compare complete multi-branch helper imports and reject incomplete snapshots."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    rows = (root/'rows').read_bytes().splitlines()
    with (root/'calls').open('ab') as log:
        def read():
            line = inp.readline()
            if not line:
                sys.exit(0)
            log.write(line)
            log.flush()
            return line.rstrip(b'\n')

        assert read() == b'capabilities'
        if mode == 'fallback':
            out.write(b'connect\n')
        out.write(b'import\noption\nobject-format\n\n')
        out.flush()
        while True:
            cmd = read()
            if not cmd:
                return
            if cmd.startswith(b'option '):
                out.write(b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                head = b'@refs/heads/main HEAD'
                if mode == 'unlisted':
                    head = b'@refs/heads/absent HEAD'
                if mode == 'unknown':
                    rows[0] = b'? '+rows[0].split(b' ')[1]
                if mode == 'mismatch':
                    rows[0] = b'1'*len(rows[0].split(b' ')[0])+b' '+rows[0].split(b' ')[1]
                if mode == 'duplicate':
                    rows.append(rows[0])
                if mode == 'tag':
                    rows.append(rows[0].split(b' ')[0]+b' refs/tags/v1')
                if mode in ('large', 'wide-missing'):
                    rows.extend(rows[0].split(b' ')[0]+b' refs/heads/'+bytes([n])*1100 for n in range(65, 69))
                if mode == 'large':
                    rows.extend(rows[0].split(b' ')[0]+b' refs/heads/'+str(n).encode()+b'x'*1100 for n in range(56))
                if mode == 'reverse':
                    rows.reverse()
                if mode != 'nohead':
                    rows.insert(len(rows) if mode == 'reverse' else 0, head)
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                key = mode if mode in ('missing', 'extra', 'swapped') else 'full'
                # The omitted feature branch is precisely the one advertised with '?'.
                stream = (root/('missing' if mode == 'unknown' else key)).read_bytes()
                if mode == 'early':
                    feature, stream = stream.split(b'\n', 1)
                    assert feature == b'feature done'
                    out.write(feature+b'\n'+b'# streaming before the rest of the batch\n'*2048)
                    out.flush()
                while cmd:
                    assert cmd.startswith(b'import refs/heads/')
                    cmd = read()
                out.write(stream)
                out.flush()
                if mode == 'late':
                    sys.exit(8)
                read()
                return
            else:
                raise AssertionError(cmd)
            out.flush()


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', DRIVER=str(Path(__file__).resolve()), FORMAT=fmt)
    helper = root/'git-remote-snapshot'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    (root/'source/data').write_bytes(b'base\n')
    setup('-C', 'source', 'add', 'data')
    setup('-C', 'source', 'commit', '-qm', 'base')
    setup('-C', 'source', 'branch', 'feature/one')
    (root/'source/data').write_bytes(b'latest\n')
    setup('-C', 'source', 'commit', '-qam', 'tip')
    # A bundle-only consumer would prefer master over the advertised main at this same ID.
    setup('-C', 'source', 'branch', 'master')
    rows = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/heads/')
    (root/'rows').write_bytes(rows)
    tips = {row.split()[1]: row.split()[0] for row in rows.splitlines()}
    full = setup('-C', 'source', 'fast-export', '--use-done-feature', '--all')
    (root/'full').write_bytes(full)
    (root/'missing').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', 'main', 'master'))
    (root/'swapped').write_bytes(full.replace(b'refs/heads/feature/one', b'refs/heads/tmp')
                                .replace(b'refs/heads/master', b'refs/heads/feature/one')
                                .replace(b'refs/heads/tmp', b'refs/heads/master'))
    setup('-C', 'source', 'branch', 'extra')
    (root/'extra').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', '--all'))

    def invoke(tool, mode, flags=(), fetch=False):
        log.write_bytes(b'')
        remote = 'snapshot::'+mode
        args = (['-C', 'reader', 'fetch', remote, 'main:refs/heads/copy'] if fetch else
                ['clone', '-q', *flags, remote, 'copy'])
        result = sp.run([tool, '-c', 'protocol.snapshot.allow=always', '-c', 'init.defaultBranch=master', *args],
                        cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, result.stderr[:190], calls)
        return result, [v[7:] for v in calls if v.startswith(b'import ')]

    def pair(mode, *flags):
        states = []
        for tool in (git, client):
            result, imports = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, flags, tool.name, result.stderr[:180], imports)
            assert set(imports) == tips.keys(), imports
            if tool != git:
                assert len(imports) == len(tips), imports
                assert log.read_bytes().count(b'option cloning true\n') == 1
            head = setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip()
            assert head == (b'refs/heads/feature/one' if '-b' in flags else b'refs/heads/main'), head
            refs = setup('-C', 'copy', 'for-each-ref', '--sort=refname', '--format=%(refname) %(objectname) %(symref)')
            assert setup('-C', 'copy', 'rev-parse', '--show-object-format').strip() == fmt.encode()
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tips[head]
            assert (root/'copy/data').read_bytes() == (b'base\n' if '-b' in flags else b'latest\n')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('full')
    pair('reverse')
    pair('fallback', '--no-tags')
    pair('full', '-b', 'feature/one')
    pair('early', '--no-tags')
    pair('full', '--ref-format=reftable')
    # Ordinary bundles have no helper HEAD. The local default disambiguates the same two tips.
    setup('-C', 'source', 'bundle', 'create', '../ordinary.bundle', '--all')
    for tool in (git, client):
        sp.run([tool, '-c', 'init.defaultBranch=master', 'clone', '-q', 'ordinary.bundle', 'copy'],
               cwd=root, env=env, timeout=15, check=True)
        assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == b'refs/heads/master'
        shutil.rmtree(root/'copy')
    print(fmt, 'ordinary bundle paired', flush=True)
    if client == git:
        return
    for mode in ('unknown', 'duplicate', 'tag', 'nohead', 'unlisted', 'large',
                 'mismatch', 'swapped', 'missing', 'extra', 'late'):
        result, imports = invoke(client, mode)
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.stderr[:180])
        assert len(imports) == (len(tips) if mode in ('unknown', 'mismatch', 'swapped', 'missing', 'extra', 'late') else 0), mode
        if mode in ('unknown', 'mismatch', 'swapped', 'missing', 'extra'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    # A selective request must not accept this helper's unconditional full stream.
    result, imports = invoke(client, 'full', ['--single-branch'])
    assert imports == [b'refs/heads/main'] and b'imported refs do not match' in result.stderr, imports
    assert result.returncode == 128 and not (root/'copy').exists()
    # The former 4 KiB refusal fixture is now in range, but the stream lacks the four extra refs.
    result, imports = invoke(client, 'wide-missing')
    assert len(imports) == len(tips)+4 and b'imported refs do not match' in result.stderr, imports
    assert result.returncode == 128 and not (root/'copy').exists()
    result, imports = invoke(client, 'full', ['--revision=main'])
    assert imports == [b'refs/heads/main'] and b'imported refs do not match' in result.stderr, imports
    assert result.returncode == 128 and not (root/'copy').exists()
    result, imports = invoke(client, 'full', ['--bare'])
    assert result.returncode == 128 and not imports and not (root/'copy').exists(), result.stderr[:160]
    setup('init', '-qb', 'start', '--object-format='+fmt, 'reader')
    result, imports = invoke(client, 'full', fetch=True)
    assert result.returncode == 128 and not imports and not setup('-C', 'reader', 'for-each-ref')
    print(fmt, 'invalid, incomplete and selective snapshots refused', flush=True)
    pair('full')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
