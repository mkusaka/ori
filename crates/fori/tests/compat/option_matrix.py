#!/usr/bin/env python3
"""Compare option parsing and effects for the 40 most recorded commands."""
import argparse
from collections import defaultdict
from dataclasses import dataclass
import os
from pathlib import Path
import random
import re
import shutil
import subprocess

import operands

# Ranked by sum of calls in usage/round2-replay.jsonl (results-2.md).
# Instrumentation aliases and the unavailable remote-curl replay are excluded.
TOP = '''rev-parse config symbolic-ref merge-base ls-files maintenance add commit init archive
worktree remote diff status reset clean show log tag rev-list for-each-ref cat-file branch
version fetch apply merge show-ref index-pack checkout pack-objects stash read-tree write-tree
clone send-pack push upload-pack merge-tree multi-pack-index'''.split()

# Safe, local operands. Subcommands not listed here can still contribute
# documentation entries; don't schedule maintenance or access a real remote.
DEFAULT = {
    'rev-parse': 'HEAD', 'config': 'user.name', 'symbolic-ref': 'HEAD', 'merge-base': 'HEAD old',
    'maintenance': 'run | --auto', 'add': 'path', 'commit': '-m operand', 'init': 'initialized',
    'archive': 'HEAD', 'worktree': 'list |', 'remote': 'get-url | origin', 'diff': 'HEAD',
    'reset': 'HEAD', 'clean': '-n', 'show': 'HEAD', 'log': 'HEAD', 'tag': 'tagged HEAD',
    'rev-list': 'HEAD', 'cat-file': 'HEAD', 'branch': 'branched HEAD', 'fetch': '{peer} main',
    'apply': 'input.patch', 'merge': 'same', 'show-ref': 'refs/heads/main', 'index-pack': 'input.pack',
    'checkout': 'same', 'pack-objects': '--stdout --revs', 'stash': 'push | -m operand path',
    'read-tree': 'HEAD', 'clone': '{peer} cloned', 'send-pack': '{peer} HEAD:refs/heads/pushed',
    'push': '{peer} HEAD:refs/heads/pushed', 'upload-pack': '.', 'merge-tree': 'HEAD same',
    'multi-pack-index': 'write |',
}
SUBCOMMANDS = {
    'config': ('list', 'get', 'set', 'unset', 'rename-section', 'remove-section'),
    'maintenance': ('run',), 'worktree': ('add', 'list', 'lock', 'move', 'prune', 'remove', 'repair', 'unlock'),
    'remote': ('add', 'get-url', 'set-url', 'set-head', 'set-branches', 'show', 'update', 'prune', 'rename', 'remove'),
    'stash': ('push', 'save', 'list', 'show', 'apply', 'pop', 'drop', 'store', 'branch', 'export', 'import'),
    'multi-pack-index': ('write', 'verify', 'expire', 'repack'),
}
# Options that override or constrain one another, in addition to seeded pairs.
INTERACTIONS = {
    'status': [('--short', '--long'), ('--porcelain', '--branch'), ('--ignored', '--untracked-files')],
    'ls-files': [('--cached', '--others'), ('--exclude-standard', '--others'), ('--stage', '--unmerged')],
    'archive': [('--format', '--output'), ('--list', '--verbose')],
    'diff': [('--name-only', '--name-status'), ('--no-renames', '--find-renames'), ('--stat', '--numstat')],
    'reset': [('--hard', '--soft'), ('--mixed', '--keep')],
    'commit': [('--all', '--only'), ('--amend', '--no-edit'), ('--reuse-message', '--edit')],
    'merge': [('--ff-only', '--no-ff'), ('--squash', '--commit')],
    'clone': [('--bare', '--no-checkout'), ('--depth', '--single-branch'), ('--mirror', '--no-tags')],
    'fetch': [('--tags', '--no-tags'), ('--prune', '--prune-tags')],
    'push': [('--atomic', '--dry-run'), ('--quiet', '--verbose')],
    'merge-tree': [('--write-tree', '--trivial-merge'), ('--quiet', '--messages')],
}
READERS = {'rev-parse', 'merge-base', 'ls-files', 'diff', 'status', 'show', 'log', 'rev-list',
           'for-each-ref', 'cat-file', 'version', 'show-ref', 'upload-pack'}
