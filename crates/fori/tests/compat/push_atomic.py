"""Keep a failed atomic preview binding across an earlier URL's hook."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import push_series, ssh_script


def trial(upstream, candidate, kind, change, intermediate=False):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        push_series(r, ('first', 'second'))
        if intermediate:
            ssh_script(r)
            r.env['REQUEST_LOG'] = str(r.root/'requested')
            r.setup('config', '--add', 'remote.pair.pushurl', 'fixture:../publish')
        peer = '../second'
        r.setup('-C', peer, 'config', 'receive.advertiseAtomic', 'false')
        r.setup('send-pack', peer, 'main')
        old = r.setup('rev-parse', 'main')
        r.setup('commit', '--allow-empty', '-qm', 'advance')
        tip = r.setup('rev-parse', 'main')
        r.setup('send-pack', peer, 'main:rival')
        r.write('../second/hooks/pre-receive', b'#!/bin/sh\ncat >input\n').chmod(0o755)
        hook = b'''#!/bin/sh
set -e
echo "$2" >>seen
cat >"$2/feed"
if test "$2" = ../first; then
    unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY
    git -C ../second config receive.advertiseAtomic true
'''
        if change == 'delete':
            hook += b'    git -C ../second update-ref -d refs/heads/main\n'
        elif change == 'delivered':
            hook += b'    git -C ../second update-ref refs/heads/main rival\n'
        elif change == 'veto':
            hook += b'else\n    exit 1\n'
        r.write('.git/hooks/pre-push', hook+b'fi\n').chmod(0o755)
        args = ['push', '--atomic', '--porcelain', 'pair', 'main']
        code, out, err = r.call(candidate, args)
        assert code == (1 if change == 'veto' else 128), (code, out, err)
        expected = b'../first\n' if change == 'delete' else b'../first\n../second\n'
        assert (r.root/'seen').read_bytes() == expected
        assert r.setup('-C', peer, 'config', 'receive.advertiseAtomic') == b'true\n'
        assert not (r.root/peer/'input').exists()
        assert r.setup('-C', '../first', 'rev-parse', 'main') == tip
        assert r.setup('rev-parse', 'pair/main') == tip
        actual = r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/main')
        assert actual == {'delete': b'', 'delivered': tip}.get(change, old)
        if change in ('repair', 'delivered'):
            assert b'does not support --atomic push' in err
        if intermediate:
            assert not (r.root/'requested').exists()
            assert not r.setup('-C', '../publish', 'for-each-ref')
            assert (b'skipping remaining push URLs' in err) == (change == 'veto')
            if change != 'delete':
                feed = (r.root/peer/'feed').read_bytes().split()
                expected = [b'refs/heads/main', tip.strip(), b'refs/heads/main', old.strip()]
                assert feed == ([] if change == 'delivered' else expected)
        if change == 'repair':
            # Only a fresh invocation can use the changed capability.
            if intermediate:
                r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$2" >>retry\ncat >/dev/null\n').chmod(0o755)
            code, out, err = r.call(candidate, args)
            assert code == 0, (code, out, err)
            assert (r.root/peer/'input').read_bytes().split() == [old.strip(), tip.strip(), b'refs/heads/main']
            assert r.setup('-C', peer, 'rev-parse', 'main') == tip
            if intermediate:
                assert (r.root/'requested').exists()
                assert (r.root/'retry').read_bytes() == b'../first\n../second\nfixture:../publish\n'
                assert r.setup('-C', '../publish', 'rev-parse', 'main') == tip
        for repo in ('.', '../first', peer, '../publish'):
            r.setup('-C', repo, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    parser.add_argument('--intermediate', action='store_true')
    args = parser.parse_args()
    for action in ('repair', 'veto', 'delete', 'delivered'):
        trial(args.upstream.resolve(), args.fori.resolve(), args.kind, action, args.intermediate)
        label = 'intermediate' if args.intermediate else 'original'
        print(args.kind, action, f'preserved {label} atomic refusal and earlier receipt')
