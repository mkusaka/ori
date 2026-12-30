"""Check the exact remote name and address delivered to a protected URL helper."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def serve(name, alias, address):
    root = Path(os.environ['HOME'])
    with (root/'calls').open('ab') as log:
        for value in (name, alias, address):
            log.write(os.fsencode(value)+b'\0')
        log.flush()
        assert input() == 'capabilities'
        print('connect\noption\n', flush=True)
        command = input()
        while command.startswith('option '):
            print('ok', flush=True)
            command = input()
        log.write(command.encode()+b'\0')
    service = command.removeprefix('connect git-')
    assert service in ('upload-pack', 'receive-pack', 'upload-archive')
    if os.environ.get('CUT'):
        sys.exit(7)
    print('', flush=True)
    git = os.environ['SERVER']
    env = {key: os.environ[key] for key in ('PATH', 'HOME', 'GIT_CONFIG_NOSYSTEM', 'LC_ALL')}
    os.execve(git, [git, service, root/'peer'], env)


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=str(root)+':'+os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               DRIVER=str(Path(__file__).resolve()), SERVER=str(git), GIT_AUTHOR_NAME='Test',
               GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
    log = root/'calls'
    schemes = ('bridge+ssh', 'bridge.v2', 'BridgeMix', '3bridge', 'v2-Bridge+ssh.test')
    for name in ('sample', 'sample-2', 'alternate', *schemes):
        helper = root/('git-remote-'+name)
        helper.write_text('#!/bin/sh\nexec python3 "$DRIVER" --serve "${0##*git-remote-}" "$1" "$2"\n')
        helper.chmod(0o700)

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    setup('init', '-qb', 'main', 'peer')
    (root/'peer/data').write_bytes(b'helper transport\n')
    setup('-C', 'peer', 'add', 'data')
    setup('-C', 'peer', 'commit', '-qm', 'first')
    tip = setup('-C', 'peer', 'rev-parse', 'HEAD')
    tar = setup('-C', 'peer', 'archive', 'HEAD')
    setup('clone', '-q', '--no-local', 'peer', 'sender')
    setup('-C', 'sender', 'remote', 'remove', 'origin')
    url = 'sample://example.invalid:4321/a%2Fb/../repo.git'
    second = 'sample-2://[::1]/repo'
    setup('-C', 'sender', 'remote', 'add', 'Team.one', url)
    setup('-C', 'sender', 'remote', 'set-url', '--push', 'Team.one', second)
    allow = ['protocol.sample.allow=always', 'protocol.sample-2.allow=always', 'protocol.alternate.allow=always']

    def run(tool, args, config, extra=None):
        log.write_bytes(b'')
        cmd = [tool]
        for field in config:
            cmd.extend(['-c', field])
        result = sp.run([*cmd, *args], env={**env, **(extra or {})}, cwd=root, capture_output=True, timeout=15)
        return result, log.read_bytes().split(b'\0')[:-1]

    def pair(label, args, alias, address, *, helper='sample', service='upload-pack', config=(), extra=None,
             output=None, clone=False, update=False, fetch=False, grants=allow):
        for tool in (git, client):
            result, calls = run(tool, args, [*grants, *config], extra)
            assert result.returncode == 0, (label, tool.name, result.stderr[:220], calls)
            assert calls == [os.fsencode(v) for v in (helper, alias, address, 'connect git-'+service)], (label, calls)
            if output is not None:
                assert result.stdout == output, label
            if clone:
                assert setup('-C', 'copy', 'rev-parse', 'HEAD') == tip
                assert setup('-C', 'copy', 'config', 'remote.'+alias+'.url') == os.fsencode(args[-2])+b'\n'
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(root/'copy')
            if fetch:
                assert setup('-C', 'empty', 'rev-parse', 'refs/heads/copy') == tip
                assert (root/'empty/.git/FETCH_HEAD').read_bytes().startswith(tip.strip()+b'\t')
                setup('-C', 'empty', 'fsck', '--strict')
                shutil.rmtree(root/'empty')
                setup('init', '-qb', 'start', 'empty')
            if update:
                assert setup('-C', 'peer', 'rev-parse', 'refs/heads/new') == tip
                setup('-C', 'peer', 'update-ref', '-d', 'refs/heads/new', tip.strip())
            else:
                assert not setup('-C', 'peer', 'for-each-ref', 'refs/heads/new')
        print(label, 'paired', flush=True)

    expected = tip.rstrip()+b'\trefs/heads/main\n'
    named = ['-C', 'sender']
    for label, address in [('literal', url), ('opaque', 'sample:///a b/%0A?one=1#two'),
                           ('nested', 'sample://host/a::b'), ('byte', os.fsdecode(b'sample://host/\xff'))]:
        pair(label, ['ls-remote', address, 'refs/heads/main'], address, address, output=expected)
    listing = [*named, 'ls-remote', 'Team.one', 'refs/heads/main']
    pair('named', listing, 'Team.one', url, output=expected)
    pair('allow-list', listing, 'Team.one', url, output=expected, grants=(), extra={'GIT_ALLOW_PROTOCOL': 'file:sample'})
    pair('user', listing, 'Team.one', url, output=expected, grants=['protocol.sample.allow=user'])
    pair('configured', listing, 'Team.one', url, helper='alternate', config=['remote.Team.one.vcs=alternate'],
         output=expected)
    pair('rewritten', ['ls-remote', 'seed:repo', 'refs/heads/main'], 'seed:repo', 'sample://host/repo',
         config=['url.sample://host/.insteadOf=seed:'], output=expected)
    pair('forced', ['ls-remote', 'sample::'+second, 'refs/heads/main'], 'sample::'+second, second, output=expected)
    pair('clone', ['clone', '-q', url, 'copy'], 'origin', url, clone=True)
    pair('clone-origin', ['clone', '-q', '-o', 'up', second, 'copy'], 'up', second, helper='sample-2', clone=True)
    setup('init', '-qb', 'start', 'empty')
    pair('fetch', ['-C', 'empty', 'fetch', '-q', 'up', 'main:refs/heads/copy'], 'up', url,
         config=['remote.up.url='+url], fetch=True)
    pair('archive', [*named, 'archive', '--remote=Team.one', 'HEAD'], 'Team.one', url,
         service='upload-archive', output=tar)
    for preview in (True, False):
        flags = ['--dry-run'] if preview else []
        pair('preview' if preview else 'send', [*named, 'push', '-q', *flags, 'Team.one', 'main:refs/heads/new'],
             'Team.one', second, helper='sample-2', service='receive-pack', update=not preview)
    for scheme in schemes:
        permission = ['protocol.'+scheme+'.allow=always']
        endpoint = scheme+'://host/project'
        pair('scheme-'+scheme, ['ls-remote', endpoint, 'refs/heads/main'], endpoint, endpoint,
             helper=scheme, grants=permission, output=expected)
        forced = scheme+'::project'
        pair('forced-'+scheme, ['ls-remote', forced, 'refs/heads/main'], forced, 'project',
             helper=scheme, grants=permission, output=expected)
        pair('vcs-'+scheme, listing, 'Team.one', url, helper=scheme, grants=permission,
             config=['remote.Team.one.vcs='+scheme], output=expected)
    pair('scheme-precedence', listing, 'Team.one', 'project', helper='bridge+ssh',
         config=['remote.Team.one.vcs=alternate', 'remote.Team.one.url=', 'remote.Team.one.url=bridge+ssh::project'],
         grants=['protocol.bridge+ssh.allow=always'], output=expected)
    for value in ('Always', 'USER', 'uSeR'):
        pair('grant-'+value, listing, 'Team.one', url, grants=['protocol.sample.allow='+value], output=expected)
    for value in ('True', 'ON', 'YeS'):
        pair('source-'+value, listing, 'Team.one', url, grants=['protocol.sample.allow=user'],
             extra={'GIT_PROTOCOL_FROM_USER': value}, output=expected)
    # A protocol subsection is case-sensitive even though its policy value is not.
    mixed = 'BridgeMix://host/project'
    request = ['ls-remote', mixed, 'refs/heads/main']
    pair('exact-list', request, mixed, mixed, helper='BridgeMix', output=expected, grants=(),
         extra={'GIT_ALLOW_PROTOCOL': 'bridge.v2:BridgeMix'})
    setup('config', '--file', 'protected', 'protocol.BridgeMix.allow', 'UsEr')
    pair('protected-file', request, mixed, mixed, helper='BridgeMix', output=expected, grants=(),
         extra={'GIT_CONFIG_GLOBAL': str(root/'protected'), 'GIT_PROTOCOL_FROM_USER': 'YES'})
    if client == git:
        return
    for policy in ('user', 'always'):
        for setting in ('bridgemix', 'Bridge', 'BridgeMix.sub'):
            wrong = ['protocol.'+setting+'.allow='+policy]
            result, calls = run(client, request, wrong)
            assert result.returncode == 128 and not calls and not result.stdout, (policy, setting, calls)
    # A local override cannot grant what the last protected entry denied, or undo a policy refusal.
    for protected, local in [('nEver', 'Always'), ('User', 'NEVER')]:
        setup('config', '--file', 'protected', 'protocol.BridgeMix.allow', protected)
        setup('-C', 'sender', 'config', 'protocol.BridgeMix.allow', local)
        result, calls = run(client, [*named, *request], [], {'GIT_CONFIG_GLOBAL': str(root/'protected')})
        assert result.returncode == 128 and not calls and not result.stdout, (protected, local, calls)
    setup('-C', 'sender', 'config', '--unset', 'protocol.BridgeMix.allow')
    for label, config, extra in [
        ('case-list', [], {'GIT_ALLOW_PROTOCOL': 'bridgemix'}),
        ('prefix-list', [], {'GIT_ALLOW_PROTOCOL': 'Bridge'}),
        ('deny-last', ['protocol.BridgeMix.allow=Always', 'protocol.BridgeMix.allow=NeVeR'], {}),
        ('deny-typo', ['protocol.BridgeMix.allow=Use'], {}),
        ('deny-space', ['protocol.BridgeMix.allow=user '], {}),
    ]:
        result, calls = run(client, request, config, extra)
        assert result.returncode == 128 and not calls and not result.stdout, (label, calls)
    for value in ('', '0', 'Off', 'FALSE', 'No', 'tru', 'y', '1x'):
        for grant in ({'GIT_ALLOW_PROTOCOL': 'BridgeMix'}, {'GIT_CONFIG_GLOBAL': str(root/'protected')}):
            result, calls = run(client, request, [], {**grant, 'GIT_PROTOCOL_FROM_USER': value})
            assert result.returncode == 128 and not calls and not result.stdout, (value, calls)
    print('mismatched grants, denied and invalid user sources refused before launch', flush=True)
    setup('config', '--file', 'global', 'protocol.sample.allow', 'always')
    setup('-C', 'sender', 'config', 'protocol.sample.allow', 'never')
    result, calls = run(client, listing, [], {'GIT_CONFIG_GLOBAL': str(root/'global')})
    assert result.returncode == 128 and not calls
    setup('-C', 'sender', 'config', 'protocol.sample.allow', 'always')
    for label, config, extra in [('local-only', [], {}), ('global-default', ['protocol.allow=always'], {}),
                                 ('deny', ['protocol.sample.allow=never'], {}),
                                 ('non-user', allow, {'GIT_PROTOCOL_FROM_USER': '0'}),
                                 ('excluded', allow, {'GIT_ALLOW_PROTOCOL': 'sample-2'}),
                                 ('different', ['protocol.sample-2.allow=always'], {})]:
        result, calls = run(client, listing, config, extra)
        assert result.returncode == 128 and not calls and not result.stdout, (label, calls)
    result, calls = run(client, ['-C', 'empty', 'fetch', url, 'main:refs/heads/copy'], [])
    assert result.returncode == 128 and not calls and not (root/'empty/.git/FETCH_HEAD').exists()
    assert not setup('-C', 'empty', 'for-each-ref')
    result, calls = run(client, [*named, 'push', 'Team.one', 'main:refs/heads/new'], [allow[0]])
    assert result.returncode == 128 and not calls and not setup('-C', 'peer', 'for-each-ref', 'refs/heads/new')
    result, calls = run(client, [*named, 'archive', '--remote=Team.one', '-o', 'out.tar', 'HEAD'], [])
    assert result.returncode == 128 and not calls and not (root/'sender/out.tar').exists()
    for address in (url, 'sample://host/bad\nvalue', 'sample://host/bad\tvalue'):
        result, calls = run(client, ['clone', '-q', address, 'copy'], [] if address == url else allow)
        assert result.returncode == 128 and not calls and not (root/'copy').exists(), (address, calls)
    result, calls = run(client, ['clone', '-q', url, 'copy'], allow, {'CUT': '1'})
    assert result.returncode != 0 and len(calls) == 4 and not (root/'copy').exists(), calls
    pair('clean-retry', ['clone', '-q', url, 'copy'], 'origin', url, clone=True)
    print('untrusted routes and invalid addresses refused before launch; one cut session and clean retry passed')


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(*sys.argv[2:])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
