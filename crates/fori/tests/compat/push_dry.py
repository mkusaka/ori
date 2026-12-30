"""Check per-URL dry-run hook feeds, receipts and fatal ordering."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.nested import recursive_push
from scenarios.transfer import demand_dry_last, ssh_script


def trial(git, candidate, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        for args, data in demand_dry_last(r, case):
            code, out, err = r.call(candidate, args, data)
            expected = {'last-veto': 1, 'success': 0}.get(case, 128)
            assert code == expected, (case, code, out, err)
            assert out.count(b'To ../parent.git\n') == int(case != 'first-veto')
            assert out.count(b'To ../last.git\n') == int(case == 'success')
            assert out.count(b'Done\n') == int(case != 'first-veto')+int(case == 'success')
            assert err.count(b'Pushing submodule') == (1 if case in ('first-veto', 'last-veto') else 2)
            assert (b'failed to push all needed submodules' in err) == (case == 'child-veto')
            assert (b'does not support --atomic push' in err) == (case in ('normal', 'first-veto', 'skip'))
        r.setup('fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


def boundary(git, candidate, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        next(recursive_push(r))
        parent, child, suffix = '../parent.git', '../child.git', '../suffix.git'
        r.setup('init', '--bare', '-qb', 'main', suffix)
        r.setup('-C', parent, 'config', 'receive.advertiseAtomic', 'false')
        ssh_script(r)
        r.env.update(GIT_SSH=str(r.root/'../ssh'), REQUEST_LOG=str(r.root/'requests'))
        r.setup('-C', 'sub', 'config', 'remote.origin.pushurl', 'fixture:../../child.git')
        for url in (parent, 'fixture:../suffix.git'):
            r.setup('config', '--add', 'remote.origin.pushurl', url)
        for peer in (parent, child, suffix):
            r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
        hook = b'#!/bin/sh\ncat >feed\necho "$2" >>events\n'
        if case in ('repair', 'veto'):
            hook += b'''unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY
git -C ../parent.git config receive.advertiseAtomic true || exit 2
'''
        if case == 'veto':
            hook += b'exit 1\n'
        r.write('.git/hooks/pre-push', hook).chmod(0o755)
        r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >feed\necho child >>../events\n').chmod(0o755)
        flags = {'skip': ['--no-verify'], 'signed': ['--signed'], 'optional': ['--signed=if-asked'],
                 'reset': ['--dry-run', '--no-dry-run']}.get(case, [])
        args = ['push', '--atomic', '--porcelain', '--recurse-submodules=on-demand', *flags, 'origin', 'main']
        code, out, err = r.call(candidate, args)
        assert code == (1 if case == 'veto' else 128) and not out, (case, code, out, err)
        if case == 'veto':
            assert b'skipping remaining push URLs' in err and b'does not support' not in err
        else:
            feature = b'--signed' if case == 'signed' else b'--atomic'
            assert b'does not support '+feature+b' push' in err
            assert (b'not sending a push certificate' in err) == (case == 'optional')
        if case == 'skip':
            assert not (r.root/'events').exists() and not (r.root/'feed').exists()
        else:
            assert (r.root/'events').read_bytes() == b'../parent.git\n'
            assert (r.root/'feed').read_bytes().split()[1] == r.setup('rev-parse', 'main').strip()
        assert not (r.root/'requests').exists() and not (r.root/'sub/feed').exists()
        assert not r.setup('-C', suffix, 'for-each-ref')
        for repo, peer in (('.', parent), ('sub', child)):
            old = r.setup('-C', repo, 'rev-parse', 'main^')
            assert r.setup('-C', peer, 'rev-parse', 'main') == old
            assert r.setup('-C', repo, 'rev-parse', 'origin/main') == old
        assert all(not (r.root/peer/'input').exists() for peer in (parent, child, suffix))
        if case in ('repair', 'veto'):
            assert r.setup('-C', parent, 'config', 'receive.advertiseAtomic') == b'true\n'
        if case == 'repair':
            code, out, err = r.call(candidate, args)
            assert code == 0 and out.count(b'Done\n') == 2, (code, out, err)
            assert (r.root/'requests').exists()
            assert (r.root/'events').read_text().splitlines() == [parent, parent, 'child', 'fixture:../suffix.git']
            for repo, peer in (('.', parent), ('sub', child), ('.', suffix)):
                tip = r.setup('-C', repo, 'rev-parse', 'main')
                assert r.setup('-C', peer, 'rev-parse', 'main') == tip
                assert r.setup('-C', repo, 'rev-parse', 'origin/main') == tip
                old = b'0'*len(tip.strip()) if peer == suffix else r.setup('-C', repo, 'rev-parse', 'main^').strip()
                assert (r.root/peer/'input').read_bytes().split() == [old, tip.strip(), b'refs/heads/main']
        for repo in ('.', 'sub', parent, child, suffix):
            r.setup('-C', repo, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    parser.add_argument('--atomic-boundary', action='store_true')
    args = parser.parse_args()
    if args.atomic_boundary:
        for action in ('repair', 'veto', 'skip', 'signed', 'optional', 'reset'):
            boundary(args.upstream.resolve(), args.fori.resolve(), args.kind, action)
            print(args.kind, action, 'kept child and later receivers behind the atomic refusal')
    else:
        for action in ('normal', 'skip', 'first-veto', 'last-veto', 'child-veto', 'success'):
            trial(args.upstream.resolve(), args.fori.resolve(), args.kind, action)
            print(args.kind, action, 'verified recursive dry-run feeds without publication')
