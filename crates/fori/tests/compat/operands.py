#!/usr/bin/env python3
"""Deterministic Git differential for revision/path operands; JSONL lists differences."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import random
import re
import shutil
import subprocess
import tempfile


# Arguments before the generated list, and fixed positional arguments after it.
# Writers run in disposable copies, with no remotes, hooks or external filters.
READ = '''
archive --format=tar HEAD
backfill --min-batch-size=1
blame
annotate
branch --list
cat-file -t
check-attr marker --
check-ignore -v
cherry HEAD
clean -nd
commit --dry-run
describe --always
diff
diff --cached
diff HEAD
diff-files
diff-index HEAD
diff-tree HEAD
difftool --no-prompt --extcmd=true
fast-export
for-each-ref
format-patch --stdout
grep -n alpha
last-modified
log --oneline
ls-files -m
ls-files -s
ls-tree HEAD
merge-base HEAD
merge-tree --write-tree HEAD
name-rev
notes show
pack-objects --stdout
reflog
reflog show
reflog exists
rev-list
rev-parse
rev-parse --verify
show --stat
show-branch
show-ref --verify
shortlog -s
status --short
submodule status
tag --list
verify-commit
verify-tag
whatchanged --oneline
'''
WRITE = '''
add
add -n
bisect start
branch
checkout
checkout-index -f
cherry-pick
commit -qm operand
commit-tree
merge --no-edit
mv -n
read-tree
rebase
replace
reset --quiet
reset --hard
restore
revert --no-edit
rm -n
sparse-checkout add
stash push -qm operand
stash apply
switch
tag
update-index --again
update-ref refs/heads/operand
worktree add --detach slot
'''
EXTRA_READ = '''
cherry old
check-ignore --no-index -v
checkout --
commit --dry-run --only
diff-index --cached HEAD
format-patch --stdout --root
fsck --no-reflogs
log -g --oneline
ls-files -d
ls-tree -r HEAD
prune -n
reflog show --format=%gs
request-pull HEAD .
rev-list HEAD
rev-list --walk-reflogs HEAD
show --oneline
show-ref --exists
shortlog -s HEAD
status --short --ignored
'''
EXTRA_WRITE = '''
bundle create out.bundle
checkout HEAD --
commit -qm operand --include
merge-ours HEAD
notes remove
read-tree --reset -u
rebase --onto=HEAD
reflog delete
restore --staged
restore --source=HEAD
rm --cached
sparse-checkout set
stash push -qum operand
stash show
switch --detach
update-index --add
worktree add -b operand slot
'''
COMMANDS = [(tuple(line.split()), write) for write, text in
            ((False, READ), (True, WRITE), (False, EXTRA_READ), (True, EXTRA_WRITE))
            for line in text.splitlines() if line.strip()]
SITES = ('main', 'subdir', 'bare', 'linked', 'unborn', 'nested', 'gone', 'staged-nested')
SINGLE = ('HEAD', '@', 'main', 'same', 'old', 'HEAD^', 'HEAD~1', '^HEAD', 'old..HEAD', 'old...HEAD',
          '...HEAD', 'HEAD..', '..', 'HEAD^!', 'HEAD:path', 'HEAD:./path', 'HEAD:sub/', ':path', ':0:path',
          ':/alpha', ':/missing', ':/', '@{0}', '@{-1}', 'same@{0}', '@{upstream}', 'path', 'same',
          '../path', './path', 'd/path', 'outside', '-odd', '--unknown', 'missing', '.', '', 'sub/',
          'sub', './sub/', 's*b/', 's*/', 'sub/f', 'sub/in/', ':(literal)sub/', ':(glob)sub/', ':(icase)SUB/',
          ':(top)path', ':(glob)**/path', ':(exclude)*.md', ':(literal)path', ':(typo)path',
          ':!*.md', ':^path', ':!missing', ':!sub/', ':!', ':', '*.md', '[p]ath', '*missing*', 'a?', 'path\\*')
SINGLE = tuple(dict.fromkeys(SINGLE))
NOTE = b'alpha\n'
ENV = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
ENV.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull, GIT_CONFIG_NOSYSTEM='1',
           GIT_AUTHOR_NAME='Operand', GIT_AUTHOR_EMAIL='operand@example.test', GIT_COMMITTER_NAME='Operand',
           GIT_COMMITTER_EMAIL='operand@example.test', GIT_AUTHOR_DATE='1700000000 +0000',
           GIT_COMMITTER_DATE='1700000000 +0000', GIT_OPTIONAL_LOCKS='0', GIT_TERMINAL_PROMPT='0',
           GIT_ALLOW_PROTOCOL='file', GIT_EDITOR='false', GIT_SEQUENCE_EDITOR='false', LC_ALL='C', TZ='UTC')


def run(exe, cwd, args, *, data=b''):
    return subprocess.run([exe, *args], cwd=cwd, env=ENV, input=data, capture_output=True, timeout=10)


def git(exe, cwd, *args):
    p = run(exe, cwd, args)
    if p.returncode:
        raise RuntimeError((cwd.name, args, p.returncode, p.stderr))
    return p.stdout


def seed(exe, root):
    repo = root / 'normal'; repo.mkdir()
    git(exe, repo, 'init', '-qb', 'main', '--object-format=sha1', '--ref-format=files')
    for k, v in [('core.ignorecase', 'false'), ('core.abbrev', '7'), ('core.hooksPath', os.devnull),
                 ('maintenance.auto', 'false'), ('gc.auto', '0'), ('advice.addEmbeddedRepo', 'false')]:
        git(exe, repo, 'config', k, v)
    (repo / 'd').mkdir()
    for row in ('path', 'd/path', 'same', 'd/same', '-odd', 'doc.md', 'd/doc.md', 'outside', '.gitignore'):
        (repo / row).write_bytes(b'ignored\n' if row == '.gitignore' else NOTE)
    unborn = root / 'unborn'
    shutil.copytree(repo, unborn)
    git(exe, unborn, 'add', '--', 'path')
    (unborn / 'path').write_bytes(b'alpha work\n')
    git(exe, repo, 'add', '-A')
    git(exe, repo, 'commit', '-qm', 'alpha base')
    git(exe, repo, 'tag', 'old')
    git(exe, repo, 'branch', 'same')
    (repo / 'path').write_bytes(b'alpha next\n')
    git(exe, repo, 'commit', '-qam', 'another alpha')
    git(exe, repo, 'clone', '-q', '--bare', '.', root / 'bare')
    bare = root / 'bare'
    git(exe, bare, 'remote', 'remove', 'origin')
    for key in ('core.ignorecase', 'core.abbrev', 'core.hooksPath', 'gc.auto', 'maintenance.auto'):
        git(exe, bare, 'config', key, git(exe, repo, 'config', key).strip().decode())
    git(exe, repo, 'worktree', 'add', '-q', '--relative-paths', '--detach', root / 'linked')
    # Clone main and linked together: both pointers are relative.
    group = root / 'pair'; group.mkdir()
    shutil.move(repo, group / 'normal'); shutil.move(root / 'linked', group / 'linked')
    repo = group / 'normal'
    for where in (repo, group / 'linked'):
        for f in ('path', 'd/path', 'doc.md', 'd/doc.md', 'ignored'):
            (where / f).write_bytes(b'alpha work\n')
    nested = root / 'nested'; shutil.copytree(repo, nested)
    shutil.rmtree(nested / '.git/worktrees')
    sub = nested / 'sub'; (sub / 'in').mkdir(parents=True)
    git(exe, sub, 'init', '-qb', 'main', '--object-format=sha1', '--ref-format=files')
    git(exe, sub, 'config', 'core.ignorecase', 'false')
    git(exe, sub, 'config', 'maintenance.auto', 'false')
    git(exe, sub, 'config', 'gc.auto', '0')
    for f in ('f', 'in/h'):
        (sub / f).write_bytes(NOTE)
    git(exe, sub, 'add', '-A')
    git(exe, sub, 'commit', '-qm', 'nested alpha')
    git(exe, nested, 'add', '--', 'sub')
    git(exe, nested, 'commit', '-qm', 'nested tree')
    (sub / 'f').write_bytes(b'alpha changed\n')
    git(exe, sub, 'commit', '-qam', 'nested next')
    shutil.copytree(nested, root / 'gone')
    shutil.rmtree(root / 'gone/sub')
    staged = root / 'staged-nested'
    shutil.copytree(nested, staged)
    git(exe, staged, 'add', '--', 'sub')
    (staged / 'sub/f').write_bytes(b'alpha changed again\n')
    git(exe, staged / 'sub', 'commit', '-qam', 'nested third')
    dirty = root / 'dirty-nested'
    shutil.copytree(nested, dirty)
    (dirty / 'sub/f').write_bytes(b'unsaved child edit\n')


def receipt(root):
    result = {}
    for base, dirs, files in os.walk(root):
        rel = Path(base).relative_to(root)
        admin = root.name.startswith('bare') or any(part in ('.git', 'peer.git') for part in rel.parts)
        if admin:
            dirs[:] = [d for d in dirs if d not in ('objects', 'hooks', 'rr-cache')]
        if not admin:
            for name in dirs:
                f = Path(base) / name
                if name == '.git':
                    continue
                if f.is_symlink():
                    files.append(name)
                else:
                    result[str(rel / name) + '/'] = 'directory'
        for name in files:
            f = Path(base) / name
            key = str(rel / name)
            if admin and name == 'index':
                # Raw bytes detect refreshes. Compare index rows only if a client wrote one.
                result[key] = f.read_bytes()
            else:
                data = os.fsencode(os.readlink(f)) if f.is_symlink() else f.read_bytes()
                mode = f.lstat().st_mode & 0o170111
                result[key] = (mode, hashlib.sha256(data.replace(os.fsencode(root), b'<fixture>')).digest())
    return result


def error_class(p):
    if not p.returncode:
        return 'ok'
    if p.returncode < 0 or b'panicked at' in p.stderr:
        return 'crash'
    e = p.stderr.lower()
    for kind, snippets in (
        ('ambiguous', (b'both revision and filename', b'is ambiguous', b'matches more than one', b'ambiguous object')),
        ('option', (b'unknown option', b'unrecognized option', b'invalid option', b'unknown switch',
                    b'unrecognized argument: -', b'must come before non-option arguments')),
        ('unknown', (b'unknown revision or path', b'no such path', b'did not match any file', b'no such ref',
                     b'does not exist in', b'does not exist (neither on disk nor in the index)')),
        ('bad-revision', (b'bad revision', b'invalid object name', b'needed a single revision', b'not a valid object',
                          b'invalid reference', b'bad object', b'invalid ref format', b'unknown revision',
                          b'not a valid ref', b'not a valid commit', b'not something we can merge')),
        ('pathspec', (b'pathspec', b'outside repository', b'outside the directory tree')),
        ('unsupported', (b'unsupported', b'not supported by fori', b'not implemented')),
        ('usage', (b'usage:',)),
    ):
        if any(s in e for s in snippets):
            return kind
    return 'usage' if p.returncode == 129 else 'other' if e else 'silent'


def lists(rng):
    core = ('HEAD', 'same', 'path', '../path', ':path', ':/alpha', 'HEAD:path', '^HEAD', 'old..HEAD',
            '@{0}', '-odd', 'missing', 'sub/', 'sub', './sub/', 's*b/', ':(literal)sub/', ':(glob)sub/',
            ':(icase)SUB/', 'sub/f', ':!sub/', ':!*.md', ':(glob)**/path', '*.md')
    other = [(p,) for p in SINGLE if p not in core]
    pairs = [('HEAD', '--', p) for p in SINGLE] + [(p, 'HEAD') for p in SINGLE]
    pairs += [('--', p) for p in SINGLE] + [('--end-of-options', p) for p in SINGLE]
    return dict.fromkeys([(p,) for p in core] + rng.sample(other, 8) + rng.sample(pairs, 8)
                         + [('HEAD', 'old', '--', '*.md', ':!doc.md'), ('--', '-odd'), ('--end-of-options', 'HEAD'), ()])


def cases(seed_value, quick):
    if quick:
        yield from quick_cases(seed_value)
        return
    rng = random.Random(seed_value)
    for cmd, write in COMMANDS:
        for site in SITES:
            for operands in lists(rng):
                if cmd[0] == 'mv':
                    operands = (*operands, 'dest')
                yield site, cmd, write, operands


def quick_cases(seed_value):
    # Live assertions for the shared decisions and the gitlink boundaries.
    # Shuffle deterministically so test order never depends on the host.
    result = []
    def group(site, invocation, operands, write=False):
        result.extend((site, tuple(invocation.split()), write, args) for args in operands)

    magic = ('sub/', './sub/', ':(literal)sub/', ':(glob)sub/', ':(icase)SUB/', ':!sub/')
    for cmd in ('log --oneline', 'rev-list HEAD', 'reflog show', 'ls-files -m'):
        group('nested', cmd, [('--', p) for p in magic])
    group('nested', 'ls-tree HEAD', [(p,) for p in ('sub/', './sub/', ':(literal)sub/', 's*b/', 'sub/f')])
    group('nested', 'archive --format=tar HEAD', [(p,) for p in magic])
    group('nested', 'check-ignore -v', [(p,) for p in ('sub/', './sub/', 'sub/f')])
    group('nested', 'commit --dry-run', [(p,) for p in ('sub/', './sub/', ':(glob)sub/')])
    group('dirty-nested', 'commit --dry-run', [('sub/',)])
    group('staged-nested', 'update-index --again', [(p,) for p in ('sub', 'sub/', ':(glob)sub/', ':!sub/')], True)
    group('gone', 'stash push -qm operand', [(), ('--', 'sub/'), ('--', ':!sub/'), ('--', 'path')], True)
    group('main', 'reflog', [('path',), ('HEAD', 'path'), ('same',), ('--', '-odd'), (':!*.md',),
                             ('--end-of-options', 'HEAD'), ('path', 'missing')])
    group('main', 'reflog exists', [('--', '-odd'), ('HEAD', 'missing'), ('old..HEAD',)])
    group('unborn', 'reflog', [(), ('path',)])
    group('linked', 'reflog show', [('path',), ('HEAD', '--', 'path')])
    group('bare', 'reflog show', [('HEAD',), ('missing',)])
    group('subdir', 'shortlog -s HEAD', [(':path',), ('../path',), ('--end-of-options', ':!*.md')])
    group('subdir', 'diff HEAD', [('../path',), (':!*.md',)])
    group('subdir', 'diff', [(':../path',)])
    group('main', 'diff HEAD', [('../absent',), ('--', '-odd'), ('--end-of-options', 'same')])
    group('main', 'fast-export', [('HEAD', 'path'), ('same',), ('--', 'HEAD', '--', 'path')])
    group('main', 'backfill --min-batch-size=1', [('HEAD', 'path'), ('same',), ('--', '-odd')])
    group('unborn', 'backfill --min-batch-size=1', [(), (':path',)])
    group('main', 'show-ref --exists', [(':path',), ('../path',), ('HEAD',)])
    group('main', 'notes remove', [('missing',), ('HEAD', 'missing')], True)
    group('main', 'cherry old', [('missing',), ('--end-of-options', 'HEAD')])
    group('main', 'fsck --no-reflogs', [('missing',)])
    group('main', 'show-branch --list', [('s*',), ('missing',), ('HEAD:path',)])
    group('main', 'last-modified', [('same',), ('path',)])
    group('subdir', 'rev-parse', [('',)])
    group('unborn', 'diff-tree HEAD', [('path\\*', 'HEAD')])
    group('unborn', 'shortlog -s', [('^HEAD',)])
    group('main', 'format-patch --stdout --root --no-signature', [('path',)])
    random.Random(seed_value).shuffle(result)
    return result


def compare(item, worker, fixture, binaries, originals, invoke=None):
    site, cmd, write, operands = item
    template = fixture / ('pair' if site in ('main', 'subdir', 'linked') else site)
    ran = []
    before = originals[template.name]
    for arm, exe in enumerate(binaries):
        root = worker / f'{template.name}-{arm}'
        if not root.exists():
            shutil.copytree(template, root)
        where = root / ('linked' if site == 'linked' else 'normal') if template.name == 'pair' else root
        if site == 'subdir':
            where /= 'd'
        p = run(exe, where, (*cmd, *operands)) if invoke is None else invoke(exe, root, where, (*cmd, *operands))
        after = receipt(root)
        state = {}
        if before != after:
            changed = {k for k in before.keys() | after.keys() if before.get(k) != after.get(k)}
            for name in sorted(changed):
                val = after.get(name)
                if Path(name).name == 'index' and isinstance(val, bytes):
                    index = root / name
                    index_env = dict(ENV, GIT_INDEX_FILE=str(index))
                    observer = index.parent.parent if index.parent.name == '.git' else where.parent if site == 'subdir' else where
                    rows = subprocess.run([binaries[0], 'ls-files', '--full-name', '-svz'], cwd=observer,
                                          env=index_env, capture_output=True, timeout=10)
                    if rows.returncode:
                        val = ('unreadable-index', rows.returncode)
                    else:
                        val = rows.stdout
                        if name in before:
                            # Ignore metadata-only refreshes, using the untouched seed index.
                            baseline = dict(index_env, GIT_INDEX_FILE=str(template / name))
                            old = subprocess.run([binaries[0], 'ls-files', '--full-name', '-svz'], cwd=observer,
                                                 env=baseline, capture_output=True, timeout=10)
                            if old.returncode == 0 and old.stdout == val:
                                continue
                state[name] = repr(val)
        if write or before != after:
            shutil.rmtree(root)
        ran.append((p, error_class(p), state))
    a, ac, sa = ran[0]
    results = []
    for b, bc, sb in ran[1:]:
        kind = [k for k, x, y in zip(('exit', 'stdout', 'class', 'state'),
                                    (a.returncode, a.stdout, ac, sa), (b.returncode, b.stdout, bc, sb)) if x != y]
        if kind:
            render = lambda raw: raw[:220].decode(errors='backslashreplace')
            results.append(dict(site=site, command=cmd, operands=operands, kind=kind, code=[a.returncode, b.returncode],
                                error=[ac, bc], stderr=[render(a.stderr), render(b.stderr)],
                                stdout=[render(a.stdout), render(b.stdout)], state=[sorted(sa), sorted(sb)],
                                refused=b'not supported by fori' in b.stderr))
        else:
            results.append(None)
    return results


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--upstream', type=lambda s: Path(s).resolve(), required=True)
    p.add_argument('--fori', type=lambda s: Path(s).resolve(), required=True)
    p.add_argument('--seed', type=int, default=90411)
    p.add_argument('--jobs', type=int, choices=range(1, 6), default=3)
    p.add_argument('--quick', action='store_true')
    p.add_argument('--command', default='')
    p.add_argument('--site', choices=SITES)
    p.add_argument('--recheck', type=Path, help='rerun the case tuples from a prior JSONL result')
    p.add_argument('--baseline', type=lambda s: Path(s).resolve())
    p.add_argument('--baseline-json', type=Path)
    p.add_argument('--json', type=Path)
    p.add_argument('--self-check', action='store_true', help='also require equality in the selected cases')
    a = p.parse_args()
    if bool(a.baseline) != bool(a.baseline_json):
        p.error('--baseline and --baseline-json must be supplied together')
    selection = None
    if a.recheck:
        with a.recheck.open() as stream:
            selection = {(row['site'], tuple(row['command']), tuple(row['operands']))
                         for row in map(json.loads, stream)}
    all_cases = [c for c in cases(a.seed, a.quick) if ' '.join(c[1]).startswith(a.command)
                 and c[0] == (a.site or c[0]) and (selection is None or (c[0], c[1], c[3]) in selection)]
    assert all_cases and (a.quick or a.command or a.site or a.recheck or len(set(all_cases)) >= 20000)
    return sweep(a, all_cases)


def sweep(a, all_cases, *, prepare=seed, invoke=None):
    assert not a.quick or len(all_cases) <= 100
    # Each worker owns its copies. Process bounded batches in stable order.
    with tempfile.TemporaryDirectory(prefix='fori-operands-') as d, ThreadPoolExecutor(a.jobs) as pool:
        root = Path(d).resolve()
        fixture = root / 'seed'; fixture.mkdir(); prepare(a.upstream, fixture)
        originals = {p.name: receipt(p) for p in fixture.iterdir()}
        workers = [root / f'worker-{i}' for i in range(a.jobs)]
        for w in workers:
            w.mkdir()
        bins = (a.upstream, a.fori)
        outputs = [a.json or Path(os.devnull)]
        if getattr(a, 'baseline', None):
            bins += (a.baseline,)
            outputs.append(a.baseline_json)
        n, bad = 0, [0] * len(outputs)
        def summary():
            suffix = f', baseline {bad[1]}' if len(bad) > 1 else ''
            print(f'{n} cases, {bad[0]} differences{suffix}', flush=True)
        with ExitStack() as stack:
            files = [stack.enter_context(path.open('w')) for path in outputs]
            for i in range(0, len(all_cases), 96):
                batch = all_cases[i:i + 96]
                def shard(j):
                    return [compare(c, workers[j], fixture, bins, originals, invoke) for c in batch[j::a.jobs]]
                results = list(pool.map(shard, range(a.jobs)))
                for j in range(len(batch)):
                    for arm, row in enumerate(results[j % a.jobs][j // a.jobs]):
                        if row is not None:
                            bad[arm] += 1
                            print(json.dumps(row), file=files[arm])
                            if a.quick and arm == 0:
                                print(json.dumps(row))
                n += len(batch)
                for f in files:
                    f.flush()
                if n % 960 == 0:
                    summary()
    summary()
    return int((a.self_check or a.quick) and bad[0] > 0)


if __name__ == '__main__':
    raise SystemExit(main())
