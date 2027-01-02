"""Replay a completed-operation trace on a disposable repository.

File images and directory entries have independent persistence. A rename
within one directory is one namespace effect; a cross-directory rename has
one effect per directory. A completed sync checkpoints that inode's latest
image, or the latest entries of that directory. The starting tree is durable.

This is a writeback model, not a hardware-cache or torn-sector model. Raw
writes record byte ranges; interposed stdio flush/close records image changes
as a group. replay() accepts any subset of pending effects; the integration
trial uses deterministic samples.
"""
import argparse
from dataclasses import dataclass
from pathlib import Path
import os
import random
import shutil
import stat
import subprocess
import tempfile

import overlap


def snapshot(root):
    entries, images = {}, {}
    for path in [root, *root.rglob('*')]:
        st = path.lstat()
        inode = (st.st_dev, st.st_ino)
        content = (os.fsencode(os.readlink(path)) if path.is_symlink() else
                   path.read_bytes() if stat.S_ISREG(st.st_mode) else b'')
        entries[path.relative_to(root)] = inode
        images[inode] = (st.st_mode, content)
    return entries, images


@dataclass(frozen=True)
class Effect:
    # Entries are keyed by parent identity, not parent name; a recreated
    # directory cannot accidentally make an old directory's edits durable.
    directory: tuple | None
    changes: tuple


def timeline(root, initial, trace):
    paths, images = (x.copy() for x in initial)
    for row in trace.read_text().splitlines():
        op, cwd, path, source, dev, ino, mode, data = row.split('\t')
        path = Path(os.path.normpath(Path(cwd) / path))
        path = path.relative_to(root)
        ident, mode = (int(dev), int(ino)), int(mode, 8)
        if op == 'sync':
            yield (), (stat.S_ISDIR(mode), ident)
            continue
        changes = {}

        def entry(name, inode):
            changes.setdefault(paths[name.parent], []).append((name.name, inode))
            if inode is None:
                del paths[name]
            else:
                paths[name] = inode

        if op == 'unlink':
            entry(path, None)
        if op == 'rename':
            source = Path(os.path.normpath(Path(cwd) / source)).relative_to(root)
            assert paths[source] == ident, (source, ident, paths.get(source))
            moved = [(p, p.relative_to(source)) for p in paths if p.is_relative_to(source) and p != source]
            entry(source, None)
            for p, relative in moved:
                paths[path / relative] = paths.pop(p)
        if op != 'unlink' and paths.get(path) != ident:
            entry(path, ident)
        effects = tuple(Effect(d, tuple(c)) for d, c in changes.items())
        if op == 'image' or op.startswith('write:'):
            data = bytes.fromhex(data)
            image = mode, data
            if op == 'image':
                if images.get(ident) != image:
                    effects += (Effect(None, ((ident, mode, data, None),)),)
            else:
                at, size = map(int, op.split(':')[1:])
                assert size > 0 and at + size <= len(data), (path, op, len(data))
                effects += (Effect(None, ((ident, mode, data[at:at+size], at),)),)
            images[ident] = image
        if effects:
            yield effects, None


def replay(initial, events, keep):
    paths, images = initial
    entries = {(paths[path.parent], path.name): inode for path, inode in paths.items() if path != Path('.')}
    images = images.copy()
    covered = {}
    effects = []
    for i, (writes, sync) in enumerate(events):
        if sync is not None:
            covered[sync] = i
        for change in writes:
            effects.append((i, change))
    for i, change in effects:
        directory = change.directory
        if directory is None:
            inode, mode, data, at = change.changes[0]
            if not stat.S_ISREG(mode) or i <= covered.get((False, inode), -1) or keep(i, change):
                if at is not None:
                    prior = images.get(inode, (mode, b''))[1]
                    data = prior[:at].ljust(at, b'\0') + data + prior[at+len(data):]
                images[inode] = mode, data
        elif i <= covered.get((True, directory), -1) or keep(i, change):
            for name, inode in change.changes:
                entries[directory, name] = inode
    children = {}
    for (parent, name), inode in entries.items():
        if inode is not None:
            children.setdefault(parent, []).append((name, inode))
    result = {}

    def visit(path, inode, parents):
        # A retained name whose writeback was lost denotes an empty file.
        mode, data = images.get(inode, (stat.S_IFREG | 0o644, b''))
        result[path] = (mode, data)
        if stat.S_ISDIR(mode) and inode not in parents:
            for name, child in children.get(inode, ()):
                visit(path / name, child, parents | {inode})

    visit(Path('.'), paths[Path('.')], set())
    return result


