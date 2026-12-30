"""Interleave another writer at close and at exclusive GC state installation."""
import argparse
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_state import stopped


def generation(path):
    # A preserved draft may now have a second name. Compare both names rather
    # than following a link to inspect a substituted path.
    st = path.lstat()
    body = os.readlink(path) if path.is_symlink() else path.read_bytes()
    return st.st_dev, st.st_ino, st.st_mode, st.st_nlink, st.st_ctime_ns, body


def publication(repo, trace, name, case, names, expected, *, empty=False):
    target = repo.dot / name
    draft = repo.dot / (name + '.lock')
    saved = repo.base / 'saved'
    diagnostic = name == 'gc.log'
    if diagnostic and not empty:
        (repo.dot / 'objects/info/commit-graph.lock').write_bytes(b'graph writer')
    held = locks(repo)
    if case not in ('insert', 'symlink', 'exclusive'):
        target.write_bytes(b'old generation\n')
        os.utime(target, (1, 1))
    original = private_stamp(target, optional=True)
    if case == 'symlink':
        saved.write_bytes(b'outside')
    peer = {}

    def intervene():
        if case in ('exclusive', 'replace'):
            check(not draft.exists() and target.is_file(), 'stopped before publication')
            if diagnostic:
                check(b'commit-graph.lock' in target.read_bytes(), 'missing worker error')
            else:
                check(target.read_bytes().split()[0].isdigit(), 'missing collector PID')
            return
        check(draft.is_file() and bool(draft.stat().st_size) != empty, 'wrong draft at gate')
        check(private_stamp(target, optional=True) == original, 'changed target before gate')
        if case == 'insert':
            target.write_bytes(b'1 peer-host\n')
        elif case == 'symlink':
            target.symlink_to(saved)
        elif case == 'target':
            target.rename(saved)
            target.write_bytes(b'old generation\n')
            os.utime(target, (1, 1))
        elif case == 'link':
            os.link(draft, saved)
        elif case == 'swap':
            draft.rename(saved)
            draft.write_bytes(b'other writer\n')
        elif case == 'rewrite':
            data = draft.read_bytes()
            draft.write_bytes(bytes(b ^ 1 for b in data))
            os.utime(draft, (1, 1))
        elif case == 'append':
            with draft.open('ab') as file:
                file.write(b'other writer\n')
        else:
            raise AssertionError(case)
        for path in (target, saved, draft):
            if path == draft and case in ('insert', 'symlink', 'target'):
                continue  # The original, uncontested draft must be retired.
            if os.path.lexists(path):
                peer[path] = generation(path)

    point = {
        'exclusive': 'after-exclusive ' + name,
        'replace': 'after-rename ' + name,
        'insert': 'before-exclusive ' + name,
        'symlink': 'before-exclusive ' + name,
    }.get(case, 'index-close ' + draft.name)
    log = repo.base / 'trace'
    log.touch()
    env = dict(trace, OV_IO_LOG=str(log), OV_INDEX_CLOSE='1')
    code, out, _ = stopped(repo, env, point, intervene)
    success = case in ('exclusive', 'replace')
    check(code == (int(diagnostic) if success else 128), ('wrong worker status', name, case, code))
    check(out == (b'\x01' if diagnostic or success else b''), ('wrong acknowledgement', name, case))
    attempts = [p for op, p in io_errors.records(log, repo.root) if op == 'rename' and p == '.git/' + name]
    check(len(attempts) == int(success or case in ('insert', 'symlink')), ('wrong rename count', name, case))
    for path, stamp in peer.items():
        check(generation(path) == stamp, ('changed peer generation', name, case, path.name))
    if draft not in peer:
        check(not os.path.lexists(draft), 'leaked private draft')
    if diagnostic or success:
        check(not (repo.dot / 'gc.pid').exists(), 'leaked private PID')
    else:
        check(not list(repo.packs.iterdir()), 'collected without PID ownership')
    for path, stamp in held.items():
        check(private_stamp(path) == stamp, 'changed graph blocker')
    check(set(repo.dot.rglob('*.lock')) == held.keys() | ({draft} & peer.keys()), 'unexpected lock')
    verify(repo, names, expected)
    repo.git('fsck --full --strict')
    print('PASS GC publication', name, case, 'empty' if empty else 'written', flush=True)


def fault(repo, trace, name, existing, names, expected):
    target = repo.dot / name
    if existing:
        target.write_bytes(b'old generation\n')
        os.utime(target, (1, 1))
    old = private_stamp(target, optional=True)
    if name == 'gc.log':
        (repo.dot / 'objects/info/commit-graph.lock').write_bytes(b'graph writer')
    held = locks(repo)
    args = argv(FORI, ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach'])
    # Use the actual trace on a separate copy; do not assume a specific number
    # of manifest replacements before publication of the diagnostic.
    control = Repo(repo.base / 'control', FORI, {}, False, seed=repo)
    # Only a successful PID install should expose the legacy rendezvous for
    # an exclusive rename. A normal stale-file replacement still exposes it.
    hit = repo.base / 'published'
    go = repo.base / 'go'
    go.touch()
    trace = dict(trace, OV_OP='after-rename', OV_PATH=name, OV_GO=str(go), OV_HIT=str(hit))
    p, events = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'gc-full')
    check(p.returncode == int(name == 'gc.log'), 'failed GC control')
    check(hit.is_dir() == (existing or name == 'gc.pid'), 'wrong publication rendezvous')
    if hit.is_dir():
        hit.rmdir()
    event, = [e for e in events if e[::2] == ('rename', '.git/' + name)]
    if name == 'gc.pid':
        check(event[1] == 1, 'shifted PID publication')
    proc, _ = io_errors.run(trace, repo.base, repo.root, args, repo.env, b'', (*event, errno.EIO), 'gc-full')
    check(proc.returncode == 128 and proc.stdout == (b'\x01' if name == 'gc.log' else b''), 'ignored rename error')
    check(not hit.exists(), 'reported publication after failed rename')
    check(private_stamp(target, optional=True) == old and held == locks(repo), 'wrong state on rename failure')
    verify(repo, names, expected)
    repo.git('fsck --full --strict')
    print('PASS GC rename EIO', name, 'existing' if existing else 'absent', flush=True)


def run(base, kind):
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.git('config gc.reflogExpire never')
    seed.git('config gc.reflogExpireUnreachable never')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    expected = receipts(seed, GIT, names)
    verify(seed, names, expected)
    for name in ('gc.pid', 'gc.log'):
        for case in ('exclusive', 'replace', 'insert', 'symlink', 'target', 'link', 'swap', 'rewrite', 'append'):
            repo = Repo(base / f'{name}-{case}', FORI, {}, table, seed=seed)
            publication(repo, trace, name, case, names, expected)
        for existing in (False, True):
            repo = Repo(base / f'{name}-{existing}', FORI, {}, table, seed=seed)
            fault(repo, trace, name, existing, names, expected)
    for case in ('link', 'swap', 'append'):
        repo = Repo(base / ('empty-' + case), FORI, {}, table, seed=seed)
        publication(repo, trace, 'gc.log', case, names, expected, empty=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), parser.parse_args().kind)
