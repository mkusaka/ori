"""Compare configured HTTP fields with defaults on discovery and upload-pack RPCs."""
import base64
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import sys
import tempfile

from home_paths import backend, prepare, server
from proxy_bypass import Redirect


class Origin(backend.Peer):
    def do_GET(self):
        self.server.seen.append((self.command, self.headers))
        if self.server.deny or any(len(self.headers.get_all(key, [])) > 1
                                   for key in ('Authorization', 'Accept-Encoding')):
            self.send_response(self.server.deny or 403)
            if self.server.deny == 401:
                self.send_header('WWW-Authenticate', 'Basic realm="fixture"')
            self.send_header('Content-Length', '0')
            self.send_header('Connection', 'close')
            self.end_headers()
            return
        super().do_GET()

    do_POST = do_GET


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    actions = home/'actions'
    secret = secrets.token_hex(16)
    token = 'Bearer '+secrets.token_hex(16)
    basic = 'Basic '+base64.b64encode(('fixture:'+secret).encode()).decode()
    helper = '''!f() {
        echo "$1" >> "$HOME/actions"
        if test "$1" = get; then printf 'username=fixture\\npassword=%s\\n' "$DEMO"; fi
    }; f'''
    env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), DEMO=secret)
    jar = home/'jar'
    jar.write_text('# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/\tFALSE\t0\tsid\tfixture\n')
    with server(keys) as secure, server(keys, cert=None) as plain, server(keys, cert=None) as entry:
        secure.RequestHandlerClass = plain.RequestHandlerClass = Origin
        entry.RequestHandlerClass = Redirect
        entry.redirect = secure.url

        def run(tool, label, op, headers, *, origin=secure, proactive=False, deny=False, scoped=False,
                cookies=False, redirect=False, version=2):
            backend.events, backend.responses = [], []
            origin.seen, origin.deny, entry.seen = [], deny, []
            actions.unlink(missing_ok=True)
            url = (entry if redirect else origin).url+'/peer.git'
            args = [tool, '-c', 'protocol.version='+str(version), '-c', 'credential.helper='+helper]
            if proactive:
                args.extend(['-c', 'http.proactiveAuth=basic'])
            if cookies:
                args.extend(['-c', 'http.cookieFile='+str(jar)])
            key = 'http.'+(url+'.' if scoped else '')+'extraHeader='
            for header in headers:
                args.extend(['-c', key+header])
            if op == 'list':
                args += ['ls-remote', url, 'HEAD']
            elif op == 'clone':
                args += ['clone', '-q', url, 'copy']
            else:
                shutil.copytree(root/'seed', copy)
                setup('-C', copy, 'remote', 'set-url', 'origin', url)
                args += ['-C', copy, 'fetch', '-q', 'origin']
            run_env = env if tool == git else dict(env, GIT_TRACE_CURL='1', GIT_TRACE_REDACT='0')
            p = sp.run(args, cwd=root, env=run_env, capture_output=True, timeout=20)
            assert all(v.encode() not in p.stdout+p.stderr for v in (token.split()[1], secret, basic.split()[1])), label
            assert p.returncode == (128 if deny else 0), (tool.name, label, p.returncode, len(origin.seen))
            assert p.stdout == (tip+b'\tHEAD\n' if op == 'list' and not deny else b''), label
            methods = ['GET']
            if not deny:
                methods += ['POST']*(int(version == 2)+int(op != 'list'))
            assert [verb for verb, _ in origin.seen] == methods, label
            assert len(entry.seen) == int(redirect), label
            if tool != git and proactive:
                if label == 'reset':
                    assert actions.read_text().splitlines() == ['get', 'store'], label
                else:
                    assert not actions.exists(), label
            state = None
            if op != 'list' and not deny:
                ids = setup('-C', copy, 'rev-parse', 'HEAD', 'origin/main').splitlines()
                assert ids == [first if op == 'fetch' else tip, tip], label
                assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n')
                assert not setup('-C', copy, 'status', '--porcelain')
                receipt = (copy/'.git/FETCH_HEAD').read_bytes() if op == 'fetch' else None
                state = setup('-C', copy, 'for-each-ref', '--format=%(refname) %(objectname) %(symref)'), receipt
                setup('-C', copy, 'fsck', '--strict')
                shutil.rmtree(copy)
            return [fields for _, fields in origin.seen], state

        def pair(label, op, headers, expected, **kwargs):
            states = []
            for tool in (git, client):
                rows, state = run(tool, label, op, headers, **kwargs)
                for index, fields in enumerate(rows):
                    for key, values in expected.items():
                        want = values[int(index != 0)] if isinstance(values, tuple) else values
                        assert fields.get_all(key, []) == want, (tool.name, label, index, key)
                states.append(state)
            assert states[0] == states[1], label
            print(label, op, 'paired', flush=True)

        result = 'application/x-git-upload-pack-result'
        for op in ('list', 'clone', 'fetch'):
            pair('identity', op, ['Accept-Encoding: identity'], {'Accept-Encoding': ['identity']})
            pair('override', op, ['aUtHoRiZaTiOn: '+token], {'Authorization': [token]}, proactive=True)
            pair('suppress', op, ['Authorization:', 'Accept-Encoding:', 'X-Fixture:'],
                 {'Authorization': [], 'Accept-Encoding': [], 'X-Fixture': []}, proactive=True)
            pair('reset', op, ['Authorization: '+token, ''], {'Authorization': [basic]}, proactive=True)
            pair('ordered', op, ['Accept: text/plain', 'Pragma: custom', 'X-Test: a', 'X-Test: b'],
                 {'Accept': (['text/plain'], ['text/plain', result]), 'Pragma': (['custom', 'no-cache'], ['custom']),
                  'X-Test': ['a', 'b']}, scoped=True)
            pair('empty', op, ['Accept:', 'Pragma:', 'User-Agent:', 'Cookie:'],
                 {'Accept': ([], [result]), 'Pragma': (['no-cache'], []), 'User-Agent': [], 'Cookie': ['sid=fixture']},
                 cookies=True)
            pair('plain', op, ['Accept-Encoding: identity'], {'Accept-Encoding': ['identity']}, origin=plain)
        pair('legacy', 'list', ['Accept:', 'Accept-Encoding:'], {'Accept': [], 'Accept-Encoding': []}, version=0)
        pair('denied', 'list', ['Authorization: '+token], {'Authorization': [token]}, proactive=True, deny=403)
        if client != git:
            for field in ('Authorization:', 'Authorization: '+token):
                rows, _ = run(client, 'challenge', 'list', [field], proactive=True, deny=401)
                assert rows[0].get_all('Authorization', []) == ([] if field.endswith(':') else [token])
            print('two challenges rejected without helper or replay')
            rows, _ = run(client, 'redirect', 'list', ['Authorization: '+token, 'Accept-Encoding:', 'X-Test: a'],
                          proactive=True, redirect=True)
            for fields in rows:
                assert not fields.get_all('Authorization') and not fields.get_all('X-Test')
                assert fields.get_all('Accept-Encoding') == ['gzip']
            print('redirect restored defaults without origin headers')
            for key in ('Host', 'Content-Length', 'Transfer-Encoding', 'Proxy-Authorization'):
                before = secure.attempts
                p = sp.run([client, '-c', 'http.extraHeader='+key+':', 'ls-remote', secure.url+'/peer.git'],
                           cwd=root, env=env, capture_output=True, timeout=15)
                assert p.returncode == 128 and b'routing or framing' in p.stderr and secure.attempts == before
            print('four routing and framing overrides refused before TCP')
        pair('retry', 'list', ['Authorization: '+token], {'Authorization': [token]}, proactive=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
