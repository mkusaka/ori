"""Check partial reflog edits and GC's private pin before any recovery command."""
import argparse
import errno
import os
from pathlib import Path
import re
from tempfile import TemporaryDirectory
from unittest.mock import patch
import zlib

import gc_faults
import io_errors
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from retry_tables import compaction_diagnostic
from upkeep_expiry import (WRITER, check_passes, check_publication, compare, inspect, log_rows,
                           non_tables, peer, publication_plan, ranges, stack)
from upkeep_faults import original_tables, private_stamp, receipts, result, verify
import writers


def diagnostic(proc, site, step, name, published):
    check(proc.returncode == 128 and os.fsencode(os.strerror(site[3])) in proc.stderr,
          ('lost checked write error', site, proc.returncode))
    warnings = [line for line in proc.stderr.splitlines() if line.startswith(b'warning: reflog edit ')]
    expected = []
    if step:
        outcome = 'was published' if published else 'failed'
        expected.append(f"warning: reflog edit {step} of 3 for '{name}' {outcome}; inspect the logs before retrying".encode())
    check(warnings == expected, ('wrong interrupted edit', site, warnings))
    if published:
        compaction_diagnostic(proc, WRITER, site)
    else:
        check(b'reference transaction was published' not in proc.stderr, ('spurious publication', site))


def maintenance(base, repo, algo, names, expected):
    # Neither maintenance copy may change the input used to test the next GC.
    original = gc_faults.physical(repo.root)
    before = writers.retry_state(repo, algo)
    images = []
    for i, tool in enumerate((GIT, FORI)):
        copy = Repo(base / f'auto-{i}', tool, {}, True, seed=repo)
        held = private_stamp(peer(copy))
        check(writers.retry_state(copy, algo) == before, 'changed maintenance input')
        copied = gc_faults.check_copy(original, copy.root)
        gc_faults.check_source(original, repo.root)
        proc = copy.run('pack-refs --auto', exe=tool)
        check(not proc.returncode, ('failed auto compaction', tool.name, proc.returncode))
        check(private_stamp(peer(copy)) == held, 'changed peer during maintenance')
        verify(copy, names, expected)
        copy.git('fsck --full --strict')
        after = writers.retry_state(copy, algo)
        check(non_tables(after) == non_tables(before), 'maintenance changed unrelated state')
        images.append(stack(copy))
        gc_faults.check_maintenance(copied, copy.root)
        gc_faults.check_source(original, repo.root)
    check(images[0] == images[1], 'maintenance layers differ from Git')
    check(writers.retry_state(repo, algo) == before, 'maintenance modified retry input')
    return images[0]


def maintenance_controls(base, seed, algo, names, expected):
    # These edits keep every object readable and escape the logical snapshot.
    run_command = Repo.run
    for i, change in enumerate(('reencode', 'replace', 'alias', 'source')):
        directory = base / ('damage-' + change)
        repo = Repo(directory / 'input', FORI, {}, True, seed=seed)
        injected = False

        def damage(copy, command, *args, **kwargs):
            nonlocal injected
            proc = run_command(copy, command, *args, **kwargs)
            if command == 'pack-refs --auto' and copy.base.name == f'auto-{i % 2}':
                check(not proc.returncode and not injected, 'invalid maintenance control')
                target = repo if change == 'source' else copy
                obj = next((target.dot / 'objects').glob('??/*'))
                if change == 'alias':
                    os.link(obj, directory / 'alias')
                else:
                    data = obj.read_bytes()
                    if change == 'reencode':
                        encoded = zlib.compress(zlib.decompress(data), 0)
                        check(encoded != data, 'unchanged loose encoding')
                        data = encoded
                    replacement = directory / 'replacement'
                    replacement.write_bytes(data)
                    replacement.chmod(obj.stat().st_mode)
                    replacement.replace(obj)
                injected = True
            return proc

        with patch.object(Repo, 'run', damage):
            try:
                maintenance(directory, repo, algo, names, expected)
            except RuntimeError as err:
                message = {'alias': 'missing or shared GC recovery input',
                           'source': 'GC recovery changed interrupted source'}
                check(injected and str(err) == message.get(change, 'GC maintenance replaced non-table input'),
                      ('wrong maintenance refusal', change, str(err)))
            else:
                raise AssertionError(('accepted changed maintenance input', change))


