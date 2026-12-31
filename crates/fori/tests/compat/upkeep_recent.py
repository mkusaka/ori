"""Check prune hook admission and protect objects staged during recent-object enumeration."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, check
from upkeep_faults import private_stamp, receipts, verify
from upkeep_prune_report import loose
from upkeep_staging import COMMANDS as TIMED, DATA, finish, stage
from upkeep_worktrees import inventory


COMMANDS = ('prune', 'prune -v --expire=now', 'gc --no-detach --quiet --prune=now',
            '-c gc.pruneExpire=now maintenance run --no-detach --quiet --task=gc')


def admission(r, tool, case):
    marker = r.root / 'calls'
    cmd = 'prune -n'
    code = 0
    runs = 0
    if case == 'packed':
        r.git('repack -adq')
    elif case == 'young':
        cmd += ' --expire=@1000000000'
        for path in (r.dot / 'objects').glob('??/*'):
            os.utime(path, (1700000000, 1700000000))
    elif case == 'never':
        cmd += ' --expire=never HEAD'
    elif case in ('bad', 'absent', 'absent-never'):
        code = 128
        if case == 'absent-never':
            cmd += ' --expire=never'
        cmd += ' HEAD ' + ('bad-tip' if case == 'bad' else '1' * len(r.git('rev-parse HEAD')))
    else:
        check(case == 'due', case)
        code = 128
        runs = 1
    r.git(['config', 'gc.recentObjectsHook', 'echo called >>calls; exit 1'])
    before = inventory(r.dot)
    p = r.run(cmd, exe=tool)
    check(p.returncode == code and not p.stdout and inventory(r.dot) == before, (case, p.returncode, p.stderr))
    check((marker.read_bytes() if marker.exists() else b'') == b'called\n' * runs, case)
    return p.stderr


def blocked(r, cmd, listed, peer):
    calls = r.root / 'calls'
    go = r.root / 'go'
    r.git(['config', '--add', 'gc.recentObjectsHook',
           'echo first >>calls; while test ! -f go; do sleep 0.02; done; echo ' + listed])
    r.git(['config', '--add', 'gc.recentObjectsHook', 'echo second >>calls'])
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=r.env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            deadline = time.monotonic() + 20
            while not calls.exists() or not calls.stat().st_size:
                check(child.poll() is None and time.monotonic() < deadline, ('hook did not start', cmd))
                time.sleep(0.01)
            check(calls.read_bytes() == b'first\n', 'hook order')
            pending = peer()
        finally:
            go.touch()
        out, err = child.communicate(timeout=30)
    check(not child.returncode and not err, (cmd, child.returncode, err))
    check(calls.read_bytes() == b'first\nsecond\n', (cmd, 'replayed hooks'))
    return pending, out


def gate(r, cmd, case):
    victim = r.git('hash-object -w --stdin', b'unrelated').decode()
    old = r.git('hash-object -w --stdin', b'old dependency').decode()
    listed = r.git('hash-object -w --stdin', b'listed').decode()

    def peer():
        if case == 'blob':
            return r.git('hash-object -w --stdin', b'pending').decode()
        if case in ('tree', 'packed-tree'):
            pending = r.git('mktree', f'100644 blob {old}\tpeer\n'.encode()).decode()
            if case == 'packed-tree':
                r.git('pack-objects -q .git/objects/pack/pack', (pending + '\n').encode())
                r.git('prune-packed')
                check(not loose(r, pending).exists(), 'tree is not pack-only')
            return pending
        if case == 'replace':
            path = loose(r, old)
            stamp = path.stat()
            path.rename(r.root / 'prior')
            pending = r.git('hash-object -w --stdin', b'old dependency').decode()
            os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            return pending
        check(case == 'stable', case)
        return listed

    pending, out = blocked(r, cmd, listed, peer)
    removed = [victim] if case in ('tree', 'packed-tree', 'replace') else [victim, old]
    expected = sorted((oid + ' blob').encode() for oid in removed) if '-v' in cmd else []
    check(sorted(out.splitlines()) == expected, (cmd, case, out))
    for oid in removed:
        check(r.run('cat-file -e ' + oid, exe=GIT).returncode == 1, (cmd, case, 'not removed', oid))
    for oid in (pending, listed):
        r.git('cat-file -e ' + oid)
    if case in ('tree', 'packed-tree'):
        check(r.git('cat-file blob ' + pending + ':peer') == b'old dependency', 'broken tree')
    r.git('update-ref refs/tags/published ' + pending)
    names = ('\n'.join([old, listed, pending, victim]) + '\n').encode()
    verify(r, names, receipts(r, GIT, names))
    check(not list(r.dot.rglob('*.lock')), 'leaked lock')
    r.git('fsck --full --strict --no-dangling')


def temporary(r, cmd, case):
    objects = r.dot / 'objects'
    stale = objects / 'tmp_stale'
    stale.write_bytes(b'old')
    os.utime(stale, (100, 100))
    directory, oid = stage(r)
    file = objects / 'tmp_pending'
    listed = r.git('hash-object -w --stdin', b'listed').decode()
    os.utime(loose(r, listed), (100, 100))
    if case == 'new':
        directory.rename(r.base / 'prior')
    else:
        file.write_bytes(b'prior')
        os.utime(file, (100, 100))

    def peer():
        if case == 'replace':
            directory.rename(r.base / 'prior')
            file.rename(r.base / 'prior-file')
        directory.mkdir(exist_ok=True)
        r.env['GIT_OBJECT_DIRECTORY'] = str(directory)
        try:
            check(r.git('hash-object -w --stdin', DATA).decode() == oid, 'peer object')
        finally:
            del r.env['GIT_OBJECT_DIRECTORY']
        # Reusing a fanout need not change the staging root's timestamp.
        if case != 'reuse':
            os.utime(directory, (100, 100))
        file.write_bytes(b'later')
        os.utime(file, (100, 100))
        return inventory(directory), private_stamp(file)

    saved, out = blocked(r, cmd, listed, peer)
    check(not out and not stale.exists(), (cmd, case, 'stable temporary not removed', out))
    check(directory.is_dir() and file.exists() and (inventory(directory), private_stamp(file)) == saved,
          (cmd, case, 'temporary changed'))
    destination = loose(r, oid)
    check(not destination.exists() and r.run('cat-file -e ' + oid, exe=GIT).returncode == 1, 'other copy')
    destination.parent.mkdir(exist_ok=True)
    (directory / oid[:2] / oid[2:]).rename(destination)
    r.git('update-ref refs/tags/published ' + oid)
    check(r.git('cat-file blob refs/tags/published') == DATA, 'peer payload')
    names = (oid + '\n' + listed + '\n').encode()
    verify(r, names, receipts(r, GIT, names))
    finish(r)


def compare(base, kind, native):
    algo, backend = kind.split('-')

    def repo(name):
        return Repo(base / name, FORI, {}, backend == 'reftable', algorithm=algo)

    for case in ('packed', 'young', 'never', 'bad', 'absent', 'absent-never', 'due'):
        left, right = [admission(repo(case + str(i)), tool, case) for i, tool in enumerate((GIT, FORI))]
        check(left == right, (case, left, right))
        print('PASS recent hook admission', case, flush=True)
    if native:
        for i, cmd in enumerate(COMMANDS):
            cases = ['stable', 'blob', 'tree', 'replace']
            if cmd.startswith('prune'):
                cases.append('packed-tree')
            for case in cases:
                gate(repo(case + str(i)), cmd, case)
            print('PASS recent hook staging', cmd, len(cases), 'gates', flush=True)
        for i, cmd in enumerate([*TIMED.values(), *COMMANDS[2:]]):
            for case in ('new', 'replace', 'reuse'):
                temporary(repo(case + '-temp-' + str(i)), cmd, case)
            print('PASS recent hook temporaries', cmd, '3 gates', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
