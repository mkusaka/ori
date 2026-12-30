"""Exercise the first and last ownership checks on rebase retirement locks."""
import errno
import os
from contextlib import ExitStack

import io_errors
from overlap import FORI, GIT, Repo, check


QUIT = 'rebase --quit'


def conflict(base, backend, algorithm, table):
    r = Repo(base, GIT, {}, table, algorithm=algorithm)
    r.git('checkout -qb side HEAD^')
    (r.root/'two').write_bytes(b'side\n')
    r.git('add two')
    r.git('commit -qm side')
    r.git('checkout -q main')
    result = r.run('rebase --'+backend+' side')
    journal = r.dot/('rebase-'+backend)
    check(result.returncode == 1 and r.git('ls-files -u') and (journal/'head-name').is_file()
          and not (journal/'autostash').exists(), (backend, result))
    return r


def snapshot(r):
    state = r.snapshot()
    check(not r.errors, r.errors)
    return state, (r.dot/'index').read_bytes(), (r.root/'one').read_bytes(), (r.root/'two').read_bytes()


def inventory(directory):
    return {p.name: (p.lstat().st_ino, p.lstat().st_mode, p.read_bytes()) for p in directory.iterdir()}


def stopped(r, journal, phase, name, error=None):
    directory = r.dot/journal
    initial = inventory(directory)
    expected = snapshot(r)
    moved = phase == 'moved'
    point = 'after-exclusive -0' if moved else 'after-create '+name
    if error:
        log, hit = r.base/'io.log', r.base/'injected'
        log.touch(exist_ok=False)
        r.trace = dict(r.trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='close',
                       OV_IO_NTH='1', OV_IO_ERR=str(error), OV_IO_LEAF=str(directory/name))
    with ExitStack() as stack:
        def change():
            nonlocal directory
            if moved:
                check(not directory.exists(), directory)
                directory, = r.dot.glob('.fori-retired-*')
            path = directory/name
            if name.endswith('.lock'):
                check(path.is_file() and not path.read_bytes(), path)
            else:
                check(not path.exists(), path)
            if phase == 'linked':
                os.link(path, r.base/'alias')
            else:
                path.write_bytes(b'peer\n')
            held = stack.enter_context(path.open('rb'))
            info = os.fstat(held.fileno())
            initial[name] = info.st_ino, info.st_mode, held.read()

        result = r.overlap(QUIT, point, 'rev-parse HEAD', pause_candidate=True, receipt=change, success=(False, True))
        check(result == (128, 0) and not r.errors, (phase, name, result, r.errors))
        check(inventory(directory) == initial, ('lost recovery files', phase, name, sorted(directory.iterdir())))
        check(snapshot(r) == expected, ('changed conflict', phase, name))
        if moved:
            check(b'journal cleanup incomplete' in r.gated_stderr and os.fsencode(directory) in r.gated_stderr,
                  r.gated_stderr)
        else:
            check(not list(r.dot.glob('.fori-retired-*')) and os.fsencode(directory/name) in r.gated_stderr,
                  r.gated_stderr)
        if error:
            check(hit.is_dir() and list(io_errors.sites(log, r.root)) == [('close', 1, '.git/'+journal+'/'+name)]
                  and os.strerror(error).encode() in r.gated_stderr, (error, r.gated_stderr))
        if phase == 'linked':
            check((r.base/'alias').samefile(directory/name), 'lost peer link')
    if not moved:
        # Only the test owner releases the contested reservation for a fresh quit.
        (directory/name).unlink()
        r.run(QUIT, exe=FORI).check_returncode()
        check(not directory.exists() and snapshot(r) == expected, 'incomplete retry after peer release')


def check_journals(base, trace):
    for backend, algorithm, table in (('merge', 'sha1', False), ('apply', 'sha256', True)):
        root = base/backend
        seed = conflict(root/'seed', backend, algorithm, table)
        journal = 'rebase-'+backend
        expected = snapshot(seed)
        for i, exe in enumerate(dict.fromkeys((GIT, FORI))):
            r = Repo(root/f'clean-{i}', exe, trace, table, seed=seed)
            r.run(QUIT, exe=exe).check_returncode()
            check(not (r.dot/journal).exists() and not list(r.dot.glob('.fori-retired-*'))
                  and snapshot(r) == expected, 'unexpected clean quit')
        if FORI == GIT:
            print('PASS journal reservations', backend, 'Git only')
            continue
        cases = [('created', 'head-name.lock'), ('created', 'autostash.lock'), ('linked', 'autostash.lock'),
                 ('moved', 'autostash.lock'), ('moved', 'autostash')]
        for i, (phase, name) in enumerate(cases):
            stopped(Repo(root/str(i), FORI, trace, table, seed=seed), journal, phase, name)
        for error in (errno.ENOSPC, errno.EIO):
            stopped(Repo(root/f'close-{error}', FORI, trace, table, seed=seed), journal, 'created', 'autostash.lock', error)
        print('PASS journal reservations', backend, 'created 3 moved 2 close 2')
