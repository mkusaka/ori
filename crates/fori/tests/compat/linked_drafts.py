"""Additional paired rollback controls. Never retry a disputed publication."""
import os
import stat
from pathlib import Path
from tempfile import TemporaryDirectory

from io_errors import linked_prefix, physical_tree, sites
from overlap import FORI, GIT, Repo, check


def trial(seed, trace, target, slot, change):
    with TemporaryDirectory() as tmp, TemporaryDirectory() as gates:
        gate = Path(gates).resolve()
        log = gate / 'trace'
        log.touch()
        r = Repo(Path(tmp).resolve(), FORI, dict(trace, OV_IO_LOG=str(log)), True, seed=seed)
        r.git('worktree add -q -b linked ../linked main')
        first, second = Path('.git/worktrees/linked/reftable'), Path('.git/reftable')
        if target != 'HEAD':
            first, second = second, first
        live = first / 'tables.list'
        locks = [d / 'tables.list.lock' for d in (first, second)]
        before = physical_tree(r.base)
        expected = before.copy()
        command = f'-C ../linked update-ref -m inspected {target} {r.a}'
        detail = (target, slot, change)
        if FORI == GIT:
            r.run(command, exe=FORI).check_returncode()
            check(r.oid('linked') == r.a, detail)
            for prefix in ('', '-C ../linked '):
                r.git(prefix + 'fsck --strict --full')
            return

        def edit():
            left, right = linked_prefix(r, before, first, second, 'first')
            path = (left, right, r.root / locks[0], r.root / locks[1])[slot]
            stamp = path.stat()
            data = path.read_bytes()
            if change == 'replace':
                peer = gate / 'replacement'
                peer.write_bytes(data)
                peer.chmod(stamp.st_mode)
                os.utime(peer, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
                peer.replace(path)
                check(path.stat().st_ino != stamp.st_ino, detail)
                # Foreign ownership blocks both commit and rollback. Loss of the
                # second lock also prevents removing its unpublished member.
                current = physical_tree(r.base)
                retained = [r.root / live, r.root / first / 'tables.list.prev', left, path]
                if slot == 3:
                    retained.append(right)
                for name in retained:
                    key = name.relative_to(r.base)
                    expected[key] = current[key]
            else:
                damaged = data[:6] if change == 'truncate' else bytes([data[0] ^ 1]) + data[1:]
                path.write_bytes(damaged)
                os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns - 5_000_000_000))
                check(path.stat().st_ino == stamp.st_ino and path.stat().st_mtime_ns != stamp.st_mtime_ns, detail)
                if slot < 2:
                    # Retain the changed member for inspection, but never list it.
                    key = path.relative_to(r.base)
                    expected[key] = stamp.st_dev, stamp.st_ino, stamp.st_mode, stamp.st_nlink, damaged

        codes = r.overlap(command, f'after-rename /{live}', '--version', pause_candidate=True, receipt=edit,
                          held=[path.relative_to('.git') for path in locks], gate_dir=gate, success=(False, True))
        moves = [event for event in sites(log, r.root) if event[0] == 'rename']
        wanted = [('rename', 1, str(live))]
        if change == 'replace':
            check(b'linked update may be split; do not retry' in r.gated_stderr, detail)
        else:
            wanted.append(('rename', 2, str(live)))
        check(codes == (128, 0) and not r.errors and moves == wanted, (detail, codes, moves, r.errors))
        after = physical_tree(r.base)
        delta = [str(p) for p in expected.keys() | after.keys() if expected.get(p) != after.get(p)]
        check(not delta, (detail, delta, r.gated_stderr[:240]))
        for prefix in ('', '-C ../linked '):
            r.git(prefix + 'fsck --strict --full')


def obstructed_list(seed, trace, change):
    # Abort before publication. Cleanup cannot rely on the peer path to
    # decide that the second member was not adopted.
    with TemporaryDirectory() as tmp, TemporaryDirectory() as gates:
        gate = Path(gates).resolve()
        log = gate / 'trace'
        log.touch()
        r = Repo(Path(tmp).resolve(), FORI, dict(trace, OV_IO_LOG=str(log)), True, seed=seed)
        r.git('worktree add -q -b linked ../linked main')
        first, second = Path('.git/worktrees/linked/reftable'), Path('.git/reftable')
        live = r.root / second / 'tables.list'
        saved = gate / 'original'
        before = physical_tree(r.base)
        expected = before.copy()
        peer = []

        def replace():
            _, member = linked_prefix(r, before, first, second, 'candidate')
            key = member.relative_to(r.base)
            expected[key] = physical_tree(r.base)[key]
            live.rename(saved)
            if change == 'fifo':
                os.mkfifo(live)
            elif change == 'alias':
                live.symlink_to(saved)
            else:
                live.write_bytes(saved.read_bytes() + b'\n' * 256)
            peer.append(live.lstat())

        codes = r.overlap(f'-C ../linked update-ref -m inspected HEAD {r.a}',
                          f'after-link /{first}/tables.list.prev', '--version', pause_candidate=True,
                          receipt=replace, held=['worktrees/linked/reftable/tables.list.lock', 'reftable/tables.list.lock'],
                          gate_dir=gate, success=(False, True))
        check(codes == (128, 0) and not r.errors, (codes, r.errors))
        check(not any(op == 'rename' for op, _, _ in sites(log, r.root)), change)
        stamp, = peer
        check(os.path.samestat(stamp, live.lstat()) and b'rollback failed:' in r.gated_stderr, change)
        if change == 'fifo':
            check(stat.S_ISFIFO(live.lstat().st_mode), change)
        elif change == 'alias':
            check(live.readlink() == saved, change)
        else:
            check(live.read_bytes() == saved.read_bytes() + b'\n' * 256, change)
        # Remove the test obstruction before asking Git to read this stack.
        saved.replace(live)
        check(physical_tree(r.base) == expected, change)
        for prefix in ('', '-C ../linked '):
            r.git(prefix + 'fsck --strict --full')


def run(base, trace):
    for algorithm in ('sha1', 'sha256'):
        seed = Repo(base / algorithm, GIT, {}, True, algorithm=algorithm)
        for target in ('HEAD', 'refs/heads/linked'):
            if FORI == GIT:
                trial(seed, trace, target, None, 'baseline')
                continue
            for slot in range(4):
                for change in ('truncate', 'mtime', 'replace'):
                    trial(seed, trace, target, slot, change)
        if FORI != GIT:
            for change in ('fifo', 'alias', 'oversize'):
                obstructed_list(seed, trace, change)
        print('linked draft controls', algorithm,
              'Git baselines 2' if FORI == GIT else 'damage 16 replacement 8 obstruction 3')