def materialize(root, state):
    for path, (mode, data) in sorted(state.items()):
        file = root / path
        if stat.S_ISDIR(mode):
            file.mkdir(exist_ok=True)
        elif stat.S_ISLNK(mode):
            file.symlink_to(os.fsdecode(data))
        else:
            file.write_bytes(data)
            file.chmod(stat.S_IMODE(mode))


def command(root, argv, env, check=True, data=b''):
    result = subprocess.run(argv, cwd=root, env=env, input=data, capture_output=True, timeout=30)
    if check and result.returncode:
        raise RuntimeError((argv[1:], result.returncode, result.stderr[-800:]))
    return result


def fixture(root, env, kind, operation):
    root.mkdir()

    def git(*args):
        return command(root, [overlap.GIT, *args], env).stdout

    algorithm = 'sha256' if kind == 'reftable' else 'sha1'
    git('init', '-q', '-b', 'main', f'--ref-format={kind}', f'--object-format={algorithm}')
    git('config', 'user.name', 'Fixture')
    git('config', 'user.email', 'fixture@example.invalid')
    git('config', 'core.ignorecase', 'false')
    git('config', 'gc.auto', '0')
    git('config', 'maintenance.auto', 'false')
    (root/'base').write_text('base\n')
    git('add', 'base')
    git('commit', '-qm', 'base')
    git('branch', 'keep')
    if operation.startswith('stash'):
        if operation == 'stash pop':
            (root/'base').write_text('older stash\n')
            git('stash', 'push', '-q')
        (root/'base').write_text('saved\n')
        git('stash', 'push', '-q')
        if operation == 'stash push':
            (root/'base').write_text('save again\n')
    if operation in ('commit', 'add', 'merge', 'rebase', 'fetch', 'gc', 'repack -ad', 'prune'):
        (root/'new').write_text('new\n')
        if operation != 'add':
            git('add', 'new')
    if operation in ('merge', 'rebase', 'fetch', 'gc', 'repack -ad', 'prune'):
        git('switch', '-qc', 'other')
        git('commit', '-qm', 'other')
        git('switch', '-q', 'main')
        (root/'base').write_text('changed\n')
        git('commit', '-qam', 'main')
    if operation in ('gc', 'repack -ad', 'prune'):
        # Give repack a redundant old pack as well as loose objects.
        git('repack', '-q')
        (root/'base').write_text('after packing\n')
        git('commit', '-qam', 'loose tip')
    if operation == 'fetch':
        remote = root.parent/'remote'
        shutil.copytree(root, remote)
        (remote/'remote').write_text('fetched\n')
        command(remote, [overlap.GIT, 'add', 'remote'], env)
        command(remote, [overlap.GIT, 'commit', '-qm', 'remote'], env)
        return ['-c', 'fetch.unpackLimit=1', 'fetch', str(remote), 'main:refs/remotes/local/main']
    if operation == 'branch -d' and kind == 'files':
        git('pack-refs', '--all')
    if operation == 'midx adoption':
        git('repack', '-a')
    return {
        'commit': ['commit', '-qm', 'commit'], 'merge': ['merge', '--no-edit', 'other'],
        'rebase': ['rebase', 'other'], 'pack-refs': ['pack-refs', '--all'],
        'repack adoption': ['repack', '-ad'],
        'graph adoption': ['commit-graph', 'write', '--reachable', '--split=replace'],
        'midx adoption': ['multi-pack-index', 'write', '--incremental'],
        'branch -d': ['branch', '-d', 'keep'], 'worktree add': ['worktree', 'add', '--relative-paths', 'linked', 'keep'],
    }.get(operation, operation.split()) + (['new'] if operation == 'add' else [])


