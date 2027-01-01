#!/usr/bin/env python3
"""Paired, local-only mutation sequences. Run with --seed N --count N --help."""
import argparse
from collections import Counter
from difflib import unified_diff
from itertools import combinations
import json
import os
from pathlib import Path
import random
import re
import shlex
import shutil
import stat
import sys
import subprocess
import tempfile

from run import KINDS, Repo, binary, difference
from state import index, references
from tables import table


PRIORITY = ('refusal-mutated', 'content', 'index', 'refs', 'reflogs', 'operation', 'fsck', 'exit', 'stdout', 'stderr', 'refusal')
STATE_KEYS = ('content', 'index', 'refs', 'reflogs', 'operation', 'fsck')
FILES = ('a', 'b', 'dir/item', 'new file', 'scratch.log', 'link', '.gitignore', '.gitattributes')
STATE = ('MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG', 'MERGE_LABELS', 'MERGE_RR', 'MERGE_AUTOSTASH',
         'AUTO_MERGE', 'ORIG_HEAD', 'FETCH_HEAD',
         'CHERRY_PICK_HEAD', 'REVERT_HEAD', 'REBASE_HEAD', 'SQUASH_MSG', 'COMMIT_EDITMSG',
         'sequencer', 'rebase-merge', 'rebase-apply', 'BISECT_START', 'info/sparse-checkout', 'config.worktree')
WIDE_STATE = (*STATE, 'shallow', 'rr-cache')
REFUSED = re.compile(rb'(?:not supported by fori|not implemented by fori|fori refuses)', re.I)


def git(*argv, data=''):
    return ('git', argv, data)


def put(path, data):
    return ('put', path, data)


def recipes(rng):
    patch = 'diff --git a/a b/a\n' + ''.join(unified_diff(['base\n'], ['from patch\n'], 'a/a', 'b/a'))
    mail = ('From: Test <test@example.org>\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n'
            'Subject: [PATCH] change a\n\n---\n' + patch)
    swap = [git('reset', '--hard', 'main'), ('swap', 'dir'), git('add', '-A'), git('commit', '-qm', 'swap'),
            ('swap', 'dir'), git('add', '-A'), git('commit', '-qm', 'swap back')]
    stash = [put('a', 'stash\n'), put('new file', 'untracked\n'), git('add', 'a'),
             git('stash', 'push', '-q', *rng.choice([(), ('-u',), ('--all',), ('--keep-index',), ('--staged',),
                                                     ('--', 'a')])),
             git('stash', *rng.choice([('pop', '--index'), ('apply',), ('drop',), ('branch', 'from-stash')]))]
    merge = [git('switch', '-f', 'main'), git('merge', *rng.choice([('--no-edit', 'fast'), ('--no-edit', 'topic'),
             ('--squash', 'topic'), ('-s', 'ours', '--no-edit', 'topic'), ('-Xours', '--no-edit', 'topic')])),
             *rng.choice([[git('merge', '--abort')], [put('a', 'resolved\n'), git('add', 'a'), git('merge', '--continue')]])]
    rebase = [git('switch', '-f', 'topic'), *rng.choice([[], [put('b', 'dirty\n')]]),
              git('rebase', *rng.choice([('main',), ('--onto', 'fast', 'root'), ('--autostash', 'main'), ('-i', 'root')])),
              *rng.choice([[git('rebase', '--abort')], [git('rebase', '--skip')],
                           [put('a', 'rebased\n'), git('add', 'a'), git('rebase', '--continue')]])]
    return [swap, stash, merge, rebase,
            [git('switch', '-f', 'main'), git('cherry-pick', 'topic'), git('cherry-pick', '--abort'),
             git('revert', '--no-edit', 'HEAD'), git('revert', '--continue')],
            [git('branch', 'scratch'), git('worktree', 'add', '-q', '../linked', 'scratch'),
             git('-C', '../linked', 'commit', '--allow-empty', '-qm', 'linked'), git('worktree', 'remove', '../linked')],
            [git('fetch', '-q', 'origin'), git('pull', '-q', '--ff-only', 'origin', 'main'),
             git('push', '-q', 'origin', 'HEAD:refs/heads/received')],
            [git('switch', '-f', '--detach', 'root'), git('apply', data=patch), git('restore', 'a'),
             git('am', '-q', data=mail), git('am', '--abort')],
            [git('sparse-checkout', 'set', '--cone', 'dir'), git('sparse-checkout', 'reapply'),
             git('sparse-checkout', 'disable')],
            [git('tag', '-a', '-m', 'note target', 'release'), git('notes', 'add', '-m', 'note', 'HEAD'),
             git('repack', '-adq'), git('gc', '--quiet')],
            [put('a', 'reenumerate\n'), git('add', 'a'), git('commit', '-qm', 'change'),
             git('reset', rng.choice(('--soft', '--mixed', '--hard', '--merge', '--keep')), 'HEAD^')]]


