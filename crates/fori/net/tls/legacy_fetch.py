"""Compare the first want and final acknowledgments from legacy upload-pack."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=os.environ['PATH'], HOME=str(root), GIT_CONFIG_NOSYSTEM='1', GIT_NO_LAZY_FETCH='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid')

    def run(*args, tool=git, trace=None):
        result = sp.run([tool, *args], cwd=root, capture_output=True, timeout=15,
                        env=dict(env, GIT_TRACE_PACKET=str(trace)) if trace else env)
        assert result.returncode == 0, (args, result.returncode, result.stderr[:240])
        return result.stdout

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'config', 'uploadpack.allowFilter', 'true')
    url = (root/'src').as_uri()
    for i in range(4):
        (root/'src/file').write_text(str(i))
        run('-C', 'src', 'add', 'file')
        run('-C', 'src', 'commit', '-qm', str(i))
        if i == 1:
            run('clone', '-q', url, 'seed')
    run('-C', 'src', 'branch', 'other', 'HEAD^')
    tip = run('-C', 'src', 'rev-parse', 'HEAD').strip()

    def observe(tool, dest, version, case):
        trace = root/(dest+'.trace')
        config = ('-c', 'protocol.version='+version)
        if case in ('clone', 'depth', 'filter'):
            flags = {'clone': [], 'depth': ['--depth=2'], 'filter': ['--filter=blob:none']}[case]
            run(*config, 'clone', '-q', '--bare', *flags, url, dest, tool=tool, trace=trace)
        elif case == 'deepen':
            run('clone', '-q', '--depth=1', url, dest)
            run('-C', dest, *config, 'fetch', '-q', '--deepen=2', 'origin', tool=tool, trace=trace)
        else:
            if case == 'incremental':
                run('clone', '-q', '--no-local', 'seed', dest)
            else:
                run('init', '-q', dest)
            flags = {'plain': [], 'tags': ['--include-tag', '--thin'], 'incremental': ['--thin'],
                     'filtered': ['--filter=blob:none']}[case]
            output = run('-C', dest, *config, 'fetch-pack', '--no-progress', *flags, url, 'HEAD', tool=tool, trace=trace)
            assert output.split() == [tip, b'HEAD'], (case, output)
        lines = trace.read_bytes().splitlines()
        wants = [line.split(b'upload-pack< want ')[1].split() for line in lines if b'upload-pack< want ' in line]
        assert wants and all(len(row) == 1 for row in wants[1:]), wants
        flags = wants[0][1:]
        assert len(flags) == len(set(flags))
        agents = [f for f in flags if f.startswith(b'agent=')]
        assert len(agents) == 1 and agents[0].startswith(b'agent=git/' if tool == git else b'agent=fori/'), flags
        flags[flags.index(agents[0])] = b'agent'
        acks = [line.split(b'upload-pack> ACK ')[1].split() for line in lines if b'upload-pack> ACK ' in line]
        if case == 'incremental':
            assert any(row[1:] == [b'common'] for row in acks) and len(acks[-1]) == 1, acks
        ids = run('-C', dest, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines()
        assert tip in ids
        shallow = root/dest/run('-C', dest, 'rev-parse', '--git-path', 'shallow').strip().decode()
        return flags, sorted(ids), shallow.read_bytes() if shallow.exists() else None

    for version in ('0', '1'):
        for case in ('plain', 'tags', 'incremental', 'filtered', 'clone', 'depth', 'filter', 'deepen'):
            dest = version+'-'+case
            expected = observe(git, 'oracle-'+dest, version, case)
            actual = observe(client, 'candidate-'+dest, version, case)
            assert actual == expected, (dest, actual[0], expected[0], len(actual[1]), len(expected[1]))
            print(dest, 'paired', *[f.decode() for f in actual[0]], flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
