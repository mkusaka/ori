"""Small local transport checks with an unwrapped Git upload-pack."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def run(*args, exe=None, data=None, trace=None, fail=False):
    env = base.copy()
    if trace:
        env['GIT_TRACE_PACKET'] = str(root / trace)
        env['GIT_TRACE2_EVENT'] = str(root / (trace + '.events'))
        env['GIT_TRACE2_EVENT_NESTING'] = '10'
    result = subprocess.run([exe or git, *args], cwd=root, env=env, input=data, capture_output=True, timeout=20)
    assert result.returncode > 0 if fail else result.returncode == 0, (args[0], result.returncode)
    return result.stderr if fail else result.stdout.strip()


def partial():
    run('init', '-q', '-b', 'main', 'source')
    source = root / 'source'
    run('-C', source, 'config', 'uploadpack.allowfilter', 'true')
    run('-C', source, 'config', 'uploadpack.allowanysha1inwant', 'true')
    for i in range(64):
        (source / str(i)).write_text('top\n1\n2\n3\n4\nbottom\n')
    run('-C', source, 'add', '.')
    run('-C', source, 'commit', '-qm', 'base')
    tree = run('-C', source, 'rev-parse', 'HEAD^{tree}')
    run('clone', '--bare', '--filter=tree:0', source.as_uri(), 'thin')
    run('-C', source, 'branch', 'side')
    for i in range(2):
        (source / str(i)).write_text('left\n1\n2\n3\n4\nbottom\n')
    run('-C', source, 'commit', '-qam', 'left')
    marker, = (root / 'thin/objects/pack').glob('*.promisor')
    marker.rename(marker.with_suffix('.saved'))
    run('-C', 'thin', 'fetch', source.as_uri(), 'main', exe=cli, trace='unpromised', fail=True)
    assert b'want ' + tree not in (root / 'unpromised').read_bytes()
    marker.with_suffix('.saved').rename(marker)
    run('-C', 'thin', 'fetch', source.as_uri(), 'main', exe=cli, trace='delta')
    assert b'want ' + tree in (root / 'delta').read_bytes()
    assert (root / 'delta.events').read_bytes().count(b'"key":"fetch_count"') == 1
    run('-C', source, 'switch', '-q', 'side')
    for i in range(2):
        (source / str(i)).write_text('top\n1\n2\n3\n4\nright\n')
    (source / 'added').write_text('added\n')
    run('-C', source, 'add', '.')
    run('-C', source, 'commit', '-qm', 'right')
    run('clone', '--filter=blob:none', '--branch=main', source.as_uri(), 'merge')
    run('-C', 'merge', 'merge', 'origin/side', exe=cli, trace='merge-inputs')
    assert (root / 'merge-inputs.events').read_bytes().count(b'"key":"fetch_count"') == 1
    assert (root / 'merge/added').read_text() == 'added\n'
    for i in range(2):
        assert (root / 'merge' / str(i)).read_text() == 'left\n1\n2\n3\n4\nright\n'
    print('one promised delta recovery and one merge input batch passed')

    run('clone', '--bare', '--origin=lop', '--filter=blob:none', source.as_uri(), 'server')
    run('-C', 'server', 'config', 'promisor.advertise', 'true')
    run('-C', 'server', 'config', 'uploadpack.allowfilter', 'true')
    blob = run('-C', source, 'rev-parse', 'HEAD:added')
    run('-C', 'server', 'pack-objects', '--revs', '--stdout', '--missing=allow-promisor', data=b'HEAD\n', exe=cli)
    run('clone', '-c', 'remote.unused.promisor=true', '-c', 'remote.unused.url=' + (root / 'absent').as_uri(),
        '-c', 'remote.unused.uploadpack=touch contacted',
        '-c', 'remote.lop.promisor=true', '-c', 'remote.lop.url=' + source.as_uri(),
        '-c', 'promisor.acceptfromserver=knownurl', '--filter=blob:limit=1', (root / 'server').as_uri(), 'accepted',
        exe=cli, trace='accepted-packets')
    assert b'> promisor-remote=lop' in (root / 'accepted-packets').read_bytes()
    assert (root / 'accepted/added').read_text() == 'added\n'
    assert not (root / 'accepted/contacted').exists()
    run('--no-lazy-fetch', '-C', 'server', 'cat-file', '-e', blob, fail=True)
    print('accepted promisor supplied checkout without populating server')
    args = ('-C', 'server', 'pack-objects', '--revs', '--stdout', '--filter=blob:limit=1')
    base['GIT_NO_LAZY_FETCH'] = '1'
    assert b'lazy fetching disabled' in run(*args, data=b'HEAD\n', exe=cli, fail=True)
    run('--no-lazy-fetch', '-C', 'server', 'cat-file', '-e', blob, fail=True)
    base['GIT_NO_LAZY_FETCH'] = '0'
    pack = run(*args, data=b'HEAD\n', exe=cli)
    del base['GIT_NO_LAZY_FETCH']
    run('--no-lazy-fetch', '-C', 'server', 'cat-file', '-e', blob)
    assert pack[:4] == b'PACK' and int.from_bytes(pack[8:12], 'big') == 4
    print('server-side lazy materialization requires permission and reapplies size filter')


if __name__ == '__main__':
    git = Path(os.environ['FORI_GIT'])
    cli = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        base = dict(PATH=str(git.parent) + os.pathsep + os.environ['PATH'], HOME=tmp, LC_ALL='C',
                    GIT_CONFIG_NOSYSTEM='1', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                    GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
        partial()
        run('init', '-q', '-b', 'main', 'src')
        (root / 'src/file').write_bytes(b'content')
        run('-C', 'src', 'add', 'file')
        run('-C', 'src', 'commit', '-qm', 'base')
        parent = run('-C', 'src', 'rev-parse', 'HEAD')
        run('-C', 'src', 'checkout', '-q', '--detach')
        run('-C', 'src', 'commit', '--allow-empty', '-qm', 'detached')
        tip = run('-C', 'src', 'rev-parse', 'HEAD')
        run('clone', '--single-branch', 'src', 'client', exe=cli)
        assert run('-C', 'client', 'rev-parse', 'HEAD') == tip
        assert not run('-C', 'client', 'for-each-ref', 'refs/remotes')
        run('-C', 'client', 'config', '--get-all', 'remote.origin.fetch', fail=True)
        run('-C', 'src', 'branch', '-f', 'main', 'HEAD')
        run('init', '-q', 'empty')
        error = run('-C', 'empty', '-c', 'protocol.version=0', 'fetch-pack', '../src', parent, exe=cli, fail=True)
        assert b'Server does not allow request for unadvertised object' in error
        print('detached single branch: no wildcard; unadvertised v0 ID refused')
        run('-C', 'src', 'config', 'uploadpack.allowFilter', 'true')
        for spec, message in [('main:absent', b'unable to access sparse blob'), ('main', b'unable to parse sparse filter data')]:
            err = run('-C', 'src', 'pack-objects', '--stdout', '--revs', '--filter=sparse:oid=' + spec,
                      data=b'HEAD\n', exe=cli, fail=True)
            assert message in err
        print('sparse filter: missing path and non-blob diagnostics passed')
        run('clone', '--bare', '--no-local', '--filter=blob:none', '--filter=tree:1', 'src', 'combined', exe=cli)
        assert run('-C', 'combined', 'config', 'remote.origin.partialclonefilter') == b'combine:blob:none+tree:1'
        run('-C', 'src', 'config', 'promisor.advertise', 'true')
        run('-C', 'src', 'config', 'remote.lop.promisor', 'true')
        run('-C', 'src', 'config', 'remote.lop.url', 'https://example.invalid/objects')
        for case, mode, suffix, accept in [('default', 'none', 'objects', False), ('mismatch', 'all', 'other', False),
                                           ('match', 'knownurl', 'objects', True)]:
            options = [] if case == 'default' else ['-c', 'promisor.acceptfromserver=' + mode]
            run(*options, '-c', 'remote.lop.promisor=true', '-c', 'remote.lop.url=https://example.invalid/' + suffix,
                'ls-remote', 'src', exe=cli, trace=case)
            packets = (root / case).read_bytes()
            assert b'< promisor-remote=<redacted>' in packets
            assert (b'> promisor-remote=lop' in packets) == accept
        print('combined clone filters; promisor default refusal, URL mismatch refusal, trusted opt-in passed')
        run('clone', '--shared', 'src', 'shared')
        run('-C', 'shared', 'tag', 'common')
        run('-C', 'shared', 'commit', '--allow-empty', '-qm', 'extra')
        (root / 'empty/.git/objects/info/alternates').write_text(str(root / 'src/.git/objects') + '\n')
        run('-C', 'empty', '-c', 'protocol.version=2', 'fetch', '../shared', 'HEAD', 'common', exe=cli, trace='alternate')
        trace = (root / 'alternate').read_bytes()
        assert b'have ' + tip in trace and b'have ' + parent not in trace
        events = (root / 'alternate.events').read_bytes().splitlines()
        assert any(b'"fetch-pack"' in line and b'"fetch-info"' in line and b'"haves":1' in line for line in events)
        run('-C', 'empty', 'fsck', '--strict')
        print('fetch: alternate tip offered; connectivity passed')
        run('-C', 'src', 'repack', '-ad')
        directory = root / 'src/.git/objects/pack'
        old = next(directory.glob('pack-*.pack'))
        staged = '.tmp-123-pack'
        checksum = run('-C', 'src', 'pack-objects', '.git/objects/pack/' + staged, data=parent+b'\n').decode()
        negative = f'^{staged}-{checksum}.pack\n'
        data = (negative + old.name + '\n').encode()
        out = run('-C', 'src', 'pack-objects', '--stdin-packs', '../rest', data=data, exe=cli)
        ids = run('verify-pack', '-v', 'rest-' + out.decode() + '.idx').splitlines()
        assert not any(row.startswith(parent) for row in ids) and any(row.startswith(tip) for row in ids)
        run('-C', 'src', 'pack-objects', '--stdin-packs', '../bad', data=negative[1:].encode(), exe=cli, fail=True)
        print('filtered repack: verified staged exclusion; staged positive refused')
        objects = root / 'src/.git/objects'
        objects.rename(root / 'saved')
        objects.mkdir()
        err = run('-C', 'src', 'pack-objects', '--stdout', '--revs', data=b'HEAD\n', exe=cli, fail=True)
        assert b'unable to read ' + tip in err
        (root / 'bare').mkdir()
        run('clone', '--bare', 'src', 'bare', exe=cli, fail=True)
        assert not list((root / 'bare').iterdir())
        print('corrupt local source left pre-existing bare directory empty')
