"""Compare partial clone discovery and checkout requests with a real upload-pack."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from home_paths import backend, prepare, server
from v2_headers import packet


class Peer(backend.Peer):
    def request_body(self):
        data = super().request_body()
        requests = self.server.requests
        if self.command == 'GET':
            requests.append('discovery')
        elif b'command=ls-refs' in data:
            requests.append('list')
        else:
            assert b'want ' in data, data[:40]
            requests.append('fetch')
        if requests == ['discovery', 'list'] and self.server.reject == 'initial':
            backend.mode = 'reject'
        if requests.count('discovery') > 1:
            if requests[-1] == self.server.reject:
                backend.mode = 'reject'
            if requests[-1] == 'fetch' and self.server.reject == 'substitute':
                # Return a valid pack for a different blob, not corrupt pack bytes.
                wanted, other = self.server.blobs
                assert b'want '+wanted in data
                data = data.replace(b'want '+wanted, b'want '+other)
        return data


def check(root, client):
    _, keys, _, tip = prepare(root)
    git, setup = backend.git, backend.setup
    copy = root/'copy'
    peer = root/'peer.git'
    for key in ('allowFilter', 'allowAnySHA1InWant'):
        setup('-C', peer, 'config', 'uploadpack.'+key, 'true')
    blob = setup('-C', peer, 'rev-parse', 'HEAD:data')
    tree = setup('-C', peer, 'rev-parse', 'HEAD^{tree}')
    old = setup('-C', peer, 'rev-parse', 'HEAD~:data')
    trace = root/'packets'
    ssh = root/'ssh'
    ssh.write_text('''#!/bin/sh
export GIT_TRACE_PACKET="$PEER_TRACE"
if test -n "$SECOND_OFFER" && ! mkdir "$FIRST" 2>/dev/null; then
    printf '%s' "$SECOND_OFFER"
    exec "$PEER_GIT" upload-pack --stateless-rpc "$PEER_PATH"
fi
exec "$PEER_GIT" upload-pack "$PEER_PATH"
''')
    ssh.chmod(0o755)
    env = dict(backend.base, GIT_SSL_CAINFO=str(keys/'ca.pem'), GIT_SSH=str(ssh), GIT_SSH_VARIANT='ssh',
               PEER_GIT=str(git), PEER_PATH=str(peer))
    env['PATH'] = str(git.parent)+os.pathsep+env['PATH']
    # Compare the upload-pack input rather than the client's packet labels.
    backend.base['GIT_TRACE_PACKET'] = str(trace)
    first_contact = root/'contact'
    ssh_env = dict(env, PEER_TRACE=str(trace), FIRST=str(first_contact))
    with server(keys) as origin:
        origin.RequestHandlerClass = Peer
        origin.blobs = blob, old
        urls = {'https': origin.url+'/peer.git', 'ssh': 'ssh://fixture.invalid'+str(peer)}

        def clone(tool, scheme, flags, version, config, reject, offer=None):
            trace.unlink(missing_ok=True)
            if first_contact.exists():
                first_contact.rmdir()
            # A later connection can support fetch without advertising ls-refs.
            ssh_env['SECOND_OFFER'] = ''
            if offer:
                caps = [b'version 2\n', b'fetch=shallow filter\n', b'object-format='+offer+b'\n']
                ssh_env['SECOND_OFFER'] = b''.join(map(packet, caps)).decode()+'0000'
            backend.events, backend.responses, backend.mode = [], [], 'normal'
            origin.requests, origin.reject = [], reject
            args = [tool, '-c', 'protocol.version='+version]
            for value in config:
                args.extend(['-c', 'remote.origin.serverOption='+value])
            args.extend(['clone', '-q', '--template=', *flags, urls[scheme], copy])
            return sp.run(args, cwd=root, env=env if scheme == 'https' else ssh_env,
                          capture_output=True, timeout=25)

        def inspect(*args):
            return sp.check_output([git, '-C', copy, *args], env=dict(env, GIT_NO_LAZY_FETCH='1'), stderr=sp.PIPE).strip()

        def run(tool, scheme, label, *, spec='blob:none', extra=(), version='2', config=(), reject=None, offer=None):
            flags = ['--filter='+spec, *extra]
            result = clone(tool, scheme, flags, version, config, reject, offer)
            assert result.returncode == 0 and not result.stdout, (tool.name, label, origin.requests, result.stderr)
            checkout = '--no-checkout' not in flags
            lazy = [blob] if checkout else []
            if checkout and spec == 'tree:0':
                lazy.insert(0, tree)
            v2 = version == '2'
            if scheme == 'https':
                first = ['discovery', 'list', 'fetch'] if v2 else ['discovery', 'fetch']
                assert origin.requests == first + ['discovery', 'fetch']*len(lazy), (label, origin.requests)
            else:
                assert not origin.requests
            incoming = [line.split(b'upload-pack< ', 1)[1] for line in trace.read_bytes().splitlines()
                        if b'upload-pack< ' in line]
            commands = [row for row in incoming if row.startswith((b'command=', b'server-option='))]
            options = [flag.split('=', 1)[1] for flag in flags if flag.startswith('--server-option=')] or config
            headers = [b'server-option='+value.encode() for value in options]
            expected = [b'command=ls-refs', *headers, b'command=fetch', *headers] + [b'command=fetch']*len(lazy)
            assert commands == (expected if v2 else []), (label, commands)
            wants = [row.split()[1] for row in incoming if row.startswith(b'want ')]
            # Git can request both HEAD and main; the client coalesces the shared tip.
            assert wants in ([tip, *lazy], [tip, tip, *lazy]), (label, wants)
            assert inspect('rev-parse', 'HEAD') == tip
            assert inspect('config', 'remote.origin.url') == urls[scheme].encode()
            assert inspect('config', '--bool', 'remote.origin.promisor') == b'true'
            assert inspect('config', 'remote.origin.partialclonefilter') == spec.encode()
            assert (copy/'.git/index').exists() == checkout
            if checkout:
                assert (copy/'data').read_bytes() == b'next\n'
                assert not inspect('status', '--porcelain')
            else:
                assert not (copy/'data').exists()
            objects = set(inspect('cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
            assert old not in objects and (blob in objects) == checkout
            assert not list((copy/'.git/objects/pack').glob('*.keep'))
            refs = inspect('for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            inspect('fsck', '--strict')
            shutil.rmtree(copy)
            return commands, list(dict.fromkeys(wants)), objects, refs

        def pair(scheme, label, **kwargs):
            expected = run(git, scheme, label, **kwargs)
            actual = run(client, scheme, label, **kwargs)
            assert actual == expected, (scheme, label)
            print(scheme, label, len(actual[1]), 'wants paired', flush=True)

        for scheme in urls:
            pair(scheme, 'basic')
            pair(scheme, 'sparse', extra=['--sparse'])
            pair(scheme, 'treeless', spec='tree:0')
            pair(scheme, 'shallow', extra=['--depth=1'])
            pair(scheme, 'no-checkout', extra=['--no-checkout'])
            pair(scheme, 'options', extra=['--server-option=one', '--server-option=two'])
            pair(scheme, 'configured', config=['first', 'second'])
            pair(scheme, 'override', config=['default'], extra=['--server-option=chosen'])
            for version in ('0', '1'):
                pair(scheme, 'legacy-'+version, version=version)
        pair('ssh', 'fetch-only', offer=b'sha1')
        pair('ssh', 'fetch-only-options', offer=b'sha1', extra=['--server-option=initial'])
        pair('https', 'reject-extra-list', reject='list')
        pair('https', 'reject-extra-list-sparse', reject='list', extra=['--sparse'])
        if client != git:
            result = clone(client, 'ssh', ['--filter=blob:none'], '2', (), None, b'sha256')
            assert result.returncode == 128 and b'incompatible direct fetch session' in result.stderr
            assert b'want '+blob not in trace.read_bytes() and not copy.exists()
            print('format mismatch stopped before checkout want')
            result = clone(client, 'https', ['--filter=blob:none'], '2', (), 'initial')
            assert result.returncode == 128 and b'503' in result.stderr
            assert origin.requests == ['discovery', 'list'] and not copy.exists()
            print('initial listing failure stopped before fetch')
            result = clone(client, 'https', ['--filter=blob:none'], '2', (), 'substitute')
            assert result.returncode == 128 and b'want '+old in trace.read_bytes(), result.stderr
            assert origin.requests == ['discovery', 'list', 'fetch', 'discovery', 'fetch']
            assert not copy.exists(), result.stderr
            print('substituted checkout blob refused before publication')
            result = clone(client, 'https', ['--filter=blob:none'], '2', (), 'fetch')
            assert result.returncode == 128 and b'503' in result.stderr, result.stderr
            assert origin.requests == ['discovery', 'list', 'fetch', 'discovery', 'fetch']
            assert not copy.exists()
            print('direct fetch failure propagated without fallback or publication')
        pair('https', 'retry')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
