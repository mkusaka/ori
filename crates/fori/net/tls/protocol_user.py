"""Compare caller intent and effective protocol policy using disposable file transfers."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid')

    def setup(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10)

    env['PATH'] = setup('--exec-path').decode().strip()+':'+env['PATH']
    setup('init', '-qb', 'main', 'peer')
    setup('-C', 'peer', 'commit', '--allow-empty', '-qm', 'tip')
    tip = setup('-C', 'peer', 'rev-parse', 'HEAD').strip()
    expected = tip+b'\trefs/heads/main\n'
    url = (root/'peer').as_uri()
    # An exec receipt distinguishes policy refusal from a failed upload-pack.
    receipt = root/'started'
    service = root/'service'
    service.write_text('#!/bin/sh\necho started >>"$HOME/started"\nexec git-upload-pack "$@"\n')
    service.chmod(0o700)

    def compare(label, source, allowed, config=(), protocols=None):
        child = env.copy()
        if source is not None:
            child['GIT_PROTOCOL_FROM_USER'] = source
        if protocols is not None:
            child['GIT_ALLOW_PROTOCOL'] = protocols
        args = []
        for item in config:
            args.extend(['-c', item])
        args.extend(['ls-remote', '--upload-pack=./service', url, 'refs/heads/main'])
        for tool in (git, client):
            receipt.unlink(missing_ok=True)
            result = sp.run([tool, *args], cwd=root, env=child, capture_output=True, timeout=10)
            assert result.returncode == (0 if allowed else 128), (label, tool.name, result.stderr[:180])
            if allowed:
                assert result.stdout == expected and receipt.read_bytes() == b'started\n', label
            else:
                assert not result.stdout and not receipt.exists(), label
                assert b"transport 'file' not allowed" in result.stderr, result.stderr[:180]
        print(label, 'paired', flush=True)

    for source in (None, '1', 'yes', 'ON', 'True', 'yEs'):
        compare('default-'+str(source), source, True)
    for source in ('', '0', 'no', 'oFF', 'False'):
        compare('default-'+source, source, False)
    compare('user-default', 'TrUE', True, ['protocol.allow=UsEr'])
    compare('specific-user', 'YES', True, ['protocol.allow=never', 'protocol.file.allow=user'])
    compare('specific-denied', 'ON', False, ['protocol.allow=always', 'protocol.file.allow=NeVer'])
    compare('specific-only-user', '0', False, ['protocol.allow=always', 'protocol.file.allow=UsEr'])
    compare('specific-always', '0', True, ['protocol.allow=never', 'protocol.file.allow=ALWAYS'])
    compare('last-denied', '1', False, ['protocol.file.allow=always', 'protocol.file.allow=never'])
    compare('exact-list', '0', True, ['protocol.file.allow=never'], 'ssh:file')
    compare('case-list', '1', False, ['protocol.file.allow=always'], 'ssh:File')
    compare('empty-list', '1', False, ['protocol.file.allow=always'], '')
    for index, tool in enumerate((git, client)):
        target = f'copy-{index}'
        args = [tool, '-c', 'protocol.file.allow=UsEr', 'clone', '-q', '--upload-pack=./service', url, target]
        receipt.unlink(missing_ok=True)
        for intent, status in [('OFF', 128), ('On', 0)]:
            result = sp.run(args, cwd=root, env=dict(env, GIT_PROTOCOL_FROM_USER=intent), capture_output=True, timeout=15)
            assert result.returncode == status, (intent, result.stderr[:180])
            if status:
                assert not receipt.exists() and not (root/target).exists()
        assert receipt.read_bytes() == b'started\n'
        assert setup('-C', target, 'rev-parse', 'HEAD').strip() == tip
        setup('-C', target, 'fsck', '--strict')
    print('clone denial and same-path retry paired', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