TAIL = {
    'config get': 'user.name', 'config set': 'user.name operand', 'config unset': 'user.name',
    'config rename-section': 'user identity', 'config remove-section': 'user',
    'worktree add': 'added same', 'worktree lock': '../linked', 'worktree unlock': '../linked',
    'worktree move': '../linked moved', 'worktree remove': '../linked',
    'remote add': 'peer {peer}', 'remote get-url': 'origin', 'remote set-url': 'origin {peer}',
    'remote set-head': 'origin main', 'remote set-branches': 'origin main', 'remote show': 'origin',
    'remote update': 'origin', 'remote prune': 'origin', 'remote rename': 'origin peer', 'remote remove': 'origin',
    'stash push': '-m operand path', 'stash save': 'operand', 'stash branch': 'saved', 'stash store': 'HEAD',
    'stash import': 'HEAD', 'maintenance run': '--auto',
}


@dataclass(frozen=True)
class Option:
    context: tuple
    name: str
    value: str = ''
    optional: bool = False


# Match documented definition terms and the spellings from parse-options -h.
# Strip AsciiDoc inline quoting only; don't pick flags from prose/examples.
FLAG = re.compile(r'(?<![\w-])(--(?:\[no-\])?[a-z][\w-]*|-[A-Za-z0-9?])(?![\w-])')
HELP = re.compile(r'^\s{4}(-\S.*?)(?:\s{2,}|$)')
INCLUDE = re.compile(r'^include::([^\[]+)\[')


def spec(context, text):
    text = text.replace('`', '').replace("'", '')
    for m in FLAG.finditer(text):
        name = m[0].replace('[no-]', '')
        if name == '-?':
            continue
        tail = text[m.end():].lstrip()
        optional = tail.startswith('[')
        tail = tail.lstrip('[=')
        if tail.startswith(('<', '(', '{')):
            value = tail.split(']')[0].split(', ')[0].strip()
        else:
            value = ''
        yield Option(context, name, value, optional)


def manual(docs, name, seen):
    path = (docs / name).resolve()
    if not path.is_relative_to(docs) or not path.is_file() or path in seen:
        return
    seen.add(path)
    for line in path.read_text().splitlines():
        if m := INCLUDE.match(line):
            if '/' not in m[1]:
                yield from manual(docs, m[1], seen)
        elif re.match(r"^\s*[`'_]*--?[^-]", line) and line.endswith('::'):
            yield line[:-2]


def help_text(git, context):
    result = subprocess.run([git, *context, '-h'], capture_output=True, env=operands.ENV,
                            stdin=subprocess.DEVNULL, timeout=8)
    return (result.stdout + result.stderr).decode(errors='replace')


def invocation(command, sub=None):
    if sub:
        return (command, sub), tuple(TAIL.get(f'{command} {sub}', '').split())
    parts = DEFAULT.get(command, '').split('|')
    return ((command, *parts[0].split()), tuple(parts[1].split())) if len(parts) > 1 else ((command,), tuple(parts[0].split()))


def inventory(git, docs):
    found = {}
    for cmd in TOP:
        ctx, _ = invocation(cmd)
        for row in manual(docs, f'git-{cmd}.adoc', set()):
            for item in spec(ctx, row):
                found[item.context, item.name] = item
        for context in dict.fromkeys(((cmd,), ctx, *((cmd, sub) for sub in SUBCOMMANDS.get(cmd, ())))):
            for row in help_text(git, context).splitlines():
                m = HELP.match(row)
                if m:
                    label = m[1]
                    owner = context
                else:
                    usage = re.search(rf'\bgit {cmd} ([a-z][a-z-]*)\b(.*)', row)
                    if not usage or usage[1] not in SUBCOMMANDS.get(cmd, ()):
                        continue
                    owner, label = (cmd, usage[1]), usage[2]
                for item in spec(owner, label):
                    key = item.context, item.name
                    if key not in found or item.value and not found[key].value:
                        found[key] = item
    return sorted(found.values(), key=lambda o: (TOP.index(o.context[0]), o.context, o.name))


