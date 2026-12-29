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
    if '--http2' in sys.argv[2:]:
        subprocess.run(['node', Path(__file__).resolve().with_name('h2.cjs'), cli], cwd=root, env=env,
                       check=True, timeout=25)
    for proxy, message in [('localhost/path', 'only SOCKS proxies support paths'),
                           ('socks4://127.0.0.1/path', 'host must be localhost if a path is present'),
                           ('htpp://127.0.0.1', "unsupported proxy scheme 'htpp'")]:
        result = subprocess.run([cli, 'clone', '-c', 'http.proxy=' + proxy, 'https://example.invalid/repo', 'bad'],
                                cwd=root, env=env, capture_output=True, timeout=10)
        assert result.returncode == 128 and message.encode() in result.stderr and not (root / 'bad').exists()
        print('clone -c refused before destination creation:', message)
    setup('-C', 'peer', 'config', 'uploadpack.advertiseBundleURIs', 'true')
    subprocess.run([cli, '-c', 'transfer.bundleURI=true', 'clone', '-c', 'http.proxy=localhost:8080',
                    (root / 'peer').as_uri(), 'local'], cwd=root, env=dict(env, GIT_TRACE_PACKET=str(root / 'trace')),
                   check=True, capture_output=True, timeout=15)
    assert b'> command=bundle-uri' in (root / 'trace').read_bytes()
    assert setup('-C', 'local', 'config', '--local', 'http.proxy') == b'localhost:8080'
    print('file:// bundle-uri request and clone -c proxy persistence passed')
    setup('-C', 'peer', 'config', '--unset', 'uploadpack.advertiseBundleURIs')
    with server(root) as target, server(root, redirect=target.url) as redirect:
        target.roots = {}
        original = redirect.url + '/missing'
        result = subprocess.run([cli, 'ls-remote', original], cwd=root, env=env, capture_output=True, timeout=10)
        assert result.returncode and f"unable to access '{original}'".encode() in result.stderr
        print('redirect error identified original repository')
    pack = subprocess.check_output([git, '-C', 'peer', 'pack-objects', '--stdout', '--all'], cwd=root, env=env, timeout=15)
    checksum = pack[-(len(oid) // 2):].hex()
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
            # Serve a single pack through the fixture's static binary endpoint.
            repo = 'packs-' + scheme
            setup('init', '-q', repo)
            prefix = [cli, '-C', repo, 'http-fetch']
            args = ['--index-pack-arg=index-pack', '--index-pack-arg=--stdin', '--index-pack-arg=--keep', url + '/seed.bundle']
            for expected, body in [('0' * len(oid), pack), (checksum, b'FAIL' + pack[4:])]:
                http.roots[str(root)].bundle = body
                result = subprocess.run([*prefix, '--packfile=' + expected, *args], cwd=root, env=env,
                                        timeout=15, capture_output=True)
                assert result.returncode != 0
                if expected != checksum:
                    assert b'does not match expected hash' in result.stderr
                assert not list((root / repo / '.git/objects/pack').iterdir())
            http.roots[str(root)].bundle = pack
            fetch = [*prefix, '--packfile=' + checksum, *args]
            with subprocess.Popen(fetch, cwd=root, env=env, stdout=subprocess.PIPE) as first:
                second = subprocess.check_output(fetch, cwd=root, env=env, timeout=15)
                first_out, _ = first.communicate(timeout=15)
                assert first.returncode == 0
            assert sorted([first_out, second]) == [f'{kind}\t{checksum}\n'.encode() for kind in ('keep', 'pack')]
            setup('-C', repo, 'cat-file', '-e', oid)
            print(scheme, 'pack hash and corruption rejection, concurrent verified installation passed')
            subprocess.run([cli, command, resource], cwd=root, env=env, check=True, timeout=10,
                           input=f'get {resource} {scheme}.bin\n\n'.encode(), capture_output=True)
            assert (root / (scheme + '.bin')).read_bytes() == RESOURCE
            archive = subprocess.check_output([git, '-C', 'peer', 'archive', 'HEAD'], cwd=root, env=env, timeout=15)
            for args in [('ls-remote', url, 'HEAD'), ('clone', '-q', url, scheme), ('archive', '--remote='+url, 'HEAD')]:
                result = subprocess.run([git, '-c', 'protocol.version=2', *args], cwd=root, timeout=15,
                                        env=dict(env, GIT_EXEC_PATH=str(helpers), CLI=str(cli)), capture_output=True)
                assert result.returncode == 0 and b'helper-called' in result.stderr, result.stderr
                if args[0] == 'ls-remote':
                    assert result.stdout == oid + b'\tHEAD\n'
                if args[0] == 'archive':
                    assert result.stdout == archive
                    native = subprocess.run([cli, *args], cwd=root, timeout=15, env=env, capture_output=True, check=True)
                    assert native.stdout == archive
                    print(command, 'Git helper and native archive bytes passed')
            output = root / 'saved.tar'
            args = [cli, 'archive', '--remote='+url, '--output=saved.tar', 'HEAD']
            legacy = subprocess.run([cli, '-c', 'protocol.version=1', *args[1:]], cwd=root, env=env,
                                    timeout=15, capture_output=True)
            assert legacy.returncode == 128 and not output.exists()
            assert legacy.stderr == b"fatal: can't connect to subservice git-upload-archive\n"
            peer = http.roots[str(root)]
            for fault in (lambda body: body[:-1], lambda body: body + b'0002'):
                peer.archive_fault = fault
                result = subprocess.run(args, cwd=root, env=env, timeout=15, capture_output=True)
                assert result.returncode and not output.exists() and not list(root.glob('tmp_fori_*'))

            def race(body):
                output.write_bytes(b'peer')
                return body

            peer.archive_fault = race
            result = subprocess.run(args, cwd=root, env=env, timeout=15, capture_output=True)
            assert result.returncode and output.read_bytes() == b'peer' and not list(root.glob('tmp_fori_*'))
            output.unlink()
            peer.archive_fault = None
            trace = root / 'archive-trace'
            traced = dict(env, GIT_TRACE_PACKET=str(trace), GIT_TRACE_REDACT='0')
            subprocess.run(args, cwd=root, env=traced, timeout=15, capture_output=True, check=True)
            packets = trace.read_bytes()
            assert b'version 2' in packets and b'argument HEAD' not in packets and b'ustar' not in packets
            assert output.read_bytes() == archive
            output.unlink()
            print(command, 'archive truncation, trailing data, competing creation and clean retry passed')
            assert setup('-C', scheme, 'rev-parse', 'HEAD') == oid
            assert (root / scheme / 'file').read_bytes() == RESOURCE
            print(command, 'get and Git v2 ls-remote and clone passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(sys.argv[1]).resolve(), Path(tmp))
