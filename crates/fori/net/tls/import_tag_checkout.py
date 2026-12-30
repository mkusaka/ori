"""Check explicit tag selection from a privately mapped helper snapshot."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_namespaces import BASE, BRANCHES, HEADS, LABELS, MAIN, PRIVATE, TAGS, TIP


ALIAS = TAGS+b'alias'
SHADOW = HEADS+b'base'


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
        if mode not in ('unmapped', 'bare-list'):
            if mode != 'heads':
                out.write(b'refspec '+LABELS+b'\n')
            out.write(b'refspec '+BRANCHES+b'\n')
        out.write(b'import\nobject-format\noption\n\n')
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
                old, new = (root/'ids').read_bytes().splitlines()
                base = {'unknown': b'?', 'mismatch': new, 'symbolic': b'@'+ALIAS}.get(mode, old)
                rows = [base+b' '+BASE, old+b' '+ALIAS, new+b' '+TIP, new+b' '+MAIN, b'@'+MAIN+b' HEAD']
                if mode == 'peel':
                    rows.insert(1, old+b' '+BASE+b'^{}')
                if mode == 'tags-only':
                    rows = rows[:3]
                if mode in ('no-head', 'bare-list'):
                    rows.pop()
                if mode == 'null-head':
                    rows[-1] = b'0'*len(new)+b' HEAD'
                if mode == 'dangling':
                    rows[-1] = b'@refs/heads/missing HEAD'
                if mode == 'tag-head':
                    rows[-1] = b'@'+BASE+b' HEAD'
                if mode in ('shadow', 'no-head', 'bare-list'):
                    rows.append(new+b' '+SHADOW)
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                key = {BASE: 'base', TIP: 'tip', SHADOW: 'shadow', ALIAS: 'alias'}[cmd[7:]]
                assert read() == b''
                if mode == 'unknown':
                    key = 'alias'  # Even a same-ID sibling cannot stand in for the requested tag.
                if mode in ('extra', 'alias', 'public', 'cut', 'head', 'bare-list'):
                    key = mode
                out.write((root/key).read_bytes())
                out.flush()
                if mode == 'late':
                    sys.exit(7)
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
    helper = root/'git-remote-tagcheckout'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for content in (b'old\n', b'new\n'):
        (root/'source/data').write_bytes(content)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    old, new = setup('-C', 'source', 'rev-parse', 'HEAD~1', 'HEAD').splitlines()
    (root/'ids').write_bytes(old+b'\n'+new+b'\n')
    for name, oid in [(BASE, old), (ALIAS, old), (TIP, new), (SHADOW, new)]:
        setup('-C', 'source', 'update-ref', name, oid)
    for key, refs in [('base', [BASE]), ('tip', [TIP]), ('shadow', [SHADOW]), ('alias', [ALIAS]),
                      ('extra', [BASE, ALIAS]), ('head', [MAIN])]:
        stream = setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+BRANCHES,
                       b'--refspec='+LABELS, *refs)
        (root/key).write_bytes(stream)
    (root/'bare-list').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', SHADOW))
    stream = (root/'base').read_bytes()
    (root/'public').write_bytes(stream.replace(PRIVATE+b'tags/', TAGS))
    (root/'cut').write_bytes(stream[:-5])

    def invoke(tool, mode, name, flags):
        log.write_bytes(b'')
        result = sp.run([tool, '-c', 'protocol.tagcheckout.allow=always', 'clone', '-q', '--single-branch',
                         '-b', name, *flags, 'tagcheckout::'+mode, 'copy'], cwd=root, env=env,
                        capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1, (mode, calls, result.stderr[:180])
        return result, [c[7:] for c in calls if c.startswith(b'import ')]

    def pair(mode, ref, *flags):
        states = []
        branch = ref == SHADOW
        tip = new if branch or ref == TIP else old
        for tool in (git, client):
            result, names = invoke(tool, mode, ref.split(b'/', 2)[2], flags)
            assert result.returncode == 0, (mode, ref, flags, tool.name, result.stderr[:240], names)
            assert names == [ref], names
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/private')
            expected = b'' if mode == 'bare-list' else tip+b' '+PRIVATE+ref[len(b'refs/'):]+b'\n'
            assert private == expected, private
            mapping = setup('-C', 'copy', 'config', '--get-all', 'remote.origin.fetch')
            dest = b'refs/remotes/origin/base' if branch else ref
            assert mapping == b'+'+ref+b':'+dest+b'\n', mapping
            head = sp.run([git, '-C', 'copy', 'symbolic-ref', '-q', 'HEAD'], cwd=root, env=env,
                          capture_output=True, timeout=10)
            assert (head.returncode, head.stdout) == ((0, SHADOW+b'\n') if branch else (1, b''))
            assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip+b'\n'
            assert (root/'copy/data').read_bytes() == (b'old\n' if tip == old else b'new\n')
            if tip == old:
                missing = sp.run([git, '-C', 'copy', 'cat-file', '-e', new], cwd=root, env=env, timeout=10)
                assert missing.returncode == 1, 'unrequested descendant imported'
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, setup('-C', 'copy', 'reflog', 'list')))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, ref, flags, states)
        print(fmt, mode, ref, flags, 'paired', flush=True)

    pair('plain', BASE)
    pair('plain', BASE, '--no-tags')
    pair('fallback', TIP, '--ref-format=reftable')
    pair('plain', TIP, '--no-tags')
    pair('plain', ALIAS, '--ref-format=reftable')
    pair('shadow', SHADOW)
    pair('shadow', SHADOW, '--no-tags')
    pair('tags-only', BASE)
    pair('tags-only', TIP, '--no-tags')
    pair('no-head', SHADOW)
    pair('bare-list', SHADOW, '--no-tags')
    if client == git:
        return
    for mode in ('null-head', 'tag-head', 'unknown', 'peel', 'symbolic', 'heads', 'unmapped', 'absent',
                 'mismatch', 'alias', 'head',
                 'public', 'extra', 'late', 'cut'):
        result, names = invoke(client, mode, 'missing' if mode == 'absent' else 'base', ['--no-tags'])
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.returncode, result.stderr[:180])
        sent = mode in ('unknown', 'mismatch', 'alias', 'head', 'public', 'extra', 'late', 'cut')
        assert names == ([BASE] if sent else []), (mode, names)
        if mode in ('unknown', 'mismatch', 'alias', 'head', 'public', 'extra'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    print(fmt, 'fifteen invalid selections refused without publication or replay', flush=True)
    pair('fallback', BASE)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
