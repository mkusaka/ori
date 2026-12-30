"""Check detached clone revisions when import writes the source branch itself."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


MAIN = b'refs/heads/main'
SIDE = b'refs/heads/topic/base'
ALSO = b'refs/heads/also'
WARNING = b'warning: this remote helper should implement refspec capability'


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], FORMAT=fmt, LC_ALL='C',
               GIT_CONFIG_NOSYSTEM='1', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid',
               DRIVER=str(Path(__file__).with_name('import_selected.py').resolve()))
    helper = root/'git-remote-pickbranch'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    calls = root/'calls'
    copy = root/'copy'

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for data in (b'base\n', b'new\n'):
        (root/'source/data').write_bytes(data)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    setup('-C', 'source', 'branch', 'topic/base', 'HEAD~1')
    setup('-C', 'source', 'branch', 'also')
    old, new = setup('-C', 'source', 'rev-parse', 'HEAD~1', 'HEAD').splitlines()
    (root/'rows').write_bytes(setup('-C', 'source', 'show-ref'))
    for key, ref in [('base', SIDE), ('main', MAIN), ('also', ALSO), ('full', '--all')]:
        (root/key).write_bytes(setup('-C', 'source', 'fast-export', '--use-done-feature', ref))
    (root/'opaque').write_bytes((root/'base').read_bytes().replace(b'topic/base', b'topic/\xff'))

    def invoke(tool, mode, rev, flags):
        calls.write_bytes(b'')
        hooks = ['-c', 'core.hooksPath='+str(root/'hooks')] if mode == 'peer' else []
        result = sp.run([tool, '-c', 'protocol.pickbranch.allow=always', '-c', 'init.defaultBranch=main',
                         *hooks, 'clone', '-q', b'--revision='+rev, *flags, 'pickbranch::'+mode, 'copy'],
                        cwd=root, env=env, capture_output=True, timeout=15)
        lines = calls.read_bytes().splitlines()
        assert lines.count(b'capabilities') == lines.count(b'list') == 1, (mode, result.stderr[:180], lines)
        assert result.stderr.splitlines().count(WARNING) == 1, result.stderr[:240]
        return result, [line[7:] for line in lines if line.startswith(b'import ')]

    def pair(mode, rev, ref, *flags):
        expected = new if ref in (MAIN, ALSO) else old
        states = []
        for tool in (git, client):
            result, names = invoke(tool, mode, rev, flags)
            assert result.returncode == 0, (tool.name, rev, mode, names, result.stderr[:300])
            assert names == [ref], names
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == expected
            symbolic = sp.run([git, '-C', 'copy', 'symbolic-ref', '-q', 'HEAD'], cwd=root, env=env,
                              capture_output=True, timeout=10)
            assert symbolic.returncode == 1 and not symbolic.stdout, symbolic
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
            assert refs == expected+b' '+ref+b'\n', (mode, rev, refs)
            config = setup('-C', 'copy', 'config', '--get-regexp', '^remote\\.origin\\.')
            assert b'remote.origin.fetch' not in config, config
            if '--no-checkout' in flags:
                assert not (copy/'data').exists()
            else:
                assert (copy/'data').read_bytes() == (b'base\n' if expected == old else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            if expected == old:
                absent = sp.run([git, '-C', 'copy', 'cat-file', '-e', new], cwd=root, env=env,
                                capture_output=True, timeout=10)
                assert absent.returncode != 0, 'imported an unrequested descendant'
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, sorted(config.splitlines())))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, rev, states)
        print(fmt, mode, rev, flags, 'paired', flush=True)

    pair('plain', b'main', MAIN)
    pair('plain', b'HEAD', MAIN)
    pair('reverse', b'heads/main', MAIN, '--no-checkout')
    pair('plain', b'also', ALSO)
    pair('fallback', b'topic/base', SIDE, '--no-tags')
    pair('plain', SIDE, SIDE, '--ref-format=reftable')
    pair('unknown', b'topic/base', SIDE)
    pair('unknown', b'main', MAIN)
    pair('wide', b'also', ALSO)
    pair('opaque', b'topic/\xff', b'refs/heads/topic/\xff', '--ref-format=reftable')
    if client == git:
        return
    for mode, rev, sent in [('plain', b'missing', None), ('plain', old, None), ('duplicate', b'main', None),
                            ('dangling', b'main', None), ('switch', b'main', None),
                            ('mismatch', b'topic/base', SIDE), ('extra', b'also', ALSO), ('wrong', b'also', ALSO),
                            ('wrong', b'topic/base', SIDE), ('cut', b'main', MAIN), ('late', b'main', MAIN)]:
        result, names = invoke(client, mode, rev, [])
        assert result.returncode == 128 and not copy.exists(), (mode, rev, result.stderr[:240])
        assert names == ([sent] if sent else []), (mode, names)
        if mode in ('wrong', 'mismatch', 'extra'):
            assert b'imported refs do not match' in result.stderr, result.stderr[:240]
    result, names = invoke(client, 'plain', b'main', ['--bare'])
    assert result.returncode == 128 and not names and not copy.exists(), result.stderr[:180]
    print(fmt, 'twelve revision refusals without publication or replay', flush=True)

    # Native compatibility guard: a previously supported one-branch snapshot may supply a raw ID.
    rows = (root/'rows').read_bytes()
    (root/'rows').write_bytes(new+b' '+MAIN+b'\n')
    result, names = invoke(client, 'plain', new, [])
    assert result.returncode == 0 and names == [MAIN], result.stderr[:200]
    assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == new
    assert not setup('-C', 'copy', 'for-each-ref')
    setup('-C', 'copy', 'fsck', '--strict')
    shutil.rmtree(copy)
    (root/'rows').write_bytes(rows)
    print(fmt, 'single-source object ID fallback retained', flush=True)

    (root/'hooks').mkdir()
    hook = root/'hooks/reference-transaction'
    hook.write_text('''#!/bin/sh
set -e
[ "$1" = preparing ] || exit 0
while read -r old new name; do
    [ "$name" = refs/heads/also ] || continue
    "$PEER" -c core.hooksPath=/dev/null update-ref "$name" "$OTHER" </dev/null
    touch "$HOME/written"
done
''')
    hook.chmod(0o700)
    env.update(PEER=str(git), OTHER=old.decode())
    for backend in ('files', 'reftable'):
        (root/'written').unlink(missing_ok=True)
        flags = ['--ref-format='+backend]
        result, names = invoke(client, 'peer', b'also', flags)
        assert (root/'written').exists() and result.returncode == 128, (backend, result.stderr[:240])
        assert names == [ALSO], names
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == old+b' '+ALSO+b'\n', refs
        assert not (copy/'data').exists()
        shutil.rmtree(copy)
        print(fmt, backend, 'local branch peer retained before checkout', flush=True)
        pair('plain', b'also', ALSO, *flags)


if __name__ == '__main__':
    for fmt in ('sha1', 'sha256'):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), fmt)
