"""Cross-check real cache sockets, including cleanup and private creation."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile


def check(server, client):
    with tempfile.TemporaryDirectory(prefix='fc-') as tmp:
        root = Path(tmp).resolve()
        sock = root / 'private' / 'socket'
        env = dict(HOME=str(root), LC_ALL='C', GIT_CONFIG_GLOBAL='/dev/null',
                   GIT_CONFIG_NOSYSTEM='1', PATH=os.environ['PATH'])

        def run(binary, action, data=b'', *args):
            result = subprocess.run([binary, 'credential-cache', '--socket', sock, action, *args],
                                    cwd=root, env=env, input=data, capture_output=True, timeout=15)
            assert result.returncode == 0, (binary, action, result.stderr)
            return result.stdout

        key = b'protocol=https\nhost=example.invalid\n'
        auth = b'username=fixture\npassword=sample\n'
        try:
            assert not run(client, 'get', key) and not sock.exists()
            run(server, 'store', key + auth)
            assert sock.is_socket() and sock.parent.stat().st_mode & 0o077 == 0
            assert run(client, 'get', key) == b'capability[]=authtype\n' + auth
            run(client, 'erase', key + b'password=different\n')
            assert run(client, 'get', key).endswith(auth)
            run(client, 'erase', key + auth)
            assert not run(server, 'get', key)
            run(client, 'store', key + auth, '--timeout=0')
            assert not run(server, 'get', key)
            run(client, 'store', key + b'ephemeral=1\n' + auth)
            assert not run(server, 'get', key)
            token = b'authtype=Bearer\ncredential=example\n'
            caps = b'capability[]=authtype\n'
            run(client, 'store', caps + key + token)
            assert run(server, 'get', key) == caps
            assert run(client, 'get', caps + key) == caps + token
        finally:
            run(client, 'exit')
        assert not sock.exists()
        print(server.name, 'daemon /', client.name, 'client: ok')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    args = parser.parse_args()
    upstream, fori = args.upstream.resolve(), args.fori.resolve()
    check(upstream, fori)
    check(fori, upstream)
    check(fori, fori)
