"""Small local transport checks with an unwrapped Git upload-pack."""
import os
from pathlib import Path
import shlex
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


def probe_peer():
    # A fetch-only v2 server: listing is neither advertised nor needed for a probe.
    def packet(data):
        return f'{len(data)+4:04x}'.encode() + data

    inp, out = sys.stdin.buffer, sys.stdout.buffer
    out.write(packet(b'version 2\n') + packet(b'fetch=wait-for-done\n') + packet(b'object-format=sha1\n') + b'0000')
    out.flush()
    rows = []
    while header := inp.read(4):
        size = int(header, 16)
        if not size:
            break
        if size > 4:
            rows.append(inp.read(size-4).rstrip(b'\n'))
    if os.environ['TEST_REPLY'] == 'listing':
        assert not rows
        return
    assert rows[0] == b'command=fetch' and rows.count(b'wait-for-done') == 1
    assert [row for row in rows if row.startswith(b'have ')] == [b'have '+os.environ['TEST_TIP'].encode()]
    assert not any(row.startswith(b'want ') for row in rows)
    reply = os.environ['TEST_REPLY'].encode()
    if reply == b'valid':
        out.write(packet(b'acknowledgments\n') + packet(b'ACK '+os.environ['TEST_TIP'].encode()+b'\n') + b'0000')
        out.flush()
        assert not inp.read(4)
    else:
        out.write(reply if reply.startswith(b'000') else packet(reply+b'\n'))


def probe_sections():
    tip = run('-C', 'src', 'rev-parse', 'HEAD')
    env = dict(base, GIT_SSH_VARIANT='ssh', TEST_TIP=tip.decode(),
               GIT_SSH_COMMAND=shlex.join([sys.executable, str(Path(__file__).resolve()), '--probe-peer']))
    remote = 'test.invalid:source'
    for reply in ('packfile', 'shallow-info', 'wanted-refs', 'packfile-uris', '0000', '0001', '0002', 'listing', 'valid'):
        args = ['ls-remote'] if reply == 'listing' else ['fetch', '--negotiate-only', '--negotiation-tip=HEAD']
        expected = "fatal: expected 'acknowledgments'"
        if reply == 'listing':
            expected = "fatal: server doesn't support 'ls-refs'"
        elif not reply.startswith('000'):
            expected += f", received '{reply}'"
        for tool in (git, cli):
            result = subprocess.run([tool, '-C', 'src', *args, remote], cwd=root, env=dict(env, TEST_REPLY=reply),
                                    capture_output=True, timeout=10)
            actual = result.returncode, result.stdout, result.stderr
            want = (0, tip+b'\n', b'') if reply == 'valid' else (128, b'', expected.encode()+b'\n')
            assert actual == want, (tool.name, reply, actual)
            assert not (root / 'src/.git/FETCH_HEAD').exists()
    print('fetch-only v2 peer: probe, listing refusal, four section names and three markers passed')


def followed_tag_guard():
    run('clone', '-q', 'src', 'tag-source')
    run('-C', 'tag-source', 'tag', '-am', 'release', 'release')
    tip = run('-C', 'tag-source', 'rev-parse', 'HEAD')
    hook = root / 'tag-hooks/reference-transaction'
    hook.parent.mkdir()
    hook.write_text('''#!/bin/sh
set -e
rows=$(cat)
case "$1:$rows" in
    preparing:*' refs/tags/release'*)
        if mkdir "$HOME/injected" 2>/dev/null; then
            git -c core.hooksPath=/dev/null update-ref refs/tags/release refs/remotes/origin/main
        fi ;;
esac
''')
    hook.chmod(0o700)
    url = (root / 'tag-source').as_uri()
    run('-c', 'core.hooksPath=' + str(hook.parent), 'clone', '-q', '--single-branch', url, 'raced-tag',
        exe=cli, fail=True)
    assert (root / 'injected').is_dir()
    assert run('-C', 'raced-tag', 'rev-parse', 'refs/tags/release') == tip
    assert not list((root / 'raced-tag/.git').rglob('*.lock'))
    run('clone', '-q', '--single-branch', url, 'clean-tag', exe=cli)
    assert run('-C', 'clean-tag', 'cat-file', '-t', 'refs/tags/release') == b'tag'
    run('-C', 'clean-tag', 'fsck', '--strict')
    print('followed tag: concurrent creation preserved and fresh clone passed')


