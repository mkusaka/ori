"""Prove which fast-import checkpoint, if any, exported its marks."""
import errno
from functools import partial
import os
from pathlib import Path
import select
import subprocess
import tempfile

import io_errors as io
import overlap
import writers


SECOND = b'blob\nmark :2\ndata 3\nabc\ndone\n'


def peer(r, args, first, path, change, expected):
    # The flushed progress response is a barrier, not a delay or a timestamp heuristic.
    with subprocess.Popen(args, cwd=r.root, env=r.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            child.stdin.write(first + b'progress saved\n\n')
            child.stdin.flush()
            if not select.select([child.stdout], [], [], 30)[0] or child.stdout.readline() != b'progress saved\n':
                raise RuntimeError('missing checkpoint barrier')
            if path.read_bytes() != expected or r.git('rev-parse imported') != expected.split()[1]:
                raise RuntimeError('wrong first checkpoint')
            original = path.stat()
            other = r.base/'other'
            other.write_bytes(expected.replace(b':1 ', b':3 '))
            if change == 'replace':
                other.write_bytes(expected)
                other.replace(path)
            elif change == 'edit':
                path.write_bytes(other.read_bytes())
                os.utime(path, ns=(original.st_atime_ns, original.st_mtime_ns))
            elif change == 'remove':
                path.unlink()
            elif change == 'symlink':
                path.unlink()
                path.symlink_to(other)
            elif change == 'locked':
                path.with_suffix('.lock').write_bytes(b'peer lock\n')
            else:
                raise ValueError(change)
            before = image(path), image(other), image(path.with_suffix('.lock'))
            _, stderr = child.communicate(SECOND, timeout=30)
        finally:
            if child.poll() is None:
                child.kill()
        if (child.returncode != 128 or not stderr or before != (image(path), image(other), image(path.with_suffix('.lock')))):
            raise RuntimeError(('lost checkpoint peer', change, child.returncode, stderr[:180]))
        if change == 'locked':
            path.with_suffix('.lock').unlink()


def image(path):
    if not os.path.lexists(path):
        return None
    meta = path.lstat()
    return meta.st_dev, meta.st_ino, meta.st_mode, os.readlink(path) if path.is_symlink() else path.read_bytes()


def checkpoint(opts, exe, expected=None, change=None, site=None, full=False, alias=False):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), exe, {}, False, seed=opts.io_seed)
        cmd, data = writers.prepare(r, 'import-checkpoint')
        args = overlap.argv(exe, cmd)
        first = data.removesuffix(b'done\n')
        r.git('branch keep-tip')
        path = r.base/'marks'
        if alias:
            path.symlink_to('saved')
        path.write_bytes(b':99 '+r.git('rev-parse HEAD')+b'\n')
        old = image(path)
        if change:
            peer(r, args, first, path, change, expected)
        else:
            result, events = io.run(opts.trace_env, r.base, r.root, args, r.env, first + SECOND, site,
                                    'import-checkpoint', full=full)
        tip = r.git('rev-parse refs/heads/imported')
        current = b':1 '+tip+b'\n'
        if (expected is not None and current != expected) or r.git('reflog --format=%H refs/heads/imported') != tip:
            raise RuntimeError('wrong imported commit or duplicated publication')
        if os.path.lexists(r.base/'marks.lock') or r.oid() != r.oid('keep-tip'):
            raise RuntimeError('stranded export guard or changed main')
        writers.check_locks(r)
        if opts.kind.endswith('reftable'):
            writers.check_listed_tables(r)
        r.git('fsck --full --strict')
        if change:
            return
        if site is None:
            final = current+b':2 '+r.git('hash-object --stdin', b'abc')+b'\n'
            if (result.returncode or path.read_bytes() != final or path.is_symlink() != alias
                    or (alias and os.readlink(path) != 'saved')):
                raise RuntimeError(('wrong complete marks export', result.returncode, result.stderr[:180]))
            return current, events
        if full:
            errors = [line for line in result.stderr.splitlines() if line.startswith(b'error: ')]
            if (result.returncode != 1 or len(errors) != 2 or not errors[1].startswith(b'error: cannot write marks ')
                    or b'automatic reftable compaction failed' not in result.stderr):
                raise RuntimeError(('lost checkpoint or marks error', site, result.returncode, errors))
        elif result.returncode != 128 or b'marks' not in result.stderr:
            raise RuntimeError(('ignored failed export', site, result.returncode, result.stderr[:180]))
        if site[0] == 'write':
            writes = [event for event in events if event[0::2] == ('write', '../marks.lock')]
            if not writes or writes[-1] != events[-1] or (not full and writes[-1] != site[:3]) or (full and len(writes) != 1):
                raise RuntimeError(('unexpected writes after failed marks export', site, events))
        # The two writes in a checkpoint stream are different generations, not retries.
        previous = [event for event in events[:site[1]-1] if event[2] == site[2]]
        if full or not previous:
            if image(path) != old:
                raise RuntimeError('failed first export lost the pre-existing marks file')
        elif len(previous) != 1 or path.is_symlink() or path.read_bytes() != current:
            raise RuntimeError('failed second export lost the first checkpoint')


def trials(opts, case):
    expected, _ = checkpoint(opts, opts.upstream)
    _, events = checkpoint(opts, opts.fori, expected)
    for exe in (opts.upstream, opts.fori):
        checkpoint(opts, exe, expected, alias=True)
    print('verified two marks generations and relative alias', case, flush=True)
    if opts.fori == opts.upstream:
        return
    run = partial(checkpoint, opts, opts.fori, expected)
    for change in ('replace', 'edit', 'remove', 'symlink', 'locked'):
        yield change, partial(run, change=change)
    for op, name in (('write', '../marks.lock'), ('close', '../marks.lock'), ('rename', '../marks')):
        first, last = [event for event in events if event[0] == op and event[2] == name]
        for event in (first, last):
            for error in io.ERRORS:
                site = (*event, error)
                yield site, partial(run, site=site)
    if opts.kind.endswith('reftable'):
        # Select the compaction write after the import's list publication, not the transaction itself.
        moves = [i for i, event in enumerate(events) if event[0::2] == ('rename', '.git/reftable/tables.list')]
        start, stop = moves
        write, = [event for event in events[start+1:stop] if event[0::2] == ('write', '.git/reftable/tmp')]
        site = (*write, errno.ENOSPC)
        yield ('persistent', site), partial(run, site=site, full=True)
