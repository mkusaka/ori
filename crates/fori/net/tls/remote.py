"""Use the pinned Git client with only its HTTP remote helper replaced."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import RESOURCE, certificates, server


def check(cli, root):
    git = Path(os.environ['FORI_GIT']).resolve()
    certificates(root)
    env = dict(os.environ, HOME=str(root), GIT_CONFIG_NOSYSTEM='1', NO_PROXY='*', no_proxy='*',
               GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_EMAIL='test@example.invalid', GIT_SSL_CAINFO=str(root / 'ca.pem'))

    def setup(*args):
        return subprocess.check_output([git, *args], cwd=root, env=env, timeout=15).strip()

    setup('init', '-q', '-b', 'main', 'peer')
    (root / 'peer/file').write_bytes(RESOURCE)
    setup('-C', 'peer', 'add', 'file')
    setup('-C', 'peer', 'commit', '-qm', 'first')
    oid = setup('-C', 'peer', 'rev-parse', 'HEAD')
    helpers = root / 'helpers'
    helpers.mkdir()
    (helpers / 'git').symlink_to(git)
    for scheme in ('http', 'https'):
        command = 'remote-' + scheme
        helper = helpers / ('git-' + command)
        helper.write_text(f'#!/bin/sh\necho helper-called >&2\nexec "$CLI" {command} "$@"\n')
        helper.chmod(0o755)
        with server(root, cert='valid' if scheme == 'https' else None) as http:
            http.roots = {str(root): SimpleNamespace(git=git, base=root, env=env)}
            url = http.url + str(root) + '/peer.git'
            resource = http.url + '/resource'
            subprocess.run([cli, command, resource], cwd=root, env=env, check=True, timeout=10,
                           input=f'get {resource} {scheme}.bin\n\n'.encode(), capture_output=True)
            assert (root / (scheme + '.bin')).read_bytes() == RESOURCE
            for args in [('ls-remote', url, 'HEAD'), ('clone', '-q', url, scheme)]:
                result = subprocess.run([git, '-c', 'protocol.version=2', *args], cwd=root, timeout=15,
                                        env=dict(env, GIT_EXEC_PATH=str(helpers), CLI=str(cli)), capture_output=True)
                assert result.returncode == 0 and b'helper-called' in result.stderr, result.stderr
                if args[0] == 'ls-remote':
                    assert result.stdout == oid + b'\tHEAD\n'
            assert setup('-C', scheme, 'rev-parse', 'HEAD') == oid
            assert (root / scheme / 'file').read_bytes() == RESOURCE
            print(command, 'get and Git v2 ls-remote and clone passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(sys.argv[1]).resolve(), Path(tmp))