def pin_sites(base, seed, trace, command, data):
    # Normalized traces call four distinct drafts "tmp". Identify the actual
    # keep writer by its inode while both the stage and its hard link exist.
    log = base / 'pin-trace'
    log.touch()
    repo = Repo(base / 'witness', FORI, dict(trace, OV_IO_LOG=str(log)), True, seed=seed)
    sites = []

    def witness():
        pin, = repo.packs.glob('*.keep')
        check(re.fullmatch(rb'fori repack in progress pid [1-9][0-9]*\n', pin.read_bytes()), 'wrong keep')
        check(pin.with_suffix('.pack').is_file() and not pin.with_suffix('.idx').exists(), 'wrong pin boundary')
        raw = list(io_errors.records(log, repo.root))
        for (op, path), event in zip(raw, io_errors.sites(log, repo.root, WRITER), strict=True):
            draft = repo.root / path
            if op == 'write' and draft.parent == repo.packs and draft.exists() and pin.samefile(draft):
                sites.append(event)

    status = repo.overlap(command, 'after-link .keep', 'rev-parse HEAD', pause_candidate=True,
                          stdin=data, receipt=witness)
    check(status == (0, 0) and not repo.errors, ('pin witness failed', status))
    check(sites == [('write', n, '.git/objects/pack/tmp') for n in (27, 28)], ('shifted private writes', sites))
    return sites


def loose_inputs(repo):
    return {p: private_stamp(p) for p in (repo.dot / 'objects').glob('??/*')}


def interrupted_pin(base, repo, algo, names, initial, original, seed_stack, clean, baseline, held, expired):
    check(not list(repo.packs.iterdir()), 'published pack component or leaked stage')
    check(stack(repo) == stack(clean), 'pin failure changed completed expiry')
    expected = initial[:2] + (b'', initial[3])
    check(maintenance(base, repo, algo, names, expected) == stack(clean), 'unexpected compaction at pin failure')
    source = gc_faults.physical(repo.root)
    control = Repo(base / 'second', GIT, {}, True, seed=repo)
    check(writers.retry_state(control, algo) == writers.retry_state(repo, algo), 'changed second GC input')
    gc_faults.check_copy(source, control.root)
    images = []
    for copy, tool, lock in ((control, GIT, private_stamp(peer(control))), (repo, FORI, held)):
        gc_faults.check_source(source, repo.root)
        proc = copy.run('gc --quiet', exe=tool)
        check(not proc.returncode, ('second GC failed', tool.name, proc.returncode))
        physical, _, _ = inspect(copy, lock, initial, names, original, complete=True)
        check_passes(seed_stack, physical, expired, retry=True)
        # The second pass compacts the two clean layers into one, including both sets of markers.
        loose, indexes, files, refs, count, outputs = result(clean)
        check(count == 2 and ranges(physical) == ((1, 10),), 'unexpected second GC layers')
        check(result(copy) == (loose, indexes, files, refs, 1, outputs), 'wrong pack membership or outputs')
        images.append(physical)
    compare(baseline, writers.retry_state(repo, algo), *images)


def deletion(base, seed, trace, algo, names):
    command = 'reflog delete --updateref --rewrite main@{0} main@{0} HEAD@{0}'
    clean = Repo(base / 'delete', FORI, {}, True, seed=seed)
    proc, events = io_errors.run(trace, clean.base, clean.root, argv(FORI, command), clean.env, b'', None, WRITER)
    check(not proc.returncode, 'failed deletion baseline')
    _, compact, append, _, _ = [e for e in events if e[::2] == ('write', '.git/reftable/tmp')]
    control = Repo(base / 'one', GIT, {}, True, seed=seed)
    control.git('reflog delete --updateref --rewrite main@{0}')
    expected = receipts(control, GIT, names)
    check(control.oid('main') == seed.oid('main^'), 'wrong surviving tip')
    for step, event in enumerate((compact, append), 1):
        directory = base / f'ordinal-{step}'
        repo = Repo(directory / 'failed', FORI, {}, True, seed=seed)
        site = (*event, errno.EIO)
        proc, _ = io_errors.run(trace, repo.base, repo.root, argv(FORI, command), repo.env, b'', site, WRITER)
        diagnostic(proc, site, step, 'refs/heads/main', step == 1)
        verify(repo, names, expected)
        check(maintenance(directory, repo, algo, names, expected) == stack(control), 'wrong surviving deletion')
    print('PASS repeated ordinal stopped after one edit', algo)