def random_step(rng, i):
    p, q = rng.sample(FILES, 2)
    rev = rng.choice(('main', 'topic', 'fast', 'root', 'HEAD^'))
    return rng.choice([
        put(p, f'edit {i}\n'), ('remove', p), ('rename', p, q), ('chmod', p), ('symlink', p, 'a'),
        put('.gitignore', rng.choice(('*.log\n', '/dir\n', 'a\n!a\n'))),
        put('.gitattributes', rng.choice(('a text eol=lf\n', 'a -diff\n', '* -text\n'))),
        git('add', *rng.choice([('-A',), ('-u',), ('-N', '--', p), ('--', p)])),
        git('rm', *rng.choice([('-f',), ('--cached',), ('-f', '--cached')]), '--', p), git('mv', '--', p, q),
        git('commit', '-qm', f'edit {i}', *rng.choice([(), ('-a',), ('--amend', '--no-edit'), ('--', p)])),
        git('switch', *rng.choice([('-f', 'main'), ('-m', 'topic'), ('--detach', rev), ('-c', 'extra')])),
        git('checkout', *rng.choice([('-f', 'topic'), ('-m', 'main'), ('--detach', rev), (rev, '--', p), ('--', p)])),
        git('restore', *rng.choice([(), ('--staged',), ('--source', rev, '--staged', '--worktree')]), '--', p),
        git('reset', rev, '--', p), git('clean', rng.choice(('-f', '-fd', '-fdx', '-fX'))),
        git('branch', '-f', 'scratch', rev), git('tag', 'marker', rev),
    ])


def wide_recipes():
    return [
        [git('submodule', 'add', '-q', '../remote.git', 'sub'), git('commit', '-qam', 'submodule'),
         git('submodule', 'update', '--init', '--recursive'), git('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child'),
         git('add', 'sub'), git('commit', '-qm', 'child tip')],
        [git('worktree', 'add', '-qb', 'linked-one', '../linked'), git('worktree', 'add', '-qb', 'linked-two', '../linked2'),
         ('at', 'linked', put('a', 'one\n')), git('-C', '../linked', 'commit', '-qam', 'one'),
         ('at', 'linked2', put('b', 'two\n')), git('-C', '../linked2', 'commit', '-qam', 'two'),
         git('-C', '../linked', 'merge', '--no-edit', 'linked-two'), git('-C', '../linked2', 'reset', '--hard', 'linked-one')],
        [git('config', 'filter.casing.clean', 'tr A-Z a-z'), git('config', 'filter.casing.smudge', 'tr a-z A-Z'),
         put('.gitattributes', 'a filter=casing\n'), put('a', 'Clean Me\n'), git('add', '.gitattributes', 'a'),
         git('commit', '-qm', 'filtered'), ('remove', 'a'), git('restore', 'a')],
        [git('config', 'filter.casing.process', '{FILTER}'), git('config', 'filter.casing.required', 'true'),
         put('.gitattributes', 'a filter=casing\nb filter=casing\n'), put('a', 'Clean\n'), put('b', 'Also\n'),
         git('add', '-A'), git('commit', '-qm', 'process'), ('remove', 'a'), ('remove', 'b'), git('restore', 'a', 'b')],
        [git('config', 'core.autocrlf', 'true'), put('a', 'first\r\nnext\r\n'), git('add', 'a'),
         git('commit', '-qm', 'lines'), ('remove', 'a'), git('restore', 'a')],
        [git('switch', '-qc', 'rename-one', 'root'), git('mv', 'b', 'b-one'), git('commit', '-qm', 'rename one'),
         git('switch', '-qc', 'rename-two', 'root'), git('mv', 'b', 'b-two'), git('commit', '-qm', 'rename two'),
         git('merge', '--no-edit', 'rename-one'), git('merge', '--abort')],
        [git('switch', '-qc', 'deleted', 'root'), git('rm', 'a'), git('commit', '-qm', 'delete'),
         git('merge', '--no-edit', 'topic'), git('rm', '-f', 'a'), git('merge', '--continue')],
        [git('switch', '-q', 'topic'), git('branch', 'also-rebase'),
         git('rebase', '--update-refs', '--exec', 'git rev-parse --verify HEAD', '--onto', 'fast', 'root'),
         git('rebase', '--skip')],
        [git('config', 'core.hooksPath', '{HOOKS}'), put('b', 'rejected\n'), git('add', 'b'),
         git('commit', '-qm', 'rejected'), git('commit', '--no-verify', '-qm', 'accepted')],
        [git('config', 'rerere.enabled', 'true'), git('branch', 'rerere-base'), git('merge', '--no-edit', 'topic'),
         put('a', 'resolution\n'), git('add', 'a'), git('commit', '-qm', 'resolved'),
         git('reset', '--hard', 'rerere-base'), git('merge', '--no-edit', 'topic'), git('rerere', 'status')],
        [git('clone', '-q', '--depth=1', '{REMOTE}', '../shallow'), git('-C', '../shallow', 'fetch', '-q', '--unshallow'),
         git('-C', '../shallow', 'commit', '--allow-empty', '-qm', 'unshallowed')],
        [git('--git-dir=../remote.git', 'config', 'uploadpack.allowFilter', 'true'),
         git('clone', '-q', '--filter=blob:none', '--no-checkout', '{REMOTE}', '../partial'),
         git('-C', '../partial', 'cat-file', '-p', 'HEAD:a'), git('-C', '../partial', 'checkout', '-q', 'main')],
    ]


