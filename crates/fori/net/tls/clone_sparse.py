"""Compare sparse partial clone checkout and the objects left with the promisor."""
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import sys
import tempfile

from home_paths import backend, prepare, server


class Peer(backend.Peer):
    def request_body(self):
        data = super().request_body()
        wants = re.findall(rb'want ([0-9a-f]{40})', data)
        self.server.wants.extend(wants)
        if self.server.race in wants:
            with (backend.root/'copy/data').open('xb') as peer:
                peer.write(b'peer edit\n')
        if self.server.reject in wants:
            backend.mode = 'reject'
        return data


def check(root, client):
    _, keys, _, _ = prepare(root)
    git, setup = backend.git, backend.setup
    src = root/'src'
    copy = root/'copy'
    repo = copy/'.git'
    (src/'dir/deep').mkdir(parents=True)
    (src/'dir/deep/file').write_bytes(b'not needed at checkout\n')
    (src/'dir/other').write_bytes(b'another nested blob\n')
    (src/'dir/shared').write_bytes((src/'data').read_bytes())
    (src/'run').write_bytes(b'#!/bin/sh\nexit 0\n')
    (src/'run').chmod(0o755)
    (src/'link').symlink_to('data')
    setup('-C', src, 'add', '.')
    setup('-C', src, 'commit', '-qm', 'directories')
    setup('-C', src, 'push', '-q', '../peer.git', 'main')
    for key in ('allowFilter', 'allowAnySHA1InWant'):
        setup('-C', 'peer.git', 'config', 'uploadpack.'+key, 'true')
    tip = setup('-C', src, 'rev-parse', 'HEAD')
    roots = set(setup('-C', src, 'rev-parse', 'HEAD:data', 'HEAD:run', 'HEAD:link').splitlines())
    nested = set(setup('-C', src, 'rev-parse', 'HEAD:dir/other', 'HEAD:dir/deep/file').splitlines())
    files = setup('-C', src, 'ls-files', '-s')
    setup('-C', src, 'rm', '-q', 'data', 'run', 'link', 'dir/shared')
    setup('-C', src, 'commit', '-qm', 'only directories')
    setup('-C', src, 'push', '-q', '../peer.git', 'HEAD:directories')
    directory_tip = setup('-C', src, 'rev-parse', 'HEAD')
    directory_files = setup('-C', src, 'ls-files', '-s')
    env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'))
    ssh = root/'ssh'
    ssh.write_text('#!/bin/sh\nexec "$PEER_GIT" upload-pack "$PEER_PATH"\n')
    ssh.chmod(0o755)
    env.update(GIT_SSH=str(ssh), GIT_SSH_VARIANT='ssh', PEER_GIT=str(git), PEER_PATH=str(root/'peer.git'))
    env['PATH'] = str(git.parent)+os.pathsep+env['PATH']
    urls = {'file': (root/'peer.git').as_uri(), 'ssh': 'ssh://fixture.invalid'+str(root/'peer.git')}

    with server(keys) as origin:
        origin.RequestHandlerClass = Peer
        urls['https'] = origin.url+'/peer.git'

        def clone(tool, scheme, flags, reject=None, race=None):
            backend.events, backend.responses, backend.mode = [], [], 'normal'
            origin.wants, origin.reject, origin.race = [], reject, race
            args = [tool, 'clone', '-q', '--template=', '--sparse', *flags, urls[scheme], copy]
            return sp.run(args, env=env, cwd=root, capture_output=True, timeout=25)

        def inspect(*args):
            return sp.check_output([git, '-C', copy, *args], env=dict(env, GIT_NO_LAZY_FETCH='1'), stderr=sp.PIPE).strip()

        def run(tool, scheme, spec, flags):
            sparse = '--no-sparse' not in flags
            checkout = '--no-checkout' not in flags
            filtered = ['--filter='+spec] if spec else []
            p = clone(tool, scheme, filtered+list(flags))
            assert p.returncode == 0 and not p.stdout, (tool.name, scheme, flags, p.returncode, p.stderr)
            directories = '--branch=directories' in flags
            selected = directory_tip if directories else tip
            assert inspect('rev-parse', 'HEAD') == selected
            assert inspect('config', 'remote.origin.url') == urls[scheme].encode()
            assert (repo/'index').exists() == checkout
            patterns = repo/'info/sparse-checkout'
            assert patterns.exists() == sparse
            if sparse:
                assert inspect('config', '--bool', 'core.sparsecheckout') == b'true'
                assert inspect('config', '--bool', 'core.sparsecheckoutcone') == b'true'
                assert patterns.read_bytes() == b'/*\n!/*/\n'
            if spec:
                assert inspect('config', '--bool', 'remote.origin.promisor') == b'true'
                assert inspect('config', 'remote.origin.partialclonefilter') == spec.encode()
                assert any((repo/'objects/pack').glob('*.promisor'))
            staged = directory_files if directories else files
            assert inspect('ls-files', '-s') == (staged if checkout else b'')
            entries = inspect('ls-files', '-t').splitlines()
            for line in entries:
                assert line[:2] == (b'S ' if sparse and b'/' in line else b'H '), line
            assert (copy/'dir').exists() == (checkout and not sparse)
            if checkout and not directories:
                assert (copy/'data').read_bytes() == b'next\n'
                assert (copy/'run').read_bytes() == b'#!/bin/sh\nexit 0\n' and os.access(copy/'run', os.X_OK)
                assert os.readlink(copy/'link') == 'data'
                assert not inspect('status', '--porcelain')
            else:
                assert list(copy.iterdir()) == [repo]
            missing = {line[1:] for line in inspect('rev-list', '--objects', '--all', '--missing=print').splitlines()
                       if line.startswith(b'?')}
            if spec and checkout and not directories:
                assert roots.isdisjoint(missing)
                assert nested.intersection(missing) == (nested if sparse else set()), missing
            if spec == 'blob:none' and (not checkout or directories):
                assert nested | roots <= missing
            if scheme == 'https' and spec == 'blob:none':
                requested = set(origin.wants)
                assert selected in requested
                assert requested & roots == (roots if checkout and not directories else set())
                assert requested & nested == (nested if checkout and not sparse else set())
            # A missing tree can hide descendants from rev-list. Compare physical objects too.
            objects = set(inspect('cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
            assert selected in objects and objects.isdisjoint(missing)
            if spec and sparse:
                assert objects.isdisjoint(nested)
                if not checkout or directories:
                    assert objects.isdisjoint(roots)
            inspect('fsck', '--strict')
            refs = inspect('for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            shallow = inspect('rev-parse', '--is-shallow-repository')
            assert shallow == (b'true' if '--depth=1' in flags else b'false')
            shutil.rmtree(copy)
            return entries, refs, missing, objects

        def pair(scheme, spec, *flags):
            expected = run(git, scheme, spec, flags)
            actual = run(client, scheme, spec, flags)
            assert actual == expected, (scheme, spec, flags, actual, expected)
            print(scheme, spec, *flags, 'missing', len(actual[2]), 'paired', flush=True)

        for scheme in urls:
            pair(scheme, 'blob:none')
            pair(scheme, 'blob:none', '--depth=1')
            pair(scheme, 'tree:0')
            pair(scheme, 'blob:none', '--branch=directories')
            pair(scheme, 'tree:0', '--no-checkout')
            pair(scheme, 'blob:none', '--no-checkout')
            pair(scheme, None, '--no-checkout')
            pair(scheme, 'blob:none', '--no-sparse')
            pair(scheme, None)
        if client != git:
            for flag in ('--bare', '--recurse-submodules'):
                p = clone(client, 'https', ['--filter=blob:none', flag])
                assert p.returncode == 128 and b'combined sparse clone' in p.stderr
                assert not copy.exists() and not backend.events
            print('bare and recursive refused before discovery')
            for key in ('GIT_INDEX_FILE', 'GIT_WORK_TREE'):
                external = root/key
                external.write_bytes(b'peer\n')
                env[key] = str(external)
                p = clone(client, 'https', ['--filter=blob:none', '--no-checkout'])
                del env[key]
                assert p.returncode == 128 and b'combined sparse clone' in p.stderr
                assert external.read_bytes() == b'peer\n' and not copy.exists() and not backend.events
            print('external overrides refused with peer contents intact')
            p = clone(client, 'https', ['--filter=blob:none'], min(roots))
            assert p.returncode == 128 and min(roots) in origin.wants, (p.returncode, p.stderr)
            assert not copy.exists() and nested.isdisjoint(origin.wants)
            print('failed root batch left no destination')
            # Interpose after discovery, while checkout blobs are still in flight.
            p = clone(client, 'https', ['--filter=blob:none'], race=min(roots))
            assert p.returncode != 0 and min(roots) in origin.wants, (p.returncode, p.stderr)
            assert (copy/'data').read_bytes() == b'peer edit\n'
            assert inspect('rev-parse', 'HEAD') == tip
            assert not (copy/'dir').exists() and not (repo/'index.lock').exists()
            inspect('fsck', '--strict')
            shutil.rmtree(copy)
            print('peer edit during root batch preserved on checkout failure')
        pair('https', 'blob:none')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
