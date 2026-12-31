"""Compare home-relative HTTP configuration against a private HTTPS origin."""
import os
from pathlib import Path
import secrets
import shutil
import ssl
import subprocess as sp
import sys
import tempfile

import pressure as backend
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import certificates, server


class Origin(backend.Peer):
    def do_GET(self):
        self.server.cookies.append(self.headers.get('Cookie'))
        if len(self.server.cookies) == 1 and getattr(self.server, 'peer', None):
            self.server.peer.write_bytes(b'# peer edit\n')
        super().do_GET()

    do_POST = do_GET


def prepare(root):
    home = root/'user home'
    home.mkdir()
    keys = home/'trust store'
    keys.mkdir()
    certificates(keys)
    sp.run(['openssl', 'rehash', 'roots'], cwd=keys, check=True, capture_output=True)
    backend.root = root
    backend.mode = 'normal'
    backend.git = Path(os.environ['FORI_GIT']).resolve()
    backend.base = dict(PATH=os.environ['PATH'], HOME=str(home), GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
                        GIT_TERMINAL_PROMPT='0', GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                        GIT_COMMITTER_NAME='Test', GIT_COMMITTER_EMAIL='test@example.invalid')
    setup = backend.setup
    setup('init', '-q', '-b', 'main', 'src')
    (root/'src/data').write_bytes(b'first\n')
    setup('-C', 'src', 'add', 'data')
    setup('-C', 'src', 'commit', '-qm', 'first')
    first = setup('-C', 'src', 'rev-parse', 'HEAD')
    setup('clone', '--bare', '-q', 'src', 'peer.git')
    setup('clone', '-q', 'peer.git', 'seed')
    (root/'src/data').write_bytes(b'next\n')
    setup('-C', 'src', 'commit', '-qam', 'next')
    setup('-C', 'src', 'push', '-q', '../peer.git', 'main')
    tip = setup('-C', 'src', 'rev-parse', 'HEAD')
    return home, keys, first, tip


