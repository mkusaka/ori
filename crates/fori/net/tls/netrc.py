"""Disposable Basic challenges. Never print credentials, headers, URLs or captured output."""
import base64
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import Local, certificates, server


def challenge(self):
    auth = self.headers.get('Authorization', '')
    source = known.get(auth, 'unexpected')
    phases.append(source)
    code, data = 403, denial
    if self.server is other:
        code = 302 if label == 'bounce' else 401
    elif not auth or label == 'rejected' and source == 'file':
        code = 401
    elif label in ('redirect', 'bounce'):
        code = 302
    elif label == 'smart':
        code, data = 200, b'001e# service=git-upload-pack\n00000000'
    elif label == 'dumb':
        code, data = 200, b''
    if label == 'response-header' and auth:
        self.send_response(code, values['file'])
        self.send_header('X-Reply', auth)
    else:
        self.send_response(code)
    if code == 401:
        self.send_header('WWW-Authenticate', 'Basic realm="test"')
        data = b''
    if code == 302:
        target = plain.url if self.server is other else other.url.replace('127.0.0.1', 'localhost')
        self.send_header('Location', target + self.path)
    media = 'application/x-git-upload-pack-advertisement' if label == 'smart' else 'text/plain'
    self.send_header('Content-Type', media)
    self.send_header('Content-Length', str(len(data)))
    self.end_headers()
    self.wfile.write(data)


def check(name, expected, *, paired=True, host='127.0.0.1', user='', mode=0o600, body=b'Access denied', proactive=False):
    global phases, label, denial
    label, denial = name, body
    for exe in ([git, cli] if paired else [cli]):
        phases = []
        path = root / '.netrc'
        path.unlink(missing_ok=True)
        if name != 'missing':
            path.write_text(f'# local\nmachine {host}\n login {login} password {values["file"]}\n')
            path.chmod(mode)
            if name == 'symlink':
                path.rename(root / 'linked')
                path.symlink_to('linked')
            if name == 'malformed':
                path.write_text(path.read_text() + 'machine incomplete\n')
        env = dict(base)
        if exe == cli:
            env.update(GIT_TRACE_CURL='1', GIT_TRACE_REDACT='0')
        endpoint = (secure if name == 'tls' else plain).url
        if user:
            endpoint = endpoint.replace('://', '://' + user + '@')
        args = ['-c', 'credential.helper=!f() { if test "$1" = get; then echo username=$LOGIN; echo password=$ANSWER; else touch "$HOME/stored"; fi; }; f']
        if name == 'smart':
            args += ['-c', 'protocol.version=0']
        if proactive:
            args += ['-c', 'http.proactiveAuth=basic']
        r = subprocess.run([exe, *args, 'ls-remote', endpoint + '/peer.git'], cwd=root, env=env,
                           timeout=10, capture_output=True)
        output = r.stdout + r.stderr
        assert all(secret not in output for secret in hidden), name
        assert phases == expected, (name, phases)
        if name == 'smart':
            assert r.returncode == 0 and not r.stdout and not (root / 'stored').exists(), name
            continue
        assert r.returncode == 128, name
        if name == 'dumb':
            assert b'unexpected smart HTTP content type' in output
        elif name not in ('redirect', 'bounce'):
            assert b'403' in output, name
            if name.startswith('echo') or name == 'rejected' and exe == cli:
                assert b'remote: ' not in output, name
            else:
                assert b'remote: Access denied' in output, name
        if name in ('permissions', 'symlink', 'malformed'):
            assert b'ignoring ~/.netrc' in output
    print(name, 'paired' if paired else 'fori', phases, flush=True)


if __name__ == '__main__':
    git, cli = os.environ['FORI_GIT'], Path(sys.argv[1]).resolve()
    login = secrets.token_hex(8)
    values = {k: secrets.token_hex(16) for k in ('file', 'url', 'helper')}
    tokens = {k: base64.b64encode((login + ':' + v).encode()) for k, v in values.items()}
    known = {'Basic ' + v.decode(): k for k, v in tokens.items()}
    known[''] = 'none'
    hidden = [v.encode() for v in values.values()] + list(tokens.values())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        certificates(root)
        base = dict(PATH=os.environ['PATH'], HOME=tmp, GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0',
                    LC_ALL='C', LOGIN=login, ANSWER=values['helper'], GIT_SSL_CAINFO=str(root / 'ca.pem'))
        Local.do_GET = challenge
        with server(root, cert=None) as plain, server(root) as secure, server(root, cert=None) as other:
            file = ['none', 'file']
            helper = ['none', 'helper']
            check('smart', file)
            check('file', file)
            check('tls', file)
            check('username', file, user=login)
            check('password', ['none', 'url'], user=login + ':' + values['url'])
            check('missing', helper)
            check('proactive', ['helper'], proactive=True)
            check('rejected', ['none', 'file', 'helper'])
            check('different', helper, host='localhost')
            check('suffix', helper, host='0.0.1')
            check('wildcard', helper, host='*.0.0.1')
            check('dumb', file, paired=False)
            check('permissions', helper, paired=False, mode=0o644)
            check('malformed', helper, paired=False)
            check('symlink', helper, paired=False)
            check('redirect', file + ['none'], paired=False)
            check('bounce', file + ['none'], paired=False)
            check('response-header', file, paired=False)
            check('echo-password', file, paired=False, body=values['file'].encode())
            check('echo-login', file, paired=False, body=login.encode())
            check('echo-basic', file, paired=False, body=tokens['file'])
            check('echo-encoded', file, paired=False, body=base64.b64encode(values['file'].encode()).rstrip(b'='))
            check('echo-escaped', file, paired=False, body=b'%41' + values['file'][1:].encode())
