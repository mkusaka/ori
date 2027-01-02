"""Sweep disk-call failures over tiny, disposable repositories.

Ordinals are independent for each client and call class. Compare outcomes
by operation, backend, call class and fault, never by syscall ordinal.
Optional cleanup, recovery and discarded edits are reported separately from
corruption; an EINTR or a real short write may be retried successfully.
"""
import argparse
from collections import Counter
import errno
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import io_errors
import overlap
import power_loss

OPS = ('add', 'commit', 'checkout', 'switch', 'merge', 'octopus', 'rebase', 'stash push', 'stash pop', 'restore',
       'fetch', 'gc', 'repack -ad', 'commit-graph', 'multi-pack-index', 'worktree add', 'pack-refs')
CLASSES = ('write', 'close', 'fsync', 'rename', 'link', 'unlink', 'mkdir')
FAILURES = ('ENOSPC', 'EIO', 'EDQUOT', 'EACCES', 'EINTR', 'short')


def run(root, args, env, data=b''):
    return subprocess.run(args, cwd=root, env=env, input=data, capture_output=True, timeout=30)


def git(root, env, *args, data=b''):
    return run(root, [overlap.GIT, '--no-optional-locks', *args], env, data)


def checked(root, env, *args):
    result = git(root, env, *args)
    if result.returncode:
        raise RuntimeError(('fixture', args, result.returncode, result.stderr[-500:]))
    return result.stdout


def seed(root, env, backend, operation, plain=False):
    args = power_loss.fixture(root, env, backend, operation)
    if operation in ('checkout', 'switch'):
        (root/'out').mkdir()
        (root/'out'/'tool').write_bytes(b'old executable\n')
        (root/'out'/'tool').chmod(0o755)
        if not plain:
            (root/'link').symlink_to('base')
            (root/'.gitattributes').write_bytes(b'converted text eol=lf\n')
            (root/'converted').write_bytes(b'old\r\n')
        checked(root, env, 'add', '--all')
        checked(root, env, 'commit', '-qm', 'old checkout')
        checked(root, env, 'switch', '-qc', 'other')
        (root/'base').write_bytes(b'branch contents\n')
        if plain:
            (root/'out'/'tool').write_bytes(b'theirs\n')
        else:
            (root/'converted').write_bytes(b'theirs\n')
            checked(root, env, 'rm', '--', 'out/tool', 'link')
            (root/'incoming').write_bytes(b'new file\n')
            checked(root, env, 'add', '--', 'incoming')
        checked(root, env, 'commit', '-qam', 'other')
        checked(root, env, 'switch', '-q', 'main')
        if not plain:
            (root/'converted').write_bytes(b'old\r\n')
        args = [operation, 'other']
    elif operation == 'octopus':
        for branch, path in (('left', 'base'), ('right', 'other'), ('main', 'local')):
            checked(root, env, 'switch', '-c' if branch != 'main' else '-q', branch)
            (root/path).write_bytes(branch.encode() + b'\n')
            checked(root, env, 'add', '--', path)
            checked(root, env, 'commit', '-qm', branch)
            if branch != 'main':
                checked(root, env, 'switch', '-q', 'main')
        args = ['merge', '--no-edit', 'left', 'right']
    elif operation == 'restore':
        (root/'base').write_bytes(b'uncommitted edit\n')
        args = ['restore', '--worktree', '--', 'base']
    elif operation == 'commit-graph':
        args = ['commit-graph', 'write', '--reachable', '--split']
    elif operation == 'multi-pack-index':
        checked(root, env, 'repack', '-a')
        args = ['multi-pack-index', 'write', '--incremental']
    (root/'protected-edit').write_bytes(b'untouched user bytes\n')
    if operation in ('checkout', 'switch', 'restore'):
        (root/'protected-index').write_bytes(b'untouched staged bytes\n')
        checked(root, env, 'add', '--', 'protected-index')
    return args


def inspect(root, env):
    refs = git(root, env, 'for-each-ref', '--format=%(refname) %(objectname)')
    head = git(root, env, 'rev-parse', '--verify', 'HEAD')
    index = git(root, env, 'ls-files', '--stage', '-z')
    status = git(root, env, 'status', '--porcelain=v1', '-z')
    reflog = git(root, env, 'reflog', 'show', '--format=%H', 'refs/stash')
    entries = {}
    for record in index.stdout.split(b'\0'):
        if record:
            entry, path = record.split(b'\t', 1)
            entries.setdefault(path, []).append(entry)
    files = {}
    for directory, dirs, names in os.walk(root):
        if '.git' in dirs:
            dirs.remove('.git')
        for name in names:
            if name != '.git':
                path = Path(directory)/name
                files[path.relative_to(root).as_posix()] = os.fsencode(os.readlink(path)) if path.is_symlink() else path.read_bytes()
    return (dict(line.split(b' ', 1) for line in refs.stdout.splitlines()), head.stdout.strip(),
            entries, files, set(reflog.stdout.split()), bool(refs.returncode or head.returncode
                                                            or index.returncode or status.returncode))


