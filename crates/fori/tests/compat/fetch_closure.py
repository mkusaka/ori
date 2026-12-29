"""Check closure visit counts and publication after an incomplete transfer."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(root, cli, count):
    def git(*args, data=None):
        return subprocess.check_output([os.environ['FORI_GIT'], *args], cwd=root, input=data).strip()

    git('init', '-q', '-b', 'main', 'source')
    git('-C', 'source', 'config', 'uploadpack.allowFilter', 'true')
    commit = b'commit refs/heads/main\ncommitter Test <test@example.invalid> 1000000000 +0000\ndata 1\nx\n'
    git('-C', 'source', 'fast-import', '--quiet', data=commit + b'M 100644 inline a\ndata 1\na\n' + commit * (count - 1))
    git('clone', '-q', '--no-local', '--no-checkout', '--filter=blob:none', 'source', 'client')
    assert int(git('-C', 'client', 'rev-list', '--count', 'HEAD')) == count
    for label in ('no-op', 'one new commit'):
        if label != 'no-op':
            git('-C', 'source', 'fast-import', '--quiet', data=commit + b'from refs/heads/main^0\nM 100644 inline a\ndata 1\nb\n')
        trace = root / label
        subprocess.run([cli, '-C', 'client', 'fetch', '-q', '--no-filter', '--no-auto-maintenance', 'origin'],
                       cwd=root, env=dict(os.environ, GIT_TRACE2_EVENT=str(trace)), check=True)
        assert git('-C', 'client', 'rev-parse', 'origin/main') == git('-C', 'source', 'rev-parse', 'main')
        events = map(json.loads, trace.read_text().splitlines())
        visits = [int(e['value']) for e in events if e.get('key') == 'closure_objects']
        print(count, label, visits)
        yield sum(visits) if visits else None

    # Git leaves three dangling objects; fori rejects the pack before installation.
    ids = git('-C', 'source', 'rev-parse', 'HEAD', 'HEAD:', 'HEAD:a') + b'\n'
    pack = subprocess.check_output([os.environ['FORI_GIT'], 'pack-objects', '--stdout'], cwd=root/'source', input=ids)
    (root/'source/.git/child.pack').write_bytes(pack)
    hook = root/'source/.git/send'
    hook.write_text('#!/bin/sh\ncat >/dev/null\ncat child.pack\n')
    hook.chmod(0o755)
    for name, tool in [('reference', os.environ['FORI_GIT']), ('candidate', cli)]:
        git('init', '-q', '-b', 'main', name)
        result = subprocess.run([tool, '-C', name, 'fetch', '--depth=2',
                                 '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack',
                                 '../source', 'main:refs/remotes/test/tip'], cwd=root, capture_output=True)
        assert result.returncode == 1, result
        assert not git('-C', name, 'for-each-ref')
        assert not (root/name/'.git/shallow').exists()
        assert not (root/name/'.git/FETCH_HEAD').read_bytes()
        assert git('-C', name, 'count-objects').split()[0] == (b'3' if name == 'reference' else b'0')
        print(name, 'missing parent: exit 1, no publication')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        noop, advance = check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), int(sys.argv[2]))
        assert noop == 1 and 1 <= advance <= 4, (noop, advance)
