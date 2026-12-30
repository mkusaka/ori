"""Supplemental GC recovery evidence. Never substitutes for an ordinary site result."""
import argparse
import errno
import os
from pathlib import Path
from tempfile import TemporaryDirectory

import gc_faults
import io_errors
import late_retry
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
import retry_tables
import upkeep_expiry as expiry
import upkeep_faults as upkeep
import upkeep_late_gc as late
import writers


WRITER = expiry.WRITER
SERVER = {29: 'info/refs', 30: 'objects/info/packs'}


def check_server_trace(git):
    # Two advertised refs and one pack plus its terminating blank line. A
    # missing second call can otherwise leave both first-call matches intact.
    tail = [event for event in git if event[0] == 'write' and event[1] >= 23]
    expected = [('write', n, '.git/'+late_retry.GC_OUTPUTS[output])
                for n, output in enumerate((29, 29, 30, 30, 31, 31), 23)]
    check(tail == expected, ('unexpected Git server and graph writes', tail))


def server_controls(trace, repo):
    # Reuse only the finished Git baseline, never an interrupted retry input.
    files = [repo.dot/name for name in SERVER.values()]
    before = [path.read_bytes() for path in files]
    for force in (False, True):
        command = argv(GIT, 'update-server-info' + (' -f' if force else ''))
        env = dict(repo.env, OV_IO_SERVER_INFO='1')
        with TemporaryDirectory(dir=repo.base) as td:
            result, events = io_errors.run(trace, Path(td), repo.root, command, env, b'', None, WRITER)
        expected = [('write', n, '.git/'+late_retry.GC_OUTPUTS[output])
                    for n, output in enumerate((29, 29, 30, 30), 1)]
        check(result.returncode == 0 and [e for e in events if e[0] == 'write'] == expected,
              ('missing or duplicated server writes', force, events))
        check([path.read_bytes() for path in files] == before, 'changed clean server output')
        for event in expected:
            target = event[2].removesuffix('_#').encode()
            path = repo.root/os.fsdecode(target)
            with TemporaryDirectory(dir=repo.base) as td, path.open('rb') as held:
                site = (*event, errno.EIO if event[1] % 2 else errno.ENOSPC)
                result, _ = io_errors.run(trace, Path(td), repo.root, command, env, b'', site, WRITER)
                check(os.path.samestat(os.fstat(held.fileno()), path.lstat()), ('replaced failed output', force, site))
            check(result.returncode == 1 and target in result.stderr and os.strerror(site[3]).encode() in result.stderr,
                  ('wrong server fault', force, site, result.returncode, result.stderr[:160]))
            check([path.read_bytes() for path in files] == before, ('changed advertisements', force, site))
            check(not any(tmp for p in files for tmp in p.parent.glob(p.name+'_*')), ('leaked server draft', force, site))
    print('PASS Git server writes existing 4 forced 4', flush=True)


def schedule(native, git, pins):
    check_server_trace(git)
    phases = gc_faults.phases(native)
    peers = late_retry.plan(WRITER, native, git, ())
    selected = [e for e in native if e[0] == 'write' and (8 <= e[1] <= 23 or e[1] in SERVER)]
    check(len(selected) == 18 and all(peers[e] for e in selected), 'missing GC counterpart')
    check({e for e, peer in peers.items() if not peer} == set(pins) and len(pins) == 2, 'unverified private writes')
    for event in selected + pins:
        other = peers[event]
        faults = [(errno.EIO, False), (errno.ENOSPC, False)]
        if not other:
            faults.append((errno.ENOSPC, True))
        for error, full in faults:
            yield (*event, error), (*other, error) if other else None, full, phases[event]


def stopped(proc, site, phase, before, actual, clean):
    action, ranges = phase
    gc_faults.check_image(clean, actual, ranges)
    step, name = 0, ''
    if action in ('append', 'compact'):
        step = ranges[-1][1] - 4 + (action == 'append')
        name = retry_tables.LOGS[step-1].decode()
        check(b'reflog expiry failed; repack and prune not run' in proc.stderr, 'missing GC stage')
    elif site[1] in SERVER:
        check(b'cannot write server info ' in proc.stderr and b'/.git/'+SERVER[site[1]].encode()+b"'" in proc.stderr,
              'wrong server information output')
    late.diagnostic(proc, site, step, name, action == 'compact')
    expected = expiry.non_tables(before)
    if site[1] == 30:
        expected['repo/.git/info/refs'] = clean['repo/.git/info/refs']
    check(expiry.non_tables(actual) == expected, 'unexpected output before recovery')


def completed(repo, image):
    # Compression is not fixed. Require the exact advertised pack, then compare its membership.
    pack, = repo.packs.glob('*.pack')
    fields = expiry.non_tables(image)
    mode, data = fields.pop('repo/.git/objects/info/packs')
    check(data == f'P {pack.name}\n\n'.encode(), 'wrong advertised pack')
    return fields, mode, upkeep.result(repo)


def next_gc(copy, command, data, first, algo):
    check(writers.retry_state(copy, algo) == first, 'changed next GC input')
    proc = copy.run(command, data, exe=copy.exe)
    check(not proc.returncode, ('next GC failed', proc.returncode))