def generate(seed, wide=False):
    rng = random.Random(seed)
    length = rng.randint(15, 40)
    blocks = recipes(rng)
    # Always try a stateful family while the starting refs are still available.
    primary = wide_recipes() if wide else blocks
    plan = primary.pop(seed % len(primary))
    if wide:
        blocks.extend(primary)
    while len(plan) < length:
        if rng.random() < .26 and blocks:
            block = blocks.pop(rng.randrange(len(blocks)))
            if len(plan) + len(block) <= length:
                plan.extend(block)
                continue
        plan.append(random_step(rng, len(plan)))
    return plan


def env_for(base, oracle):
    env = {key: os.environ[key] for key in ('PATH', 'TMPDIR', 'SYSTEMROOT') if key in os.environ}
    env.update(HOME=str(base), XDG_CONFIG_HOME=str(base/'xdg'), LC_ALL='C', TZ='UTC',
               PATH=str(Path(oracle).parent)+os.pathsep+env.get('PATH', os.defpath),
               GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_NOSYSTEM='1', GIT_TEMPLATE_DIR=str(base/'template'),
               GIT_ALLOW_PROTOCOL='file', GIT_TERMINAL_PROMPT='0', GIT_ASKPASS='/bin/false',
               GIT_EDITOR=':', GIT_PAGER='cat', GIT_SEQUENCE_EDITOR=str(base/'todo'),
               GIT_CONFIG_COUNT='5', GIT_CONFIG_KEY_0='maintenance.auto', GIT_CONFIG_VALUE_0='false',
               GIT_CONFIG_KEY_1='gc.auto', GIT_CONFIG_VALUE_1='0',
               GIT_CONFIG_KEY_2='gc.autoDetach', GIT_CONFIG_VALUE_2='false',
               GIT_CONFIG_KEY_3='maintenance.autoDetach', GIT_CONFIG_VALUE_3='false',
               GIT_CONFIG_KEY_4='commit.gpgSign', GIT_CONFIG_VALUE_4='false')
    for role in ('AUTHOR', 'COMMITTER'):
        env.update({f'GIT_{role}_{k}': v for k, v in
                    dict(NAME='Test', EMAIL='test@example.org', DATE='1700000000 +0000').items()})
    return env


