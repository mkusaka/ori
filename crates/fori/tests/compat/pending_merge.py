"""A pending merge must not publish a changed draft or overwrite a peer marker."""
from functools import partial
import os
from pathlib import Path
import tempfile

import overlap
import writers


NAMES = ('MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG')


def pending(opts, exe, change=None, name=None, installed=0, clean=None):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), exe, opts.trace_env, False, seed=opts.io_seed)
        cmd, _ = writers.prepare(r, 'merge-pending')
        tip = r.oid()
        if not change:
            result = r.run(cmd, exe=exe)
            if result.returncode:
                raise RuntimeError(('pending merge failed', result.stderr[:200]))
        else:
            target = r.dot/name
            if change in ('replace', 'edit', 'remove'):
                target.write_bytes(b'mine\n')
            gate = 'after-exclusive ' + NAMES[installed-1] if installed else 'after-create MERGE_MSG.lock'
            if change == 'last-create':
                gate = 'before-exclusive ' + name
            peer = None

            def edit():
                nonlocal peer
                if change == 'draft':
                    lock = r.dot/(name + '.lock')
                    lock.write_bytes(b'X' * lock.stat().st_size)
                    return
                if change == 'remove':
                    target.unlink()
                    return
                if change == 'replace':
                    tmp = r.dot/'peer'
                    tmp.write_bytes(target.read_bytes())
                    tmp.replace(target)
                elif change == 'edit':
                    old = target.stat()
                    target.write_bytes(b'peer\n')
                    os.utime(target, ns=(old.st_atime_ns, old.st_mtime_ns))
                else:
                    target.write_bytes(b'peer\n')
                peer = target.stat().st_ino, target.read_bytes()

            status = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, receipt=edit, success=(False, True))
            error = b'rename to' if change == 'last-create' else b'changed during merge publication'
            if status != (128, 0) or r.errors or error not in r.gated_stderr:
                raise RuntimeError(('unreported merge marker race', status, r.errors, r.gated_stderr[:200]))
            expected = dict(list(clean[0].items())[:installed])
            if peer:
                if target.stat().st_ino != peer[0]:
                    raise RuntimeError('peer marker replaced')
                expected[name] = peer[1]
        writers.check_locks(r)
        r.git('fsck --full --strict')
        if r.oid() != tip or r.oid('ORIG_HEAD') != tip:
            raise RuntimeError('pending merge moved HEAD')
        markers = {key: (r.dot/key).read_bytes() for key in NAMES if (r.dot/key).exists()}
        outputs = r.oid('AUTO_MERGE'), r.git('ls-files -s'), (r.root/'three').read_bytes()
        if change and (markers != expected or outputs != clean[1]):
            raise RuntimeError(('wrong partial merge', markers, expected))
        return markers, outputs


def trials(opts, case):
    clean = pending(opts, opts.upstream)
    if len(clean[0]) != 3 or pending(opts, opts.fori) != clean:
        raise RuntimeError('pending merge differs from Git')
    print('verified pending merge markers, tree, index and worktree', flush=True)
    if opts.fori == opts.upstream:
        return
    for installed in (1, 2):
        yield ('published', installed), partial(pending, opts, opts.fori, 'create', 'MERGE_HEAD', installed, clean)
    for i, name in enumerate(NAMES):
        yield (name, 'last-create'), partial(pending, opts, opts.fori, 'last-create', name, i, clean)
        for installed in range(i + 1):
            for change in ('create', 'draft', 'replace', 'edit', 'remove'):
                if not i and change not in ('create', 'draft'):
                    continue  # An existing MERGE_HEAD precludes starting the merge.
                if change == 'draft' and name == 'MERGE_MSG' and not installed:
                    continue  # The last draft is still empty at create.
                yield (name, installed, change), partial(pending, opts, opts.fori, change, name, installed, clean)
