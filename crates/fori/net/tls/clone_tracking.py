"""Compare clone tracking configuration and inject one writer after HEAD publication."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


HOOK = '''#!/bin/sh
set -e
[ "$1" = committed ] || exit 0
while read -r old new ref; do
    case "$ref" in HEAD|refs/heads/main) ;; *) continue ;; esac
    case "$new" in ref:*) continue ;; esac
    file="$GIT_DIR/config"
    case "$MODE" in
        redirect) "$GIT" -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/peer </dev/null ;;
        move) "$GIT" -c core.hooksPath=/dev/null update-ref refs/heads/main "$OTHER" </dev/null ;;
        lock) echo peer >"$file.lock" ;;
        readonly) chmod 444 "$file" ;;
        delete) mv "$file" "$HOME/receipt"; exit 0 ;;
        symlink) mv "$file" "$HOME/other"; ln -s "$HOME/other" "$file" ;;
        malformed) echo '[unfinished' >>"$file" ;;
        comment) echo '# keep this comment' >>"$file" ;;
        remove) "$GIT" config --local --unset-all branch.main.merge </dev/null ;;
        *) "$GIT" config --local --add "$MODE" peer </dev/null ;;
    esac
    cp "$file" "$HOME/receipt"
    exit 0
done
'''


def check(root, git, client):
    env = dict(HOME=str(root), PATH=os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', GIT=str(git))

    def run(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10).strip()

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'commit', '--allow-empty', '-qm', 'base')
    env['OTHER'] = run('-C', 'src', 'rev-parse', 'HEAD').decode()
    (root/'src/file').write_text('tip\n')
    run('-C', 'src', 'add', 'file')
    run('-C', 'src', 'commit', '-qm', 'one')
    run('-C', 'src', 'branch', 'Topic/v1.0')
    run('init', '-qb', 'new', 'empty')
    hooks = root/'hooks'
    hooks.mkdir()
    hook = hooks/'reference-transaction'
    hook.write_text(HOOK)
    hook.chmod(0o700)
    receipt = root/'receipt'
    service = root/'service'
    service.write_text('#!/bin/sh\ntouch "$HOME/contacted"\nexec "$GIT" upload-pack "$@"\n')
    service.chmod(0o700)
    contacted = root/'contacted'

    def clone(tool, dest, settings, flags=(), source='src', mode=None):
        args = [tool]
        if mode:
            args += ['-c', 'core.hooksPath='+str(hooks), '-c', 'core.configLockTimeout=0']
        args += ['clone', '-q', '--upload-pack='+str(service)]
        for setting in settings:
            args += ['-c', setting]
        args += [*flags, (root/source).as_uri(), dest]
        receipt.unlink(missing_ok=True)
        contacted.unlink(missing_ok=True)
        return sp.run(args, cwd=root, env=dict(env, MODE=mode or ''), capture_output=True, timeout=15)

    auto = 'branch.autoSetupRebase=remote'
    cases = {
        'remote': ([auto], []),
        'always': (['branch.autoSetupRebase=always'], ['--origin=up']),
        'local': (['branch.autoSetupRebase=local'], []),
        'last': ([auto, 'branch.autoSetupRebase=never'], []),
        'clear': (['branch.autoSetupRebase=bad'], ['--no-config']),
        'reorder': (['branch.main.merge=old', 'branch.main.rebase=false'], []),
        'remotes': (['branch.main.remote=a', 'branch.main.remote=b'], []),
        'merges': (['branch.main.merge=a', 'branch.main.merge=b'], []),
        'rebases': ([auto, 'branch.main.rebase=no', 'branch.main.rebase=false'], []),
        'mixed': (['branch.Topic/v1.0.merge=old', auto], ['--branch=Topic/v1.0']),
        'unborn': ([auto], []),
        'bare': ([auto], ['--bare']),
        'detached': ([auto], ['--revision=main']),
        'invalid': (['branch.autoSetupRebase=REMOTE'], []),
        'invalid-first': (['branch.autoSetupRebase=bad', auto], []),
        'missing': (['branch.autoSetupRebase'], []),
        'boolean': (['branch.autoSetupMerge=bad'], []),
    }
    for label, (settings, flags) in cases.items():
        def observe(tool, dest):
            result = clone(tool, dest, settings, flags, 'empty' if label == 'unborn' else 'src')
            if label in ('invalid', 'invalid-first', 'missing', 'boolean'):
                assert result.returncode == 128 and not (root/dest).exists(), (label, result.returncode)
                if tool != git:
                    assert not contacted.exists(), label
                return result.returncode, result.stdout
            assert result.returncode == 0, (label, result.stderr[:180])
            config = run('-C', dest, 'config', '--local', '--list', '-z')
            rows = [row for row in config.split(b'\0') if row.startswith(b'branch.')]
            warnings = [line for line in result.stderr.splitlines() if b'multiple values' in line]
            return rows, warnings
        reference = observe(git, label+'-git')
        candidate = observe(client, label+'-client')
        assert reference == candidate, (label, reference, candidate)
        print(label, 'paired', flush=True)
    if client == git:
        return

    modes = ['branch.main.remote', 'branch.main.merge', 'branch.main.rebase', 'branch.autoSetupRebase',
             'remote.origin.url', 'remote.origin.fetch', 'remote.origin.vcs', 'remove', 'malformed',
             'lock', 'delete', 'symlink', 'redirect', 'move', 'comment', 'branch.other.merge']
    if os.geteuid() != 0:
        modes.append('readonly')
    for n, mode in enumerate(modes):
        dest = 'race'+str(n)
        settings = [auto, 'branch.main.merge=old']
        result = clone(client, dest, settings, mode=mode)
        path = root/dest/'.git/config'
        assert receipt.is_file(), (mode, result.stderr[:180])
        if mode in ('comment', 'branch.other.merge'):
            marker = b'# keep this comment' if mode == 'comment' else b'peer'
            assert result.returncode == 0 and marker in path.read_bytes(), mode
            assert run('-C', dest, 'config', 'branch.main.remote') == b'origin'
            assert run('-C', dest, 'config', 'branch.main.merge') == b'refs/heads/main'
            assert run('-C', dest, 'config', 'branch.main.rebase') == b'true'
        else:
            assert result.returncode == 128 and path.parent.is_dir(), (mode, result.returncode, result.stderr[:180])
            if mode == 'delete':
                assert not os.path.lexists(path)
            else:
                assert path.read_bytes() == receipt.read_bytes(), mode
            if mode == 'symlink':
                assert path.is_symlink() and path.resolve() == root/'other'
            if mode == 'redirect':
                assert run('-C', dest, 'symbolic-ref', 'HEAD') == b'refs/heads/peer'
            if mode == 'move':
                assert run('-C', dest, 'rev-parse', 'HEAD').decode() == env['OTHER']
            assert not (root/dest/'file').exists()
            if mode == 'lock':
                assert path.with_suffix('.lock').read_bytes() == b'peer\n'
            else:
                assert not path.with_suffix('.lock').exists()
            assert not list(path.parent.rglob('*.keep'))
            assert clone(client, dest+'-retry', settings).returncode == 0
            run('-C', dest+'-retry', 'fsck', '--strict')
        print(mode, 'peer preserved', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(os.environ['FORI_GIT']).resolve(), Path(sys.argv[1]).resolve())
