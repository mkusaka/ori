"""Fail detached collection and the diagnostic it writes on the same full disk."""
import argparse
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_expiry import (WRITER, check_logs, check_passes, check_publication, log_rows,
                           publication_plan, stack, visible_before_retry)
from upkeep_faults import locks, original_tables, private_stamp, receipts, result, verify


LOG = '.git/gc.log.lock'
GRAPH = 'objects/info/commit-graph'
OUTPUTS = ['.git/objects/pack/tmp'] * 5 + ['.git/info/tmp', '.git/objects/info/tmp', '.git/' + GRAPH + '.lock']


def worker(repo, trace, site=None, *, full=False):
    # Be the foreground parent: capture the acknowledgement separately from exit.
    cmd = ['gc', f'--fori-upkeep-child={os.getpid()}', '--detach']
    return io_errors.run(trace, repo.base, repo.root, argv(FORI, cmd), repo.env, b'', site, WRITER, full=full)


def check_exit(proc, *, acknowledged, code):
    check(proc.stdout == (b'\x01' if acknowledged else b''), 'wrong detach boundary')
    check(proc.returncode == code, ('GC worker exit', proc.returncode, code))
    if acknowledged:
        check(not proc.stderr, 'worker wrote to parent after acknowledgement')
    else:
        check(os.fsencode(os.strerror(errno.ENOSPC)) in proc.stderr, 'missing foreground error')


def check_log(path, previous, *, error=None):
    if error is None:
        check(private_stamp(path, optional=True) == previous, 'published incomplete log or lost previous diagnostic')
        return
    data = private_stamp(path)[-1]
    check(data.startswith(b'fatal: ') and data.endswith(b'\n') and data.count(b'\n') == 1
          and error in data, 'missing or incomplete GC error')


def source_files(repo):
    return {p: private_stamp(p) for p in (repo.dot / 'objects').glob('??/*')}


def check_outputs(repo, clean, offset, sources):
    # The first five writes precede pack publication. Server info and the graph
    # follow duplicate removal and are three independent publications.
    if offset < 5:
        check(not list(repo.packs.iterdir()) and sources and source_files(repo) == sources,
              'changed loose generation or installed a partial pack')
    else:
        check(result(repo)[:3] == result(clean)[:3] and sorted(p.suffix for p in repo.packs.iterdir())
              == ['.idx', '.pack', '.rev'], 'wrong published pack family')
    for directory in ('info', 'objects/info'):
        check(not list((repo.dot / directory).glob('tmp*')), ('leaked server-info draft', directory))
    for index, name in enumerate(('info/refs', 'objects/info/packs', GRAPH), 5):
        path = repo.dot / name
        if index < offset:
            check(path.read_bytes() == (clean.dot / name).read_bytes(), ('wrong published output', name))
        else:
            check(not os.path.lexists(path), ('premature publication', name))


def retry(repo, clean, names, expected, seed_stack, expired):
    proc = repo.run('gc --no-detach --quiet', exe=FORI)
    check(not proc.returncode and not (repo.dot / 'gc.log').exists(), 'failed collection after space returned')
    check(not locks(repo) and not (repo.dot / 'gc.pid').exists(), 'left lock after recovery')
    check_outputs(repo, clean, 8, None)
    if seed_stack:
        final = stack(repo)
        check_logs(log_rows(seed_stack), final, complete=True)
        check_passes(seed_stack, final, expired, retry=True)
    verify(repo, names, expected)
    repo.git('fsck --full --strict')
    repo.git('commit-graph verify')