def sample(item):
    n, v = item.name, item.value.lower()
    exact = {'--filter': 'blob:none', '--date': 'iso', '--cleanup': 'strip', '--format': 'tar' if item.context[0] == 'archive' else '%h',
             '--config': 'core.abbrev=7', '--no-write-index': 'false', '--version': '2', '--path-format': 'relative',
             '--author': 'Operand <operand@example.test>', '--strategy': 'ort', '--object-format': 'sha1',
             '--ref-format': 'files', '--signature': 'operand', '--show-current-patch': 'diff',
             '--output-indicator-new': '+', '--output-indicator-old': '-', '--output-indicator-context': ' ',
             '--upload-pack': 'false', '--receive-pack': 'false', '--exec': 'false', '--extcmd': 'false',
             '--git-dir': '.git', '--reference': '{peer}', '--reference-if-able': '{peer}', '--onto': 'same'}
    if n in exact:
        return exact[n]
    # Use a documented choice when possible, not a made-up enum value.
    m = re.search(r'\(([-\w]+)(?:\|[-\w]+)+\)', v)
    if m:
        return m[1]
    if any(w in v for w in ('<n>', '<num', 'count', 'length', 'depth', 'size', 'limit', 'width', '<mode>')):
        return '1'
    if any(w in v for w in ('file', 'path', 'dir', 'template', 'output')):
        return 'path' if 'pathspec' in n or 'prefix' in n else 'out'
    if any(w in v for w in ('branch', 'commit', 'revision', '<ref', 'object', 'tree')):
        return 'HEAD' if not any(w in n for w in ('branch', 'orphan')) else 'generated'
    if any(w in v for w in ('date', 'time')):
        return '2023-11-14'
    if any(w in v for w in ('regex', 'pattern', 'glob', 'word')):
        return 'alpha'
    return 'operand'


def words(item, val=None):
    n = item.name
    return (n,) if val is None else (n + '=' + val,) if n.startswith('--') else (n, val)


def vectors(opts, seed):
    rng = random.Random(seed)
    group = defaultdict(list)
    for item in opts:
        group[item.context].append(item)
    for item in opts:
        ctx, name = item.context, item.name
        default, tail = invocation(ctx[0], ctx[1] if len(ctx) > 1 else None)
        if len(ctx) == 1 and len(default) > 1:
            # Top-level options on commands with subcommands precede the verb.
            tail = (*default[1:], *tail)
        valid = words(item, sample(item)) if item.value else (name,)
        no = '--no-' + name[2:] if name.startswith('--') and not name.startswith('--no-') else None
        peers = group[ctx]
        values = [(valid, tail, 'valid'), ((name,), (), 'missing'),
                  (words(item, '@invalid!'), tail, 'invalid'), (words(item, ''), tail, 'empty'),
                  ((*valid, *valid), tail, 'repeat'), ((*valid, *words(item, '@invalid!')), tail, 'later-invalid')]
        if item.value and name.startswith('--'):
            values.append(((name, sample(item)), tail, 'separate-value'))
        if no:
            values.extend([((no,), tail, 'negation'), ((*valid, no), tail, 'negation-last'), ((no, *valid), tail, 'positive-last')])
            other = [o.name for o in peers if o.name.startswith('--') and o.name != name]
            abbr = next((name[:i] for i in range(3, len(name)) if not any(s.startswith(name[:i]) for s in other)), None)
            if abbr:
                values.append((words(Option(ctx, abbr), sample(item) if item.value else None), tail, 'abbreviation'))
        related = {b if name == a else a for a, b in INTERACTIONS.get(ctx[0], ()) if name in (a, b)}
        for peer in dict.fromkeys([rng.choice(peers), *(p for p in peers if p.name in related)]):
            pair = words(peer, sample(peer) if peer.value else None)
            values += [((*valid, *pair), tail, 'pair'), ((*pair, *valid), tail, 'reverse-pair')]
        for args, following, kind in values:
            yield ('main', ctx, ctx[0] not in READERS, (*args, *following)), item.name, kind


def discovery(opts, seed):
    cases = list(vectors(opts, seed))
    # All documented spellings get a base case. Add seeded contexts until
    # there are at least 20,000 distinct invocations, not repeated timings.
    result = dict((case, (option, kind)) for case, option, kind in cases)
    rng = random.Random(seed)
    rng.shuffle(cases)
    for site in ('subdir', 'linked', 'unborn', 'bare'):
        for (_, cmd, write, args), option, kind in cases:
            if len(result) >= 20500:
                return result
            result.setdefault((site, cmd, write, args), (option, kind))
    assert len(result) >= 20000, len(result)
    return result


