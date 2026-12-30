"""Negative controls for reset_faults. Run separately with FORI and FORI_GIT set."""
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory

import io_errors
import overlap
import reset_faults as reset
import writers


def reject(func, *args):
    try:
        func(*args)
    except RuntimeError:
        return
    raise AssertionError(('accepted invalid hard reset receipt', func.__name__))


def controls(base, trace, algorithm, table):
    seed = overlap.Repo(base/'seed', overlap.GIT, {}, table, algorithm=algorithm)
    cmd, data = writers.prepare(seed, 'reset-hard')
    seed.git('branch keep-tip')
    initial = writers.retry_state(seed, algorithm)
    clean = overlap.Repo(base/'clean', overlap.FORI, {}, table, seed=seed)
    args = overlap.argv(clean.exe, cmd)
    result, events = io_errors.run(trace, clean.base, clean.root, args, clean.env, data, None, 'reset-hard')
    assert result.returncode == 0 and not result.stderr
    writers.check_publication(clean, 'reset-hard')
    writers.check_locks(clean)
    image = writers.retry_state(clean, algorithm)
    assert reset.expected(initial, image, 'cleanup', seed.b) == image
    if overlap.FORI == overlap.GIT:
        print('Git clean hard reset', algorithm, table)
        return

    phases = reset.phases(events, table)
    for i in range(len(events)):
        reject(reset.phases, events[:i] + events[i+1:], table)
        reject(reset.phases, events[:i+1] + events[i:], table)
    reject(reset.phases, events[:-2] + events[-2:][::-1], table)
    for op, n, path in events[-2:]:
        assert phases[op, n, path] == 'cleanup'
        for error in io_errors.ERRORS:
            site = op, n, path, error
            r = overlap.Repo(base/f'failed-{n}-{error}', clean.exe, {}, table, seed=seed)
            p, _ = io_errors.run(trace, r.base, r.root, args, r.env, data, site, 'reset-hard')
            committed = reset.check(r, initial, image, algorithm, p, site, 'cleanup', seed.b)
            assert committed
            warning, failure = p.stderr.splitlines(keepends=True)
            for bad in (CompletedProcess(args, 0, p.stdout, p.stderr), CompletedProcess(args, 128, b'', p.stderr),
                        CompletedProcess(args, 128, p.stdout, failure), CompletedProcess(args, 128, p.stdout, warning*2 + failure)):
                reject(reset.check, r, initial, image, algorithm, bad, site, 'cleanup', seed.b)
            reject(reset.check, r, initial, image, algorithm, p, site, 'head', seed.b)
            wrong = op, n, path, next(other for other in io_errors.ERRORS if other != error)
            reject(reset.check, r, initial, image, algorithm, p, wrong, 'cleanup', seed.b)
            for key in ('references', 'repo/two', 'repo/.git/index'):
                damaged = image | {key: initial[key]}
                reject(reset.check_image, image, damaged, 'cleanup', site)
            reject(reset.check_image, image, image | {'repo/' + path: (0o100644, b'')}, 'cleanup', site)

            # Deliberately violate the warning in a separate copy, never as recovery.
            copy = overlap.Repo(base/f'blind-{n}-{error}', clean.exe, {}, table, seed=r)
            blind = copy.run(cmd, exe=copy.exe)
            assert blind.returncode == 0, blind.stderr
            log = clean.git('reflog --format=%H%x20%gs HEAD').splitlines()
            assert copy.git('reflog --format=%H%x20%gs HEAD').splitlines() == log[:1] + log
            replay = writers.retry_state(copy, algorithm)
            reject(reset.check_image, image, replay, 'cleanup', site)
            reject(writers.compare_retry, image, replay, copy, 'reset-hard', site)
            if not table:
                mode, raw = image[reset.LOG]
                assert replay == image | {reset.LOG: (mode, raw + raw.splitlines(keepends=True)[-1])}
            print('rejected duplicate HEAD after blind reset', algorithm, site)


if __name__ == '__main__':
    with TemporaryDirectory() as td:
        root = Path(td).resolve()
        tracer = overlap.build_trace(root, io_errors=True)
        controls(root/'files', tracer, 'sha1', False)
        controls(root/'tables', tracer, 'sha256', True)