def run(base, kind):
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    seed.git('branch keep-tip')
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    seed_stack = stack(seed) if table else None
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    check(initial[2] and names.strip() and b' missing\n' not in initial[3], 'missing input receipts')
    expected = initial[:2] + (b'', initial[3])
    verify(seed, names, initial)
    clean = Repo(base / 'clean', FORI, {}, table, seed=seed)
    proc, events = worker(clean, trace)
    check_exit(proc, acknowledged=True, code=0)
    verify(clean, names, expected)
    clean.git('commit-graph verify')
    writes = [e for e in events if e[0] == 'write']
    outputs = writes[-len(OUTPUTS):]
    check([e[2] for e in outputs] == OUTPUTS, 'changed GC publication schedule')
    foreground = []
    if table:
        before, _, _ = publication_plan(seed_stack, events, stack(clean))
        foreground = [e for e in writes if e[1] >= 8 and e[2].startswith('.git/reftable/')]
        check([e[1] for e in foreground + outputs] == list(range(8, 32)), 'shifted GC writes')

    blocked = Repo(base / 'blocked', FORI, {}, table, seed=seed)
    (blocked.dot / (GRAPH + '.lock')).write_bytes(b'peer')
    proc, events = worker(blocked, trace)
    check_exit(proc, acknowledged=True, code=1)
    check_log(blocked.dot / 'gc.log', None, error=b'commit-graph.lock')
    log_writes = [e for e in events if e[::2] == ('write', LOG)]
    check(len(log_writes) >= 2, 'missing partial diagnostic boundary')
    # Exercise both a partial line and failure of a complete draft at close or rename.
    log_finish = [e for e in events if e[::2] in (('close', LOG), ('rename', '.git/gc.log'))]
    check([e[0] for e in log_finish] == ['close', 'rename'], 'missing log publication boundary')
    trials = [(e, errno.ENOSPC, True) for e in foreground + outputs + log_writes]
    trials.extend((e, errno.EIO, False) for e in outputs + log_writes + log_finish)
    for number, (event, error, full) in enumerate(trials):
        with TemporaryDirectory(dir=base) as directory:
            repo = Repo(Path(directory), FORI, {}, table, seed=seed)
            log = repo.dot / 'gc.log'
            blocked_graph = event in log_writes + log_finish
            if number % 2 == 0 or blocked_graph:
                log.write_bytes(b'previous diagnostic\n')
                os.utime(log, (1, 1))
            previous = private_stamp(log, optional=True)
            blocker = repo.dot / (GRAPH + '.lock')
            if blocked_graph:
                blocker.write_bytes(b'peer')
            held = {blocker: private_stamp(blocker)} if blocked_graph else {}
            sources = source_files(repo)
            if table:
                original = original_tables(repo)
            proc, hits = worker(repo, trace, (*event, error), full=full)
            logged = event in outputs and not full
            check_exit(proc, acknowledged=event not in foreground, code=1 if logged else 128)
            if full and event in outputs:
                check(any(e[2] == LOG for e in hits[event[1]:]), 'did not exercise second failure')
            check_log(log, previous, error=os.fsencode(os.strerror(error)) if logged else None)
            check(locks(repo) == held and not (repo.dot / 'gc.pid').exists(), 'changed peer or left GC lock')
            offset = outputs.index(event) if event in outputs else (7 if blocked_graph else 0)
            check_outputs(repo, clean, offset, sources)
            visible = expected
            expired = []
            if table:
                current = stack(repo)
                layers = before[event] if event in foreground else before[outputs[0]]
                check_publication(layers, current, event, original, seed_stack)
                expired = check_logs(log_rows(seed_stack), current, complete=False)
                check_passes(seed_stack, current, expired)
                visible = initial[:2] + (visible_before_retry(initial[2], expired), initial[3])
            verify(repo, names, visible)
            repo.git('fsck --full --strict')
            if blocked_graph:
                check(private_stamp(blocker) == held[blocker], 'graph blocker changed before release')
                blocker.unlink()
            retry(repo, clean, names, expected, seed_stack, expired)
    print('PASS GC disk', kind, 'foreground', len(foreground), 'outputs', len(outputs),
          'log writes', len(log_writes), 'finish', len(log_finish), 'trials', len(trials))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), parser.parse_args().kind)