def quick(seed):
    rows = [
        ('status', ('--porcelain', '-uall')), ('status', ('-uno', '-uall', '--short')),
        ('diff', ('--name-only', '--no-renames', '-z', 'old', 'HEAD')),
        ('diff', ('--no-color', '--color=always', '--name-only')), ('ls-files', ('-z', '--full-name')),
        ('rev-parse', ('--verify', '--quiet', '--end-of-options', 'missing')),
        ('rev-parse', ('--show-prefix', '--is-inside-work-tree')),
        ('reset', ('--quiet', '--hard', 'HEAD')), ('add', ('--dry-run', '-A')),
        ('show-ref', ('--exists', '--end-of-options', 'refs/heads/main')),
        ('symbolic-ref', ('--short', 'HEAD')), ('merge-base', ('--is-ancestor', 'old', 'HEAD')),
        ('checkout', ('--quiet', '--detach', 'old')), ('ls-files', ('--full-n', '-z')),
        ('archive', ('--form=tar', '--list')), ('reset', ('--hard', '--soft', 'HEAD')),
        ('merge-tree', ('--write-tree', 'HEAD', 'same')),
        ('difftool', ('--no-prompt', '--extcmd=true', '--end-of-options', 'HEAD', 'HEAD')),
        ('bisect', ('start', '--', ':(literal)doc.md')), ('request-pull', ('old', '.', 'HEAD')),
    ]
    cases = [(site, (cmd,), True, argv) for site in ('main', 'linked') for cmd, argv in rows]
    cases += [('nested', ('difftool',), False, ('--no-prompt', '--extcmd=cat', '--', 'sub/')),
              ('linked', ('sparse-checkout', 'set'), True, ('*.md',)),
              ('linked', ('sparse-checkout', 'set'), True, ()),
              ('nested', ('submodule', 'status'), False, ('s*/',)),
              ('main', ('update-index', '--add'), True, ('s*/',)),
              ('main', ('diff',), True, ('--output=out', '--output=out', 'HEAD')),
              ('main', ('merge', '--no-edit'), True, ('--end-of-options', 'HEAD')),
              ('bare', ('restore', '--staged'), True, ('path',)),
              ('main', ('apply',), True, ('--ad', 'input.patch')),
              ('main', ('init',), True, ('--b', '--template=', 'initialized')),
              ('main', ('diff-tree',), False, ('HEAD', 'old..HEAD')),
              ('main', ('diff',), False, ('--name-status', '^HEAD', 'old')),
              ('main', ('rev-list',), False, ('--count', '--bisect-all', 'HEAD')),
              ('main', ('checkout',), True, ('--end-of-options', 'path')),
              ('main', ('switch',), True, ('--detach', '--end-of-options', 'HEAD')),
              ('main', ('commit',), True, ('--dry-run', '--short', '--end-of-options', 'path')),
              ('bare', ('update-ref',), True, ('refs/heads/operand', '@{0}')),
              ('unborn', ('reset',), True, ('--no-refresh', '-N', '--', 'path')),
              ('main', ('apply',), True, ('--no-add', 'input.patch')),
              ('main', ('apply',), True, ('--stat', '--no-stat', 'input.patch')),
              ('main', ('diff',), False, ('--check', '--remerge-diff', 'HEAD')),
              ('main', ('log',), False, ('--count', '--objects', '--oneline', 'HEAD')),
              ('main', ('show',), False, ('--word-diff-regex',)),
              ('main', ('apply',), True, ('--intent-to-add', 'input.patch')),
              ('main', ('apply',), True, ('--build-fake-ancestor=', 'input.patch')),
              ('main', ('commit',), True, ('--no-allow-empty', '--allow-empty', '-m', 'operand')),
              ('main', ('remote', 'set-url'), True, ('--push', 'origin', '{peer}')),
              ('main', ('diff',), True, ('--output=out', '--output=patch', 'HEAD')),
              ('main', ('fetch',), True, ('-q', '', '{peer}', 'main')),
              ('main', ('reset',), True, ('--quiet', '@')),
              ('bare', ('bisect', 'start'), True, ('HEAD:./path',)),
              ('main', ('ls-files',), False, ('--exclude-per-directory=custom', '--modified')),
              ('main', ('prune',), False, ('-n', '--end-of-options', 'HEAD')),
              ('main', ('name-rev',), False, ('HEAD', '^HEAD'))]
    random.Random(seed).shuffle(cases)
    return cases


def prepare(git, root):
    operands.seed(git, root)
    # Installed Git and a build-tree executable don't share an install prefix.
    template = root.parent / 'templates'
    (template / 'info').mkdir(parents=True)
    (template / 'description').write_bytes(b'Option matrix repository\n')
    (template / 'info/exclude').write_bytes(b'# Option matrix excludes\n')
    base = root / 'pair/normal'
    peer = root / 'pair/peer.git'
    operands.git(git, base, 'clone', '-q', '--bare', '.', peer)
    operands.git(git, peer, 'remote', 'remove', 'origin')
    operands.git(git, peer, 'config', 'core.ignorecase', 'false')
    operands.git(git, peer, 'config', 'maintenance.auto', 'false')
    operands.git(git, peer, 'repack', '-ad')
    payload = operands.run(git, base, ('pack-objects', '--window=0', '--stdout', '--revs'), data=b'HEAD\n')
    assert payload.returncode == 0, payload.stderr
    for site in ('pair/normal', 'pair/linked', 'unborn', 'bare'):
        where = root / site
        (where / 'input.pack').write_bytes(payload.stdout)
        (where / 'input.patch').write_bytes(b'--- a/path\n+++ b/path\n@@ -1 +1 @@\n-alpha work\n+changed by option test\n')
        for name, value in [('core.ignorecase', 'false'), ('maintenance.autodetach', 'false'), ('gc.autodetach', 'false')]:
            operands.git(git, where, 'config', name, value)
        admin = where if site == 'bare' else root / 'pair/normal/.git' if site.startswith('pair/') else where / '.git'
        (admin / 'objects/maintenance.lock').touch()