def run(base, algo):
    trace = build_trace(base, io_errors=True)
    for tool in (GIT, FORI):
        require_dynamic(tool, trace, base)
    seed = Repo(base/'seed', GIT, {}, True, algorithm=algo)
    command, data = writers.prepare(seed, WRITER)
    seed.git('branch keep-tip')
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    expiry.peer(seed).write_bytes(b'other writer')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = upkeep.receipts(seed, GIT, names)
    seed_stack = expiry.stack(seed)
    original = expiry.log_rows(seed_stack)
    check(sorted(original) == list(retry_tables.LOGS) and initial[2] and b' missing\n' not in initial[3], 'bad GC seed')
    upkeep.verify(seed, names, initial)
    pins = late.pin_sites(base, seed, trace, command, data)

    def inject(repo, site=None, full=False):
        env = repo.env
        if repo.exe == GIT:
            env = dict(env, OV_IO_SERVER_INFO='1')
        return io_errors.run(trace, repo.base, repo.root, argv(repo.exe, command), env, data, site, WRITER, full=full)

    clean = Repo(base/'clean', FORI, {}, True, seed=seed)
    control = Repo(base/'control', GIT, {}, True, seed=seed)
    proc, native = inject(clean)
    other, git = inject(control)
    baseline = writers.retry_state(clean, algo)
    check(not proc.returncode and not other.returncode, 'failed clean GC')
    reference = writers.retry_state(control, algo)
    outputs = completed(clean, baseline)
    check(completed(control, reference) == outputs and expiry.stack(control) == expiry.stack(clean),
          'different clean GC results')
    server_controls(trace, control)

    def recover(directory, repo, expired, visible):
        first = writers.retry_state(repo, algo)
        expected = initial[:2] + (visible, initial[3])
        repaired = late.maintenance(directory, repo, algo, names, expected)
        if repo.exe == FORI:
            expiry.check_passes(seed_stack, repaired, expired)
            check(expiry.ranges(repaired) == ((1, 4), (5, 4 + len(expired))), 'wrong repaired prefix')
        recovered = []
        for i, tool in enumerate((GIT, FORI)):
            copy = Repo(directory / f'next-{i}', tool, {}, True, seed=repo)
            held = upkeep.private_stamp(expiry.peer(copy))
            next_gc(copy, command, data, first, algo)
            physical, _, _ = expiry.inspect(copy, held, initial, names, original, complete=True)
            if repo.exe == FORI:
                expiry.check_passes(seed_stack, physical, expired, retry=True)
            fields, mode, result = completed(copy, writers.retry_state(copy, algo))
            check((fields, mode) == outputs[:2] and result[:4] == outputs[2][:4], 'unexpected output after recovery')
            recovered.append((physical, result))
        check(recovered[0] == recovered[1], 'different next GC results')

    def trial(tool, site, full, phase, private):
        with TemporaryDirectory(dir=base) as td:
            directory = Path(td)
            repo = Repo(directory/'failed', tool, {}, True, seed=seed)
            held = upkeep.private_stamp(expiry.peer(repo))
            tables = upkeep.original_tables(repo)
            loose = late.loose_inputs(repo)
            before = writers.retry_state(repo, algo)
            result, _ = inject(repo, site, full)
            if tool == FORI:
                stopped(result, site, phase, before, writers.retry_state(repo, algo), baseline)
                if site[1] in SERVER:
                    check(upkeep.result(repo)[:5] == outputs[2][:5], 'incomplete pack before server information')
                else:
                    check(loose and late.loose_inputs(repo) == loose and not list(repo.packs.iterdir()),
                          'object change before pack publication')
            else:
                check(result.returncode == 0, ('unexpected counterpart status', result.returncode))
            physical, expired, visible = expiry.inspect(repo, held, initial, names, original, complete=False)
            check(len(set(visible.values())) == 1, 'different visible logs')
            if tool == FORI:
                expiry.check_publication(phase[1], physical, site, tables, seed_stack)
                expiry.check_passes(seed_stack, physical, expired)
            if private:
                late.interrupted_pin(directory, repo, algo, names, initial, original, seed_stack, clean, baseline, held, expired)
            else:
                recover(directory, repo, expired, visible['expected'])

    checked = set()
    stops = private = 0
    for site, peer, full, phase in schedule(native, git, pins):
        trial(FORI, site, full, phase, peer is None)
        if peer:
            if peer not in checked:
                trial(GIT, peer, full, phase, False)
                checked.add(peer)
            stops += 1
            print('GC recovery stops earlier than Git', site, 'Git', peer, 'full', full, flush=True)
        else:
            private += 1
            print('GC recovery no Git counterpart, recovery verified', site, 'full', full, flush=True)
    check((stops, private) == (36, 6), 'incomplete GC recovery schedule')
    print('GC recovery counts stops', stops, 'private', private, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind', choices=('sha1-reftable', 'sha256-reftable'))
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), parser.parse_args().kind.split('-')[0])