def query(root, env, *args, data=b''):
    argv = [overlap.GIT, '--no-optional-locks', *args]
    try:
        return command(root, argv, env, check=False, data=data)
    except subprocess.TimeoutExpired:
        return subprocess.CompletedProcess(argv, 124, b'', b'diagnostic timed out')


def git_state(root, env, objects=b''):
    listed = query(root, env, 'show-ref', '--head')
    refs = {name: oid for oid, name in (line.split() for line in listed.stdout.splitlines())}
    head = query(root, env, 'rev-parse', '--verify', 'HEAD^{commit}')
    status = query(root, env, 'status', '--porcelain', '--untracked-files=no')
    fsck_args = ('fsck', '--no-progress', '--no-dangling')
    fsck = query(root, env, *fsck_args)
    broken = fsck.returncode != 0
    if broken and listed.returncode == head.returncode == 0 and refs:
        # Full fsck also walks dangling objects and the index cache-tree.
        # Attribute missing objects to history only if a live tip reaches them.
        tips = sorted({oid.decode('ascii') for oid in refs.values()})
        closure = query(root, env, 'rev-list', '--objects', '--missing=print', *tips)
        broken = closure.returncode != 0 or any(row.startswith(b'?') for row in closure.stdout.splitlines())
    missing = ()
    if objects:
        checked = query(root, env, 'cat-file', '--batch-check', data=objects)
        missing = tuple(row.split()[0] for row in checked.stdout.splitlines() if row.endswith(b' missing'))
        # A corrupt repository can prevent the query altogether. That is a
        # broken-history witness, not evidence that all its objects vanished.
    return refs, head.stdout.strip(), (broken, status.returncode != 0, status.stdout, missing)


def lost_tips(before, live, observed):
    return {name for name, oid in live.items() if before.get(name) != oid and observed.get(name) != oid}


def milestone(before, after, refs, body, returned):
    def value(name):
        oid = refs.get(name)
        if oid == before.get(name):
            return 'before', b''
        if oid == after.get(name):
            return 'after', b''
        return 'intermediate', oid or b''

    return ('return' if returned else 'prefix',
            tuple(sorted((name, value(name)) for name in before.keys() | after.keys() | refs.keys())), body)


def comparable_losses(losses):
    # One implementation may have returned while the other only has private cleanup.
    return losses | {(('prefix', *phase[1:]), kind, role)
                     for phase, kind, role in losses if phase[0] == 'return'}


def arbitrary_masks(events, count):
    rng = random.Random(1729 + len(events))
    positions = [(i, effect) for i, (effects, _) in enumerate(events) for effect in effects]
    for _ in range(count):
        retain = rng.uniform(0.1, 0.9)
        chosen = {pos for pos in positions if rng.random() < retain}
        yield lambda i, effect, chosen=chosen: (i, effect) in chosen


def stash_log(root, env):
    return set(query(root, env, 'reflog', 'show', '--format=%H', 'refs/stash').stdout.split())


