"""Compare tags followed from a selected branch with tags suppressed at clone time."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


MAIN = b'refs/heads/main'
TOPIC = b'refs/heads/topic'


def serve(mode):
    root = Path(os.environ['HOME'])
    inp, out = sys.stdin.buffer, sys.stdout.buffer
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
                rows = (root/'rows').read_bytes().splitlines()
                if mode in ('one', 'one-unknown'):
                    rows = [row for row in rows if not row.endswith(b' refs/heads/topic')]
                if mode == 'one-unknown':
                    rows[0] = b'? '+MAIN
                if mode == 'reverse':
                    rows = rows[2:]+rows[:2]
                if mode == 'no-peel':
                    rows = [row for row in rows if not row.endswith(b'^{}')]
                if mode == 'absent':
                    rows = [row for row in rows if not row.endswith(b' refs/tags/base')]
                if mode == 'duplicate':
                    rows.append(rows[-2])
                if mode == 'orphan':
                    rows.pop(-2)
                if mode == 'unknown':
                    # An unknown tag cannot override an existing listing for the same name.
                    rows.append(b'? refs/tags/light')
                if mode == 'foreign':
                    rows.append(rows[0].split()[0]+b' refs/notes/example')
                if mode == 'tag-head':
                    rows.append(b'@refs/tags/light HEAD')
                else:
                    rows.insert(0, b'@refs/heads/main HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                key = {frozenset([MAIN]): 'main', frozenset([TOPIC]): 'topic',
                       frozenset([MAIN, TOPIC]): 'heads'}[frozenset(names)]
                if mode in ('extra', 'substitute'):
                    key = mode
                out.write((root/key).read_bytes())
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
    helper = root/'git-remote-tagimport'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for content in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(content)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    setup('-C', 'source', 'branch', 'topic', 'HEAD~1')
    setup('-C', 'source', 'tag', 'base', 'HEAD~1')
    setup('-C', 'source', 'tag', 'light')
    setup('-C', 'source', 'tag', '-am', 'release', 'release', 'HEAD~1')
    rows = setup('-C', 'source', 'show-ref', '-d')
    (root/'rows').write_bytes(rows)
    advertised = {name: oid for oid, name in map(bytes.split, rows.splitlines())}
    assert advertised[b'refs/tags/release^{}'] == advertised[TOPIC]
    for key, refs in [('main', [MAIN]), ('topic', [TOPIC]), ('heads', [MAIN, TOPIC]),
                      ('extra', [MAIN, b'refs/tags/light']), ('substitute', [TOPIC])]:
        (root/key).write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', *refs))

    def invoke(tool, mode, flags):
        log.write_bytes(b'')
        result = sp.run([tool, '-c', 'protocol.tagimport.allow=always', 'clone', '-q', *flags,
                         'tagimport::'+mode, 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, result.stderr[:180], calls)
        return result, [c[7:] for c in calls if c.startswith(b'import ')]

    def pair(mode, *flags):
        states = []
        branch = TOPIC if 'topic' in flags else MAIN
        expected = [branch] if '--single-branch' in flags or mode in ('one', 'one-unknown') else [MAIN, TOPIC]
        tags = [] if '--no-tags' in flags or mode == 'absent' else [b'refs/tags/base']
        if '--no-tags' not in flags and branch == MAIN:
            tags.append(b'refs/tags/light')
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, flags, tool.name, result.stderr[:180], names)
            assert set(names) == set(expected), (mode, names)
            if tool != git:
                assert names == expected, names
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            tag_rows = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/tags')
            assert tag_rows.splitlines() == [advertised[tag]+b' '+tag for tag in tags], tag_rows
            for name in [b'refs/tags/release'] + ([MAIN] if branch == TOPIC else []):
                missing = sp.run([git, '-C', 'copy', 'cat-file', '-e', advertised[name]], cwd=root, env=env, timeout=10)
                assert missing.returncode == 1, name
            if '--no-tags' in flags:
                assert setup('-C', 'copy', 'config', 'remote.origin.tagOpt') == b'--no-tags\n'
            assert (root/'copy/data').read_bytes() == (b'base\n' if branch == TOPIC else b'new\n')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, setup('-C', 'copy', 'symbolic-ref', 'HEAD')))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('plain', '--single-branch')
    pair('reverse', '--single-branch', '--ref-format=reftable')
    pair('no-peel', '--single-branch', '-b', 'topic')
    pair('fallback', '--single-branch', '-b', 'main')
    pair('absent', '--single-branch', '-b', 'topic')
    pair('plain', '--no-tags')
    pair('one', '--no-tags')
    pair('one-unknown', '--no-tags')
    pair('fallback', '--no-tags', '--ref-format=reftable')
    if client == git:
        return
    for mode in ('duplicate', 'unknown', 'orphan', 'foreign', 'tag-head', 'extra', 'substitute', 'late'):
        result, names = invoke(client, mode, ['--single-branch'])
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.returncode, result.stderr[:180])
        assert names == ([MAIN] if mode in ('extra', 'substitute', 'late') else []), (mode, names)
    for flags in ([], ['--no-tags', '-b', 'main'], ['--single-branch', '-b', 'light']):
        result, names = invoke(client, 'plain', flags)
        assert result.returncode == 128 and not names and not (root/'copy').exists(), (flags, names)
    print(fmt, 'eleven refused tag snapshots without publication or replay', flush=True)
    pair('plain', '--single-branch')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