def check(root, client):
    home, keys, first, tip = prepare(root)
    git, setup = backend.git, backend.setup
    cookie = 'sid='+secrets.token_hex(12)
    jar = home/'.gitcookies'
    jar.write_text('# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/peer.git\tTRUE\t0\t'+cookie.replace('=', '\t')+'\n')
    original = jar.read_bytes()
    ca = 'sslCAInfo=~/trust store/ca.pem'
    directory = 'sslCAPath=~/trust store/roots'
    identity = ['sslCert=~/trust store/client.pem', 'sslKey=~/trust store/client.key']
    cookies = 'cookieFile=~/.gitcookies'
    absolute = 'sslCAInfo='+str(keys/'ca.pem')
    copy = root/'copy'

    def run(tool, endpoint, op, config, *, environment=None, global_config=False):
        backend.events, backend.responses, endpoint.cookies = [], [], []
        url = endpoint.url+'/peer.git'
        args = [tool]
        env = backend.base.copy()
        if environment:
            env.update(environment)
        for setting in config:
            if global_config:
                key, value = setting.split('=', 1)
                setup('config', '--global', 'http.'+key, value)
            else:
                args += ['-c', 'http.'+setting]
        if op == 'fetch':
            shutil.copytree(root/'seed', copy)
            setup('-C', 'copy', 'remote', 'set-url', 'origin', url)
            args += ['-C', 'copy', 'fetch', '-q', 'origin']
        elif op == 'clone':
            args += ['clone', '-q', url, 'copy']
        else:
            args += ['ls-remote', url, 'HEAD']
        try:
            result = sp.run(args, cwd=root, env=env, capture_output=True, timeout=15)
        finally:
            (home/'.gitconfig').unlink(missing_ok=True)
        assert cookie.encode() not in result.stdout+result.stderr
        assert jar.read_bytes() == original
        return result

    def pair(label, endpoint, config, op='list', *, fail=False, send=False, **kwargs):
        states = []
        for tool in (git, client):
            result = run(tool, endpoint, op, config, **kwargs)
            assert result.returncode == (128 if fail else 0), (label, tool.name, result.returncode, result.stderr[:200])
            state = [result.returncode, result.stdout]
            if fail:
                assert not endpoint.cookies and not backend.events, label
            else:
                assert endpoint.cookies and all(v == (cookie if send else None) for v in endpoint.cookies), label
                assert backend.events[0][0] == 'get' and any(e[0] == 'post' for e in backend.events), label
            if op == 'list':
                assert result.stdout == (b'' if fail else tip+b'\tHEAD\n'), label
            elif op == 'clone' and fail:
                assert not copy.exists(), label
            else:
                local = setup('-C', 'copy', 'rev-parse', 'HEAD', 'refs/remotes/origin/main').splitlines()
                assert local == [first if op == 'fetch' else tip, first if fail else tip], (label, local)
                assert (copy/'data').read_bytes() == (b'first\n' if op == 'fetch' else b'next\n')
                assert not setup('-C', 'copy', 'status', '--porcelain')
                state.append(setup('-C', 'copy', 'for-each-ref', '--format=%(refname) %(objectname) %(symref)'))
                if op == 'fetch' and not fail:
                    state.append((copy/'.git/FETCH_HEAD').read_bytes())
                setup('-C', 'copy', 'fsck', '--strict')
                shutil.rmtree(copy)
            states.append(state)
        assert states[0] == states[1], label
        print(label, op, states[0][0], 'paired', flush=True)

    with server(keys) as origin, server(keys, client=True) as mutual:
        origin.RequestHandlerClass = mutual.RequestHandlerClass = Origin
        mutual.socket.context.maximum_version = ssl.TLSVersion.TLSv1_2
        scope = origin.url+'/peer.git.'
        pair('ca-file', origin, [ca])
        pair('ca-dir', origin, [directory])
        pair('global', origin, [ca], 'clone', global_config=True)
        pair('scoped', origin, [scope+ca, 'sslCAInfo=absent'], 'fetch')
        pair('combined', origin, [ca, directory, cookies], 'clone', send=True)
        pair('cookie', origin, [absolute, cookies], send=True)
        pair('cookie-global', origin, [ca, cookies], 'fetch', global_config=True, send=True)
        pair('cookie-other', origin, [ca, mutual.url+'.'+cookies])
        pair('identity', mutual, [absolute, *identity])
        pair('identity-clone', mutual, [ca, *identity], 'clone')
        pair('identity-fetch', mutual, [directory, *identity], 'fetch')
        pair('env-wins', origin, ['sslCAInfo=~/absent'], environment={'GIT_SSL_CAINFO': str(keys/'ca.pem')})
        pair('other-port', origin, [mutual.url+'.'+ca], fail=True)
        pair('missing-root', origin, ['sslCAInfo=~/absent'], 'clone', fail=True)
        pair('missing-key', mutual, [ca, identity[0], 'sslKey=~/absent'], 'fetch', fail=True)
        pair('identity-needed', mutual, [ca], fail=True)
        pair('env-literal', origin, [ca], fail=True, environment={'GIT_SSL_CAINFO': '~/trust store/ca.pem'})
        if client == git:
            return
        for setting, extra in [(ca, {'HOME': ''}), (ca, {'HOME': 'user home'}),
                               (cookies, {'HOME': 'user home'}), ('sslCAInfo=~other/path', {}),
                               ('cookieFile=~other/path', {}), ('cookieFile=-', {}),
                               ('sslCAInfo=~/'+('x'*65520), {}), ('cookieFile=~/'+('x'*65520), {})]:
            result = run(client, origin, 'list', [absolute, setting], environment=extra)
            assert result.returncode == 128 and not origin.cookies and not backend.events and not result.stdout
        print('eight unsafe or oversized paths refused before HTTP', flush=True)
        # A writer may change the expanded jar after the initial request but before save.
        target = home/'session jar'
        target.write_bytes(original)
        save = [ca, 'cookieFile=~/session jar', 'saveCookies=true']
        origin.peer = target
        result = run(client, origin, 'list', save)
        assert result.returncode == 128 and origin.cookies[0] == cookie
        assert target.read_bytes() == b'# peer edit\n' and not (home/'session jar.lock').exists()
        origin.peer = None
        target.unlink()
        target.symlink_to(jar)
        result = run(client, origin, 'list', save)
        assert result.returncode == 128 and not backend.events and target.is_symlink()
        target.unlink()
        target.write_bytes(original)
        result = run(client, origin, 'list', save)
        assert result.returncode == 0 and result.stdout == tip+b'\tHEAD\n'
        assert origin.cookies and all(v == cookie for v in origin.cookies)
        assert target.read_bytes() == original and not (home/'session jar.lock').exists()
        print('cookie peer and symlink preserved, clean save retry', flush=True)
        pair('retry', origin, [ca, cookies], 'fetch', send=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