def launcher(git):
    def invoke(exe, root, cwd, args):
        peer = root / 'peer.git'
        local = peer if peer.is_dir() else cwd  # only the paired fixture has a second repository
        env = dict(operands.ENV, HOME=str(root), XDG_CONFIG_HOME=str(root), GNUPGHOME=str(root / 'no-keys'),
                   GIT_TEMPLATE_DIR=str(root.parents[1] / 'templates'),
                   GIT_CONFIG_GLOBAL=str(root / 'global.config'), GIT_CONFIG_SYSTEM=str(root / 'system.config'),
                   GIT_SSH_COMMAND='false', GIT_ASKPASS='false', GIT_PAGER='cat', GIT_MAN_VIEWER='false',
                   PATH=str(git.parent) + os.pathsep + os.defpath)
        settings = {'remote.origin.url': str(local), 'gpg.program': 'false', 'gpg.ssh.program': 'false',
                    'gpg.x509.program': 'false', 'core.ignorecase': 'false', 'maintenance.auto': 'false',
                    'maintenance.autodetach': 'false', 'gc.autodetach': 'false', 'gc.auto': '0', 'user.name': 'Operand'}
        env['GIT_CONFIG_COUNT'] = str(len(settings))
        for i, (k, v) in enumerate(settings.items()):
            env[f'GIT_CONFIG_KEY_{i}'] = k
            env[f'GIT_CONFIG_VALUE_{i}'] = v
        args = [arg.replace('{peer}', os.path.relpath(local, cwd)) for arg in args]
        data = b''
        if args[0] == 'pack-objects':
            data = b'HEAD\n'
        elif args[0] == 'index-pack' and '--stdin' in args:
            data = (cwd / 'input.pack').read_bytes() if (cwd / 'input.pack').exists() else b''
        elif args[:2] == ['rev-parse', '--parseopt']:
            data = b'operand [options]\n--\nverbose v\n'
        result = subprocess.run([exe, '--no-pager', *args], cwd=cwd, env=env, input=data,
                                capture_output=True, timeout=12)
        result.stdout = result.stdout.replace(os.fsencode(root), b'<fixture>')
        return result
    return invoke


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--upstream', type=lambda s: Path(s).resolve(), required=True)
    p.add_argument('--fori', type=lambda s: Path(s).resolve(), required=True)
    p.add_argument('--docs', type=lambda s: Path(s).resolve())
    p.add_argument('--baseline', type=lambda s: Path(s).resolve())
    p.add_argument('--baseline-json', type=Path)
    p.add_argument('--seed', type=int, default=104029)
    p.add_argument('--jobs', type=int, choices=range(1, 6), default=3)
    p.add_argument('--command')
    p.add_argument('--json', type=Path)
    p.add_argument('--inventory', type=Path)
    p.add_argument('--quick', action='store_true')
    p.add_argument('--self-check', action='store_true')
    a = p.parse_args()
    if bool(a.baseline) != bool(a.baseline_json):
        p.error('--baseline and --baseline-json must be supplied together')
    if a.quick:
        cases = quick(a.seed)
    else:
        if not a.docs or not a.docs.is_dir():
            p.error('discovery requires --docs pointing to the tested Git source Documentation directory')
        opts = inventory(a.upstream, a.docs)
        cases = discovery(opts, a.seed)
        print(f'{len(opts)} documented/help option spellings; {len(cases)} distinct cases', flush=True)
        if a.inventory:
            with a.inventory.open('w') as out:
                for item in opts:
                    print(' '.join(item.context), item.name, item.value, 'optional' if item.optional else '',
                          sep='\t', file=out)
    if a.command:
        cases = [c for c in cases if ' '.join(c[1]).startswith(a.command)]
    assert cases
    return operands.sweep(a, list(cases), prepare=prepare, invoke=launcher(a.upstream))


if __name__ == '__main__':
    raise SystemExit(main())
