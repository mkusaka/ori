"""Candidate-only checks for changes between URL preflight and publication."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import protected_group


def trial(upstream, client, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), upstream, kind)
        old = protected_group(r)
        base = r.setup('rev-parse', 'base')
        main = r.setup('rev-parse', 'main')
        target = 'pair'
        shared = case in ('urls', 'atomic', 'custom-urls')
        if shared:
            target = 'origin'
            for peer in ('../peer', '../other'):
                r.setup('config', '--add', 'remote.origin.pushurl', peer)
        tracking = 'refs/remotes/'+('origin' if shared else 'other')+'/topic'
        flags = ['--force-with-lease=topic']
        specs = ['base:topic']
        edit = 'git update-ref '+tracking+' published'
        expected = old
        if case == 'create':
            r.setup('-C', '../other', 'update-ref', '-d', 'refs/heads/topic')
            edit = 'git update-ref -d '+tracking
            expected = b''
        elif case == 'absent':
            r.setup('update-ref', '-d', tracking)
        elif case == 'source':
            edit = 'git update-ref refs/heads/base main'
        elif case == 'advance':
            edit = 'git -C ../other update-ref refs/heads/topic topic^ && git update-ref '+tracking+' base'
            specs = ['main:topic']
            expected = base
        elif case == 'reflog':
            flags.append('--force-if-includes')
            edit = 'git branch topic published'
        else:
            r.setup('update-ref', tracking, 'base')
            if case == 'delete':
                specs = [':topic']
            elif case == 'mixed':
                specs.append('main:new')
            elif case == 'atomic':
                flags.append('--atomic')
        if case.startswith('custom'):
            flags.extend(['--no-verify', '--exec=./gate'])
            script = b'#!/bin/sh\nset -e\necho "$1" >>calls\nif test "$1" = ../peer; then '+edit.encode()
            r.write('gate', script+b'; fi\nexec git receive-pack "$@"\n').chmod(0o755)
        else:
            hook = b'''#!/bin/sh
set -e
echo "$2" >>calls
cat >"$2/feed"
unset GIT_DIR GIT_WORK_TREE GIT_OBJECT_DIRECTORY GIT_INDEX_FILE
if test "$2" = ../peer; then '''+edit.encode()+b'; fi\n'
            r.write('.git/hooks/pre-push', hook).chmod(0o755)
        code, out, err = r.call(client, ['push', '--porcelain', *flags, target, *specs])
        assert code == 1 and b'[rejected] (stale info)' in out.split(b'To ../other\n')[-1], (code, out, err)
        assert (r.root/'calls').read_bytes() == b'../peer\n../other\n'
        assert r.setup('-C', '../other', 'for-each-ref', '--format=%(objectname)', 'refs/heads/topic') == expected
        assert r.setup('for-each-ref', '--format=%(objectname)', tracking) == expected
        first = old if shared or case == 'reflog' else main if case == 'advance' else b'' if case == 'delete' else base
        assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', 'refs/heads/topic') == first
        if not shared:
            assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/origin/topic') == first
        received = r.root/'../other/input'
        if case == 'mixed':
            command = b'0'*len(main.strip())+b' '+main.strip()+b' refs/heads/new\n'
            assert received.read_bytes() == command
            assert r.setup('-C', '../other', 'rev-parse', 'new') == main
            assert r.setup('rev-parse', 'other/new') == main
        else:
            assert not received.exists()
        if not case.startswith('custom'):
            feed = (r.root/'../other/feed').read_bytes().splitlines()
            assert len(feed) == int(case == 'mixed')
            if feed:
                assert feed[0].split()[2] == b'refs/heads/new'
        if case == 'grant':
            code, out, err = r.call(client, ['push', '--no-verify', *flags, 'other', *specs])
            assert code == 0, (code, out, err)
            assert received.read_bytes() == old.strip()+b' '+base.strip()+b' refs/heads/topic\n'
            assert r.setup('rev-parse', 'other/topic') == base
            assert r.setup('-C', '../other', 'rev-parse', 'topic') == base
        for repo in ('.', '../peer', '../other'):
            r.setup('-C', repo, 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    for case in ('grant', 'delete', 'absent', 'create', 'advance', 'source', 'reflog', 'mixed',
                 'urls', 'atomic', 'custom', 'custom-urls'):
        trial(args.upstream.resolve(), args.fori.resolve(), args.kind, case)
        print(args.kind, case, 'kept later lease bound to preflight')
