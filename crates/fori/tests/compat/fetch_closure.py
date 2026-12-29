"""Count closure visits, not elapsed time, on a linear partial clone."""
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


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        noop, advance = check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), int(sys.argv[2]))
        assert noop == 1 and 1 <= advance <= 4, (noop, advance)
