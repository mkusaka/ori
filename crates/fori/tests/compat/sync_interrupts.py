"""Check that only the interrupted fsync is repeated, before publication."""
import errno
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

import io_errors
import overlap
import writers


# Each fixture has exactly one enabled barrier and one public rename.
CASES = (
    ('index', 'add three', '.git/index.lock', '.git/index'),
    ('reference', 'update-ref refs/heads/new HEAD', '.git/refs/heads/new.lock', '.git/refs/heads/new'),
    ('reference', 'pack-refs --all', '.git/packed-refs.new', '.git/packed-refs'),
    ('commit-graph', 'commit-graph write --reachable', '.git/objects/info/commit-graph.lock',
     '.git/objects/info/commit-graph'),
)


def check_trace(clean, events, draft, target, error):
    barrier = ('fsync', draft)
    syncs = [e for e in clean if e[0] in ('fsync', 'fullfsync', 'writeout', 'fsync-intr', 'fsync-error')]
    if syncs != [barrier] or [e for e in clean if e[0] in ('link', 'rename')] != [('rename', target)]:
        raise RuntimeError(('unexpected fsync baseline', clean))
    cut = clean.index(barrier)
    if (not any(op in ('write', 'flush') and path == draft for op, path in clean[:cut])
            or clean.index(('rename', target)) <= cut):
        raise RuntimeError(('misplaced baseline fsync', clean))
    prefix = clean[:cut] + [('fsync-intr', draft)]*2
    if error:
        # TempFile can unlink its guard before dropping the failed writer.
        # The tracer checks the same descriptor and zero links for this spelling.
        close = ('close', draft)
        deleted = ('close', draft+' (deleted)')
        if sys.platform == 'linux' and events[-1:] == [deleted]:
            close = deleted
        expected = prefix + [('fsync-error', draft), close]
    else:
        expected = prefix + clean[cut:]
    if events != expected:
        raise RuntimeError(('wrong interrupted fsync sequence', draft, error, events))


def check_result(result, error, before, after, expected):
    if error:
        if (result.returncode != 128 or result.stdout or os.fsencode(os.strerror(error)) not in result.stderr
                or after != before):
            raise RuntimeError(('failed fsync changed output or lost error', error, result.returncode, result.stderr[:200]))
    elif (result.returncode or result.stdout or result.stderr or after == before
          or (expected is not None and after != expected)):
        raise RuntimeError(('interrupted fsync did not complete publication', result.returncode, result.stderr[:200]))


def trial(seed, trace, exe, case, error, clean=None, reference=None):
    component, command, draft, target = case
    # Exercise fsync itself on both platforms, not F_FULLFSYNC or sync_file_range.
    method = 'writeout-only' if sys.platform == 'darwin' else 'fsync'
    args = [exe, '-c', 'core.fsync=-all,'+component, '-c', 'core.fsyncMethod='+method, *command.split()]
    with TemporaryDirectory() as td:
        base = Path(td).resolve()
        r = overlap.Repo(base, exe, {}, False, seed=seed)
        r.env['GIT_TEST_FSYNC'] = '1'
        # Pre-store the blob so refusing the index cannot leave a new loose object.
        if component == 'index':
            (r.root/'three').write_bytes(b'three\n')
            r.git('hash-object -w three')
        before = writers.retry_state(r, 'sha1')
        index = (r.dot/'index').read_bytes()
        env = r.env if error is None else dict(r.env, OV_IO_SYNC_INTR=str(error))
        result, _ = io_errors.run(trace, base, r.root, args, env, b'', None, 'durability')
        events = list(io_errors.records(base/'io.log', r.root))
        if error is not None:
            check_trace(clean, events, draft, target, error)
        writers.check_locks(r)
        after = writers.retry_state(r, 'sha1')
        check_result(result, error, before, after, reference)
        if error:
            if (r.dot/'index').read_bytes() != index:
                raise RuntimeError('failed fsync rewrote the original index')
            r.git('fsck --full --strict')
            # Only the disposable refusal fixture is retried without the interposer.
            retry = r.run(' '.join(args[1:]), exe=exe)
            writers.check_locks(r)
            check_result(retry, 0, before, writers.retry_state(r, 'sha1'), reference)
        r.git('fsck --full --strict')
        return events, after


def check_interrupts(seed, trace):
    for case in CASES:
        git, reference = trial(seed, trace, overlap.GIT, case, None)
        trial(seed, trace, overlap.GIT, case, 0, git, reference)
        if overlap.FORI != overlap.GIT:
            clean, _ = trial(seed, trace, overlap.FORI, case, None, reference=reference)
            for error in (0, errno.EIO, errno.ENOSPC):
                trial(seed, trace, overlap.FORI, case, error, clean, reference)
