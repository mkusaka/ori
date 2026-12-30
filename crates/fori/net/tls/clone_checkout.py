"""Check checkout of a newly cloned tree when a peer writes after ref publication."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


REFERENCE = '''#!/bin/sh
set -e
[ "$1" = committed ] || exit 0
while read -r old new name; do
    case "$name" in HEAD|refs/heads/main) ;; *) continue ;; esac
    case "$new" in ref:*) continue ;; esac
    peer() { "$GIT" -c core.hooksPath=/dev/null "$@" </dev/null; }
    case "$MODE" in
        redirect) peer symbolic-ref HEAD refs/heads/peer ;;
        replace) peer update-ref --no-deref HEAD "$BASE" ;;
        same) peer update-ref refs/heads/peer "$new"; peer symbolic-ref HEAD refs/heads/peer ;;
        file|parent|directory|link|unrelated|plain)
            mkdir -p "$GIT_DIR/info"
            if [ "$MODE" != plain ]; then
                printf 'file\\nfolder\\nextra\\n' >"$GIT_DIR/info/exclude"
            fi
            case "$MODE" in
                file|plain) echo peer >file ;;
                parent) echo peer >folder ;;
                directory) mkdir file; echo peer >file/child ;;
                link) ln -s "$HOME/sentinel" file ;;
                unrelated) echo peer >extra ;;
            esac ;;
        *) continue ;;
    esac
    touch "$HOME/written"
    exit 0
done
'''

INDEX = '''#!/bin/sh
set -e
case "$MODE" in
    index) "$GIT" -c core.hooksPath=/dev/null update-ref --no-deref HEAD "$BASE" ;;
    alias)
        "$GIT" -c core.hooksPath=/dev/null update-ref refs/heads/peer HEAD
        "$GIT" -c core.hooksPath=/dev/null symbolic-ref refs/heads/main refs/heads/peer ;;
    *) exit 0 ;;
esac
touch "$HOME/written"
'''


def check(root, client, backend):
    git = Path(os.environ['FORI_GIT']).resolve()
    root.mkdir()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1', GIT=str(git),
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid')

    def run(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10).strip()

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'commit', '--allow-empty', '-qm', 'base')
    env['BASE'] = run('-C', 'src', 'rev-parse', 'HEAD').decode()
    (root/'src/folder').mkdir()
    (root/'src/folder/child').write_bytes(b'child\n')
    (root/'src/file').write_bytes(b'tip\n')
    run('-C', 'src', 'add', '.')
    run('-C', 'src', 'commit', '-qm', 'tip')
    run('-C', 'src', 'tag', '-am', 'tag', 'release')
    tip = run('-C', 'src', 'rev-parse', 'HEAD')
    hooks = root/'hooks'
    hooks.mkdir()
    (root/'sentinel').write_bytes(b'peer\n')
    for name, script in [('reference-transaction', REFERENCE), ('post-index-change', INDEX),
                         ('post-checkout', '#!/bin/sh\necho "$@" >>"$HOME/checkout"\n')]:
        (hooks/name).write_text(script)
        (hooks/name).chmod(0o700)
    receipt = root/'written'
    checkout = root/'checkout'
    flags = {'branch': [], 'tag': ['-b', 'release'], 'revision': ['--revision=main'], 'sparse': ['--sparse'],
             'single': ['--single-branch'], 'local': [], 'skip': ['--no-checkout']}

    def clone(tool, dest, case, mode='none'):
        receipt.unlink(missing_ok=True)
        checkout.unlink(missing_ok=True)
        source = 'src' if case == 'local' else (root/'src').as_uri()
        args = [tool, '-c', 'core.hooksPath='+str(hooks), '-c', 'advice.detachedHead=false', 'clone', '-q',
                '--ref-format='+backend, *flags[case], source, dest]
        return sp.run(args, cwd=root, env=dict(env, MODE=mode), capture_output=True, timeout=15)

    for case in flags:
        def observe(tool, dest):
            result = clone(tool, dest, case)
            assert result.returncode == 0 and not receipt.exists(), (case, result.stderr[:180])
            assert run('-C', dest, 'rev-parse', 'HEAD') == tip
            assert checkout.exists() == (case != 'skip')
            files = [(p, (root/dest/p).read_bytes()) for p in ('file', 'folder/child') if (root/dest/p).exists()]
            hook = checkout.read_bytes() if checkout.exists() else None
            return result.stdout, run('-C', dest, 'ls-files', '-st'), files, hook
        assert observe(git, case+'-git') == observe(client, case+'-client'), (backend, case)
        print(backend, case, 'paired', flush=True)
    if client == git:
        return
    for case in ('branch', 'tag', 'revision', 'sparse', 'local'):
        modes = ['file', 'unrelated']
        if case == 'branch':
            modes += ['plain', 'parent', 'directory', 'link', 'alias']
        if case in ('tag', 'revision'):
            modes += ['redirect', 'replace', 'same']
        if case in ('branch', 'revision'):
            modes += ['index']
        for mode in modes:
            dest = case+'-'+mode
            result = clone(client, dest, case, mode)
            path = root/dest
            assert receipt.exists(), (case, mode, 'peer not run', result.stderr[:160])
            if mode == 'unrelated':
                assert result.returncode == 0 and checkout.exists()
                assert (path/'extra').read_bytes() == b'peer\n' and (path/'file').read_bytes() == b'tip\n'
                print(backend, dest, 'preserved, checkout passed', flush=True)
                continue
            moved = mode in ('redirect', 'same', 'replace', 'index', 'alias')
            assert result.returncode == (128 if moved else 1), (backend, dest, result.returncode, result.stderr[:180])
            assert path.is_dir() and not checkout.exists()
            if mode == 'alias':
                assert run('-C', dest, 'symbolic-ref', 'refs/heads/main') == b'refs/heads/peer'
                assert run('-C', dest, 'rev-parse', 'HEAD') == tip
            elif mode in ('redirect', 'same'):
                assert run('-C', dest, 'symbolic-ref', 'HEAD') == b'refs/heads/peer'
                assert not (path/'file').exists()
            elif mode in ('replace', 'index'):
                assert run('-C', dest, 'rev-parse', 'HEAD').decode() == env['BASE']
                if mode == 'replace':
                    assert not (path/'file').exists()
            else:
                peer = {'parent': 'folder', 'directory': 'file/child'}.get(mode, 'file')
                assert (path/peer).read_bytes() == b'peer\n'
                if mode == 'link':
                    assert (path/peer).is_symlink() and (path/peer).resolve() == root/'sentinel'
                if mode != 'parent':
                    assert not (path/'folder/child').exists()
                else:
                    assert not (path/'file').exists()
            assert not list(path.rglob('*.lock')) and not list(path.rglob('*.keep'))
            assert clone(client, dest+'-retry', case).returncode == 0 and checkout.exists()
            run('-C', dest+'-retry', 'fsck', '--strict')
            print(backend, dest, 'preserved, retry passed', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        for storage in ('files', 'reftable'):
            check(Path(tmp).resolve()/storage, Path(sys.argv[1]).resolve(), storage)
