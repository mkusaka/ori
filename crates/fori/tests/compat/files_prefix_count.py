"""A diagnostic listing must not reopen loose refs once per output page."""
import json
import os
from pathlib import Path
import subprocess as sp
from tempfile import TemporaryDirectory


def main():
    upstream, candidate = os.environ['FORI_GIT'], os.environ['FORI']
    with TemporaryDirectory(prefix='files-prefix-') as tmp:
        repo = Path(tmp) / 'repo'
        trace = Path(tmp) / 'trace'
        git = [upstream, '-C', repo]
        repo.mkdir()
        sp.run([*git, 'init', '-q', '--ref-format=files', '-b', 'main'], check=True)
        sp.run([*git, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                'commit', '-qm', 'root', '--allow-empty'], check=True)
        tip = sp.check_output([*git, 'rev-parse', 'HEAD']).strip()
        commands = (('fsck', '--no-reflogs', '--no-dangling'), ('rev-list', '--count', '--all'))
        counts = {cmd[0]: [] for cmd in commands}
        for start, end in ((0, 1), (1, 1100)):
            for i in range(start, end):
                (repo / '.git' / 'refs' / 'heads' / f'branch-{i:04}').write_bytes(tip + b'\n')
            for cmd in commands:
                trace.unlink(missing_ok=True)
                expected = sp.run([*git, *cmd], capture_output=True, check=True)
                actual = sp.run([candidate, '-C', repo, *cmd], capture_output=True, check=True,
                                env=dict(os.environ, GIT_TRACE2_EVENT=str(trace)))
                assert (actual.stdout, actual.stderr) == (expected.stdout, expected.stderr), cmd
                if not os.path.samefile(upstream, candidate):
                    events = [json.loads(line) for line in trace.read_bytes().splitlines()]
                    count, = [e['count'] for e in events if e.get('event') == 'counter'
                              and e.get('category') == 'refs' and e.get('name') == 'files_prefix_scans']
                    counts[cmd[0]].append(count)
        for pair in counts.values():
            if pair:
                assert 0 < pair[0] == pair[1], counts
        print('loose prefix scans independent of page count:', counts)


if __name__ == '__main__':
    main()