def reference_guards():
    for name in ['first-store', 'next-store']:
        run('init', '-q', '--bare', name)
    url = (root / 'src').as_uri()
    link = root / 'borrow'
    link.symlink_to('first-store')
    # Change only the reference path while the server advertises its format.
    service = root / 'swap-reference'
    service.write_text('''#!/bin/sh
set -e
rm "$HOME/borrow"
ln -s next-store "$HOME/borrow"
exec git-upload-pack "$@"
''')
    service.chmod(0o700)
    err = run('clone', '-q', '--reference-if-able=borrow', '--upload-pack=' + str(service), url, 'redirected',
              exe=cli, fail=True)
    assert link.resolve() == (root / 'next-store').resolve() and not (root / 'redirected').exists()
    assert b'clone reference changed during discovery' in err, err[:200]
    run('clone', '-q', '--reference=borrow', url, 'stable', exe=cli)
    paths = (root / 'stable/.git/objects/info/alternates').read_text().splitlines()
    assert paths == [str((link / 'objects').resolve())]
    run('-C', 'stable', 'fsck', '--strict')
    run('init', '-q', '--object-format=sha256', 'wide-reference')
    for option in ['--reference', '--reference-if-able']:
        run('clone', option, 'wide-reference', 'src', 'wrong-format', exe=cli, fail=True)
        assert not (root / 'wrong-format').exists()
    print('reference redirection and incompatible hashes refused; stable retry verified')


def shallow_guards():
    service = root / 'unexpected-upload'
    service.write_text('#!/bin/sh\ntouch "$HOME/upload-started"\nexit 1\n')
    service.chmod(0o700)
    url = (root / 'src').as_uri()
    for flags in [
            ['--depth=1', '--shallow-exclude=main'],
            ['--shallow-since=2023-11-14T22:13:27Z', '--depth=1'],
            ['--shallow-exclude=main', '--shallow-exclude=bad\ndeepen 2'],
            ['--shallow-exclude=main', '--shallow-exclude='],
            ['--shallow-exclude=main', '--shallow-exclude=' + 'x'*65506],
            ['--bundle-uri=unused', '--shallow-exclude=one', '--shallow-exclude=two']]:
        run('clone', '--upload-pack=' + str(service), *flags, url, 'bad-boundary', exe=cli, fail=True)
        assert not (root / 'upload-started').exists() and not (root / 'bad-boundary').exists()
        if not flags[0].startswith('--bundle-uri'):
            run('-C', 'src', 'fetch', '--upload-pack=' + str(service), *flags, url, exe=cli, fail=True)
            assert not (root / 'upload-started').exists() and not (root / 'src/.git/FETCH_HEAD').exists()
    print('six clone and five fetch shallow refusals before upload and publication passed')


