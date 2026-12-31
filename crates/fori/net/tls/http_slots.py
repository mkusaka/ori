"""Check smart HTTP session settings and numeric validation before discovery."""
from pathlib import Path
import os
import shutil
import subprocess as sp
import sys
import tempfile

from home_paths import backend, prepare, server


LIMITS = ('maxRequests', 'minSessions', 'lowSpeedLimit', 'lowSpeedTime',
          'maxRetries', 'retryAfter', 'maxRetryTime', 'keepAliveIdle', 'keepAliveInterval', 'keepAliveCount')


def worker_settings(root, client, tls, plain, env, tip):
    # Observe the three numeric values passed to each worker without modifying the installed binaries.
    parent, worker = root/'parent', root/'worker'
    parent.mkdir()
    worker.mkdir()
    for original, dest in ((client, parent/'fori'), (client.with_name('fori-http'), worker/'fori-http')):
        try:
            os.link(original, dest)
        except OSError:
            shutil.copy2(original, dest)
    (parent/'fori-tls').symlink_to(worker/'fori-tls')
    log = root/'values'
    for path in (parent/'fori-http', worker/'fori-tls'):
        path.write_text('''#!/bin/sh
name=${0##*/}
printf '%s %s %s %s\\n' "$name" "${GIT_TCP_KEEPIDLE:-default}" "${GIT_TCP_KEEPINTVL:-default}" "${GIT_TCP_KEEPCNT:-default}" >> "$VALUES"
if test "$name" = fori-http; then exec "$REAL_HTTP" "$@"; fi
exec "$REAL_TLS" "$@"
''')
        path.chmod(0o755)
    base = dict(env, VALUES=str(log), REAL_HTTP=str(worker/'fori-http'), REAL_TLS=str(client.with_name('fori-tls')))

    def run(label, origin, settings, expected, **overrides):
        log.unlink(missing_ok=True)
        args = [parent/'fori']
        for setting in settings:
            args.extend(['-c', 'http.'+setting])
        args.extend(['ls-remote', origin.url+'/peer.git', 'HEAD'])
        backend.events, backend.responses, backend.mode = [], [], 'normal'
        result = sp.run(args, cwd=root, env=dict(base, **overrides), capture_output=True, timeout=15)
        assert result.returncode == 0 and result.stdout == tip+b'\tHEAD\n', (label, result.stderr)
        assert [event[0] for event in backend.events] == ['get', 'post']
        workers = ['fori-http', 'fori-tls'] if origin == tls else ['fori-http']
        assert log.read_text().splitlines() == [name+' '+expected for name in workers], label
        return result.stderr

    settings = ['keepAliveIdle=71', 'keepAliveInterval=12', 'keepAliveCount=4']
    run('defaults', tls, [], 'default default default')
    run('plain', plain, settings, '71 12 4')
    run('tls', tls, settings, '71 12 4')
    scoped = [tls.url+'/peer.git.keepAliveIdle=1k', plain.url+'.keepAliveCount=3']
    run('scope', tls, scoped+settings, '1024 12 4')
    run('reverse', tls, settings+scoped, '1024 12 4')
    run('override', tls, settings, '10 7 2', GIT_TCP_KEEPIDLE='010', GIT_TCP_KEEPINTVL='+7', GIT_TCP_KEEPCNT='2')
    run('reset', tls, settings, 'default 12 4', GIT_TCP_KEEPIDLE='-1')
    error = run('invalid', tls, settings, '71 12 4', GIT_TCP_KEEPINTVL='invalid-private-value')
    assert b'failed to parse GIT_TCP_KEEPINTVL' in error and b'invalid-private-value' not in error
    print('eight worker policies verified across HTTP and TLS', flush=True)


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'))

    def invoke(tool, origin, op, settings, *, overrides=None, mode='normal', version=2, global_config=False):
        backend.events, backend.responses, backend.mode = [], [], mode
        url = origin.url+('/old' if mode == 'redirect' else '')+'/peer.git'
        args = [tool, '-c', 'protocol.version='+str(version)]
        for setting in settings:
            if global_config:
                key, value = setting.split('=', 1)
                setup('config', '--global', 'http.'+key, value)
            else:
                args.extend(['-c', 'http.'+setting])
        if op == 'fetch':
            shutil.copytree(root/'seed', copy)
            setup('-C', 'copy', 'remote', 'set-url', 'origin', url)
            args.extend(['-C', 'copy', 'fetch', '-q', 'origin'])
        elif op == 'clone':
            args.extend(['clone', '-q', url, 'copy'])
        else:
            args.extend(['ls-remote', url, 'HEAD'])
        try:
            return sp.run(args, cwd=root, env={**env, **(overrides or {})}, capture_output=True, timeout=15)
        finally:
            (home/'.gitconfig').unlink(missing_ok=True)

    def repository(tool, op, success):
        if op == 'list' or (op == 'clone' and not success):
            assert not copy.exists()
            return None
        ids = setup('-C', 'copy', 'rev-parse', 'HEAD', 'refs/remotes/origin/main').splitlines()
        assert ids == [first if op == 'fetch' else tip, tip if success else first], ids
        assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n')
        assert not setup('-C', 'copy', 'status', '--porcelain')
        refs = setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)')
        fetch_head = copy/'.git/FETCH_HEAD'
        if op == 'fetch' and not success:
            # Git opens FETCH_HEAD before discovery; native preflight makes no write.
            if tool == git:
                assert fetch_head.read_bytes() == b''
            else:
                assert not fetch_head.exists()
        setup('-C', 'copy', 'fsck', '--strict')
        state = refs, fetch_head.read_bytes() if op == 'fetch' and success else None
        shutil.rmtree(copy)
        return state

    def pair(label, origin, op, settings, **options):
        states = []
        for tool in (git, client):
            result = invoke(tool, origin, op, settings, **options)
            phases = [event[0] for event in backend.events]
            assert result.returncode == 0, (label, tool.name, result.returncode, phases, result.stderr[:180])
            assert result.stdout == (tip+b'\tHEAD\n' if op == 'list' else b''), label
            expected = ['get']
            if options.get('mode') in ('redirect', '503'):
                expected.append('get')
            if options.get('version', 2) == 2:
                expected.append('post')
            if op != 'list':
                expected.append('post')
            assert phases == expected, (label, tool.name, phases)
            if 'mode' not in options:
                assert len({event[1] for event in backend.events}) == 1, label
            states.append((result.stdout, repository(tool, op, True)))
        assert states[0] == states[1], label
        print(label, op, 'paired', flush=True)

    def reject(origin, op, name, value, reason, **options):
        setting = name if value is None else name+'='+value
        for tool in (git, client):
            result = invoke(tool, origin, op, [setting], **options)
            assert result.returncode == 128 and not backend.events and not result.stdout, (name, tool.name, result.returncode)
            assert name.lower().encode() in result.stderr and reason in result.stderr, (name, result.stderr[:160])
            repository(tool, op, False)
        print(name, op, reason.decode(), 'refused before HTTP', flush=True)

    with server(keys) as tls, server(keys, cert=None) as plain:
        tls.RequestHandlerClass = plain.RequestHandlerClass = backend.Peer
        for op in ('list', 'clone', 'fetch'):
            pair('one', tls, op, ['maxRequests=1'])
            pair('retain', tls, op, ['minSessions=1'])
        pair('global', tls, 'clone', ['maxRequests=8', 'minSessions=5'], global_config=True)
        pair('default', tls, 'fetch', ['maxRequests=0', 'minSessions=2'])
        pair('signed', tls, 'list', ['maxRequests=-2147483648', 'minSessions=2147483647'])
        pair('scaled', tls, 'clone', ['maxRequests=1k', 'minSessions=0x10'])
        pair('octal', plain, 'fetch', ['maxRequests=010', 'minSessions=+1'])
        pair('legacy', tls, 'list', ['maxRequests=-1'], version=0)
        pair('legacy-clone', tls, 'clone', ['maxRequests=1', 'minSessions=2'], version=1)
        pair('override', tls, 'list', ['maxRequests=12'], overrides={'GIT_HTTP_MAX_REQUESTS': '1'})
        scope = tls.url+'/peer.git.'
        pair('scoped', tls, 'fetch', [scope+'minSessions=3', 'minSessions=1', plain.url+'.maxRequests=bad'])
        pair('specific', tls, 'list', [scope+'maxRequests=1', 'maxRequests=bad'])
        pair('redirect', tls, 'list', ['maxRequests=1', 'minSessions=3'], mode='redirect')
        pair('retry', tls, 'list', ['maxRequests=1', 'maxRetries=1', 'retryAfter=0', 'retryStatusCodes=503'], mode='503')
        pair('speed', tls, 'fetch', ['lowSpeedTime=10', 'lowSpeedLimit=1', 'minSessions=1'])
        probes = ['keepAliveIdle=71', 'keepAliveInterval=12', 'keepAliveCount=4']
        for op in ('list', 'clone', 'fetch'):
            pair('probes', tls, op, probes)
            pair('plain-probes', plain, op, probes)
        with server(keys, cert=None, target=tls.server_port) as proxy:
            pair('probe-connect', tls, 'fetch', probes+['proxy='+proxy.url])
            assert len(proxy.seen) == 2
            assert all(name == '127.0.0.1:'+str(tls.server_port) for name, _ in proxy.seen)
        pair('probe-redirect', plain, 'list', probes, mode='redirect')
        pair('probe-global', tls, 'clone', probes, global_config=True)
        pair('probe-scoped', tls, 'fetch', [scope+'keepAliveIdle=1k', 'keepAliveIdle=bad'])
        pair('probe-default', tls, 'list', ['keepAliveCount=-1', 'keepAliveIdle=0'])
        pair('probe-env', tls, 'list', probes, overrides={'GIT_TCP_KEEPIDLE': '30', 'GIT_TCP_KEEPCNT': '5'})
        pair('probe-retry', tls, 'list', probes+['maxRetries=1', 'retryAfter=0', 'retryStatusCodes=503'], mode='503')
        # Config numbers accept scaled units; environment values are decimal only.
        retry = ['retryAfter=0', 'retryStatusCodes=503']
        pair('decimal-env', tls, 'list', retry, mode='503', overrides={'GIT_HTTP_MAX_RETRIES': '08'})
        for name in ('GIT_HTTP_MAX_RETRIES', 'GIT_HTTP_RETRY_AFTER', 'GIT_HTTP_MAX_RETRY_TIME',
                     'GIT_HTTP_LOW_SPEED_TIME', 'GIT_HTTP_LOW_SPEED_LIMIT',
                     'GIT_TCP_KEEPIDLE', 'GIT_TCP_KEEPINTVL', 'GIT_TCP_KEEPCNT'):
            for tool in (git, client):
                p = invoke(tool, tls, 'list', retry+['maxRetries=1'], overrides={name: 'invalid-private-value'}, mode='503')
                assert p.returncode == 0 and p.stdout == tip+b'\tHEAD\n', (name, p.stderr)
                assert b'failed to parse '+name.encode() in p.stderr and b'invalid-private-value' not in p.stderr
                assert [event[0] for event in backend.events] == ['get', 'get', 'post']
            print(name, 'warning and fallback paired', flush=True)
        for value in ('1k', '0x1', '1 ', '9223372036854775808'):
            for tool in (git, client):
                p = invoke(tool, tls, 'list', retry, overrides={'GIT_HTTP_MAX_RETRIES': value}, mode='503')
                assert p.returncode == 128 and not p.stdout, (tool.name, value, p.stderr)
                assert b'failed to parse GIT_HTTP_MAX_RETRIES' in p.stderr and b'503' in p.stderr
                assert [event[0] for event in backend.events] == ['get']
            print(repr(value), 'invalid retry override stopped after 503 paired', flush=True)
        reject(tls, 'clone', 'keepAliveCount', 'bad', b'invalid unit', overrides={'GIT_TCP_KEEPCNT': '5'})
        reject(plain, 'fetch', 'keepAliveInterval', '-2147483649', b'out of range')
        for name in LIMITS:
            reject(tls, 'list', name, '2g', b'out of range')
        reject(tls, 'clone', 'maxRequests', '-2147483649', b'out of range')
        reject(tls, 'fetch', 'minSessions', '1.5', b'invalid unit')
        reject(tls, 'list', 'maxRequests', None, b'invalid unit')
        reject(tls, 'list', 'minSessions', '', b'invalid unit')
        reject(tls, 'list', 'maxRequests', 'bad', b'invalid unit', overrides={'GIT_HTTP_MAX_REQUESTS': '1'})
        if client != git:
            worker_settings(root, client, tls, plain, env, tip)
            for value in ('0', '-1'):
                result = invoke(client, tls, 'list', ['minSessions='+value])
                assert result.returncode == 128 and not backend.events and b'minSessions' in result.stderr
            result = invoke(client, tls, 'list', [scope+'maxRequests=invalid-private-value'])
            assert result.returncode == 128 and not backend.events
            assert b'invalid-private-value' not in result.stderr and tls.url.encode() not in result.stderr
            print('two unsupported session policies and one masked scoped error', flush=True)
            # Only the winning session policy governs reuse; malformed integers still fail on parse.
            for settings in (['minSessions=0', scope+'minSessions=1'], [scope+'minSessions=1', 'minSessions=0']):
                result = invoke(client, tls, 'list', settings)
                assert result.returncode == 0 and result.stdout == tip+b'\tHEAD\n'
                assert [e[0] for e in backend.events] == ['get', 'post']
            print('both orders of a more specific positive session policy', flush=True)
            # Preserve any earlier fetch receipt when rejecting an oversized request setting.
            receipt = root/'seed/.git/FETCH_HEAD'
            receipt.write_bytes(first+b'\t\tprevious fetch\n')
            for invalid in ('lowSpeedLimit=2g', scope+'keepAliveIdle=invalid-private-value'):
                result = invoke(client, tls, 'fetch', ['maxRequests=1', invalid])
                assert result.returncode == 128 and not backend.events
                assert b'invalid-private-value' not in result.stderr and tls.url.encode() not in result.stderr
                assert (copy/'.git/FETCH_HEAD').read_bytes() == receipt.read_bytes()
                assert setup('-C', 'copy', 'rev-parse', 'origin/main') == first
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(copy)
            receipt.unlink()
            print('earlier fetch receipt retained before retry', flush=True)
        pair('clean', tls, 'fetch', ['maxRequests=1', 'minSessions=1'])


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