def trial(base, tracer, exe, kind, policy, operation, env, cuts, samples, sought=()):
    root = base/'repo'
    args = fixture(root, env, kind, operation)
    before = git_state(root, env)
    stashing = operation.startswith('stash')
    old_stashes = stash_log(root, env) if stashing else set()
    initial = snapshot(root)
    old_objects = query(root, env, 'rev-list', '--objects', '--no-object-names', '--all', '--reflog').stdout
    trace = base/'events'
    trace.touch()
    traced = dict(env, **tracer, OV_POWER=str(trace), OV_POWER_ROOT=str(root))
    if operation.endswith(' adoption'):
        first = ['repack', '-a'] if operation == 'repack adoption' else args.copy()
        if operation == 'midx adoption':
            first.append('--no-write-chain-file')
        command(root, [exe, '-c', 'core.fsync=none', *first], traced)
    command(root, [exe, *(['-c', 'core.fsync=all'] if policy else []), *args], traced)
    events = list(timeline(root, initial, trace))
    after = git_state(root, env)
    retained_stashes = old_stashes & stash_log(root, env) if old_stashes else set()
    new_objects = query(root, env, 'rev-list', '--objects', '--no-object-names', '--all', '--reflog').stdout
    objects = b'\n'.join(sorted(set((old_objects + new_objects).split()))) + b'\n'
    actual_paths, actual_images = snapshot(root)
    expected = {p: actual_images[i] for p, i in actual_paths.items()}
    full = replay(initial, events, lambda *_: True)
    if {p: image[1] for p, image in full.items()} != {p: image[1] for p, image in expected.items()}:
        bad = {p for p in full.keys() | expected.keys() if full.get(p, (0, None))[1] != expected.get(p, (0, None))[1]}
        raise RuntimeError(('incomplete trace', operation, exe.name, sorted(map(str, bad))[:12]))
    assert events, (operation, 'no effects')
    if operation.endswith(' adoption'):
        # Persist all namespace edits but only data covered by a barrier.
        state = replay(initial, events, lambda _, effect: effect.directory is not None)
        if operation == 'repack adoption':
            with tempfile.TemporaryDirectory(dir=base) as image:
                copy = Path(image)
                materialize(copy, state)
                _, _, (broken, _, _, missing) = git_state(copy, env, old_objects)
                if broken or missing:
                    raise RuntimeError((exe.name, 'repack retired durable loose copies without flushing the selected pack'))
        else:
            suffix = '.graph' if operation == 'graph adoption' else '.midx'
            layers = [p for p in expected if p.suffix == suffix]
            if not layers or any(state.get(p, (0, b''))[1] != expected[p][1] for p in layers):
                raise RuntimeError((exe.name, 'adopted layer data was not flushed'))
    losses = set()
    seen = {}
    expected_refs = (set(before[0]) & set(after[0])) - {b'HEAD'}
    cuts = len(events) if cuts < 0 else cuts
    prefixes = sorted({len(events) * i // cuts for i in range(cuts + 1)}) if cuts else ()
    if cuts:
        # Also cut immediately before and after a completed component barrier.
        prefixes = sorted(set(prefixes) | {n + offset for n, (_, sync) in enumerate(events) if sync for offset in (0, 1)})
    target_phases = {phase for phase, _, _ in sought}
    for cut in (reversed(prefixes) if sought else prefixes):
        choices = [lambda *_: True, lambda *_: False,
                   lambda _, e: e.directory is not None, lambda _, e: e.directory is None,
                   lambda _, e: e.directory is None or all(i is None for _, i in e.changes),
                   lambda _, e: e.directory is None or any(i is not None for _, i in e.changes)]
        if any(kind == 'broken history' for _, kind, _ in sought):
            # An unpublished object name alone can account for a dangling ref.
            choices.extend(lambda i, effect, skip=(j, entry): (i, effect) != skip
                           for j, (effects, _) in enumerate(events[:cut]) for entry in effects
                           if entry.directory is not None and any(
                               inode is not None and (len(name) in (38, 62) or name.endswith(('.pack', '.idx')))
                               for name, inode in entry.changes))
        if any(kind == 'unreadable index or worktree' for _, kind, _ in sought):
            # So can the contents of one renamed index; no default barrier covers them.
            choices.extend(lambda i, effect, skip=(j, entry): (i, effect) != skip
                           for j, (effects, _) in enumerate(events[:cut]) for entry in effects
                           if entry.directory is None)
        choices.extend(arbitrary_masks(events[:cut], samples))
        for policy_index, keep in enumerate(choices):
            state = replay(initial, events[:cut], keep)
            # Lockfiles and unlinked drafts are ignored by these read-only
            # queries, so writing another draft chunk need not repeat them.
            signature = frozenset((p, v) for p, v in state.items() if not (
                p.parts and p.parts[0] == '.git' and
                (p.name.endswith('.lock') or p.name.startswith(('tmp_', '.tmp-')))))
            if signature not in seen:
                with tempfile.TemporaryDirectory(dir=base) as image:
                    copy = Path(image)
                    materialize(copy, state)
                    linked = copy/'linked'
                    bad_link = (operation == 'worktree add' and (linked/'.git').is_file() and
                                query(linked, env, 'status', '--porcelain').returncode != 0)
                    log = stash_log(copy, env) if retained_stashes else set()
                    seen[signature] = (*git_state(copy, env, objects), bad_link, log)
            refs, head, (broken, bad_status, _, missing), bad_link, log = seen[signature]
            if policy_index == 0:
                body = state.get(Path('base'), (0, b''))[1] if operation.startswith('stash') else b''
                phase = milestone(before[0], after[0], refs, body, cut == len(events))
                live_refs = refs
                if sought and phase not in target_phases and ('prefix', *phase[1:]) not in target_phases:
                    break
            losses.update((phase, 'published ref value', name) for name in lost_tips(before[0], live_refs, refs))
            if head:
                losses.update((phase, 'ref', name) for name in expected_refs - set(refs))
            losses.update((phase, 'object', oid) for oid in set(old_objects.split()) & set(missing))
            if broken or not head:
                losses.add((phase, 'broken history', b''))
            if bad_status and head and not broken:
                losses.add((phase, 'unreadable index or worktree', b''))
            if bad_link:
                losses.add((phase, 'linked checkout', b''))
            if stashing:
                losses.update((phase, 'older stash', oid) for oid in retained_stashes - log)
                stash = (after if operation.endswith('push') else before)[0].get(b'refs/stash')
                # Losing the new stash is allowed before reset, as is dropping
                # the old stash once its changes have returned to the worktree.
                desired = b'save again\n' if operation.endswith('push') else b'saved\n'
                recovered = state.get(Path('base'), (0, b''))[1] == desired
                if not recovered and (refs.get(b'refs/stash') != stash or stash in missing):
                    losses.add((phase, 'stash and worktree', b''))
            if sought and sought <= comparable_losses(losses):
                return losses, len(events), len(seen)
    return losses, len(events), len(seen)


def self_test():
    a, b = (1, 1), (1, 2)
    d, f = stat.S_IFDIR | 0o755, stat.S_IFREG | 0o644
    initial = {Path('.'): a}, {a: (d, b'')}
    create = Effect(a, (('new', b),))
    write = Effect(None, ((b, f, b'written', 0),))
    events = [((create, write), None), ((), (False, b))]
    lose = lambda *_: False
    assert Path('new') not in replay(initial, events, lose)
    assert replay(initial, events, lambda _, e: e == create)[Path('new')] == (f, b'written')
    dir_sync = ((), (True, a))
    assert replay(initial, [events[0], dir_sync], lose)[Path('new')][1] == b''
    assert replay(initial, [*events, dir_sync], lose)[Path('new')][1] == b'written'
    append = Effect(None, ((b, f, b'!', 7),))
    assert replay(initial, [events[0], ((append,), None)], lambda _, e: e != write)[Path('new')][1] == b'\0'*7 + b'!'
    name = b'refs/heads/main'
    assert lost_tips({name: b'old'}, {name: b'published'}, {name: b'old'}) == {name}
    assert not lost_tips({name: b'old'}, {name: b'published'}, {name: b'published'})
    peer = Effect(a, (('peer', (1, 3)),))
    peer_write = Effect(None, (((1, 3), f, b'peer data', 0),))
    pending = [create, write, peer, peer_write]
    for mask in range(16):
        chosen = {e for n, e in enumerate(pending) if mask & (1 << n)}
        state = replay(initial, [((create, write), None), ((peer, peer_write), None)], lambda _, e: e in chosen)
        expected = {Path('.')}
        for entry, update, path, text in [(create, write, 'new', b'written'), (peer, peer_write, 'peer', b'peer data')]:
            if entry in chosen:
                expected.add(Path(path))
                assert state[Path(path)][1] == (text if update in chosen else b'')
        assert set(state) == expected
    start = {name: b'old'}
    final = {name: b'published'}
    finished = (milestone(start, final, final, b'', True), 'published ref value', name)
    assert (milestone(start, final, final, b'', False), *finished[1:]) in comparable_losses({finished})
    intermediate = milestone(start, final, {name: b'temporary'}, b'', False)
    assert (intermediate, *finished[1:]) not in comparable_losses({finished})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operations', nargs='*', default=[
        'commit', 'add', 'stash push', 'stash pop', 'merge', 'rebase', 'fetch', 'gc',
        'repack -ad', 'repack adoption', 'prune', 'pack-refs', 'branch -d', 'worktree add',
        'graph adoption', 'midx adoption'])
    parser.add_argument('--scratch', type=Path, required=True)
    parser.add_argument('--backend', choices=('files', 'reftable'))
    parser.add_argument('--policy', choices=('default', 'all'))
    parser.add_argument('--cuts', type=int, default=4, help='even cuts plus barriers; -1 for all, 0 to only record')
    parser.add_argument('--samples', type=int, default=3, help='additional arbitrary loss masks per cut')
    options = parser.parse_args()
    self_test()
    env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_TEST_FSYNC='1', GIT_AUTHOR_DATE='1700000000 +0000', GIT_COMMITTER_DATE='1700000000 +0000')
    # Local transport starts the installed upload-pack, not the system version.
    env['PATH'] = os.pathsep.join((str(overlap.GIT.parent), os.environ.get('PATH', os.defpath)))
    failures = 0
    with tempfile.TemporaryDirectory(dir=options.scratch.resolve()) as trace_dir:
        trace = overlap.build_trace(Path(trace_dir), durability=True)
        for kind in (options.backend,) if options.backend else ('files', 'reftable'):
            for policy in (options.policy == 'all',) if options.policy else (False, True):
                for op in options.operations:
                    with tempfile.TemporaryDirectory(dir=trace_dir) as directory:
                        base = Path(directory)
                        try:
                            (base/'reference').mkdir()
                            (base/'native').mkdir()
                            git = trial(base/'reference', trace, overlap.GIT, kind, policy, op, env, options.cuts, options.samples)
                            native = trial(base/'native', trace, overlap.FORI, kind, policy, op, env, options.cuts, options.samples)
                            novel = native[0] - comparable_losses(git[0])
                            if novel:
                                # Search for a reference witness at the same logical
                                # position, not just the same random draw/syscall number.
                                (base/'oracle').mkdir()
                                exact = trial(base/'oracle', trace, overlap.GIT, kind, policy, op, env,
                                              -1, max(options.samples, 24), novel)
                                novel -= comparable_losses(exact[0])
                            failures += bool(novel)
                            print(kind, 'all' if policy else 'default', op, f'events {git[1]}/{native[1]}',
                                  f'images {git[2]}/{native[2]}', f'additional loss {sorted(novel)}', flush=True)
                        except (AssertionError, RuntimeError) as error:
                            failures += 1
                            print(kind, 'all' if policy else 'default', op, 'ERROR', error, flush=True)
    raise SystemExit(bool(failures))


if __name__ == '__main__':
    main()