def borrowed_depth():
    run('init', '-qb', 'main', 'origin')
    for n in range(3):
        (root / 'origin/file').write_text(str(n))
        run('-C', 'origin', 'add', 'file')
        run('-C', 'origin', 'commit', '-qm', str(n))
    run('clone', '-q', '--no-hardlinks', 'origin', 'cache')
    url = (root / 'origin').as_uri()
    args = ['-c', 'protocol.version=2', 'clone', '-q', '-n', '--depth=2', '--reference=cache', url]
    dst = root / 'borrowed-depth'
    dst.mkdir()
    # An empty incoming pack is legitimate, but the boundary commit must
    # still have its complete tree, even without a checkout.
    for rev in ['HEAD:file', 'HEAD^:file', 'HEAD^^{tree}']:
        oid = run('-C', 'cache', 'rev-parse', rev).decode()
        path = root / 'cache/.git/objects' / oid[:2] / oid[2:]
        data = path.read_bytes()
        path.unlink()
        err = run(*args, dst.name, exe=cli, trace='broken-depth', fail=True)
        assert b'not supported' not in err and not list(dst.iterdir()), err[:200]
        assert b'> have ' + run('-C', 'cache', 'rev-parse', 'HEAD') in (root / 'broken-depth').read_bytes()
        (root / 'broken-depth').unlink()
        path.write_bytes(data)
    run(*args, dst.name, exe=cli)
    assert (dst / '.git/shallow').read_bytes().strip() == run('-C', 'origin', 'rev-parse', 'HEAD^')
    assert run('-C', dst.name, 'rev-list', '--count', 'HEAD') == b'2'
    run('-C', dst.name, 'fsck', '--full', '--strict')
    command = 'echo ran >"$HOME/alternate-command"'
    for extra in [['--filter=blob:none'], ['-c', 'core.alternateRefsCommand=' + command],
                  ['-c', 'core.alternateRefsPrefixes=refs/heads/*']]:
        err = run('clone', '--reference=cache', '--depth=1', *extra, url, 'unsupported-depth', exe=cli, fail=True)
        assert b'not supported' in err and not (root / 'unsupported-depth').exists(), err[:200]
        assert not (root / 'alternate-command').exists()
    # A shallow destination is valid; borrowing from a shallow store is not.
    err = run('clone', '--depth=1', '--reference', dst.name, url, 'bad-cache', exe=cli, fail=True)
    assert b'is shallow' in err and not (root / 'bad-cache').exists(), err[:200]
    err = run('clone', '--depth=1', '--reference=wide-reference', url, 'bad-cache', exe=cli, fail=True)
    assert b'incompatible clone reference' in err and not (root / 'bad-cache').exists(), err[:200]
    print('borrowed depth: three incomplete closures refused, retry, filter, enumeration and reference guards passed')


def borrowed_filter():
    url = (root / 'origin').as_uri()
    run('-C', 'origin', 'config', 'uploadpack.allowFilter', 'true')
    dst = root / 'borrowed-filter'
    dst.mkdir()
    args = ['clone', '-q', '-n', '--reference=cache', '--filter=blob:none', url, dst.name]
    cached = run('-C', 'cache', 'rev-parse', 'HEAD')

    def missing(rev, contacted):
        oid = run('-C', 'cache', 'rev-parse', rev).decode()
        path = root / 'cache/.git/objects' / oid[:2] / oid[2:]
        data = path.read_bytes()
        path.unlink()
        try:
            error = run(*args, exe=cli, trace='broken-filter', fail=True)
            assert b'not supported' not in error and not list(dst.iterdir()), error[:200]
            trace = root / 'broken-filter'
            lines = trace.read_bytes()
            assert (b'> have ' + cached in lines) == contacted, lines[-300:]
            assert b'> want ' + oid.encode() not in lines
            trace.unlink()
        finally:
            path.write_bytes(data)

    # The exact tip needs no pack, hence not even a blob is promised.
    missing('HEAD:file', False)
    (root / 'origin/extra').write_text('new')
    run('-C', 'origin', 'add', 'extra')
    run('-C', 'origin', 'commit', '-qm', 'one more file')
    # HEAD:file is also named by the incoming tree. That edge cannot
    # excuse an incomplete borrowed commit or a missing ancestor tree.
    for rev in ['HEAD:file', 'HEAD^:file', 'HEAD^^{tree}']:
        missing(rev, True)
    for spec in ['tree:0', 'combine:blob:none+tree:1']:
        error = run('clone', '--reference=cache', '--filter=' + spec, url, dst.name, exe=cli, fail=True)
        assert b'not supported' in error and not list(dst.iterdir())
    run('clone', '-q', '--depth=1', url, 'short-source')
    run('-C', 'short-source', 'config', 'uploadpack.allowFilter', 'true')
    for version in ('0', '2'):
        error = run('-c', 'protocol.version=' + version, *args[:-2], (root / 'short-source').as_uri(),
                    dst.name, exe=cli, fail=True)
        assert b'shallow source' in error and not list(dst.iterdir()), error[:200]

    def members(name):
        packs = root / name / '.git/objects/pack'
        assert not list(packs.glob('*.keep'))
        run('-C', name, 'fsck', '--full', '--strict')
        result = {}
        for index in packs.glob('*.idx'):
            raw = run('-C', name, 'show-index', data=index.read_bytes())
            marker = index.with_suffix('.promisor').read_bytes()
            assert marker not in result
            result[marker] = sorted(line.split()[1] for line in raw.splitlines())
        assert len(result) == 2
        assert result[b''] == sorted(run('-C', 'cache', 'rev-list', '--objects', '--no-object-names', 'HEAD').splitlines())
        return result

    run(*args, exe=cli)
    run(*args[:-1], 'filtered-control')
    assert members(dst.name) == members('filtered-control')
    run('-C', 'cache', 'repack', '-ad')
    run(*args[:-1], 'packed-cache', exe=cli)
    run(*args[:-1], 'packed-control')
    assert members('packed-cache') == members('packed-control')
    print('filtered reference: four incomplete closures refused, tree and shallow guards, retry and loose/packed membership passed')


