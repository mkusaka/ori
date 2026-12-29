"""Exercise bundle-list origin checks with a private CA and live listeners."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

import https


class Bundles(https.Local):
    def do_GET(self):
        if '/peer.git/' in self.path:
            return super().do_GET()
        self.server.seen.append(self.path)
        body = self.server.files.get(self.path, b'')
        self.send_response(200 if self.path in self.server.files else 404)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def check(root, cli):
    env = dict(os.environ, HOME=str(root), GIT_CONFIG_NOSYSTEM='1', NO_PROXY='*', no_proxy='*')

    def git(*args):
        return subprocess.check_output([env['FORI_GIT'], *args], cwd=root, env=env)

    https.certificates(root)
    git('init', '-q', '-b', 'main', 'peer')
    git('-C', 'peer', '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
        'commit', '-q', '--allow-empty', '-m', 'seed')
    bundle = git('-C', 'peer', 'bundle', 'create', '-', 'main')
    with patch.object(https, 'Local', Bundles), https.server(root) as origin, \
            https.server(root) as other, https.server(root, cert=None) as plain:
        origin.files = {'/seed.bundle': bundle}
        origin.roots = {str(root): SimpleNamespace(git=env['FORI_GIT'], base=root, env=env)}
        other.files = plain.files = {'/seed.bundle': bundle}
        for dest, child in [('same', 'seed.bundle'), ('foreign', other.url+'/seed.bundle'),
                            ('downgrade', plain.url+'/seed.bundle')]:
            origin.seen.clear()
            origin.files['/list'] = (f'[bundle]\nversion=1\nmode=all\n[bundle "a"]\nuri={child}\n').encode()
            result = subprocess.run([cli, '-c', 'http.sslCAInfo='+str(root/'ca.pem'), 'clone', '-q',
                                     '--bundle-uri='+origin.url+'/list', '--no-local', 'peer', dest],
                                    cwd=root, env=env, capture_output=True, timeout=15)
            print(dest, result.returncode, origin.seen, 'foreign/plain attempts', other.attempts, plain.attempts)
            assert not other.attempts and not plain.attempts
            if dest == 'same':
                assert result.returncode == 0 and origin.seen == ['/list', '/seed.bundle'], result.stderr
                assert git('-C', dest, 'rev-parse', 'refs/bundles/heads/main') == git('-C', 'peer', 'rev-parse', 'HEAD')
            else:
                assert origin.seen == ['/list'] and result.returncode == 128 and not (root/dest).exists(), result.stderr

        def run(*args):
            subprocess.run([cli, '-c', 'http.sslCAInfo='+str(root/'ca.pem'), *args], cwd=root,
                           env=env, timeout=15, check=True)

        origin.seen.clear()
        origin.files['/list'] = (b'[bundle]\nversion=1\nmode=all\nheuristic=creationToken\n'
                                 b'[bundle "base"]\nuri=seed.bundle\ncreationToken=1\n'
                                 b'[bundle "next"]\nuri=missing.bundle\ncreationToken=2\n')
        run('clone', '-q', '--bundle-uri='+origin.url+'/list', '--no-local', 'peer', 'tokens')
        assert origin.seen == ['/list', '/missing.bundle', '/seed.bundle'], origin.seen
        assert git('-C', 'tokens', 'config', 'fetch.bundleCreationToken') == b'1\n'
        git('-C', 'tokens', 'remote', 'add', 'second', '../peer')
        origin.seen.clear()
        run('-C', 'tokens', 'fetch', '-q', '--all', '--no-auto-maintenance')
        assert origin.seen == ['/list', '/missing.bundle'], origin.seen
        print('descending tokens, failed member retry, fetch --all reuse:', origin.seen)

        for key, value in [('uploadpack.advertiseBundleURIs', 'true'), ('bundle.version', '1'),
                           ('bundle.mode', 'all'), ('bundle.seed.uri', origin.url+'/seed.bundle')]:
            git('-C', 'peer', 'config', key, value)
        origin.seen.clear()
        run('-c', 'transfer.bundleURI=true', 'clone', '-q', origin.url+str(root)+'/peer.git', 'advertised')
        assert '/seed.bundle' in origin.seen, origin.seen
        assert git('-C', 'advertised', 'rev-parse', 'refs/bundles/heads/main') == git('-C', 'peer', 'rev-parse', 'HEAD')
        print('HTTPS v2 advertisement and bundle ref verified')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
