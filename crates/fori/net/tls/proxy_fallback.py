"""Compare direct discovery followed by an HTTP proxy or HTTPS CONNECT."""
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
from urllib.parse import urlsplit

from home_paths import backend, prepare, server
from proxy_bypass import Redirect
from proxy_redirect import Direct


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    env = dict(backend.base, no_proxy='localhost', GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_ASKPASS=str(ask))
    with server(keys, cert=None) as entry, server(keys) as secure, server(keys, cert=None) as plain, \
            server(keys, cert=None) as forward, server(keys, cert=None, target=secure.server_port) as tunnel:
        entry.RequestHandlerClass = Redirect
        forward.RequestHandlerClass = secure.RequestHandlerClass = Direct
        source = entry.url.replace('127.0.0.1', 'localhost')+'/peer.git'
        discovery = '/info/refs?service=git-upload-pack'

        def run(tool, label, op, tls, *, named=False, bare=False, retire=False, disabled=False, family=False,
                scoped=False, unavailable=None, variable=None):
            proxy, target, handler = (tunnel, secure, secure) if tls else (forward, plain, forward)
            entry.redirect = target.url
            handler.retire = retire
            for listener in (entry, plain, secure, tunnel, forward):
                listener.seen.clear()
            backend.events, backend.responses = [], []
            before = (plain.attempts, secure.attempts, tunnel.attempts, forward.attempts)
            settings = env.copy()
            route = proxy.url.removeprefix('http://') if bare else proxy.url
            if unavailable in ('login', 'environment-login'):
                route = route.replace('://', '://fixture@')
            if unavailable == 'invalid':
                route += '/path'
            if unavailable == 'authority':
                route = 'http://[broken'
            args = [tool]
            if unavailable == 'environment-login' or variable:
                settings[variable or 'http_proxy'] = route
            else:
                key = 'remote.origin.proxy' if named else 'http.'+source+'.proxy' if scoped else 'http.proxy'
                args.extend(['-c', key+'='+route])
            if disabled:
                args.extend(['-c', 'http.followRedirects=false'])
            flags = ['-4'] if family else []
            if op == 'fetch':
                shutil.copytree(root/'seed', copy)
                setup('-C', copy, 'remote', 'set-url', 'origin', source)
                args += ['-C', copy, 'fetch', '-q', *flags, 'origin']
            elif op == 'clone':
                args += ['clone', '-q', *flags, source, 'copy']
            else:
                args += ['ls-remote', source, 'HEAD']
            p = sp.run(args, cwd=root, env=settings, capture_output=True, timeout=20)
            assert entry.seen == ['/peer.git'+discovery], (label, tool.name, entry.seen)
            assert not (home/'prompt').exists(), label
            failed = disabled or unavailable is not None
            assert p.returncode == (128 if failed else 0), (label, tool.name, p.returncode, p.stderr[:140])
            assert p.stdout == (tip+b'\tHEAD\n' if op == 'list' and not failed else b''), label
            if failed:
                assert (plain.attempts, secure.attempts, tunnel.attempts, forward.attempts) == before, label
                assert not backend.events, label
                if unavailable:
                    assert b'proxy bypass policy' in p.stderr, label
                if op == 'clone':
                    assert not copy.exists(), label
                    return
            else:
                phases = ['get', 'post'] + ([] if op == 'list' else ['post'])
                assert [e[0] for e in backend.events] == phases, label
                count = len(phases) if retire else 1
                assert proxy.attempts-before[2 if tls else 3] == count, label
                assert plain.attempts == before[0] and secure.attempts-before[1] == (count if tls else 0), label
                assert (not forward.seen if tls else not tunnel.seen), label
                assert len(tunnel.seen) == (count if tls else 0), label
                for authority, headers in tunnel.seen:
                    assert authority == urlsplit(target.url).netloc and not headers['Proxy-Authorization'], label
                assert len(handler.seen) == len(phases), label
                for method, path, headers in handler.seen:
                    prefix = '' if tls else target.url
                    suffix = discovery if method == 'GET' else '/git-upload-pack'
                    assert path == prefix+'/peer.git'+suffix, label
                    assert headers['Host'] == urlsplit(target.url).netloc, label
                    assert not headers['Proxy-Authorization'] and not headers['Authorization'], label
            if op == 'list':
                return
            ids = setup('-C', copy, 'rev-parse', 'HEAD', 'origin/main').splitlines()
            assert ids == [first if op == 'fetch' else tip, first if failed else tip], label
            assert setup('-C', copy, 'config', 'remote.origin.url') == source.encode(), label
            assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n'), label
            assert not setup('-C', copy, 'status', '--porcelain'), label
            refs = setup('-C', copy, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            setup('-C', copy, 'fsck', '--strict')
            receipt = (copy/'.git/FETCH_HEAD').read_bytes() if op == 'fetch' and not failed else None
            shutil.rmtree(copy)
            return refs, receipt

        def pair(label, op, tls, **kwargs):
            gold = run(git, label, op, tls, **kwargs)
            actual = run(client, label, op, tls, **kwargs)
            assert gold == actual, label
            print(label, op, 'paired', flush=True)

        if client != git:
            forward.retire = False
            backend.events, backend.responses = [], []
            p = sp.run([client, '-c', 'http.proxy=http://[broken', 'ls-remote', forward.url+'/peer.git', 'HEAD'],
                       cwd=root, env=dict(env, no_proxy='127.0.0.1'), capture_output=True, timeout=15)
            assert p.returncode == 0 and p.stdout == tip+b'\tHEAD\n'
            assert [e[0] for e in backend.events] == ['get', 'post']
            print('unused invalid authority left direct access intact', flush=True)

        for op in ('list', 'clone', 'fetch'):
            pair('forward', op, False)
            pair('connect', op, True)
            pair('environment', op, False, variable='http_proxy')
            pair('environment-upgrade', op, True, variable='http_proxy')
            pair('all', op, True, variable='ALL_PROXY')
            pair('bare', op, False, bare=True)
            pair('scoped', op, True, scoped=True)
            pair('reopen', op, False, retire=True)
            pair('reconnect', op, True, retire=True)
            pair('disabled', op, False, disabled=True)
            if op != 'list':
                pair('named', op, False, named=True)
                pair('family', op, True, family=True)
            if client != git:
                for reason in ('login', 'invalid', 'authority', 'environment-login'):
                    run(client, reason, op, False, unavailable=reason)
                print(op, 'four unavailable routes refused before second hop', flush=True)
            pair('retry', op, True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
