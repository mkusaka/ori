"""Compare combined filter packets, registered spelling and actual object sets."""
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

    def run(*args, tool=git, data=None, trace=None):
        result = sp.run([tool, *args], cwd=root, input=data, capture_output=True, timeout=15,
                        env=dict(env, GIT_TRACE_PACKET=str(trace)) if trace else env)
        assert not result.returncode, (args, result.returncode, result.stderr[:240])
        return result.stdout

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'config', 'uploadpack.allowFilter', 'true')
    (root/'src/rules+%').write_bytes(b'/keep/\n')
    for name in ('keep', 'omit'):
        (root/'src'/name).mkdir()
        (root/'src'/name/'file').write_text(name)
    run('-C', 'src', 'add', '.')
    run('-C', 'src', 'commit', '-qm', 'filters')
    keep, omit = run('-C', 'src', 'rev-parse', 'HEAD:keep/file', 'HEAD:omit/file').splitlines()

    def members(repo):
        return set(run('-C', repo, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())

    def clone(tool, dest, specs, expected):
        trace = root/(dest+'.trace')
        run('-c', 'protocol.version=2', 'clone', '-q', '--bare', *('--filter='+s for s in specs),
            (root/'src').as_uri(), dest, tool=tool, trace=trace)
        registered = run('-C', dest, 'config', 'remote.origin.partialclonefilter').strip()
        assert registered == expected, (specs, registered)
        packets = [line.split(b'< filter ', 1)[1] for line in trace.read_bytes().splitlines()
                   if b'upload-pack< filter ' in line]
        assert packets == [expected], (specs, packets)
        return members(dest)

    sparse = 'sparse:oid=HEAD:rules+%'
    combined = 'combine:sparse:oid=HEAD:rules%2b%25+tree:3'
    cases = [(['tree:2', 'combine:blob:none+tree:1'], b'combine:tree:2+combine:blob:none%2btree:1'),
             (['combine:tree:3+blob:limit=1k', 'tree:2'], b'combine:tree:3+blob:limit=1k+tree:2'),
             (['combine:tree%3A2+blob:none'], b'combine:tree%3A2+blob:none'),
             ([sparse, 'tree:3'], combined.encode()),
             (['tree:3', combined], b'combine:tree:3+combine:sparse:oid=HEAD:rules%252b%2525%2btree:3')]
    for i, (specs, expected) in enumerate(cases):
        oracle = clone(git, 'oracle'+str(i), specs, expected)
        assert clone(client, 'candidate'+str(i), specs, expected) == oracle
        if i >= 3:
            assert keep in oracle and omit not in oracle
        print('clone paired', expected.decode(), flush=True)

    for i, spec in enumerate((combined, cases[-1][1].decode())):
        def receive(tool, dest):
            run('init', '-q', dest)
            config = root/dest/'.git/config'
            before = config.read_bytes()
            trace = root/(dest+'.trace')
            output = run('-C', dest, '-c', 'protocol.version=2', 'fetch-pack', '--no-progress', '--filter='+spec,
                         '../src', 'HEAD', tool=tool, trace=trace)
            assert trace.read_bytes().count(b'upload-pack< filter '+spec.encode()+b'\n') == 1
            assert config.read_bytes() == before and not (config.parent/'FETCH_HEAD').exists()
            assert not run('-C', dest, 'for-each-ref') and not list(config.parent.rglob('*.keep'))
            return output, members(dest)
        oracle = receive(git, 'receive-git'+str(i))
        assert keep in oracle[1] and omit not in oracle[1]
        assert receive(client, 'receive-client'+str(i)) == oracle
        print('fetch-pack paired', spec, flush=True)

    for i, spec in enumerate((sparse, combined, cases[-1][1].decode())):
        def packed(tool, dest):
            pack = run('-C', 'src', 'pack-objects', '--stdout', '--revs', '--filter='+spec, tool=tool, data=b'HEAD\n')
            run('init', '-q', '--bare', dest)
            run('-C', dest, 'index-pack', '--stdin', data=pack)
            return members(dest)
        oracle = packed(git, 'pack-git'+str(i))
        assert keep in oracle and omit not in oracle
        assert packed(client, 'pack-client'+str(i)) == oracle
        print('pack paired', spec, flush=True)

    for spec in (combined, 'combine:tree:2++blob:none', cases[-1][1].decode()):
        args = ('-C', 'src', 'rev-list', '--objects', '--filter='+spec, 'HEAD')
        assert run(*args, tool=client) == run(*args)
        print('rev-list paired', spec, flush=True)

    for i in range(3):
        run('-C', 'src', 'commit', '-qm', str(i), '--allow-empty')

    def deepen(tool, dest):
        run('clone', '-q', '--depth=1', (root/'src').as_uri(), dest)
        trace = root/(dest+'.trace')
        run('-C', dest, '-c', 'protocol.version=2', 'fetch', '-q', '--deepen=2', 'origin', tool=tool, trace=trace)
        lines = [line.split(b'upload-pack< ')[1] for line in trace.read_bytes().splitlines() if b'upload-pack< ' in line]
        start = lines.index(b'thin-pack')
        end = next(i for i in range(start, len(lines)) if lines[i].startswith(b'have '))
        assert run('-C', dest, 'rev-list', '--count', 'HEAD') == b'3\n'
        return lines[start:end+1], (root/dest/'.git/shallow').read_bytes()

    oracle = deepen(git, 'deepen-git')
    assert [line.split()[0] for line in oracle[0]] == [b'thin-pack', b'no-progress', b'include-tag', b'ofs-delta',
                                                      b'shallow', b'deepen', b'deepen-relative', b'want', b'have']
    assert deepen(client, 'deepen-client') == oracle
    print('relative deepen argument order and boundary paired', flush=True)

    if client == git:
        return
    service = root/'service'
    service.write_text('#!/bin/sh\ntouch "$HOME/contacted"\nexit 1\n')
    service.chmod(0o700)
    control = sp.run([client, 'clone', '-q', '--bare', '--upload-pack='+str(service), '--filter=blob:none',
                      '--filter=tree:1', (root/'src').as_uri(), 'control'], cwd=root, env=env,
                     capture_output=True, timeout=10)
    assert control.returncode and (root/'contacted').exists()
    (root/'contacted').unlink()
    for spec in ('combine:tree:1+combine:tree:2%2b', 'combine:sparse:oid=x%00', 'combine:sparse:oid=x%0a',
                 'combine:sparse:oid=bad%xx', 'combine:sparse:oid=bad@name', 'sparse:oid='+'+'*40):
        result = sp.run([client, 'clone', '-q', '--bare', '--upload-pack='+str(service), '--filter=blob:none',
                         '--filter='+spec, (root/'src').as_uri(), 'refused'], cwd=root, env=env,
                        capture_output=True, timeout=10)
        assert result.returncode == 128 and not (root/'refused').exists() and not (root/'contacted').exists(), spec
    print('six invalid or over-budget combinations refused before contact', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
