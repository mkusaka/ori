"""Check which proxy receives a request after direct HTTP upgrades to HTTPS."""
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
from urllib.parse import urlsplit

from home_paths import backend, prepare, server
from proxy_bypass import Redirect, Reject
from proxy_redirect import Direct


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    ask = root/'ask'
    ask.write_text('#!/bin/sh\ntouch "$HOME/prompt"\nexit 1\n')
    ask.chmod(0o700)
    with server(keys) as secure, server(keys, cert=None, target=secure.server_port) as tunnel, \
            server(keys, cert=None) as deny, server(keys, cert=None) as middle, \
            server(keys, cert=None) as entry:
        entry.RequestHandlerClass = middle.RequestHandlerClass = Redirect
        deny.RequestHandlerClass = Reject
        secure.RequestHandlerClass = Direct
        source = entry.url.replace('127.0.0.1', 'localhost')+'/peer.git'
        middle.redirect = secure.url
        discovery = '/peer.git/info/refs?service=git-upload-pack'
        authority = urlsplit(secure.url).netloc

        def run(tool, label, op, route, variables, *, config=(), chain=False, retire=False):
            entry.redirect = middle.url if chain else secure.url
            secure.retire = retire
            for listener in (entry, middle, deny, secure, tunnel):
                listener.seen.clear()
            start = secure.attempts
            backend.events, backend.responses = [], []
            env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_ASKPASS=str(ask), **variables)
            args = [tool]
            for setting in config:
                args.extend(['-c', setting])
            if op == 'list':
                args += ['ls-remote', source, 'HEAD']
            elif op == 'clone':
                args += ['clone', '-q', source, 'copy']
            else:
                shutil.copytree(root/'seed', copy)
                setup('-C', copy, 'remote', 'set-url', 'origin', source)
                args += ['-C', copy, 'fetch', '-q', 'origin']
            result = sp.run(args, cwd=root, env=env, capture_output=True, timeout=20)
            assert not (home/'prompt').exists(), label
            assert entry.seen == [discovery], (label, entry.seen)
            assert middle.seen == ([discovery] if chain else []), label
            success = route in ('direct', 'tunnel')
            assert result.returncode == (0 if success else 128), (tool.name, label, result.returncode)
            assert result.stdout == (tip+b'\tHEAD\n' if op == 'list' and success else b''), label
            assert deny.seen == ([('CONNECT', authority)] if route == 'denied' else []), label
            phases = ['get', 'post'] + ([] if op == 'list' else ['post'])
            count = len(phases) if retire else 1
            assert len(tunnel.seen) == (count if route == 'tunnel' else 0), label
            for name, headers in tunnel.seen:
                assert name == authority and not headers['Proxy-Authorization'] and not headers['Authorization'], label
            assert secure.attempts-start == (count if success else 0), label
            if success:
                assert [event[0] for event in backend.events] == phases, label
                assert len(secure.seen) == len(phases), label
                for verb, path, headers in secure.seen:
                    assert path == (discovery if verb == 'GET' else '/peer.git/git-upload-pack'), label
                    assert headers['Host'] == authority and not headers['Proxy-Authorization'], label
            else:
                assert not secure.seen and not backend.events, label
                if route == 'unavailable':
                    assert b'proxy bypass policy' in result.stderr, label
                if op == 'clone':
                    assert not copy.exists(), label
                    return
            if op == 'list':
                return
            ids = setup('-C', copy, 'rev-parse', 'HEAD', 'origin/main').splitlines()
            assert ids == [first if op == 'fetch' else tip, tip if success else first], label
            assert setup('-C', copy, 'config', 'remote.origin.url') == source.encode(), label
            assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n'), label
            assert not setup('-C', copy, 'status', '--porcelain'), label
            refs = setup('-C', copy, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            setup('-C', copy, 'fsck', '--strict')
            receipt = (copy/'.git/FETCH_HEAD').read_bytes() if op == 'fetch' and success else None
            shutil.rmtree(copy)
            return refs, receipt

        def pair(label, op, route, variables, **kwargs):
            gold = run(git, label, op, route, variables, **kwargs)
            actual = run(client, label, op, route, variables, **kwargs)
            assert actual == gold, label
            print(label, op, route, 'paired', flush=True)

        for op in ('list', 'clone', 'fetch'):
            pair('https', op, 'tunnel', dict(https_proxy=tunnel.url))
            pair('upper', op, 'tunnel', dict(HTTPS_PROXY=tunnel.url), chain=True)
            pair('reopen', op, 'tunnel', dict(https_proxy=tunnel.url), retire=True)
            pair('denied', op, 'denied', dict(https_proxy=deny.url))
            pair('lower-wins', op, 'tunnel', dict(HTTPS_PROXY=deny.url, https_proxy=tunnel.url))
            pair('match-target', op, 'direct', dict(https_proxy=deny.url, NO_PROXY='127.0.0.1'))
            pair('explicit-empty', op, 'direct', dict(https_proxy=deny.url), config=['http.proxy='])
            pair('empty-http', op, 'direct', dict(http_proxy='', https_proxy=deny.url))
            pair('fixed-http', op, 'tunnel', dict(http_proxy=tunnel.url, https_proxy=deny.url, no_proxy='localhost'))
            pair('fixed-all', op, 'tunnel', dict(ALL_PROXY=tunnel.url, https_proxy=deny.url, no_proxy='localhost'))
            if client != git:
                for value in (deny.url.replace('://', '://fixture@'), deny.url+'/path'):
                    run(client, 'unavailable', op, 'unavailable', dict(https_proxy=value), chain=True)
                print(op, 'two unavailable upgrade routes stopped before CONNECT', flush=True)
            pair('retry', op, 'tunnel', dict(https_proxy=tunnel.url))


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
