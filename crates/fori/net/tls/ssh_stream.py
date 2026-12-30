"""Compare real upload-pack via disposable SSH stand-ins, without a network connection."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


def check(root, client):
    git = Path(os.environ['FORI_GIT']).resolve()
    log = root/'calls'
    env = dict(PATH=os.environ['PATH'], HOME=str(root), GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_SERVICE=str(git), CALLS=str(log), SOURCE=str(root/'source'))
    script = root/'ssh'
    script.write_text('''#!/bin/sh
printf '%s|%s|%s\\n' "${GIT_PROTOCOL-unset}" "${EXTRA-unset}" "$*" >>"$CALLS"
if test "$1" = -G; then exit 0; fi
"$GIT_SERVICE" upload-pack "$SOURCE" || exit 1
exit "${LATE-0}"
''')
    script.chmod(0o755)
    for name in ('probe', 'space ssh'):
        (root/name).symlink_to(script.name)

    def upstream(*args):
        return sp.check_output([git, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', *args],
                               cwd=root, env=env)

    upstream('init', '-qb', 'main', 'source')
    (root/'source'/'file').write_bytes(b'contents\n')
    upstream('-C', 'source', 'add', 'file')
    upstream('-C', 'source', 'commit', '-qm', 'base')
    tip = upstream('-C', 'source', 'rev-parse', 'HEAD')
    url = "ssh://user@host:2222/repo%20with%20a%27quote!"

    def run(tool, label, settings, version='2', clone=False, late=False):
        log.unlink(missing_ok=True)
        config = ['-c', 'protocol.version='+version]
        if 'core.sshCommand' in settings:
            config += ['-c', 'core.sshCommand='+settings['core.sshCommand']]
        options = {k: v for k, v in settings.items() if k != 'core.sshCommand'}
        dest = root/(label+('-gold' if tool == git else '-native'))
        args = ['clone', '-q', url, dest] if clone else ['ls-remote', url, 'HEAD']
        result = sp.run([tool, *config, *args], cwd=root, env=dict(env, LATE='17' if late else '0', **options),
                        capture_output=True, timeout=15)
        calls = log.read_bytes().splitlines()
        if late:
            assert result.returncode and not dest.exists(), (label, result.returncode, result.stderr[:160])
        else:
            assert result.returncode == 0, (label, result.stderr[:160])
            if clone:
                assert upstream('-C', dest, 'rev-parse', 'HEAD') == tip
                assert (dest/'file').read_bytes() == b'contents\n'
                upstream('-C', dest, 'fsck', '--strict')
            else:
                assert result.stdout == tip.rstrip()+b'\tHEAD\n', (label, result.stdout)
        return calls

    for label, settings in [
        ('plain', dict(GIT_SSH_COMMAND='./ssh')),
        ('configured', {'core.sshCommand': './ssh'}),
        ('override', {'core.sshCommand': './missing', 'GIT_SSH_COMMAND': './ssh'}),
        ('literal', dict(GIT_SSH='./space ssh', GIT_SSH_VARIANT='ssh')),
        ('probe', dict(GIT_SSH_COMMAND='./probe')),
        ('quoted', dict(GIT_SSH_COMMAND="'./space ssh'", GIT_SSH_VARIANT='ssh')),
        ('shell', dict(GIT_SSH_COMMAND='EXTRA=expanded ./ssh', GIT_SSH_VARIANT='ssh')),
    ]:
        for version in ('0', '2'):
            name = label+version
            clone = label in ('plain', 'probe', 'shell')
            gold = run(git, name, settings, version, clone)
            actual = run(client, name+'-candidate', settings, version, clone)
            assert actual == gold and len(actual) == (2 if label == 'probe' else 1), (name, gold, actual)
            print(name, 'paired', len(actual))
    if client != git:
        for label, command in [('direct', './ssh'), ('shell', 'EXTRA=expanded ./ssh')]:
            options = dict(GIT_SSH_COMMAND=command, GIT_SSH_VARIANT='ssh')
            failed = run(client, label, options, clone=True, late=True)
            assert failed == run(client, label, options, clone=True)
            print(label, 'late exit refused; retry passed')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
