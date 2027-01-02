"""An uncovered tip must not send its graph-covered parents to the object walk."""
import json
import os
from pathlib import Path
import subprocess as sp
from tempfile import TemporaryDirectory


def main():
    upstream, candidate = os.environ['FORI_GIT'], os.environ['FORI']
    with TemporaryDirectory(prefix='graph-count-') as tmp:
        repo = Path(tmp) / 'repo'
        trace = Path(tmp) / 'trace'
        repo.mkdir()
        git = [upstream, '-C', repo]
        sp.run([*git, 'init', '-q', '-b', 'main'], check=True)
        for i in range(3):
            sp.run([*git, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    'commit', '-qm', str(i), '--allow-empty'], check=True)
            if i < 2:
                sp.run([*git, 'commit-graph', 'write', '--reachable', '--split=no-merge'], check=True)
        for tip, expected_rows in [('HEAD^', {'count/graph_rows': 2, 'count/object_rows': 0}),
                                   ('HEAD', {'count/graph_rows': 2, 'count/object_rows': 1})]:
            trace.unlink(missing_ok=True)
            args = ['rev-list', '--count', tip]
            expected = sp.check_output([*git, *args])
            actual = sp.check_output([candidate, '-C', repo, *args],
                                     env=dict(os.environ, GIT_TRACE2_EVENT=str(trace)))
            assert actual == expected == f'{sum(expected_rows.values())}\n'.encode(), tip
            if not os.path.samefile(upstream, candidate):
                events = (json.loads(line) for line in trace.read_bytes().splitlines())
                rows = {row['key']: int(row['value']) for row in events if row.get('event') == 'data'
                        and row.get('category') == 'commit-graph' and row['key'].startswith('count/')}
                assert rows == expected_rows, rows
    print('graph count uses object rows only above the split graph')


if __name__ == '__main__':
    main()