def fixture(base, oracle, kind, wide=False):
    repo = Repo.__new__(Repo)
    repo.base, repo.git = base, oracle
    repo.root = repo.cwd = base/'repo'
    repo.algo, backend = kind.split('-')
    repo.root.mkdir(parents=True)
    (base/'template').mkdir()
    editor = base/'todo'
    editor.write_text('#!/bin/sh\nsed "1s/^pick /reword /" "$1" > "$1.tmp" && mv "$1.tmp" "$1"\n')
    editor.chmod(0o700)
    if wide:
        (base/'hooks').mkdir()
        hook = base/'hooks/pre-commit'
        hook.write_text('#!/bin/sh\nprintf "fixture rejects commit\\n" >&2\nexit 1\n')
        hook.chmod(0o700)
        shutil.copyfile(Path(__file__).with_name('sequence_filter.py'), base/'process-filter.py')
    repo.env = env_for(base, oracle)

    def setup(*args):
        result = repo.call(oracle, args)
        if result[0]:
            raise RuntimeError((args, result))

    setup('init', '-qb', 'main', '--object-format='+repo.algo, '--ref-format='+backend)
    repo.write('a', b'base\n')
    repo.write('b', b'other\n')
    repo.write('dir/item', b'leaf\n')
    setup('add', '-A')
    setup('commit', '-qm', 'root')
    setup('tag', 'root')
    setup('branch', 'topic')
    repo.write('a', b'main\n')
    setup('commit', '-qam', 'main')
    setup('switch', '-qc', 'fast')
    repo.write('b', b'fast\n')
    setup('commit', '-qam', 'fast')
    setup('switch', '-q', 'topic')
    repo.write('a', b'topic\n')
    setup('commit', '-qam', 'topic')
    setup('switch', '-q', 'main')
    setup('init', '--bare', '-qb', 'main', '--object-format='+repo.algo, '--ref-format='+backend, '../remote.git')
    setup('remote', 'add', 'origin', '../remote.git')
    setup('push', '-q', 'origin', 'main')
    return repo


def normalize(data, base):
    return data.replace(os.fsencode(base), b'<ROOT>')


def worktree(root):
    result = {}
    if not root.exists():
        return None
    for current, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d != '.git')
        for path in map(Path(current).__truediv__, [*dirs, *(f for f in files if f != '.git')]):
            mode = path.lstat().st_mode
            value = (os.readlink(path) if stat.S_ISLNK(mode) else
                     path.read_bytes() if stat.S_ISREG(mode) else None)
            result[str(path.relative_to(root))] = (mode, value)
    return result


def reflogs(gitdir, base):
    stack = gitdir/'reftable/tables.list'
    if stack.is_file():
        entries = {}
        for name in stack.read_text().splitlines():
            entries.update((key, value) for key, value in table((stack.parent/name).read_bytes()).items()
                           if isinstance(key, tuple) and key[0] == 'log')
        logs = {}
        for (_, refname, _), value in sorted(entries.items()):
            if value is not None:
                logs.setdefault(refname, []).append((*value[:-1], normalize(value[-1], base)))
        return logs
    root = gitdir/'logs'
    return {str(p.relative_to(root)): normalize(p.read_bytes(), base) for p in sorted(root.rglob('*')) if p.is_file()}


def dir_state(gitdir, base, names):
    result = {}
    for name in names:
        p = gitdir/name
        if p.is_file():
            result[name] = normalize(p.read_bytes(), base)
        elif p.is_dir():
            result[name] = {str(q.relative_to(p)): normalize(q.read_bytes(), base)
                            for q in sorted(p.rglob('*')) if q.is_file()}
    return result


