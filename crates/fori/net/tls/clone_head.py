"""Check clone HEAD publication against a Git writer between ref transactions."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile


HOOK = '''#!/bin/sh
set -e
while read -r old new name; do
    case "$name" in
        HEAD|refs/heads/main|refs/remotes/origin/HEAD)
            echo "$1 $old $new $name" >>"$HOME/events" ;;
    esac
    if [ "$1:$name" = prepared:refs/remotes/origin/main ] && [ -f "$GIT_DIR/packed-refs.lock" ]; then
        case "$MODE" in
            nested) "$PEER_GIT" -c core.hooksPath=/dev/null update-ref "$name" "$OTHER" </dev/null ;;
            lock) echo peer >"$GIT_DIR/refs/heads/other.lock" ;;
            link) ln -s missing "$GIT_DIR/refs/heads/other" ;;
            broken) echo peer >"$GIT_DIR/refs/heads/other" ;;
            *) continue ;;
        esac
        touch "$HOME/written"
        # An independent veto must not bypass the post-error presence check.
        if [ "$MODE" = lock ]; then exit 1; fi
    fi
    [ "$1" = preparing ] || continue
    case "$MODE:$name:$new" in
        veto:HEAD:ref:*) exit 1 ;;
        initial:refs/remotes/origin/main:*|early:refs/remotes/origin/main:*|remote:refs/remotes/origin/HEAD:*) ;;
        unrelated:refs/remotes/origin/main:*|dangling:refs/remotes/origin/main:*) ;;
        symbol:HEAD:ref:*|bare:HEAD:ref:*|mapped:HEAD:ref:*) ;;
        *:HEAD:ref:*) continue ;;
        branch:HEAD:*|alias:HEAD:*|redirect:HEAD:*|detach:HEAD:*|direct:HEAD:*) ;;
        *) continue ;;
    esac
    mkdir "$HOME/injected" 2>/dev/null || continue
    peer() { "$PEER_GIT" -c core.hooksPath=/dev/null "$@" </dev/null; }
    case "$MODE" in
        initial|remote) peer symbolic-ref "$name" refs/heads/peer ;;
        branch|early|mapped) peer update-ref refs/heads/main "$OTHER" ;;
        unrelated) peer update-ref refs/heads/other "$OTHER" ;;
        dangling) peer symbolic-ref refs/heads/other refs/heads/peer ;;
        alias) peer symbolic-ref refs/heads/main refs/heads/peer ;;
        direct) peer update-ref --no-deref HEAD "$OTHER" ;;
        *) peer symbolic-ref HEAD refs/heads/peer ;;
    esac
    touch "$HOME/written"
done
'''


def check(root, git, client, backend):
    root.mkdir()
    env = dict(HOME=str(root), PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1', LC_ALL='C', PEER_GIT=str(git),
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', GIT_AUTHOR_DATE='1700000000 +0000',
               GIT_COMMITTER_DATE='1700000000 +0000', GIT_CONFIG_GLOBAL=os.devnull)

    def run(*args):
        return sp.check_output([git, *args], cwd=root, env=env, stderr=sp.PIPE, timeout=10).strip()

    run('init', '-qb', 'main', 'src')
    run('-C', 'src', 'commit', '-qm', 'base', '--allow-empty')
    other = run('-C', 'src', 'rev-parse', 'HEAD')
    run('-C', 'src', 'commit', '-qm', 'tip', '--allow-empty')
    tip = run('-C', 'src', 'rev-parse', 'HEAD')
    run('-C', 'src', 'tag', 'release')
    hooks = root/'hooks'
    hooks.mkdir()
    hook = hooks/'reference-transaction'
    hook.write_text(HOOK)
    hook.chmod(0o700)
    events = root/'events'

    def clone(tool, name, mode, flags):
        events.write_bytes(b'')
        (root/'written').unlink(missing_ok=True)
        if (root/'injected').exists():
            (root/'injected').rmdir()
        return sp.run([tool, '-c', 'core.hooksPath='+str(hooks), '-c', 'init.defaultBranch=start',
                       'clone', '-q', '--ref-format='+backend, *flags, (root/'src').as_uri(), name],
                      cwd=root, env=dict(env, MODE=mode, OTHER=other.decode()), capture_output=True, timeout=15)

    mapping = ['-c', 'remote.origin.fetch=+refs/heads/main:refs/heads/main']
    for label, flags in [('normal', []), ('mapped', mapping), ('bare', ['--bare']), ('detach', ['-b', 'release']),
                         ('revision', ['--revision=main']), ('skip', ['-n']), ('single', ['--single-branch'])]:
        def observe(tool, name):
            result = clone(tool, name, 'none', flags)
            assert result.returncode == 0, (backend, label, result.stderr[:180])
            assert run('-C', name, 'rev-parse', 'HEAD') == tip
            return (run('-C', name, 'show-ref', '--head'), run('-C', name, 'reflog', '--format=%H %gs'),
                    events.read_bytes())
        reference = observe(git, label+'-git')
        native = observe(client, label+'-client')
        assert reference == native, (backend, label, reference[2], native[2])
        print(backend, label, 'refs, reflog and hook rows paired', flush=True)
    if client == git:
        return
    veto = clone(client, 'veto', 'veto', [])
    assert veto.returncode != 0 and not (root/'veto').exists(), (backend, veto.stderr[:160])
    modes = ['symbol', 'branch', 'alias', 'redirect', 'direct', 'detach', 'bare', 'remote', 'initial', 'mapped', 'early']
    if backend == 'files':
        # Packed bootstrap requires an empty store; tables allow disjoint writes.
        modes.extend(['unrelated', 'dangling', 'nested', 'lock', 'link', 'broken'])
    for mode in modes:
        flags = {'detach': ['--revision=main'], 'bare': ['--bare'], 'mapped': mapping}.get(mode, [])
        result = clone(client, mode, mode, flags)
        assert (root/'written').exists(), (backend, mode, 'no peer receipt', result.stderr[:160], events.read_bytes())
        assert result.returncode == 128 and (root/mode).is_dir(), (backend, mode, result.returncode, result.stderr[:180])
        gitdir = root/mode/'.git'
        leaf = gitdir/'refs/heads/other'
        if mode in ('nested', 'lock', 'link', 'broken'):
            assert not (gitdir/'packed-refs').exists() and not (gitdir/'packed-refs.new').exists()
            if mode == 'nested':
                assert run('-C', mode, 'rev-parse', 'refs/remotes/origin/main') == other
            elif mode == 'link':
                assert os.readlink(leaf) == 'missing'
            elif mode == 'lock':
                assert leaf.with_suffix('.lock').read_bytes() == b'peer\n'
            else:
                assert leaf.read_bytes() == b'peer\n'
        elif mode in ('branch', 'direct', 'early', 'mapped', 'unrelated'):
            name = {'direct': 'HEAD', 'unrelated': 'refs/heads/other'}.get(mode, 'refs/heads/main')
            assert run('-C', mode, 'rev-parse', name) == other
        else:
            name = {'alias': 'refs/heads/main', 'remote': 'refs/remotes/origin/HEAD', 'dangling': 'refs/heads/other',
                    'initial': 'refs/remotes/origin/main'}.get(mode, 'HEAD')
            assert run('-C', mode, 'symbolic-ref', '--no-recurse', name) == b'refs/heads/peer'
        assert b'refs/heads/peer' not in run('-C', mode, 'for-each-ref', '--format=%(refname)')
        expected_locks = [leaf.with_suffix('.lock')] if mode == 'lock' else []
        assert list((root/mode).rglob('*.lock')) == expected_locks and not list((root/mode).rglob('*.keep'))
        assert clone(client, mode+'-retry', 'none', flags).returncode == 0
        run('-C', mode+'-retry', 'fsck', '--strict')
        print(backend, mode, 'peer retained and clean retry passed', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        for storage in ('files', 'reftable'):
            check(Path(tmp).resolve()/storage, Path(os.environ['FORI_GIT']).resolve(), Path(sys.argv[1]).resolve(), storage)