def live_ids(root, env, state):
    return set(checked(root, env, 'rev-list', '--objects', '--no-object-names', '--all', '--reflog').split()) | {
        entry.split()[1] for group in state[2].values() for entry in group}


def assess(root, env, before, after, live, result, operation):
    old_refs, old_head, old_index, old_files, old_stashes, _ = before
    new_refs, new_head, new_index, new_files, new_stashes, _ = after
    refs, head, index, files, stashes, unreadable = inspect(root, env)
    problems = set()
    checked_objects = git(root, env, 'cat-file', '--batch-check', data=b'\n'.join(sorted(live)) + b'\n')
    if checked_objects.returncode or len(checked_objects.stdout.splitlines()) != len(live):
        problems.add('unreadable objects')
    elif any(row.endswith(b' missing') for row in checked_objects.stdout.splitlines()):
        problems.add('lost live object')
    tips = {oid.decode() for oid in refs.values() if len(oid) in (40, 64)}
    if head:
        tips.add(head.decode())
    if tips:
        reach = git(root, env, 'rev-list', '--objects', '--missing=print', *sorted(tips))
        if reach.returncode or any(row.startswith(b'?') for row in reach.stdout.splitlines()):
            problems.add('broken ref closure')
    if unreadable:
        problems.add('unreadable repository or index')
    if any(refs.get(name) not in (old_refs.get(name), new_refs.get(name)) for name in old_refs.keys() | new_refs.keys()):
        problems.add('lost or unexpected ref')
    if head not in (old_head, new_head) and operation != 'rebase':
        problems.add('unexpected HEAD')
    if operation in ('checkout', 'switch') and result.returncode and index == old_index:
        tool, link = root/'out'/'tool', root/'link'
        if files != old_files or ('link' in old_files and not link.is_symlink()) or not tool.is_file() or not tool.stat().st_mode & 0o100:
            problems.add('checkout did not restore old worktree')
    if operation == 'octopus' and result.returncode and index == old_index and files != old_files:
        problems.add('octopus did not restore old worktree')
    transitional = operation == 'rebase' and any((root/'.git'/p).exists() for p in ('rebase-merge', 'rebase-apply'))
    for path in old_index.keys() | new_index.keys():
        if index.get(path) in (old_index.get(path), new_index.get(path)):
            continue
        name = os.fsdecode(path)
        if operation == 'stash pop' and result.returncode and name in files and path in index:
            # A failed unstage can leave applied bytes staged. Verify those
            # bytes and the unrelated pre-existing staged entry separately.
            oid = git(root, env, 'hash-object', '--stdin', data=files[name]).stdout.strip()
            if path != b'protected-index' and [row.split()[1] for row in index[path]] == [oid]:
                problems.add('applied index not unstaged')
                continue
        if not transitional or path == b'protected-index':
            problems.add('lost or unexpected staged entry')
    for path in old_files.keys() | new_files.keys():
        if files.get(path) not in (old_files.get(path), new_files.get(path)):
            stash = refs.get(b'refs/stash')
            saved = (operation == 'stash push' and stash and path in old_files
                     and git(root, env, 'show', stash.decode()+':'+path).stdout == old_files[path])
            if not saved and (not transitional or path == 'protected-edit'):
                problems.add('lost or damaged worktree file')
        elif result.returncode and path == 'base' and operation == 'restore' and files.get(path) != old_files.get(path):
            problems.add('edit removed on failure')
    if not old_stashes.intersection(new_stashes) <= stashes:
        problems.add('lost earlier stash')
    if operation == 'stash push' and files.get('base') != old_files.get('base') and not new_stashes - old_stashes <= stashes:
        problems.add('reset without saved stash')
    if operation == 'stash pop' and old_stashes - new_stashes - stashes and files.get('base') != new_files.get('base'):
        problems.add('dropped stash without restored edit')
    dot = root/'.git'
    if operation == 'worktree add' and (dot/'worktrees'/'linked'/'locked').exists():
        problems.add('left initializing marker')
    for p in dot.rglob('*'):
        if p.name.endswith('.lock') or p.name == 'gc.pid':
            if p.relative_to(dot).parts[0].startswith('.fori-retired-'):
                problems.add('retired residue')
            else:
                problems.add('left lock')
    if not result.returncode and (refs, head, index, files) != after[:4]:
        problems.add('incomplete reported success')
    return problems