def snapshot(repo, wide=False):
    main, linked, remote = repo.root, repo.base/'linked', repo.base/'remote.git'
    gitdir = main/'.git'
    sites = {'main': (main, gitdir), 'remote': (remote, remote)}
    if (linked/'.git').is_file():
        sites['linked'] = linked, gitdir/'worktrees/linked'
    if wide:
        for name in ('linked2', 'shallow', 'partial', 'sub'):
            root = main/'sub' if name == 'sub' else repo.base/name
            dot = root/'.git'
            if dot.is_dir():
                sites[name] = root, dot
            elif dot.is_file():
                raw = dot.read_bytes().strip().removeprefix(b'gitdir: ')
                admin = (root/os.fsdecode(raw)).resolve()
                if admin.is_relative_to(repo.base):
                    sites[name] = root, admin
    indices, refs, logs, states, fsck = {}, {}, {}, {}, {}
    for name, (root, location) in sites.items():
        filename = location/'index'
        if filename.is_file():
            parsed = index(filename.read_bytes(), root, repo.algo)
            indices[name] = (parsed['checksum'], tuple((v['path'], v['mode'], v['oid'], v['stage'],
                                                       v['flags'][0] & 0x8000, v['flags'][1] or 0)
                                                      for k, v in parsed.items() if isinstance(k, int)))
        refs[name] = references(repo.git, root, repo.env)
        logs[name] = reflogs(location, repo.base)
        states[name] = dir_state(location, repo.base, WIDE_STATE if wide else STATE)
        # Common objects of linked worktrees are checked by the main repository.
        if not name.startswith('linked'):
            code, out, err = repo.call(repo.git, ['-C', str(root), 'fsck', '--full', '--strict', '--no-dangling'])
            fsck[name] = code, sorted(normalize(out, repo.base).splitlines()), sorted(normalize(err, repo.base).splitlines())
    contents = {'main': worktree(main), 'linked': worktree(linked)}
    if wide:
        contents.update({name: worktree(repo.base/name) for name in ('linked2', 'shallow', 'partial')})
    return dict(content=contents, index=indices, refs=refs, reflogs=logs, operation=states, fsck=fsck)


def execute(repo, tool, step, root=None):
    op, *args = step
    if op == 'git':
        argv, data = args
        substitutions = {'{REMOTE}': (repo.base/'remote.git').as_uri(), '{HOOKS}': str(repo.base/'hooks'),
                         '{FILTER}': shlex.join([sys.executable, str(repo.base/'process-filter.py')])}
        code, out, err = repo.call(tool, [substitutions.get(arg, arg) for arg in argv], data.encode())
        return code, normalize(out, repo.base), normalize(err, repo.base)
    if op == 'at':
        linked = repo.base/args[0]
        if (linked/'.git').is_file() and not linked.is_symlink():
            return execute(repo, tool, args[1], linked)
        return None
    root = root or repo.root
    # Never follow a generated symlink, including in intermediate components.
    path = root/args[0]
    if any(p.is_symlink() for p in path.parents if p != root and root in p.parents):
        return None
    try:
        if op == 'put':
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.is_symlink():
                path.write_text(args[1])
        elif op == 'remove':
            path.unlink()
        elif op == 'rename':
            dest = root/args[1]
            if not any(p.is_symlink() for p in dest.parents if p != root and root in p.parents):
                path.rename(dest)
        elif op == 'chmod' and path.is_file() and not path.is_symlink():
            path.chmod(0o644 if path.stat().st_mode & 0o111 else 0o755)
        elif op == 'symlink' and args[0] != args[1]:
            path.symlink_to(args[1])
        elif op == 'swap':
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path)
                path.write_text('file instead of directory\n')
            elif path.exists() or path.is_symlink():
                path.unlink()
                path.mkdir()
                (path/'item').write_text('directory instead of file\n')
    except (FileNotFoundError, NotADirectoryError, IsADirectoryError, FileExistsError):
        pass
    return None


def compare(left, right, outputs):
    result = {key: difference(left[key], right[key], key) for key in left if left[key] != right[key]}
    a, b = outputs
    if a is not None:
        if b[0] and REFUSED.search(b[2]):
            result['refusal'] = repr(b[2][:400])
        else:
            for key, x, y in zip(('exit', 'stdout', 'stderr'), a, b):
                if x != y:
                    result[key] = difference(x, y, key)
    return result


def signature(key, detail):
    if key in STATE_KEYS or key == 'refusal-mutated':
        return re.split(r' byte \d+|: | missing$| unexpected$', detail, maxsplit=1)[0]
    snippet = re.sub(r'^(?:stdout|stderr) byte \d+: ', '', detail)
    return re.sub(r'\b[0-9a-f]{7,64}\b', '<oid>', snippet)