def run(base, algo):
    trace = build_trace(base, io_errors=True)
    require_dynamic(FORI, trace, base)
    seed = Repo(base / 'seed', GIT, {}, True, algorithm=algo)
    command, data = writers.prepare(seed, WRITER)
    seed.git('branch keep-tip')
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    peer(seed).write_bytes(b'other writer')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    seed_stack = stack(seed)
    original = log_rows(seed_stack)
    check(names.strip() and initial[2] and b' missing\n' not in initial[3], 'missing seed receipts')
    verify(seed, names, initial)
    maintenance_controls(base, seed, algo, names, initial)
    pins = pin_sites(base, seed, trace, command, data)
    clean = Repo(base / 'clean', FORI, {}, True, seed=seed)
    guard = private_stamp(peer(clean))
    proc, events = io_errors.run(trace, clean.base, clean.root, argv(FORI, command), clean.env, data, None, WRITER)
    check(not proc.returncode and all(e in events for e in pins), 'missing private pin writes')
    physical, cuts, _ = inspect(clean, guard, initial, names, original, complete=True)
    check_passes(seed_stack, physical, cuts)
    baseline = writers.retry_state(clean, algo)
    before, history, _ = publication_plan(seed_stack, events, physical)
    check(len(history) == 5, 'unexpected expiry schedule')
    edits = [(2, 'refs/heads/keep-tip', False), (2, 'refs/heads/keep-tip', True),
             (3, 'refs/heads/main', False), (3, 'refs/heads/main', True)]
    targets = {e: edits[history.index(layers)] for e, layers in before.items()
               if layers in history[:-1] and e[2].startswith('.git/reftable/')}
    check([e[1] for e in targets] == list(range(8, 24)), 'shifted late expiry writes')
    for event in [*targets, *pins]:
        faults = [(errno.EIO, False), (errno.ENOSPC, False)]
        if event in pins:
            faults.append((errno.ENOSPC, True))
        for error, full in faults:
            site = (*event, error)
            with TemporaryDirectory(dir=base) as td:
                directory = Path(td)
                repo = Repo(directory / 'failed', FORI, {}, True, seed=seed)
                held = private_stamp(peer(repo))
                tables = original_tables(repo)
                loose = loose_inputs(repo)
                prior = writers.retry_state(repo, algo)
                proc, _ = io_errors.run(trace, repo.base, repo.root, argv(FORI, command), repo.env, data,
                                        site, WRITER, full=full)
                diagnostic(proc, site, *targets.get(event, (0, '', False)))
                check(loose and loose == loose_inputs(repo), 'changed source objects before pack publication')
                check(non_tables(writers.retry_state(repo, algo)) == non_tables(prior), 'unexpected GC output')
                current, expired, visible = inspect(repo, held, initial, names, original, complete=False)
                check_publication(before[event], current, site, tables, seed_stack)
                check_passes(seed_stack, current, expired)
                check(len(set(visible.values())) == 1, 'interrupted reader mismatch')
                if event in pins:
                    interrupted_pin(directory, repo, algo, names, initial, original, seed_stack, clean,
                                    baseline, held, expired)
                    print('PASS private pin', algo, site, 'persistent' if full else 'once')
                else:
                    expected = initial[:2] + (visible['expected'], initial[3])
                    repaired = maintenance(directory, repo, algo, names, expected)
                    check_passes(seed_stack, repaired, expired)
                    check(ranges(repaired) == ((1, 4), (5, 4 + len(expired))), 'wrong compacted prefix')
    print('PASS late expiry maintenance', algo, len(targets) * 2)
    deletion(base, seed, trace, algo, names)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-reftable', 'sha256-reftable'])
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), parser.parse_args().kind.split('-')[0])
