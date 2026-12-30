"""Compare one-argument HTTP remote lookup and explicit URL precedence on loopback."""
from contextlib import ExitStack
import os
from pathlib import Path
import select
import subprocess as sp
import sys
import tempfile

from http_family import ADV, REQUEST, certificates, listen
from http_remote_proxy import Peer


def check(root, tool):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C', GIT_TERMINAL_PROMPT='0')
    repo = root/'repo'
    sp.run([git, 'init', '-qb', 'main', repo], cwd=root, env=env, check=True)
    certificates(root)
    with ExitStack() as stack:
        first, second, secure = peers = [stack.enter_context(listen(root, tls)) for tls in (False, False, True)]
        for peer in peers:
            peer.RequestHandlerClass = Peer
        a, b, tls = [f'http://127.0.0.1:{p.server_port}' for p in peers]
        tls = tls.replace('http:', 'https:')
        primary, other = a+'/repo', b+'/repo'
        key = 'remote.Team.one.url='
        redirect = 'url.'+b+'/.insteadOf='+a+'/'
        listing = b'option object-format true\nlist\nlist\n\n'
        artifact = repo/'saved'

        def run(client, label, args, settings, peer, *, cwd=repo, helper='remote-http', mode='list', resource=None):
            for server in peers:
                server.events.clear()
            command = [client, '-c', 'http.sslCAInfo='+str(root/'ca.pem')]
            for setting in settings:
                command.extend(['-c', setting])
            command.extend([helper, *args])
            data, expected = listing, b'ok\n\n\n'
            path = '/repo/info/refs?service=git-upload-pack'
            if mode == 'receive':
                data, expected = b'list for-push\n\n', b'\n'
                path = '/repo/info/refs?service=git-receive-pack'
            elif mode == 'get':
                data, expected = b'get '+resource.encode()+b' saved\n\n', b'\n'
                path = '/resource'
            if mode == 'rpc':
                with sp.Popen(command, cwd=cwd, env=env, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE) as proc:
                    try:
                        proc.stdin.write(b'list\nstateless-connect git-upload-pack\n')
                        proc.stdin.flush()
                        intro = b'\n\n'+ADV
                        received = bytearray()
                        while len(received) < len(intro):
                            assert select.select([proc.stdout], [], [], 10)[0], label
                            part = os.read(proc.stdout.fileno(), len(intro)-len(received))
                            assert part, label
                            received.extend(part)
                        assert received == intro, label
                        out, err = proc.communicate(REQUEST, timeout=12)
                    finally:
                        if proc.poll() is None:
                            proc.kill()
                expected = b'00000002'
            else:
                proc = sp.run(command, cwd=cwd, env=env, input=data, capture_output=True, timeout=12)
                out, err = proc.stdout, proc.stderr
            for server in peers:
                if server is not peer:
                    assert not server.events, (label, 'wrong destination')
            if peer is None:
                assert proc.returncode and not out and not artifact.exists(), label
                assert b'fixture-private' not in err, label
                return
            assert proc.returncode == 0 and out == expected, (label, client.name, proc.returncode, out[:64], err[:110])
            events = [('GET', path)]
            if mode == 'rpc':
                events.append(('POST', '/repo/git-upload-pack'))
            if label == 'proxy':
                events = [('GET', a+path)]
            assert [(method, uri) for method, uri, _ in peer.events] == events, label
            if mode == 'get':
                assert artifact.read_bytes() == b'fixture'
                artifact.unlink()

        def pair(label, args, settings, peer=first, **kwargs):
            for client in (git, tool):
                run(client, label, args, settings, peer, **kwargs)
            print(label, 'paired', flush=True)

        # The shared selector must preserve byte names, reset semantics and absence of a default.
        for label, args, status, expected in [
            ('no-default', [], 128, b''),
            ('reset-literal', ['-c', key+other, '-c', key], 0, b'Team.one\n'),
            ('literal-fallback', ['-c', key, '-c', 'url.'+primary+'.insteadOf=Team.one'], 0, primary.encode()+b'\n'),
            ('non-utf8', ['-c', b'remote.t\xffst.url=seed:repo', '-c', 'url.'+a+'/.insteadOf=seed:'], 0, primary.encode()+b'\n'),
        ]:
            requested = [] if not args else [b't\xffst' if label == 'non-utf8' else 'Team.one']
            for client in (git, tool):
                p = sp.run([client, *args, 'ls-remote', '--get-url', *requested], cwd=repo, env=env,
                           capture_output=True, timeout=10)
                assert (p.returncode, p.stdout) == (status, expected), (label, p.returncode, p.stdout)
            print(label, 'paired', flush=True)

        name = ['Team.one']
        pair('configured', name, [key+primary])
        pair('standalone', name, [key+primary], cwd=root)
        pair('literal', [primary], [])
        pair('literal-standalone', [primary], [], cwd=root)
        pair('first', name, [key+primary, key+other])
        pair('reset', name, [key+other, key, key+primary])
        pair('pushurl', name, [key+primary, 'remote.Team.one.pushurl='+other], mode='receive')
        pair('push-alias', name, [key+primary, 'url.'+b+'/.pushInsteadOf='+a+'/'], mode='receive')
        pair('explicit', [*name, primary], [key+other, redirect])
        pair('literal-rewrite', [primary], [redirect], second)
        pair('configured-rewrite', name, [key+primary, redirect], second)
        pair('longest', name, [key+'seed:project/repo', 'url.'+b+'/.insteadOf=seed:',
                              'url.'+a+'/.insteadOf=seed:project/'])
        pair('single-pass', ['seed:repo'], ['url.'+a+'/.insteadOf=seed:', redirect])
        pair('standalone-alias', ['seed:repo'], ['url.'+a+'/.insteadOf=seed:'], cwd=root)
        pair('proxy', name, [key+primary, 'remote.Team.one.proxy='+b], second)
        pair('cached', name, [key+primary], mode='rpc')
        pair('literal-rpc', [primary], [], mode='rpc')
        pair('tls', name, [key+tls+'/repo'], secure, helper='remote-https', mode='rpc')
        pair('get', name, [key+a+'/resource'], resource=a+'/resource', mode='get')
        pair('get-literal', [a+'/resource'], [], resource=a+'/resource', mode='get')
        pair('get-rewrite', [a+'/resource'], [redirect], resource=a+'/resource', mode='get')
        sp.run([git, 'config', '--local', key[:-1], primary], cwd=repo, env=env, check=True)
        pair('local', name, [])
        pair('local-reset', name, [key, key+other], second)
        pair('local-explicit', [*name, other], [], second)
        for directory, content in [('remotes', 'URL: '+primary+'\n'), ('branches', primary+'#main\n')]:
            path = repo/'.git'/directory/'legacy'
            path.parent.mkdir(exist_ok=True)
            path.write_text(content)
            pair(directory, ['legacy'], [])
            path.unlink()
        # A valueless declaration after the selected URL still invalidates the configuration.
        config = repo/'.git/config'
        original = config.read_bytes()
        config.write_bytes(original+b'\n[remote "Team.one"]\n\turl\n')
        for client in (git, tool):
            run(client, 'late-invalid', name, [], None, mode='receive')
        print('late-invalid paired')
        config.write_bytes(original)
        if tool == git:
            return
        # A rewritten discovery and a literal resource read have independent URL policies.
        for peer in peers:
            peer.events.clear()
        raw = a+'/resource'
        result = sp.run([tool, '-c', redirect, '-c', 'http.'+a+'/.extraHeader=X-Route: direct',
                         '-c', 'http.'+b+'/.extraHeader=X-Route: alias', 'remote-http', raw],
                        input=b'list\nget '+raw.encode()+b' saved\n\n', cwd=repo, env=env, capture_output=True, timeout=10)
        assert result.returncode == 0 and result.stdout == b'\n\n' and artifact.read_bytes() == b'fixture'
        assert [(uri, headers['X-Route']) for _, uri, headers in second.events] == [
            ('/resource/info/refs?service=git-upload-pack', 'alias')]
        assert [(uri, headers['X-Route']) for _, uri, headers in first.events] == [('/resource', 'direct')]
        assert not secure.events
        artifact.write_bytes(b'peer')
        result = sp.run([tool, 'remote-http', raw], input=b'get '+raw.encode()+b' saved\n\n', cwd=repo, env=env,
                        capture_output=True, timeout=10)
        assert result.returncode and not result.stdout and artifact.read_bytes() == b'peer'
        artifact.unlink()
        print('separate URL scopes and existing destination preserved')
        legacy = repo/'.git/remotes/reset'
        legacy.write_text('URL: '+primary+'\nURL: \n')
        run(tool, 'terminal-legacy-reset', ['reset'], [], None, mode='receive')
        legacy.unlink()
        print('terminal legacy reset refused without contact')
        for label, args, settings in [
            ('missing', ['missing'], []), ('case', ['team.one'], []),
            ('denied', name, ['protocol.http.allow=never']),
            ('rewrite-denied', name, ['url.file:///repo.insteadOf='+primary]),
            ('custom', ['custom'], ['remote.custom.url=ext::fixture-private']),
            ('helper', ['other'], ['remote.other.url=test::fixture-private']),
            ('query', ['query'], ['remote.query.url='+primary+'?fixture-private']),
        ]:
            run(tool, label, args, settings, None, mode='receive')
        for label, args, settings, resource in [
            ('wrong-host', name, [], other), ('wrong-path', name, [], primary+'-suffix'),
            ('nickname', name, [], name[0]), ('traversal', name, [], primary+' ../escape'),
            ('rewritten-get', [a+'/resource'], [redirect], b+'/resource'),
            ('get-denied', [a+'/resource'], ['url.'+tls+'/.insteadOf='+a+'/', 'protocol.http.allow=never'], a+'/resource'),
        ]:
            run(tool, label, args, settings, None, mode='get', resource=resource)
        assert not (root/'escape saved').exists()
        run(tool, 'retry', name, [], first)
        print('invalid destinations, policy and resource binding refused; clean retry passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
