"""Check that read-only reftable log traversal does not reload per name."""
import json
import os
from pathlib import Path
import subprocess as sp
from tempfile import TemporaryDirectory


def main():
    upstream, candidate = os.environ['FORI_GIT'], os.environ['FORI']
    with TemporaryDirectory(prefix='reflog-count-') as tmp:
        repo = Path(tmp)
        git = [upstream, '-C', repo]
        sp.run([*git, 'init', '-q', '--ref-format=reftable', '-b', 'main'], check=True)
        sp.run([*git, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                'commit', '-qm', 'root', '--allow-empty'], check=True)
        tip = sp.check_output([*git, 'rev-parse', 'HEAD']).strip()
        counts = []
        for n in (1, 64):
            updates = b''.join(b'create refs/heads/log-%03d %s\n' % (i, tip) for i in range(n))
            sp.run([*git, 'update-ref', '--stdin'], input=updates, check=True)
            trace = repo.parent / f'{repo.name}-{n}.trace'
            try:
                expected = sp.run([*git, 'fsck', '--no-dangling'], capture_output=True, check=True)
                actual = sp.run([candidate, '-C', repo, 'fsck', '--no-dangling'], capture_output=True,
                                env=dict(os.environ, GIT_TRACE2_EVENT=str(trace)), check=True)
                assert (actual.stdout, actual.stderr) == (expected.stdout, expected.stderr)
                if not os.path.samefile(candidate, upstream):
                    rows = [json.loads(line) for line in trace.read_bytes().splitlines()]
                    matches = [row['count'] for row in rows if row.get('event') == 'counter'
                               and row.get('category') == 'reftable' and row.get('name') == 'stack_reads']
                    assert len(matches) == 1, matches
                    counts.append(matches[0])
            finally:
                trace.unlink(missing_ok=True)
            sp.run([*git, 'update-ref', '--stdin'],
                   input=b''.join(b'delete refs/heads/log-%03d\n' % i for i in range(n)), check=True)
        if counts:
            assert 0 < counts[0] == counts[1] <= 8, counts
        print('reflog stack reads independent of log count', counts)


if __name__ == '__main__':
    main()
