"""The sparse metadata lock must survive index hooks without claiming a peer's edits."""
import os
from pathlib import Path
import stat

from overlap import Repo, check


PATTERNS = 'info/sparse-checkout'
CONFIG = 'config.worktree'
EDITS = {
    'append': 'echo "# peer" >>"$path"',
    'replace': 'mv "$path" ../original; cp -p ../original "$path"',
    'delete': 'rm "$path"',
    'mode': 'chmod 600 "$path"',
    'symlink': 'mv "$path" ../original; ln -s "$PWD/../original" "$path"',
    'draft-edit': 'echo "# peer" >>"$path.lock"',
    'draft-replace': 'mv "$path.lock" ../original; cp -p ../original "$path.lock"',
    'draft-shared': 'ln "$path.lock" ../alias',
}


def hook_trial(r, command, name, edit):
    target = r.dot / name
    target.chmod(0o640)
    before = target.read_bytes()
    stamp = target.stat()
    lock = Path(str(target) + '.lock')
    hook = r.dot / 'hooks/post-index-change'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text(f'''#!/bin/sh
set -eu
path=.git/{name}
test -f "$path.lock"
cp "$path.lock" ../draft
{EDITS[edit]}
touch ../fired
''')
    hook.chmod(0o755)
    result = r.run(command, exe=r.exe)
    detail = name, edit, result.returncode, result.stderr[:360]
    check((r.base / 'fired').exists() and result.returncode == 128, detail)
    check(b'sparse index update was installed' in result.stderr, detail)
    check((r.root / 'outside/file').read_bytes() == b'outside\n', detail)
    check(not (r.dot / 'index.lock').exists(), detail)
    if edit == 'delete':
        check(not os.path.lexists(target), detail)
    elif edit == 'symlink':
        check(target.is_symlink() and target.samefile(r.base / 'original') and target.read_bytes() == before, detail)
    else:
        check(target.read_bytes() == before + (b'# peer\n' if edit == 'append' else b''), detail)
        check(os.path.samestat(target.lstat(), stamp) == (edit != 'replace'), detail)
        check(stat.S_IMODE(target.stat().st_mode) == (0o600 if edit == 'mode' else 0o640), detail)
    if edit.startswith('draft-'):
        expected = (r.base / 'draft').read_bytes() + (b'# peer\n' if edit == 'draft-edit' else b'')
        check(stat.S_ISREG(lock.lstat().st_mode) and lock.read_bytes() == expected, detail)
        if edit == 'draft-shared':
            check(lock.samefile(r.base / 'alias'), detail)
    else:
        check(not os.path.lexists(lock), detail)
    r.git('fsck --full --strict')


def race_absence(r, name):
    target = r.dot / name
    peer = b'# concurrent creation\n'
    identity = []

    def create():
        with target.open('xb') as f:
            f.write(peer)
        identity.append(target.stat())

    codes = r.overlap('sparse-checkout set --cone inside', 'before-exclusive /' + name, 'rev-parse HEAD',
                      pause_candidate=True, held=[name + '.lock'], receipt=create, success=(False, True))
    check(codes == (128, 0) and not r.errors, (name, codes, r.errors))
    check(target.read_bytes() == peer and os.path.samestat(identity[0], target.lstat()), name)
    check(not list(r.dot.rglob('*.lock')), name)
    r.git('fsck --full --strict')


def config_pair(r, name):
    # A repository using the common sparse settings must migrate both configs.
    r.git('config --local --unset extensions.worktreeconfig')
    r.git('config --local core.sparseCheckout true')
    r.git('config --local core.sparseCheckoutCone true')
    (r.dot / CONFIG).unlink()
    original = (r.dot / 'config').read_bytes()
    hook = r.dot / 'hooks/post-index-change'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text(f'''#!/bin/sh
set -eu
test -f .git/config.lock
test -f .git/config.worktree.lock
echo "# peer" >>.git/{name}
cp .git/{name} ../edited
''')
    hook.chmod(0o755)
    result = r.run('sparse-checkout disable', exe=r.exe)
    detail = name, result.returncode, result.stderr[:360]
    check(result.returncode == 128 and b'sparse index update was installed' in result.stderr, detail)
    edited = (r.base / 'edited').read_bytes()
    check(edited.endswith(b'# peer\n') and (r.dot / name).read_bytes() == edited, detail)
    check((r.dot / 'config').read_bytes() == (edited if name == 'config' else original), detail)
    check((r.dot / CONFIG).exists() == (name == CONFIG), detail)
    check([p.name for p in r.dot.rglob('*.lock')] == ([name] if name.endswith('.lock') else []), detail)
    r.git('fsck --full --strict')


def controls(opts, base):
    seed = Repo(base / 'seed', opts.upstream, {}, False, seed=opts.io_seed)
    for name in ('inside', 'outside'):
        (seed.root / name).mkdir()
        (seed.root / name / 'file').write_text(name + '\n')
    seed.git('add inside outside')
    seed.git('commit -qm directories')
    native = opts.fori != opts.upstream
    if native:
        for name in (CONFIG, PATTERNS):
            race_absence(Repo(base / 'absent' / name, opts.fori, opts.trace_env, False, seed=seed), name)
    seed.git('sparse-checkout set --cone --no-sparse-index inside')
    for name, action in [(PATTERNS, 'set outside'), (CONFIG, 'disable')]:
        command = 'sparse-checkout ' + action
        clean = Repo(base / name / 'clean', opts.fori, {}, False, seed=seed)
        result = clean.run(command, exe=opts.fori)
        check(not result.returncode and not list(clean.dot.rglob('*.lock')), (action, result.stderr))
        check((clean.root / 'outside/file').read_bytes() == b'outside\n', action)
        if name == CONFIG:
            check(clean.git('config --bool core.sparseCheckout') == b'false', action)
        else:
            check(clean.git('sparse-checkout list') == b'outside', action)
        if native:
            for edit in EDITS:
                hook_trial(Repo(base / name / edit, opts.fori, {}, False, seed=seed), command, name, edit)
    if native:
        for name in ('config', CONFIG, 'config.lock', CONFIG + '.lock'):
            config_pair(Repo(base / 'pair' / name, opts.fori, {}, False, seed=seed), name)
    print('checked sparse metadata', opts.kind, 'hooks 16 pair 4 exclusive 2 clean 2' if native else 'Git clean 2',
          flush=True)
