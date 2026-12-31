"""Check prune hook admission and protect objects staged during recent-object enumeration."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, check
from upkeep_faults import receipts, verify
from upkeep_prune_report import loose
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


def gate(r, cmd, case):
    victim = r.git('hash-object -w --stdin', b'unrelated').decode()
    old = r.git('hash-object -w --stdin', b'old dependency').decode()
    listed = r.git('hash-object -w --stdin', b'listed').decode()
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
            if case == 'blob':
                pending = r.git('hash-object -w --stdin', b'pending').decode()
            elif case in ('tree', 'packed-tree'):
                pending = r.git('mktree', f'100644 blob {old}\tpeer\n'.encode()).decode()
                if case == 'packed-tree':
                    r.git('pack-objects -q .git/objects/pack/pack', (pending + '\n').encode())
                    r.git('prune-packed')
                    check(not loose(r, pending).exists(), 'tree is not pack-only')
            elif case == 'replace':
                path = loose(r, old)
                stamp = path.stat()
                path.rename(r.root / 'prior')
                pending = r.git('hash-object -w --stdin', b'old dependency').decode()
                os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            else:
                check(case == 'stable', case)
                pending = listed
        finally:
            go.touch()
        out, err = child.communicate(timeout=30)
    check(not child.returncode and not err, (cmd, case, child.returncode, err))
    check(calls.read_bytes() == b'first\nsecond\n', (cmd, case, 'replayed hooks'))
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


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args.kind, args.native)