def trial(oracle, candidate, kind, plan, *, stop=None, wide=False):
    with tempfile.TemporaryDirectory(prefix='compat-seq-') as directory:
        base = Path(directory).resolve()
        sides = [fixture(base/name, oracle, kind, wide) for name in ('client-a', 'client-b')]
        # Detect a bad fixture separately from a client mismatch.
        before = [snapshot(side, wide) for side in sides]
        if result := compare(*before, (None, None)):
            raise RuntimeError(f'fixtures differ: {result}')
        seen = []
        for i, step in enumerate(plan):
            outputs = [execute(repo, tool, step) for repo, tool in zip(sides, (oracle, candidate))]
            after = [snapshot(side, wide) for side in sides]
            result = compare(*after, outputs)
            if 'refusal' in result and before[1] != after[1]:
                result['refusal-mutated'] = difference(before[1], after[1], 'candidate')
            before = after
            if result:
                seen.append({'step': i, 'differences': result,
                             'exits': [output[0] if output is not None else None for output in outputs]})
                if stop is not None and i == len(plan)-1:
                    key, wanted = stop
                    return key in result and signature(key, result[key]) == wanted
        return seen if stop is None else False


def minimize(plan, reproduces, exact_attempts):
    """Keep the triggering step; reduce its prerequisites and optionally prove minimality."""
    original, trigger = list(plan[:-1]), plan[-1]
    best = original[:]
    granularity = 2
    while best:
        width = (len(best) + granularity - 1)//granularity
        for start in range(0, len(best), width):
            trial_steps = best[:start] + best[start+width:]
            if reproduces(trial_steps+[trigger]):
                best = trial_steps
                granularity = max(2, granularity-1)
                break
        else:
            if width == 1:
                break
            granularity *= 2
    # shortcut: bounded exact search; report 1-minimal rather than shortest when the budget expires.
    for size in range(len(best)):
        for subset in combinations(original, size):
            if exact_attempts == 0:
                return best+[trigger], '1-minimal'
            exact_attempts -= 1
            if reproduces([*subset, trigger]):
                return [*subset, trigger], 'shortest'
    return best+[trigger], 'shortest'


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--upstream', default=os.environ.get('FORI_GIT', 'git'))
    p.add_argument('--fori', default=os.environ.get('FORI', 'fori'))
    p.add_argument('--seed', type=int, default=0)
    p.add_argument('--count', type=int, default=1)
    p.add_argument('--wide', action='store_true', help='also generate filters, linked checkouts, submodules and clones')
    p.add_argument('--kinds', default=','.join(KINDS))
    p.add_argument('--shrink', type=int, help='maximum distinct failures to shrink per backend (default: all)')
    p.add_argument('--exact-attempts', type=int, default=40, help='extra shortest-subsequence probes per shrink')
    p.add_argument('--jsonl', type=Path)
    p.add_argument('--fail-on-difference', action='store_true')
    args = p.parse_args(argv)
    kinds = args.kinds.split(',')
    if any(kind not in KINDS for kind in kinds) or min(args.count, args.shrink or 0, args.exact_attempts) < 0:
        p.error('invalid kind or negative count')
    oracle, candidate = (binary(shutil.which(name) or name) for name in (args.upstream, args.fori))
    mismatches = False
    with args.jsonl.open('w') if args.jsonl else open(os.devnull, 'w') as output:
        for kind in kinds:
            stats, shrunk = Counter(), set()
            for seed in range(args.seed, args.seed+args.count):
                plan = generate(seed, args.wide)
                issues = trial(oracle, candidate, kind, plan, wide=args.wide)
                row = dict(kind=kind, seed=seed, wide=args.wide, plan=plan, differences=issues)
                stats.update(sequences=1, steps=len(plan))
                if issues:
                    mismatches = True
                    labels = {key for issue in issues for key in issue['differences']}
                    stats.update(labels)
                    if args.shrink is None or len(shrunk) < args.shrink:
                        key = next(label for label in PRIORITY if label in labels)
                        issue = next(issue for issue in issues if key in issue['differences'])
                        target = issue['step']
                        match = signature(key, issue['differences'][key])
                        seen = repr(plan[target]), key, match
                        if seen not in shrunk:
                            reduced, proof = minimize(plan[:target+1],
                                                      lambda steps: trial(oracle, candidate, kind, steps, stop=(key, match), wide=args.wide),
                                                      args.exact_attempts)
                            row.update(shrunk=reduced, shrink_kind=key, shrink_proof=proof)
                            shrunk.add(seen)
                print(json.dumps(row), file=output, flush=True)
            print(kind, dict(sorted(stats.items())), flush=True)
    return int(mismatches and args.fail_on_difference)


if __name__ == '__main__':
    raise SystemExit(main())
