"""Compare helper snapshots whose list leaves some or all object IDs to import."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_namespaces import BASE, BRANCHES, LABELS, MAIN, PRIVATE, SIDE, TIP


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
        if mode not in ('direct', 'mixed-direct', 'direct-tags'):
            out.write(b'refspec '+BRANCHES+b'\n')
            if mode not in ('one', 'heads'):
                out.write(b'refspec '+LABELS+b'\n')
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
                listed = (root/'rows').read_bytes().splitlines()
                rows = [b'? '+line.split()[1] for line in listed]
                if mode.startswith('mixed'):
                    rows[0] = listed[0]
                if mode == 'mixed-tag':
                    rows[-1] = listed[-1]
                if mode == 'one':
                    rows = rows[:1]
                if mode in ('heads', 'direct', 'mixed-direct'):
                    rows = rows[:2]
                if mode == 'known-wrong':
                    rows[1] = listed[0].split()[0]+b' '+SIDE
                if mode == 'null':
                    rows[0] = b'0'*len(listed[0].split()[0])+b' '+MAIN
                if mode == 'duplicate':
                    rows.append(listed[0])
                if mode == 'reverse':
                    rows.reverse()
                rows.append(b'@'+MAIN+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                key = {frozenset([MAIN]): 'main', frozenset([SIDE]): 'side', frozenset([BASE]): 'base',
                       frozenset([MAIN, SIDE]): 'heads', frozenset([MAIN, SIDE, BASE, TIP]): 'full'}[frozenset(names)]
                if mode == 'direct-tags':
                    key = 'direct-side'
                if mode in ('direct', 'mixed-direct', 'public'):
                    key = 'direct'
                if mode in ('missing', 'wrong-name'):
                    key = mode
                if mode == 'extra':
                    key = 'full'
                stream = (root/key).read_bytes()
                out.write(stream[:-5] if mode == 'cut' else stream)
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
    helper = root/'git-remote-discover'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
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
    setup('-C', 'source', 'tag', 'release/current')
    rows = setup('-C', 'source', 'show-ref')
    (root/'rows').write_bytes(rows)
    tips = {name: oid for oid, name in map(bytes.split, rows.splitlines())}
    assert list(tips) == [MAIN, SIDE, BASE, TIP]
    export = ['-C', 'source', 'fast-export', '--use-done-feature']
    for key, refs in [('main', [MAIN]), ('side', [SIDE]), ('base', [BASE]), ('heads', [MAIN, SIDE]),
                      ('full', list(tips)), ('missing', [MAIN, SIDE, BASE])]:
        (root/key).write_bytes(setup(*export, b'--refspec='+BRANCHES, b'--refspec='+LABELS, *refs))
    (root/'direct').write_bytes(setup(*export, MAIN, SIDE))
    (root/'direct-side').write_bytes(setup(*export, SIDE))
    (root/'wrong-name').write_bytes((root/'full').read_bytes().replace(PRIVATE+b'tags/base', PRIVATE+b'tags/other'))

    def invoke(tool, mode, flags):
        log.write_bytes(b'')
        result = sp.run([tool, '-c', 'protocol.discover.allow=always', 'clone', '-q', *flags,
                         'discover::'+mode, 'copy'], cwd=root, env=env, capture_output=True, timeout=20)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, calls, result.stderr[:180])
        return result, [c[7:] for c in calls if c.startswith(b'import ')]

    def pair(mode, *flags):
        states = []
        selected = BASE if 'base' in flags else SIDE if 'topic' in flags else MAIN
        direct = mode in ('direct', 'mixed-direct', 'direct-tags')
        expected = list(tips)
        if '--single-branch' in flags or mode == 'one':
            expected = [selected]
        elif direct or mode == 'heads' or '--no-tags' in flags:
            expected = [MAIN, SIDE]
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, flags, tool.name, result.stderr[:240], names)
            assert set(names) == set(expected), (mode, flags, names)
            if tool != git:
                assert len(names) == len(expected), names
            assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tips[selected]+b'\n'
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/private')
            mapped = [] if direct else [tips[n]+b' '+PRIVATE+n[len(b'refs/'):] for n in expected]
            assert private.splitlines() == mapped, private
            if '--single-branch' in flags:
                tags = setup('-C', 'copy', 'tag', '--list').splitlines()
                # Never infer an unknown sibling from an available commit with the same ID.
                want = [b'base'] if selected == BASE else [b'release/current'] if mode == 'mixed-tag' else []
                assert tags == want, (mode, flags, tags)
            config = sorted(setup('-C', 'copy', 'config', '--get-regexp', '^remote\\.origin\\.').splitlines())
            if '--bare' not in flags and '--mirror' not in flags:
                assert (root/'copy/data').read_bytes() == (b'new\n' if selected == MAIN else b'base\n')
            if '--single-branch' in flags and selected != MAIN:
                missing = sp.run([git, '-C', 'copy', 'cat-file', '-e', tips[MAIN]], cwd=root, env=env, timeout=10)
                assert missing.returncode == 1, 'unrequested descendant imported'
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, config, setup('-C', 'copy', 'rev-parse', '--abbrev-ref', 'HEAD')))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('one')
    pair('heads')
    pair('plain')
    pair('mixed', '--bare')
    pair('reverse', '--mirror', '--ref-format=reftable')
    pair('fallback', '--no-tags')
    pair('heads', '--single-branch', '-b', 'topic')
    pair('plain', '--single-branch', '-b', 'base', '--no-tags')
    pair('mixed-tag', '--single-branch', '-b', 'base')
    pair('direct')
    pair('mixed-direct')
    pair('plain', '--single-branch')
    pair('reverse', '--single-branch', '-b', 'base')
    pair('mixed-tag', '--single-branch')
    pair('direct-tags', '--single-branch', '-b', 'topic')
    if client == git:
        return
    for mode in ('null', 'duplicate', 'known-wrong', 'missing', 'extra', 'wrong-name', 'public', 'cut', 'late'):
        flags = ['--no-tags'] if mode in ('extra', 'public') else []
        result, names = invoke(client, mode, flags)
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.returncode, result.stderr[:180])
        assert names == ([] if mode in ('null', 'duplicate') else [MAIN, SIDE] if flags else list(tips)), (mode, names)
        if mode in ('known-wrong', 'missing', 'extra', 'wrong-name', 'public'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    print(fmt, 'nine invalid snapshots refused without publication or replay', flush=True)
    pair('fallback')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
