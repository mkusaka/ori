"""Recursive clone must respect the inner checkout's ownership decisions."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


REFERENCE = '''#!/bin/sh
set -e
case "$MODE:$1" in
    veto:prepared) touch "$HOME/receipt"; exit 1 ;;
    *:committed) ;;
    *) exit 0 ;;
esac
while read -r old new name; do
    case "$name" in HEAD|refs/heads/main) ;; *) continue ;; esac
    case "$new" in ref:*) continue ;; esac
    case "$MODE" in
        config) "$GIT" config branch.main.remote peer ;;
        config.lock|index.lock) echo peer >"$GIT_DIR/$MODE" ;;
        head) "$GIT" -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/peer </dev/null ;;
        ignored) mkdir -p "$GIT_DIR/info"; echo file >"$GIT_DIR/info/exclude"; echo peer >file ;;
        *) exit 0 ;;
    esac
    pwd -P >"$HOME/receipt"
    exit 0
done
'''

POST = '''#!/bin/sh
set -e
pwd -P >"$HOME/receipt"
case "$MODE" in
    fail|both) echo peer >recovery ;;
    sibling) echo peer >../sibling ;;
    swap) here=$(pwd -P); mv "$here" "$here.saved"; mkdir "$here"; echo peer >"$here/marker" ;;
esac
case "$MODE" in
    both|public) mkdir "$DEST"; echo other >"$DEST/marker" ;;
esac
case "$MODE" in fail|both) exit 13 ;; esac
'''


def check(root, client, storage):
    root.mkdir()
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT=str(git), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid')

    def run(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10).strip()

    run('init', '-qb', 'main', 'src')
    (root/'src/file').write_text('tip\n')
    run('-C', 'src', 'add', 'file')
    run('-C', 'src', 'commit', '-qm', 'base')
    tip = run('-C', 'src', 'rev-parse', 'HEAD')
    hooks = root/'hooks'
    hooks.mkdir()
    for name, script in [('reference-transaction', REFERENCE), ('post-checkout', POST),
                         ('post-index-change', '''#!/bin/sh
[ "$MODE" = index ] || exit 0
"$GIT" -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/peer || exit 1
pwd -P >"$HOME/receipt"
''')]:
        (hooks/name).write_text(script)
        (hooks/name).chmod(0o700)
    receipt = root/'receipt'

    def clone(tool, name, mode):
        receipt.unlink(missing_ok=True)
        dest = root/name/'copy'
        dest.parent.mkdir()
        result = sp.run([tool, '-c', 'core.hooksPath='+str(hooks), 'clone', '-q', '--ref-format='+storage,
                         '--recurse-submodules', (root/'src').as_uri(), dest], cwd=root, capture_output=True,
                        env=dict(env, MODE=mode, DEST=str(dest)), timeout=20)
        assert receipt.exists(), (mode, result.returncode, result.stderr[:150])
        return result, dest

    def completed(tool, name, mode):
        result, dest = clone(tool, name, mode)
        assert result.returncode == (13 if mode == 'fail' else 0), (mode, result.stderr[:150])
        assert dest.is_dir() and list(dest.parent.iterdir()) == [dest], (storage, mode, 'missing or leaked checkout')
        assert (dest/'file').read_bytes() == b'tip\n' and run('-C', dest, 'rev-parse', 'HEAD') == tip
        if mode == 'fail':
            assert (dest/'recovery').read_bytes() == b'peer\n'
        run('-C', dest, 'fsck', '--strict')
        return result.stdout, run('-C', dest, 'ls-files', '-s'), run('-C', dest, 'status', '--porcelain')

    for mode in ('clean', 'fail'):
        assert completed(git, mode+'-git', mode) == completed(client, mode+'-client', mode)
        print(storage, mode, 'paired', flush=True)
    if client == git:
        return
    for mode in ('config', 'config.lock', 'index.lock', 'head', 'ignored', 'index', 'both', 'public', 'veto',
                 'sibling', 'swap'):
        result, dest = clone(client, mode, mode)
        expected = {'ignored': 1, 'sibling': 0}.get(mode, 128)
        assert result.returncode == expected, (mode, result.returncode, result.stderr[:180])
        if mode in ('public', 'both'):
            assert [p.name for p in dest.iterdir()] == ['marker'] and (dest/'marker').read_bytes() == b'other\n'
        elif mode == 'sibling':
            assert (dest/'file').read_bytes() == b'tip\n'
        else:
            assert not dest.exists()
        if mode in ('public', 'veto'):
            assert not list(dest.parent.glob('.fori-stage-*'))
        else:
            stage = Path(receipt.read_text().strip())
            assert stage.parent.parent == dest.parent and stage.parent.name.startswith('.fori-stage-')
            if mode == 'sibling':
                assert not stage.exists() and (stage.parent/'sibling').read_bytes() == b'peer\n'
            elif mode == 'swap':
                assert (stage/'marker').read_bytes() == b'peer\n'
                assert (Path(str(stage)+'.saved')/'file').read_bytes() == b'tip\n'
            else:
                assert stage.is_dir() and os.fsencode(stage) in result.stderr, (mode, result.stderr[:200])
                if mode == 'config':
                    assert run('-C', stage, 'config', 'branch.main.remote') == b'peer'
                elif mode.endswith('.lock'):
                    assert (stage/'.git'/mode).read_bytes() == b'peer\n'
                elif mode in ('head', 'index'):
                    assert run('-C', stage, 'symbolic-ref', 'HEAD') == b'refs/heads/peer'
                elif mode == 'ignored':
                    assert (stage/'file').read_bytes() == b'peer\n'
                elif mode == 'both':
                    assert (stage/'recovery').read_bytes() == b'peer\n'
        completed(client, mode+'-retry', 'clean')
        print(storage, mode, 'checked, retry passed', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        for backend in ('files', 'reftable'):
            check(Path(tmp).resolve()/backend, Path(sys.argv[1]).resolve(), backend)
