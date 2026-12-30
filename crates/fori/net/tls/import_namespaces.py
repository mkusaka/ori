"""Compare disjoint helper branch and tag mappings in full and selective clones."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


HEADS = b'refs/heads/'
TAGS = b'refs/tags/'
PRIVATE = b'refs/private/bridge/'
BRANCHES = HEADS+b'*:'+PRIVATE+b'heads/*'
LABELS = TAGS+b'*:'+PRIVATE+b'tags/*'
MAIN = HEADS+b'main'
SIDE = HEADS+b'topic'
BASE = TAGS+b'base'
TIP = TAGS+b'release/current'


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
        specs = [BRANCHES, LABELS]
        if mode == 'fallback':
            out.write(b'connect\n')
        if mode == 'reverse':
            specs.reverse()
        if mode == 'duplicate':
            specs.append(LABELS)
        if mode == 'same':
            specs[1] = TAGS+b'*:'+PRIVATE+b'heads/*'
        if mode == 'parent':
            specs[1] = TAGS+b'*:'+PRIVATE+b'*'
        if mode == 'child':
            specs[1] = TAGS+b'*:'+PRIVATE+b'heads/nested/*'
        if mode == 'public':
            specs[1] = TAGS+b'*:refs/tags/*'
        if mode == 'only':
            specs.pop(0)
        if mode == 'bidi':
            out.write(b'bidi-import\n')
        if mode == 'marks':
            out.write(b'export-marks guard\n')
        for spec in specs:
            out.write(b'refspec '+spec+b'\n')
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
                if mode == 'reverse':
                    rows.reverse()
                if mode == 'unknown':
                    rows[-1] = b'? '+TIP
                if mode == 'peel':
                    rows.append(rows[0].split()[0]+b' '+TIP+b'^{}')
                if mode == 'mismatch':
                    rows[-1] = rows[1].split()[0]+b' '+TIP
                if mode == 'heads':
                    rows = rows[:2]
                rows.insert(0, b'@'+MAIN+b' HEAD')
                out.write(b':object-format '+os.environ['FORMAT'].encode()+b'\n'+b'\n'.join(rows)+b'\n\n')
            elif cmd.startswith(b'import '):
                names = set()
                while cmd:
                    assert cmd.startswith(b'import ')
                    names.add(cmd[7:])
                    cmd = read()
                key = {frozenset([MAIN]): 'main', frozenset([SIDE]): 'side', frozenset([MAIN, SIDE]): 'heads',
                       frozenset([MAIN, SIDE, BASE, TIP]): 'full'}[frozenset(names)]
                if mode in ('missing', 'extra', 'wrong', 'swapped'):
                    key = mode
                if mode == 'unknown':
                    key = 'missing'  # The unknown tag must still appear at its exact destination.
                if mode == 'unsolicited':
                    key = 'full'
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
    helper = root/'git-remote-nsimport'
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
    setup('-C', 'source', 'tag', 'release/current')
    rows = setup('-C', 'source', 'show-ref')
    (root/'rows').write_bytes(rows)
    tips = {name: oid for oid, name in map(bytes.split, rows.splitlines())}
    assert list(tips) == [MAIN, SIDE, BASE, TIP]
    for key, refs in [('main', [MAIN]), ('side', [SIDE]), ('heads', [MAIN, SIDE]), ('full', list(tips)),
                      ('missing', [MAIN, SIDE, BASE])]:
        stream = setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+BRANCHES,
                       b'--refspec='+LABELS, *refs)
        (root/key).write_bytes(stream)
    full = (root/'full').read_bytes()
    (root/'wrong').write_bytes(full.replace(PRIVATE+b'tags/', TAGS))
    (root/'swapped').write_bytes(full.replace(PRIVATE+b'tags/base', PRIVATE+b'tags/tmp')
                                .replace(PRIVATE+b'tags/release/current', PRIVATE+b'tags/base')
                                .replace(PRIVATE+b'tags/tmp', PRIVATE+b'tags/release/current'))
    setup('-C', 'source', 'tag', 'extra')
    (root/'extra').write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+BRANCHES,
                                     b'--refspec='+LABELS, '--all'))

    def invoke(tool, mode, flags):
        log.write_bytes(b'')
        hooks = ['-c', 'core.hooksPath='+str(root/'hooks')] if mode == 'peer' else []
        result = sp.run([tool, '-c', 'protocol.nsimport.allow=always', *hooks, 'clone', '-q', *flags,
                         'nsimport::'+mode, 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == 1, (mode, calls, result.stderr[:180])
        return result, [c[7:] for c in calls if c.startswith(b'import ')]

    def pair(mode, *flags):
        states = []
        branch = SIDE if 'topic' in flags else MAIN
        expected = list(tips)
        if '--single-branch' in flags:
            expected = [branch]
        elif mode == 'heads' or ('--no-tags' in flags and '-b' not in flags):
            expected = [MAIN, SIDE]
        for tool in (git, client):
            result, names = invoke(tool, mode, flags)
            assert result.returncode == 0, (mode, flags, tool.name, result.stderr[:180], names)
            assert set(names) == set(expected), names
            if tool != git:
                assert len(names) == len(expected), names
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            private = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)', 'refs/private')
            assert private.splitlines() == [tips[n]+b' '+PRIVATE+n[len(b'refs/'):] for n in expected], private
            mapping = setup('-C', 'copy', 'config', '--get-all', 'remote.origin.fetch')
            assert b'refs/private/' not in mapping
            assert (root/'copy/data').read_bytes() == (b'base\n' if branch == SIDE or 'base' in flags else b'new\n')
            head = sp.run([git, '-C', 'copy', 'symbolic-ref', '-q', 'HEAD'], cwd=root, env=env,
                          capture_output=True, timeout=10)
            assert (head.returncode, head.stdout) == ((1, b'') if 'base' in flags else (0, branch+b'\n'))
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, mapping, setup('-C', 'copy', 'rev-parse', 'HEAD')))
            shutil.rmtree(root/'copy')
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, mode, flags, 'paired', flush=True)

    pair('plain')
    pair('reverse', '--ref-format=reftable')
    pair('heads')
    pair('fallback', '--no-tags')
    pair('plain', '-b', 'base')
    pair('plain', '--no-tags', '-b', 'topic')
    pair('plain', '--single-branch')
    pair('fallback', '--single-branch', '-b', 'topic')
    if client == git:
        return
    for mode in ('same', 'parent', 'child', 'duplicate', 'public', 'only', 'bidi', 'marks', 'unknown', 'peel',
                 'mismatch', 'missing', 'extra', 'wrong', 'swapped', 'unsolicited', 'late'):
        result, names = invoke(client, mode, ['--no-tags'] if mode == 'unsolicited' else [])
        assert result.returncode == 128 and not (root/'copy').exists(), (mode, result.returncode, result.stderr[:180])
        sent = mode in ('unknown', 'mismatch', 'missing', 'extra', 'wrong', 'swapped', 'late')
        assert names == (list(tips) if sent else [MAIN, SIDE] if mode == 'unsolicited' else []), (mode, names)
        if mode in ('unknown', 'mismatch', 'missing', 'extra', 'wrong', 'swapped', 'unsolicited'):
            assert b'imported refs do not match' in result.stderr, (mode, result.stderr[:180])
    print(fmt, 'seventeen invalid imports refused without publication or replay', flush=True)

    (root/'hooks').mkdir()
    hook = root/'hooks/reference-transaction'
    hook.write_text('''#!/bin/sh
set -e
[ "$1" = preparing ] || exit 0
while read -r old new name; do
    [ "$name" = "$TARGET" ] || continue
    "$PEER" -c core.hooksPath=/dev/null update-ref "$name" "$OTHER" </dev/null
    touch "$HOME/written"
done
''')
    hook.chmod(0o700)
    for backend, target in [('files', PRIVATE+b'tags/base'), ('reftable', BASE)]:
        env.update(PEER=str(git), OTHER=tips[MAIN].decode(), TARGET=target.decode())
        (root/'written').unlink(missing_ok=True)
        result, names = invoke(client, 'peer', ['--ref-format='+backend])
        assert (root/'written').exists() and result.returncode == 128, (backend, result.returncode, result.stderr[:180])
        assert names == list(tips)
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == tips[MAIN]+b' '+target+b'\n', refs
        shutil.rmtree(root/'copy')
        print(fmt, backend, 'peer tag retained without partial publication', flush=True)
        pair('plain', '--ref-format='+backend)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2])
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
