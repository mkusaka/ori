"""Compare proxy authentication selection before discovery, including HTTPS CONNECT."""
import base64
from contextlib import ExitStack
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile
from types import SimpleNamespace
from urllib.parse import urlsplit

from home_paths import backend, prepare, server
from native_proxy import Peer, listen


def check(root, client):
    home, keys, old, tip = prepare(root)
    git, setup = backend.git, backend.setup
    (root/'src').rename(root/'peer')
    prompt = home/'prompt'
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    helper = 'credential.helper=!f() { echo "$1" >>"$HOME/actions"; }; f'
    actions = home/'actions'
    token = secrets.token_hex(16)
    encoded = base64.b64encode(('fixture:'+token).encode()).decode()
    with ExitStack() as stack:
        origin, proxy, other, secure = peers = [stack.enter_context(listen(keys, tls))
                                                 for tls in (False, False, False, True)]
        for peer in peers:
            peer.RequestHandlerClass = Peer
            peer.roots = {'': SimpleNamespace(base=root, env=backend.base, git=git)}
            peer.reject = False
        tunnel = stack.enter_context(server(keys, cert=None, target=secure.server_port))
        url = f'http://127.0.0.1:{origin.server_port}/peer.git'
        tls = f'https://127.0.0.1:{secure.server_port}/peer.git'
        route = f'http://fixture:{token}@127.0.0.1:{proxy.server_port}'
        connect = tunnel.url.replace('://', '://fixture:'+token+'@')
        fallback = f'http://fixture@127.0.0.1:{other.server_port}'
        default = 'http.proxyAuthMethod='
        scoped = 'http.'+url+'.proxyAuthMethod='
        named = 'remote.origin.proxyAuthMethod='
        copy = root/'copy'

        def run(tool, label, op, methods, *, https=False, override=None, fail=False, password=True, direct=False):
            for peer in peers:
                peer.events.clear()
            tunnel.seen.clear()
            endpoint = tls if https else url
            env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_ASKPASS=str(ask))
            if override is not None:
                env['GIT_HTTP_PROXY_AUTHMETHOD'] = override
            if direct:
                env['no_proxy'] = '127.0.0.1'
            chosen = connect if https else route
            if not password:
                chosen = chosen.replace(':'+token+'@', '@')
            cmd = [tool, '-c', 'http.proxy='+fallback, '-c', 'remote.origin.proxy='+chosen]
            if fail:
                cmd.extend(['-c', helper])
            for setting in methods:
                cmd.extend(['-c', setting])
            if op == 'clone':
                cmd.extend(['clone', '-q', endpoint, copy])
            else:
                shutil.copytree(root/'seed', copy)
                setup('-C', copy, 'remote', 'set-url', 'origin', endpoint)
                receipt = copy/'.git/FETCH_HEAD'
                receipt.write_bytes(b'previous receipt\n')
                cmd.extend(['-C', copy])
                cmd.extend(['fetch', '-q', 'origin'] if op == 'fetch' else ['ls-remote', 'origin', 'HEAD'])
            p = sp.run(cmd, cwd=root, env=env, capture_output=True, timeout=20)
            assert all(v.encode() not in p.stdout+p.stderr for v in (token, encoded)), label
            assert not prompt.exists() and not actions.exists(), label
            assert p.returncode == (128 if fail else 0), (label, tool.name, p.returncode)
            assert p.stdout == (tip+b'\tHEAD\n' if op == 'list' and not fail else b''), label
            expected = secure if https else origin if direct else proxy
            for peer in peers:
                if fail or peer is not expected:
                    assert not peer.events, (label, 'unexpected request')
            assert len(tunnel.seen) == int(https and not direct and not fail), (label, 'CONNECT count')
            if fail:
                assert b'authentication method' in p.stderr or b'needs a value' in p.stderr, label
            else:
                events = expected.events
                assert [m for m, _, _ in events] == ['GET', 'POST'] + (['POST'] if op != 'list' else []), label
                for _, headers in tunnel.seen:
                    assert headers['Proxy-Authorization'] == 'Basic '+encoded and not headers['Authorization'], label
                for verb, path, headers in events:
                    suffix = 'info/refs?service=git-upload-pack' if verb == 'GET' else 'git-upload-pack'
                    assert path == (url if expected is proxy else '/peer.git')+'/'+suffix, label
                    assert headers['Host'] == urlsplit(endpoint).netloc and not headers['Authorization'], label
                    assert headers['Proxy-Authorization'] == ('Basic '+encoded if expected is proxy else None), label
            if op == 'clone' and fail:
                assert not copy.exists(), label
                return
            head = tip if op == 'clone' else old
            tracking = old if fail or op == 'list' else tip
            assert setup('-C', copy, 'rev-parse', 'HEAD') == head, label
            assert setup('-C', copy, 'rev-parse', 'origin/main') == tracking, label
            assert (copy/'data').read_bytes() == (b'next\n' if op == 'clone' else b'first\n'), label
            assert not setup('-C', copy, 'status', '--porcelain'), label
            assert token.encode() not in (copy/'.git/config').read_bytes(), label
            setup('-C', copy, 'fsck', '--strict')
            result = None
            if op != 'clone':
                if fail or op == 'list':
                    assert receipt.read_bytes() == b'previous receipt\n', label
                else:
                    result = receipt.read_bytes()
                    assert result.startswith(tip+b'\t\t'), label
            shutil.rmtree(copy)
            return result

        def pair(label, op, methods, **kwargs):
            expected = run(git, label, op, methods, **kwargs)
            assert run(client, label, op, methods, **kwargs) == expected, label
            print(label, op, 'paired', flush=True)

        if client != git:
            # Prove the same username-only proxy reaches both controls with a supported policy.
            settings = ['-c', helper, '-c', 'http.proxy='+route.replace(':'+token+'@', '@'),
                        '-c', default+'basic']
            result = sp.run([client, *settings, 'ls-remote', url], cwd=root, capture_output=True,
                            env=dict(backend.base, GIT_ASKPASS=str(ask)), timeout=15)
            assert result.returncode and actions.read_bytes() == b'get\n' and prompt.exists()
            assert not any(peer.events for peer in peers) and not tunnel.seen
            actions.unlink()
            prompt.unlink()
            print('helper and askpass witnesses passed', flush=True)

        setup('config', '--global', 'http.proxyAuthMethod', 'negotiate')
        for op in ('list', 'clone', 'fetch'):
            pair('global-to-url', op, [scoped+'basic'])
            pair('global-to-named', op, [named+'basic'], https=True)
            pair('global-to-env', op, [], override='basic')
        setup('config', '--global', '--unset', 'http.proxyAuthMethod')

        for op in ('list', 'clone', 'fetch'):
            pair('specific', op, [default+'digest', scoped+'basic'])
            pair('specific-first', op, [scoped+'basic', default+'negotiate'])
            pair('last', op, [default+'negotiate', default+'basic'])
            pair('environment', op, [default+'digest'], override='basic')
            pair('named-environment', op, [named+'negotiate'], override='basic')
            pair('tunnel', op, [default+'digest', named+'negotiate'], https=True, override='basic')
            pair('tunnel-scoped', op, [default+'negotiate', 'http.'+tls+'.proxyAuthMethod=basic'], https=True)
            pair('named', op, [named+'basic', scoped+'digest'])
            pair('bypass', op, [default+'digest', scoped+'basic'], direct=True)
            pair('bypass-tunnel', op, [default+'negotiate', named+'basic'], direct=True, https=True)
            pair('bypass-env', op, [named+'basic'], override='digest', direct=True)
            if client != git:
                for label, config, override in [
                    ('last', [default+'basic', default+'digest'], None),
                    ('specific', [scoped+'negotiate', default+'basic'], None),
                    ('unrelated', [default+'digest', 'http.'+tls+'.proxyAuthMethod=basic'], None),
                    ('named', [named+'digest', scoped+'basic'], None),
                    ('environment', [named+'basic'], 'negotiate'),
                    ('missing', ['http.proxyAuthMethod', named+'basic'], 'basic'),
                ]:
                    for password in (False, True):
                        run(client, label, op, config, override=override, fail=True, password=password)
                for password in (False, True):
                    run(client, 'tunnel', op, [named+'basic'], override='digest', https=True,
                        fail=True, password=password)
                print(op, '14 denials before prompt or contact', flush=True)
            pair('retry', op, [named+'basic'], https=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