def calls(trace, base, root, exe, args, env, failure=None, probe=None):
    log, hit = base/'io.log', base/'hit'
    log.write_bytes(b'')
    injected = dict(env, **trace, OV_IO_LOG=str(log), OV_IO_DISK='1', OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    if probe:
        injected.update(OV_IO_OP=probe, OV_IO_NTH='0')
    if failure:
        op, n, error = failure
        if hit.is_dir():
            hit.rmdir()
        injected.update(OV_IO_OP=op, OV_IO_NTH=str(n), OV_IO_HIT=str(hit),
                        OV_IO_ERR=str(getattr(errno, error, errno.EIO)))
        if error == 'short':
            injected['OV_IO_SHORT'] = '1'
    result = run(root, [exe, '-c', 'core.fsync=all', *args], injected)
    events = list(io_errors.records(log, root))
    return result, events, hit.is_dir()


def sweep(base, tracer, exe, backend, operation, env, modes, classes, limit, offset, detail=None, recover=False, plain=False):
    base.mkdir()
    original, root = base/'seed', base/'repo'
    args = seed(original, env, backend, operation, plain)
    before = inspect(original, env)
    live = live_ids(original, env, before)

    def copy():
        if root.exists():
            shutil.rmtree(root)
        shutil.copytree(original, root, symlinks=True)
        if operation in ('checkout', 'switch'):
            # Copying changes the inode/ctime. Refresh the clone to exercise
            # stat-proven removal in addition to the inode-backup tests.
            checked(root, env, 'update-index', '--really-refresh')

    copy()
    clean = run(root, [exe, '-c', 'core.fsync=all', *args], env)
    if clean.returncode:
        raise RuntimeError(('clean operation', operation, clean.returncode, clean.stderr[-500:]))
    after = inspect(root, env)
    assert not before[-1] and not after[-1]
    sites, ordinals = [], {}
    for op in classes:
        copy()
        # Logging unrelated calls can change an index refresh's timing. Plan
        # ordinals with the same class filter as the failing run.
        control, events, _ = calls(tracer, base, root, exe, args, env, probe=op)
        if control.returncode or inspect(root, env) != after:
            raise RuntimeError(('traced control differs', operation, op, control.returncode, control.stderr[-200:]))
        if plain and any('.fori-stage-' in os.fsdecode(path) for _, path in events):
            raise RuntimeError(('plain checkout used an inode backup', operation, op))
        ordinals[op] = len(events)
        for n, (tag, path) in enumerate(events, 1):
            assert tag.partition(':')[0] == op
            for mode in modes:
                size = tag.partition(':')[2]
                if mode != 'short' or (op == 'write' and size.isdecimal() and int(size) > 1):
                    sites.append((op, n, mode, path))
    if not any(ordinals.values()) and set(classes) == set(CLASSES):
        raise RuntimeError(('missing disk trace', operation))
    outcomes, examples = Counter(), {}
    selected = sites[offset:offset+limit] if limit else sites[offset:]
    tested = 0
    for op, nth, error, path in selected:
        # Index refresh and automatic compaction can change which writes a
        # clean clone performs. Do not deem a missed injection a passed trial.
        for _ in range(5):
            copy()
            result, seen, hit = calls(tracer, base, root, exe, args, env, (op, nth, error))
            if hit:
                break
        if not hit:
            key = op, error, 'site unavailable'
            outcomes[key] += 1
            examples.setdefault(key, (nth, path))
            continue
        actual_op, path = seen[nth-1]
        kind, _, size = actual_op.partition(':')
        assert kind == op and (error != 'short' or int(size) > 1), (op, actual_op, nth)
        tested += 1
        problems = assess(root, env, before, after, live, result, operation)
        if not result.returncode and error not in ('EINTR', 'short'):
            problems.add('reported success')
        retry = None
        recovery = []
        if result.returncode:
            retry = run(root, [exe, '-c', 'core.fsync=all', *args], env)
            recovered = inspect(root, env)
            if retry.returncode:
                problems.add('retry failed')
            elif recovered[:5] != after[:5]:
                problems.add('retry did not reach clean result')
            if before[4].intersection(after[4]) - recovered[4]:
                problems.add('retry lost earlier stash')
            if recovered[3].get('protected-edit') != before[3]['protected-edit']:
                problems.add('retry lost protected edit')
            if retry.returncode and recovered[:5] == after[:5]:
                problems.add('retry found result already applied')
            if recover and retry.returncode and operation in ('merge', 'octopus', 'rebase'):
                command = 'rebase' if operation == 'rebase' else 'merge'
                applied = 'retry found result already applied' in problems
                dot = root/'.git'
                live_journal = ((dot/'MERGE_HEAD').is_file() if command == 'merge' else
                                any((dot/p).is_dir() for p in ('rebase-merge', 'rebase-apply')))
                action = 'quit' if applied and live_journal else 'abort'
                if not applied or action == 'quit':
                    recovery.append(run(root, [exe, command, '--'+action], env))
                    if not recovery[0].returncode:
                        recovery.append(run(root, [exe, '-c', 'core.fsync=all', *args], env))
                        if not recovery[1].returncode and inspect(root, env)[:5] == after[:5]:
                            problems.add(action+' then retry reached clean result')
        if problems and detail:
            detail(op, nth, error, path, problems, result, retry, recovery)
        outcomes[op, error, 'tested'] += 1
        for symptom in sorted(problems):
            key = op, error, symptom
            outcomes[key] += 1
            examples.setdefault(key, (nth, path))
    return outcomes, examples, tested, len(sites), ordinals


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--scratch', type=Path, required=True)
    parser.add_argument('--backend', choices=('files', 'reftable'), required=True)
    parser.add_argument('--client', choices=('both', 'native', 'reference'), default='both')
    parser.add_argument('--errors', nargs='+', choices=FAILURES, default=FAILURES)
    parser.add_argument('--limit', type=int, default=0, help='slice of fault sites; zero runs all remaining sites')
    parser.add_argument('--offset', type=int, default=0)
    parser.add_argument('--call', action='append', choices=CLASSES, help='select call classes (default: all)')
    parser.add_argument('--details', action='store_true', help='emit every anomalous site as a JSON record')
    parser.add_argument('--recover', action='store_true', help='probe merge/rebase abort or quit before another retry')
    parser.add_argument('--plain', action='store_true', help='exercise branch rollback with only same-name replacements')
    parser.add_argument('--reject', action='append', default=[], help='fail if the native client has this outcome')
    parser.add_argument('operation', choices=OPS)
    opts = parser.parse_args()
    if opts.plain and opts.operation not in ('checkout', 'switch'):
        parser.error('--plain needs checkout or switch')
    env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C',
               GIT_TEST_FSYNC='1', GIT_AUTHOR_DATE='1700000000 +0000', GIT_COMMITTER_DATE='1700000000 +0000')
    env['PATH'] = os.pathsep.join((str(overlap.GIT.parent), env.get('PATH', os.defpath)))
    with tempfile.TemporaryDirectory(dir=opts.scratch.resolve()) as d:
        base = Path(d)
        trace = overlap.build_trace(base, durability=True)
        results = {}
        for name, exe in (('reference', overlap.GIT), ('native', overlap.FORI)):
            if opts.client in ('both', name):
                def detail(call, nth, fault, path, problems, result, retry, recovery):
                    def outcome(p):
                        return None if p is None else [p.returncode, os.fsdecode(p.stderr[-1000:])]
                    print('detail', json.dumps(dict(client=name, backend=opts.backend, command=opts.operation,
                                                   call=call, ordinal=nth, fault=fault, path=os.fsdecode(path),
                                                   outcomes=sorted(problems), result=outcome(result), retry=outcome(retry),
                                                   recovery=[outcome(p) for p in recovery])))

                outcomes, examples, tested, total, counts = sweep(base/name, trace, exe, opts.backend,
                                                                   opts.operation, env, opts.errors, opts.call or CLASSES,
                                                                   opts.limit, opts.offset, detail if opts.details else None,
                                                                   opts.recover, opts.plain)
                results[name] = outcomes
                print(name, opts.backend, opts.operation, f'sites {tested}/{total}', dict(sorted(counts.items())), flush=True)
                for key in sorted(examples):
                    print(name, *key, outcomes[key], 'first', *examples[key], flush=True)
        if len(results) == 2:
            for key in sorted(set(results['native']) | set(results['reference'])):
                if key[2] != 'tested' and not all(key in v for v in results.values()):
                    print('class difference', *key, 'reference', results['reference'][key], 'native', results['native'][key])
        if any(key[2] in opts.reject for key in results.get('native', ())):
            raise SystemExit(1)


if __name__ == '__main__':
    main()
