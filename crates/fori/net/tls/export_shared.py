"""Check that a helper exports shared history once but reports every destination."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile

from export_branches import DEST


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', FORMAT=fmt,
               DRIVER=str(Path(__file__).resolve().with_name('export_branches.py')))
    helper = root/'git-remote-shared'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    log, stream = root/'calls', root/'stream'

    def setup(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, input=data, stderr=sp.PIPE, timeout=10)

    init = ['init', '-q', '--object-format='+fmt]
    setup(*init, '-b', 'main', 'source')
    for branch in ('base', 'tip'):
        (root/'source/data').write_bytes(branch.encode()+b'\ndone\ncommit refs/heads/fake\n\x00')
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', branch)
        setup('-C', 'source', 'branch', branch)
    setup('-C', 'source', 'branch', 'alias')
    setup('-C', 'source', 'branch', 'old', 'base')
    setup('-C', 'source', 'checkout', '-qb', 'other', 'base')
    setup('-C', 'source', 'commit', '--allow-empty', '-qm', 'side')
    setup('-C', 'source', 'checkout', '-q', 'main')
    (root/'tip').write_bytes(setup('-C', 'source', 'rev-parse', 'main'))
    original = setup('-C', 'source', 'for-each-ref', 'refs/heads')
    count = 0

    def invoke(tool, mode, names, *flags, dest=DEST, seeded=False):
        nonlocal count
        count += 1
        remote = 'target'+str(count)
        prefix = 'refs/remotes/'+remote+'/'
        if seeded:
            for dst in DEST:
                setup('-C', 'source', 'update-ref', prefix.encode()+dst[len(b'refs/heads/'):], 'base')
        specs = [name.encode()+b':'+dst for name, dst in zip(names, dest, strict=True)]
        log.write_bytes(b'')
        stream.unlink(missing_ok=True)
        result = sp.run([tool, '-C', 'source', '-c', 'protocol.shared.allow=always',
                         '-c', f'remote.{remote}.url=shared::{mode}',
                         '-c', f'remote.{remote}.fetch=+refs/heads/*:{prefix}*',
                         'push', '--porcelain', *flags, remote, *specs],
                        cwd=root, env=env, capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        assert calls.count(b'capabilities') == calls.count(b'list') == 1, (calls, result.stderr[:180])
        assert calls.count(b'export') == int(stream.exists()), calls
        assert setup('-C', 'source', 'for-each-ref', 'refs/heads') == original
        assert not setup('-C', 'source', 'for-each-ref', 'refs/internal')
        tracked = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', prefix)
        return result, calls, tracked.replace(prefix.encode(), b'refs/heads/')

    def verify_stream(names):
        # Skip length-delimited payloads: even a blob can contain commit or done lines.
        lines = []
        with stream.open('rb') as data:
            for line in data:
                if line.startswith(b'data '):
                    size = int(line[5:])
                    assert len(data.read(size)) == size
                else:
                    lines.append(line)
        assert lines.count(b'done\n') == 1 and lines[-1] == b'done\n'
        commits = setup('-C', 'source', 'rev-list', '--count', *names)
        assert sum(line.startswith(b'commit ') for line in lines) == int(commits), lines
        receiver = 'peer'+str(count)
        setup(*init, '--bare', receiver)
        setup('-C', receiver, 'fast-import', '--quiet', '--done', data=stream.read_bytes())
        refs = setup('-C', receiver, 'for-each-ref', '--format=%(objectname) %(refname)')
        expected = [setup('-C', 'source', 'rev-parse', src).strip()+b' '+dst+b'\n'
                    for src, dst in zip(names, DEST, strict=True)]
        assert refs == b''.join(expected), (names, refs, expected)
        setup('-C', receiver, 'fsck', '--strict')
        return expected

    def accepted(tool, mode, names):
        result, calls, tracked = invoke(tool, mode, names)
        assert result.returncode == int(mode == 'partial'), (tool.name, mode, names, result.stderr[:240], calls)
        assert calls.count(b'export') == 1 and calls.count(b'connect git-receive-pack') == 2*int(mode == 'fallback')
        expected = verify_stream(names)
        assert tracked == b''.join(expected[1:] if mode == 'partial' else expected), (mode, tracked)
        rows = [line for line in result.stdout.splitlines() if b'\t' in line]
        assert len(rows) == len(DEST), rows
        for index, dst in enumerate(DEST):
            status = b'!' if mode == 'partial' and not index else b'*'
            assert any(row.startswith(status+b'\t') and b':'+dst+b'\t' in row for row in rows), rows
        return result.stdout

    all_same = ['main', 'alias', 'tip']
    for mode, names in [('plain', all_same), ('partial', all_same), ('reverse', ['base', 'main', 'alias']),
                        ('fallback', ['main', 'tip', 'other']), ('plain', ['base', 'main', 'old']),
                        ('partial', ['main', 'other', 'alias'])]:
        expected = accepted(git, mode, names)
        actual = accepted(client, mode, names)
        if mode != 'partial':
            assert actual == expected, (actual, expected)
        print(fmt, mode, names, 'paired', flush=True)
    # A complete rejection must leave just that destination's old tracking value intact.
    old = setup('-C', 'source', 'rev-parse', 'base').strip()
    previous = [old+b' '+dst+b'\n' for dst in DEST]
    for tool in (git, client):
        result, calls, tracked = invoke(tool, 'partial', all_same, seeded=True)
        assert result.returncode == 1 and calls.count(b'export') == 1, (result.stderr[:180], calls)
        expected = verify_stream(all_same)
        assert tracked == previous[0]+b''.join(expected[1:]), tracked
    print(fmt, 'rejected sibling kept previous tracking value paired', flush=True)
    # Reject the middle name alone, then both outer names. Neither stream order nor
    # a decision on another alias of the same object may decide a tracking update.
    for mode, rejected in [('middle', {1}), ('ends', {0, 2})]:
        for tool in (git, client):
            result, calls, tracked = invoke(tool, mode, all_same, seeded=True)
            assert result.returncode == 1 and calls.count(b'export') == 1, (mode, result.stderr[:180], calls)
            expected = verify_stream(all_same)
            rows = [line.split(b'\t') for line in result.stdout.splitlines() if b'\t' in line]
            assert len(rows) == len(DEST), rows
            for index, dst in enumerate(DEST):
                status = b'!' if index in rejected else b'*'
                assert [row[0] for row in rows if row[1].endswith(b':'+dst)] == [status], rows
                if index in rejected:
                    expected[index] = previous[index]
            assert tracked == b''.join(expected), (mode, tool.name, tracked)
        print(fmt, mode, 'independent tracking paired', flush=True)
    if client == git:
        return
    for mode in ('missing', 'duplicate', 'extra', 'malformed', 'cut', 'late'):
        result, calls, tracked = invoke(client, mode, all_same)
        assert result.returncode and not tracked and calls.count(b'export') == 1, (mode, calls, tracked)
        verify_stream(all_same)
    print(fmt, 'six invalid reports with full streams but no tracking or replay', flush=True)
    for mode in ('duplicate', 'missing', 'late', 'contradict', 'source'):
        result, calls, tracked = invoke(client, mode, all_same, seeded=True)
        assert result.returncode and calls.count(b'export') == 1, (mode, calls)
        assert tracked == b''.join(previous), (mode, tracked)
        verify_stream(all_same)
    print(fmt, 'five invalid exchanges left previous tracking intact', flush=True)
    for mode, flags, dest in [('occupied', [], DEST), ('plain', ['--atomic'], DEST),
                              ('plain', [], [*DEST[:2], DEST[1]+b'/sub']),
                              ('plain', [], [*DEST[:2], b'refs/tags/new']), ('plain', ['--dry-run'], DEST)]:
        result, calls, tracked = invoke(client, mode, all_same, *flags, dest=dest)
        assert (result.returncode == 0) == ('--dry-run' in flags), (mode, flags, result.stderr[:180])
        assert not tracked and b'export' not in calls and not stream.exists(), (mode, calls)
    print(fmt, 'four denied shared batches and preview without export', flush=True)
    accepted(client, 'fallback', ['HEAD', 'main', 'main'])
    print(fmt, 'one repeated source exported to three targets', flush=True)
    accepted(client, 'plain', all_same)
    print(fmt, 'clean shared retry passed', flush=True)


if __name__ == '__main__':
    for algorithm in ('sha1', 'sha256'):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
