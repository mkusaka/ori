"""Check single-branch imports selected by symbolic HEAD, not list order or tip ID."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


DEFAULT = b'refs/heads/team/stable'
OTHER = b'refs/heads/main'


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
                out.write(b'unsupported\n' if mode == 'optional' and cmd == b'option followtags true' else b'ok\n')
            elif cmd == b'connect git-upload-pack':
                out.write(b'fallback\n')
            elif cmd == b'list':
                base, tip = (root/'ids').read_bytes().splitlines()
                head = b'@'+DEFAULT+b' HEAD'
                rows = [tip+b' '+OTHER, base+b' refs/heads/master', base+b' '+DEFAULT]
                if mode == 'unknown':
                    rows = [b'? '+row.split()[1] for row in rows]
                if mode == 'wide':
                    rows.extend(tip+b' refs/heads/'+bytes([n])*900 for n in range(65, 71))
                if mode == 'mismatch':
                    rows[-1] = tip+b' '+DEFAULT
                if mode == 'absent':
                    rows.pop()
                if mode == 'direct':
                    head = base+b' HEAD'
                if mode in ('tags', 'unknown-tag', 'tag-head', 'extra-tag', 'bad-peel'):
                    tag = (root/'tag').read_bytes().strip()
                    rows.extend([tip+b' refs/tags/new', tag+b' refs/tags/base'])
                    rows.append(base+b' refs/tags/'+(b'new' if mode == 'bad-peel' else b'base')+b'^{}')
                if mode == 'unknown-tag':
                    rows.append(b'? refs/tags/unresolved')
                    # An unknown tag cannot carry a peel even when not selected.
                    rows.append(base+b' refs/tags/unresolved^{}')
                if mode == 'tag-head':
                    head = b'@refs/tags/base HEAD'
                if mode == 'last':
                    rows.reverse()
                rows.insert(len(rows) if mode == 'last' else 0, head)
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                name = cmd[7:]
                while cmd:
                    assert cmd == b'import '+name, cmd
                    cmd = read()
                key = {DEFAULT: 'stable', OTHER: 'main'}[name]
                if mode in ('extra-tag', 'sibling'):
                    key = mode
                stream = (root/key).read_bytes()
                out.write(stream[:-5] if mode == 'cut' else stream)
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
    helper = root/'git-remote-defaultbranch'
    helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log = root/'calls'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for content in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(content)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'change')
    setup('-C', 'source', 'branch', 'team/stable', 'HEAD~1')
    setup('-C', 'source', 'branch', 'master', 'HEAD~1')
    setup('-C', 'source', 'tag', '-am', 'annotated', 'base', 'HEAD~1')
    setup('-C', 'source', 'tag', 'new')
    (root/'tag').write_bytes(setup('-C', 'source', 'rev-parse', 'refs/tags/base'))
    ids = setup('-C', 'source', 'rev-parse', 'HEAD~1', 'HEAD')
    (root/'ids').write_bytes(ids)
    base, tip = ids.splitlines()
    for key, refs in [('stable', ['team/stable']), ('main', ['main']), ('sibling', ['master']),
                      ('extra-tag', ['team/stable', 'refs/tags/base'])]:
        (root/key).write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', *refs))

    def invoke(tool, mode, flags):
        log.write_bytes(b'')
        result = sp.run([tool, '-c', 'protocol.defaultbranch.allow=always', '-c', 'init.defaultBranch=master',
                         'clone', '-q', '--single-branch', *flags, 'defaultbranch::'+mode, 'copy'],
                        cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (mode, result.stderr[:160], calls)
        return result, calls

    def pair(mode, *flags):
        states = []
        branch = OTHER if '-b' in flags else DEFAULT
        short = branch[len(b'refs/heads/'):]
        for tool in (git, client):
            result, calls = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, tool.name, result.stderr[:180], calls)
            imports = [c for c in calls if c.startswith(b'import ')]
            # Git asks for HEAD and its target. The snapshot importer requests the target once.
            assert imports == [b'import '+branch]*(2 if tool == git and branch == DEFAULT else 1), calls
            assert calls.count(b'option followtags true') == 1
            assert calls.index(b'option followtags true') < calls.index(b'list')
            assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').strip() == branch
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == (base if branch == DEFAULT else tip)
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            assert len(refs.splitlines()) == (3 if branch == DEFAULT else 2), refs
            mapping = setup('-C', 'copy', 'config', '--get-all', 'remote.origin.fetch')
            assert mapping == b'+'+branch+b':refs/remotes/origin/'+short+b'\n', mapping
            if '--no-tags' in flags:
                assert setup('-C', 'copy', 'config', 'remote.origin.tagOpt') == b'--no-tags\n'
            if branch == DEFAULT:
                missing = sp.run([git, '-C', 'copy', 'cat-file', '-e', tip], cwd=root, env=env, timeout=10)
                assert missing.returncode == 1, missing.returncode
            if '--no-checkout' not in flags:
                assert (root/'copy/data').read_bytes() == (b'base\n' if branch == DEFAULT else b'new\n')
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, mapping, [c for c in calls if not c.startswith(b'import ')]))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('plain')
    pair('last', '--ref-format=reftable')
    pair('unknown')
    pair('wide', '--no-checkout')
    pair('optional')
    pair('fallback', '--no-tags')
    pair('tags', '--no-tags')
    pair('tags', '--no-tags', '-b', 'main')
    if client == git:
        return
    for mode in ('absent', 'direct', 'bad-peel', 'tag-head', 'unknown-tag', 'mismatch', 'sibling', 'extra-tag', 'cut', 'late'):
        flags = [] if mode == 'unknown-tag' else ['--no-tags']
        if mode == 'tag-head':
            flags.extend(['-b', 'main'])
        result, calls = invoke(client, mode, flags)
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.stderr[:180], calls)
        sent = mode in ('mismatch', 'sibling', 'extra-tag', 'cut', 'late')
        assert [c for c in calls if c.startswith(b'import ')] == ([b'import '+DEFAULT] if sent else []), calls
        if mode in ('mismatch', 'sibling', 'extra-tag'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    print(fmt, 'ten rejected snapshots without publication or replay', flush=True)
    pair('plain')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
