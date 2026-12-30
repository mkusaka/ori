"""Compare detached revision clones from privately mapped import helpers."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_private import MAIN, SIDE, SPEC, private_peer
from import_tag_checkout import ALIAS, BASE, BRANCHES, LABELS, PRIVATE, SHADOW, TAGS, TIP


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], FORMAT=fmt, LC_ALL='C',
               GIT_CONFIG_NOSYSTEM='1', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
    for name, driver in [('privateimport', 'import_private'), ('tagcheckout', 'import_tag_checkout')]:
        helper = root/('git-remote-'+name)
        env[driver.upper()] = str(Path(__file__).with_name(driver+'.py').resolve())
        helper.write_text('#!/bin/sh\nexec python3 -B "$'+driver.upper()+'" --serve "$2"\n')
        helper.chmod(0o700)

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, timeout=10, stderr=sp.PIPE)

    setup('init', '-qb', 'main', '--object-format='+fmt, 'source')
    for content in (b'old\n', b'new\n'):
        (root/'source/data').write_bytes(content)
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', 'snapshot')
    old, new = setup('-C', 'source', 'rev-parse', 'HEAD~1', 'HEAD').splitlines()
    (root/'ids').write_bytes(old+b'\n'+new+b'\n')
    setup('-C', 'source', 'update-ref', SIDE, old)
    (root/'rows').write_bytes(setup('-C', 'source', 'show-ref'))
    for ref, oid in [(BASE, old), (ALIAS, old), (TIP, new), (SHADOW, new)]:
        setup('-C', 'source', 'update-ref', ref, oid)
    for key, refs in [('main', [MAIN]), ('side', [SIDE]), ('shadow', [SHADOW]), ('base', [BASE]),
                      ('alias', [ALIAS]), ('tip', [TIP]), ('extra', [BASE, ALIAS]), ('head', [MAIN])]:
        stream = setup('-C', 'source', 'fast-export', '--use-done-feature', b'--refspec='+BRANCHES,
                       b'--refspec='+LABELS, *refs)
        (root/key).write_bytes(stream)
    assert BRANCHES == SPEC
    stream = (root/'base').read_bytes()
    (root/'cut').write_bytes(stream[:-5])
    (root/'public').write_bytes(stream.replace(PRIVATE+b'tags/', TAGS))
    copy = root/'copy'
    calls = root/'calls'

    def invoke(tool, helper, mode, rev, flags):
        calls.write_bytes(b'')
        hooks = ['-c', 'core.hooksPath='+str(root/'hooks')] if mode == 'peer' else []
        result = sp.run([tool, '-c', 'protocol.'+helper+'.allow=always', *hooks, 'clone', '-q', '--revision='+rev,
                         *flags, helper+'::'+mode, 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
        lines = calls.read_bytes().splitlines()
        assert lines.count(b'capabilities') == 1, (mode, lines, result.stderr[:160])
        return result, [line[7:] for line in lines if line.startswith(b'import ')]

    def pair(mode, rev, ref, *flags):
        helper = 'privateimport' if ref in (MAIN, SIDE) else 'tagcheckout'
        expected = old if ref in (BASE, SIDE, ALIAS) else new
        states = []
        for tool in (git, client):
            result, names = invoke(tool, helper, mode, rev, flags)
            assert result.returncode == 0, (mode, rev, flags, tool.name, result.stderr[:240], names)
            assert names == [ref], names
            bare = '--bare' in flags
            assert setup('-C', 'copy', 'rev-parse', 'HEAD').strip() == expected
            symbolic = sp.run([git, '-C', 'copy', 'symbolic-ref', '-q', 'HEAD'], cwd=root, env=env,
                              capture_output=True, timeout=10)
            assert symbolic.returncode == 1 and not symbolic.stdout, symbolic
            refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
            assert refs == expected+b' '+PRIVATE+ref[len(b'refs/'):]+b'\n', (mode, rev, refs)
            config = setup('-C', 'copy', 'config', '--get-regexp', '^remote\\.origin\\.')
            assert b'remote.origin.fetch' not in config, config
            if not bare and '--no-checkout' not in flags:
                assert (copy/'data').read_bytes() == (b'old\n' if expected == old else b'new\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
            else:
                assert not (copy/'data').exists()
            setup('-C', 'copy', 'fsck', '--strict')
            states.append((result.stdout, refs, sorted(config.splitlines())))
            shutil.rmtree(copy)
        assert states[0] == states[1], (mode, rev, states)
        print(fmt, mode, rev, flags, 'paired', flush=True)

    pair('plain', 'main', MAIN)
    pair('plain', 'HEAD', MAIN)
    pair('reverse', 'heads/main', MAIN, '--no-checkout')
    pair('fallback', 'topic/base', SIDE)
    pair('plain', 'refs/heads/topic/base', SIDE, '--bare')
    pair('plain', 'topic/base', SIDE, '--ref-format=reftable')
    pair('plain', 'base', BASE)
    pair('tags-only', 'refs/tags/base', BASE, '--no-tags')
    pair('fallback', 'tags/release/current', TIP)
    pair('shadow', 'base', BASE)
    pair('shadow', 'heads/base', SHADOW)
    pair('no-head', 'refs/heads/base', SHADOW)
    if client == git:
        return
    for mode, rev, sent in [('plain', 'missing', False), ('plain', old.decode(), False),
                            ('heads', 'base', False), ('peel', 'base', False), ('null-head', 'base', False),
                            ('dangling', 'base', False), ('no-head', 'HEAD', False), ('symbolic', 'base', False),
                            ('mismatch', 'base', True), ('unknown', 'base', True), ('extra', 'base', True),
                            ('head', 'base', True), ('public', 'base', True), ('alias', 'base', True),
                            ('cut', 'base', True), ('late', 'base', True)]:
        result, names = invoke(client, 'tagcheckout', mode, rev, [])
        assert result.returncode == 128 and not copy.exists(), (mode, rev, result.stderr[:160])
        assert names == ([BASE] if sent else []), (mode, names)
    print(fmt, 'sixteen revision refusals without publication or replay', flush=True)
    pair('plain', 'base', BASE, '--ref-format=reftable')

    # The import helper must not get to install its result over a newer private ref.
    private_peer(root, env, git, old)
    for backend in ('files', 'reftable'):
        (root/'written').unlink(missing_ok=True)
        flags = ['--ref-format='+backend]
        result, names = invoke(client, 'privateimport', 'peer', 'main', flags)
        assert (root/'written').exists() and result.returncode == 128, (backend, result.stderr[:180])
        assert names == [MAIN], names
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(objectname) %(refname)')
        assert refs == old+b' '+PRIVATE+b'heads/main\n', refs
        # Files bootstrap an unborn symref; reftable starts with no HEAD record.
        if backend == 'files':
            assert setup('-C', 'copy', 'symbolic-ref', 'HEAD').startswith(b'refs/heads/')
        head = sp.run([git, '-C', 'copy', 'rev-parse', '--verify', '-q', 'HEAD'], cwd=root, env=env,
                      capture_output=True, timeout=10)
        assert head.returncode == 1 and not head.stdout, head
        assert not (copy/'data').exists()
        shutil.rmtree(copy)
        print(fmt, backend, 'private peer retained before detached checkout', flush=True)
        pair('plain', 'main', MAIN, *flags)


if __name__ == '__main__':
    for fmt in ('sha1', 'sha256'):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), fmt)