def progress():
    # A quiet client can still ask the server for progress. Check the actual
    # counters separately from the request packets in the compatibility tests.
    src = (root / 'src').as_uri()
    for i, (flags, remote, local) in enumerate([
            (['--progress'], True, True), (['-q', '--progress'], True, False),
            (['--progress', '--no-progress'], False, False), (['-v'], False, False)]):
        for j, tool in enumerate((git, cli)):
            dest = f'progress-{i}-{j}'
            result = subprocess.run([tool, 'clone', *flags, src, dest], cwd=root, env=base,
                                    capture_output=True, check=True, timeout=20)
            assert not result.stdout
            assert (b'remote: Counting objects: 100% (3/3)' in result.stderr) == remote
            assert (b'Receiving objects: 100% (3/3), done.' in result.stderr) == local
            assert (root / dest / 'file').read_bytes() == b'content'
    for j, tool in enumerate((git, cli)):
        result = subprocess.run([tool, 'clone', '-vv', src, f'verbose-{j}'], cwd=root, env=base,
                                capture_output=True, check=True, timeout=20)
        tip = run('-C', 'src', 'rev-parse', 'HEAD')
        assert result.stderr.splitlines()[1:] == [b'want '+tip+b' (HEAD)', b'want '+tip+b' (refs/heads/main)']
    print('redirected clone progress, quiet override and verbose wants passed')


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
    blob = run('-C', source, 'rev-parse', 'HEAD:0')
    base['GIT_INTERNAL_LAZY_FETCH_DEPTH'] = '5'
    args = ('clone', '-q', '--filter=blob:none', source.as_uri(), 'limited')
    err = run(*args, exe=cli, trace='limit', fail=True)
    assert b'too many nested lazy fetches' in err
    assert b'want ' + blob not in (root / 'limit').read_bytes()
    assert not (root / 'limited').exists()
    base['GIT_INTERNAL_LAZY_FETCH_DEPTH'] = '4'
    run(*args, exe=cli, trace='retry')
    assert b'want ' + blob in (root / 'retry').read_bytes()
    assert (root / 'limited/0').read_bytes() == (source / '0').read_bytes()
    del base['GIT_INTERNAL_LAZY_FETCH_DEPTH']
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
    run('-C', 'server', 'config', 'promisor.sendFields', 'partialCloneFilter')
    rule = 'promisor.acceptFromServerUrl=cdn=' + root.as_uri() + '/*'
    run('clone', '-c', rule, '-c', 'remote.cdn.url=' + (root / 'taken').as_uri(),
        '-c', 'remote.cdn.promisor=true', '-c', 'remote.cdn.uploadpack=touch contacted',
        '-c', 'promisor.storeFields=partialCloneFilter', '--filter=blob:none', (root / 'server').as_uri(),
        'created', exe=cli, trace='auto-peer')
    assert run('-C', 'created', 'config', 'remote.cdn.url') == (root / 'taken').as_uri().encode()
    assert not (root / 'created/contacted').exists()
    assert run('-C', 'created', 'config', 'remote.cdn-1.url') == source.as_uri().encode()
    assert run('-C', 'created', 'config', 'remote.cdn-1.advertisedas') == b'lop'
    assert run('-C', 'created', 'config', 'remote.cdn-1.partialclonefilter') == b'blob:none'
    assert (root / 'created/added').read_text() == 'added\n'
    run('-C', 'created', 'config', 'promisor.acceptFromServer', 'All')
    run('-C', 'created', 'config', 'remote.lop.url', source.as_uri())
    run('-C', 'created', 'config', 'remote.lop.promisor', 'true')
    run('-C', 'created', 'ls-remote', 'origin', exe=cli, trace='untrusted')
    # The installed upload-pack also writes its own outgoing advertisement to this trace.
    assert b'ls-remote> promisor-remote=' not in (root / 'untrusted').read_bytes()
    run('-C', 'created', '-c', 'promisor.acceptFromServer=KnownUrl', 'ls-remote', 'origin', exe=cli, trace='local-url')
    assert b'ls-remote> promisor-remote=' not in (root / 'local-url').read_bytes()
    for spec, accepted in [('blob:none', True), ('blob:limit=1', False)]:
        run('-c', 'remote.lop.url=' + source.as_uri(), '-c', 'remote.lop.promisor=true',
            '-c', 'remote.lop.partialCloneFilter=' + spec, '-c', 'promisor.acceptFromServer=KnownUrl',
            '-c', 'promisor.checkFields=partialCloneFilter', 'ls-remote', (root / 'server').as_uri(),
            exe=cli, trace='fields')
        packets = (root / 'fields').read_bytes()
        assert (b'ls-remote> promisor-remote=lop' in packets) == accepted
        (root / 'fields').unlink()
    print('allowlisted peer: collision suffix, filter storage and matching, local-only trust refusal passed')

    grant = ('-c', 'promisor.acceptFromServer=KnownUrl', '-c', 'remote.lop.promisor=true',
             '-c', 'remote.lop.url=' + source.as_uri())
    origin = (root / 'server').as_uri()
    run('clone', '--filter=auto', origin, 'denied', exe=cli, fail=True)
    assert not (root / 'denied').exists()
    for i, size in enumerate(('9500', '5678', '5432')):
        run('-C', 'server', 'config', 'remote.lop.partialCloneFilter', 'blob:limit=' + size)
        if not i:
            run(*grant, 'clone', '--no-checkout', '--filter=auto', origin, 'auto', exe=cli, trace=size)
        else:
            run('-C', source, 'commit', '--allow-empty', '-qm', size)
            run('-C', source, 'push', '-q', origin, 'HEAD:refs/heads/auto-update')
            run('-C', 'auto', *grant, 'fetch', *(['--filter=auto'] if i == 1 else []), exe=cli, trace=size)
        assert run('-C', 'auto', 'config', 'remote.origin.partialclonefilter') == b'auto'
        packets = (root / size).read_bytes()
        assert b'> filter blob:limit=' + size.encode() in packets and b'> filter auto' not in packets
    run('-C', 'auto', 'config', 'promisor.acceptFromServer', 'All')
    run('-C', 'auto', 'config', 'remote.lop.url', source.as_uri())
    run('-C', 'auto', 'config', 'remote.lop.promisor', 'true')
    assert b'protected promisor' in run('-C', 'auto', 'fetch', exe=cli, fail=True)
    print('protected auto: clone 9500, explicit fetch 5678, implicit fetch 5432; local-only refused')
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
    if sys.argv[1] == '--probe-peer':
        sys.exit(probe_peer())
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
        probe_sections()
        followed_tag_guard()
        reference_guards()
        shallow_guards()
        borrowed_depth()
        borrowed_filter()
        progress()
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
        for args, expected in [
                (['--depth=1', 'src', 'local-depth'], b"Cloning into 'local-depth'...\nwarning: --depth is ignored"),
                (['empty', 'unborn'], b'warning: You appear to have cloned an empty repository.'),
                (['--branch', 'missing', 'src', 'no-branch'], b'Remote branch missing not found in upstream origin'),
                (['src', 'client'], b"destination path 'client' already exists and is not an empty directory.")]:
            result = subprocess.run([cli, 'clone', *args], cwd=root, env=base, capture_output=True, timeout=12)
            assert result.returncode == (128 if args[-1] in ('no-branch', 'client') else 0)
            assert expected in result.stderr
        assert not (root / 'no-branch').exists()
        print('local clone warning order, empty source and destination diagnostics passed')
        error = run('-C', 'empty', '-c', 'protocol.version=0', 'fetch-pack', '../src', parent, exe=cli, fail=True)
        assert b'Server does not allow request for unadvertised object' in error
        print('detached single branch: no wildcard; unadvertised v0 ID refused')
        run('-C', 'src', 'config', 'uploadpack.allowFilter', 'true')
        run('-C', 'src', 'branch', 'base', parent)
        run('-C', 'src', 'bundle', 'create', '../slice.bundle', 'main', '--not', 'base', exe=cli)
        assert run('-C', 'src', 'bundle', 'list-heads', '../slice.bundle') == tip + b' refs/heads/main'
        run('-C', 'src', 'bundle', 'verify', '../slice.bundle')
        run('-C', 'src', 'branch', '-D', 'base')
        service = 'test -z "$GIT_PROTOCOL" && git-upload-archive'
        assert run('archive', '--exec=' + service, '--remote=src', 'HEAD', exe=cli) == run('archive', '--remote=src', 'HEAD')
        url = (root / 'src').as_uri()
        run('init', '-q', 'filtered')
        run('-C', 'filtered', 'fetch', '--filter=blob:none', url, 'main:refs/heads/other', exe=cli)
        assert run('-C', 'filtered', 'config', 'remote.' + url + '.promisor') == b'true'
        assert run('-C', 'filtered', 'rev-parse', 'other') == tip
        assert b'?' in run('-C', 'filtered', 'rev-list', '--objects', '--missing=print', 'other')
        run('-C', 'filtered', 'fsck')
        run('clone', '--no-local', '-c', 'remote.origin.vcs=testgit', 'src', 'unsupported', exe=cli, fail=True)
        assert not (root / 'unsupported').exists()
        run('init', '-q', 'relative')
        run('-C', 'relative', 'fetch', '--filter=blob:none', '../src', 'main:refs/heads/other', exe=cli)
        assert run('-C', 'relative', 'config', 'remote.../src.promisor') == b'true'
        for version in ('0', '2'):
            dest = 'limit' + version
            run('-c', 'protocol.version=' + version, 'clone', '--filter=blob:limit=1k', url, dest,
                exe=cli, trace=dest + '.trace')
            assert run('-C', dest, 'config', 'remote.origin.partialclonefilter') == b'blob:limit=1024'
            packets = (root / (dest + '.trace')).read_bytes()
            assert b'> filter blob:limit=1024' in packets and b'blob:limit=1k' not in packets
        print('negated bundle, custom archive, unnamed and relative filtered fetch, v0/v2 limit expansion passed')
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
