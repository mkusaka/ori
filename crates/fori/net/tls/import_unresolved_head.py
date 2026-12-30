"""Compare named snapshot imports when the helper cannot identify a default branch."""
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_direct_head import ALIAS, BASE, MAIN, PRIVATE, SIDE, fixture
from import_private import private_peer


def check(root, client, fmt):
    git, env, setup, invoke, old, new = fixture(root, fmt)
    copy = root/'copy'

    def pair(head, mode, ref, revision=False, *extra):
        short = ref.split(b'/', 2)[2]
        flags = [b'--revision='+short] if revision else ['--single-branch', '-b', short]
        tip = old if ref in (BASE, SIDE) else new
        detached = revision or ref == BASE
        bare = '--bare' in extra or '--mirror' in extra
        states = []
        for tool in (git, client):
            result, names = invoke(tool, head+'-with-'+mode, [*flags, *extra])
            assert result.returncode == 0, (head, mode, tool.name, flags, result.stderr[:200], names)
            assert names == [ref], (head, mode, names)
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == tip
            branch = setup('-C', 'copy', 'rev-parse', '--abbrev-ref', 'HEAD').strip()
            assert branch == (b'HEAD' if detached else short), branch
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname) %(symref)')
            expected = set()
            if mode != 'local':
                expected.add(PRIVATE+ref[len(b'refs/'):])
            if not detached or mode == 'local':
                expected.add(ref)
            if not detached and not bare:
                expected.add(b'refs/remotes/origin/'+short)
            lines = [tip+b' '+name+b' ' for name in expected]
            follow = '--no-tags' not in extra and '--mirror' not in extra
            if not revision and mode != 'local' and (ref == BASE or follow):
                lines.append(old+b' '+BASE+b' ')
            assert sorted(refs.splitlines()) == sorted(lines), (flags, refs, lines)
            config = setup('-C', 'copy', 'config', '--get-regexp', '^remote\\.origin\\.')
            if '--mirror' in extra:
                assert b'remote.origin.fetch +refs/*:refs/*' in config and b'remote.origin.mirror true' in config, config
            else:
                assert (b'remote.origin.fetch' in config) == (not revision and not bare), config
            assert b'gone' not in config and b'refs/private/' not in config, config
            if bare:
                assert not (copy/'data').exists() and not (copy/'.git').exists()
                assert setup('-C', 'copy', 'rev-parse', '--is-bare-repository') == b'true\n'
            else:
                assert (copy/'data').read_bytes() == (b'base\n' if tip == old else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            if tip == old:
                missing = sp.run([git, '-C', 'copy', 'cat-file', '-e', new], cwd=root, env=env,
                                 timeout=10, capture_output=True)
                assert missing.returncode, 'unrequested descendant imported'
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, sorted(config.splitlines())))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, flags, states)
        print(fmt, head, mode, flags, extra, 'paired', flush=True)

    for head in ('unknown', 'dangling'):
        pair(head, 'plain', MAIN, False, '--no-tags')
        pair(head, 'plain', MAIN)
        pair(head, 'reverse', SIDE, False, '--bare')
        pair(head, 'plain', BASE, False, '--bare', '--no-tags')
        pair(head, 'fallback', SIDE, False, '--mirror', '--ref-format=reftable')
        pair(head, 'reverse', SIDE, False, '--no-tags')
        pair(head, 'fallback', BASE, False, '--no-tags')
        pair(head, 'unknown-branch', MAIN, False, '--no-tags')
        pair(head, 'plain', BASE, True)
        pair(head, 'plain', ALIAS, True, '--ref-format=reftable')
        pair(head, 'local', SIDE)
        pair(head, 'local', MAIN, True)
    # An absent default branch can share its short name with a real tag. Only an
    # explicit tag selection should resolve that name, and it must stay detached.
    pair('shadow', 'plain', BASE, False, '--no-tags')
    pair('shadow', 'reverse', BASE, True)
    if client == git:
        return

    for flags in ([], ['--single-branch'], ['--revision=HEAD']):
        result, names = invoke(client, 'shadow-with-plain', flags)
        assert result.returncode == 128 and not names and not copy.exists(), (flags, names)
    for mode in ('bad-name', 'wrong-namespace', 'bad-id', 'null-branch'):
        for flags in (['--single-branch', '-b', 'base'], ['--revision=main']):
            result, names = invoke(client, mode, flags)
            assert result.returncode == 128 and not names and not copy.exists(), (mode, flags, names)
    print(fmt, 'no implicit tag fallback and eight malformed listings refused before import', flush=True)

    for head in ('unknown', 'dangling'):
        # The unavailable default cannot supply a source name, including in revision mode.
        for flags in ([], ['--bare'], ['--mirror'], ['--single-branch'], ['--revision=HEAD'], ['--revision=gone'],
                      ['--single-branch', '-b', 'gone'], ['--revision='+new.decode()]):
            result, names = invoke(client, head, flags)
            assert result.returncode == 128 and not names and not copy.exists(), (head, flags, result.stderr[:180])
        for mode in ('duplicate', 'mismatch', 'substitute', 'extra', 'cut', 'late'):
            result, names = invoke(client, head+'-with-'+mode, ['--single-branch', '-b', 'main', '--no-tags'])
            assert result.returncode == 128 and not copy.exists(), (head, mode, names, result.stderr[:180])
            assert names == ([] if mode == 'duplicate' else [MAIN]), names
            if mode in ('mismatch', 'substitute', 'extra'):
                assert b'imported refs do not match' in result.stderr, result.stderr[:180]
        print(fmt, head, 'fourteen failed snapshots without publication or replay', flush=True)
        pair(head, 'plain', SIDE, True)

    private_peer(root, env, git, old)
    for head, backend in [('unknown', 'files'), ('dangling', 'reftable')]:
        (root/'written').unlink(missing_ok=True)
        flags = ['--ref-format='+backend, '--revision=main']
        result, names = invoke(client, head, flags, peer=True)
        assert result.returncode == 128 and (root/'written').exists(), (head, result.stderr[:200], names)
        assert names == [MAIN] and not (copy/'data').exists()
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == old+b' '+PRIVATE+MAIN[len(b'refs/'):]+b'\n', refs
        unresolved = sp.run([git, '-C', 'copy', 'rev-parse', '--verify', '-q', 'HEAD'], cwd=root, env=env,
                            timeout=10, capture_output=True)
        assert unresolved.returncode == 1 and not unresolved.stdout, unresolved
        shutil.rmtree(copy)
        print(fmt, head, backend, 'competing private ref retained before checkout', flush=True)
        pair(head, 'plain', MAIN, True, '--ref-format='+backend)


if __name__ == '__main__':
    for algorithm in ('sha1', 'sha256'):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
