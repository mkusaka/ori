"""Error-site replay for faults.py. Never count an unobserved injection."""
from collections import Counter
import errno
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile

import writers

ERRORS = (errno.ENOSPC, errno.EIO)

# An equivalent failure still needs an observed, successful Git injection.
# Key by fixture, operation and exact destination, never by global ordinal.
EQUIVALENT = {
    ('fetch', 'write', '.git/refs/remotes/origin/HEAD.lock'):
        ('rename', '.git/refs/remotes/origin/HEAD', 'optional default-branch symref, not the fetched branch'),
    ('fetch', 'close', '.git/refs/remotes/origin/HEAD.lock'):
        ('rename', '.git/refs/remotes/origin/HEAD', 'closing the symref draft prevents the same optional publication'),
    ('fetch', 'close', '.git/logs/refs/remotes/origin/HEAD.lock'):
        ('rename', '.git/refs/remotes/origin/HEAD', 'log reservation failure also skips only the default-branch symref'),
}


def table_unlink(op, path):
    # Directory enumeration changes with each table's random filename.
    return op == 'unlink' and (path == 'tables.list' or re.fullmatch(r'0x[0-9a-f]+-0x[0-9a-f]+-#\.ref', path))


def sites(log, root):
    # The interposer appends fixed-size records across threads and subprocesses.
    raw = log.read_bytes()
    if len(raw) % 1024:
        raise RuntimeError('short I/O trace')
    counts = Counter()
    for i in range(0, len(raw), 1024):
        op, path = os.fsdecode(raw[i:i+1024].rstrip(b'\0')).split(' ', 1)
        if path.startswith('/'):
            path = os.path.relpath(path, root)
        path = re.sub(r'/tmp_objdir-incoming-\w+/', '/tmp_objdir-incoming/', path)
        path = re.sub(r'tmp_objdir-(?:fori-\d+-\d+|transaction-\w+)', 'tmp_objdir', path)
        path = re.sub(r'(^|/)(?:tmp_fori_\d+_\d+|tmp_(?:graph|obj)_\w+)(?= \(deleted\)$|$)', r'\1tmp', path)
        path = re.sub(r'^(two_(?:BASE|LOCAL|REMOTE|BACKUP)_)\d+(?= \(deleted\)$|$)', r'\1#', path)
        # Keep the reftable update range; only the random suffix varies.
        path = re.sub(r'(0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}(?=\.ref$)', r'\1#', path)
        path = re.sub(r'(ref_migration\.|\.fori-stage-)\d+-\d+', r'\1#', path)
        counts[op] += 1
        if table_unlink(op, path):
            counts[op, path] += 1
            yield op, counts[op, path], path
        else:
            yield op, counts[op], path


def run(trace, base, root, args, env, data, site, writer):
    log, hit = base/'io.log', base/'injected'
    log.write_bytes(b'')
    env = dict(env, **trace, OV_IO_LOG=str(log))
    if writer == 'config-edit':
        # A system shell can strip loader variables before starting the editor.
        env['GIT_EDITOR'] = shlex.join(['env', *(f'{k}={v}' for k, v in trace.items())]) + ' ' + env['GIT_EDITOR']
    if writer in writers.UNLINK_ONLY:
        env['OV_IO_UNLINK'] = '1'
    if writer == 'send-pack':
        env['OV_IO_SEND'] = '1'
    if site:
        op, nth, path, error = site
        if table_unlink(op, path):
            env['OV_IO_LEAF'] = path.replace('#', '????????')
        env.update(OV_IO_OP=op, OV_IO_NTH=str(nth), OV_IO_ERR=str(error), OV_IO_HIT=str(hit))
    p = subprocess.run(args, input=data, cwd=root, env=env, capture_output=True, timeout=60)
    events = list(sites(log, root))
    if site and (not hit.is_dir() or len(events) < nth or events[nth-1] != site[:3]):
        raise RuntimeError(('missed or shifted injection', site, events[nth-1:nth], p.stderr[:160]))
    if p.returncode < 0 or p.returncode == 125:
        raise RuntimeError(('signal or tracer failure', p.returncode, p.stderr[:160]))
    return p, events


# A visible marker alone does not prove the wrapper returned the requested
# errno. Check the caller's result, including that close consumed the fd.
CONTROL = r'''
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdio.h>
int main(int argc, char **argv) {
    if (argc == 2) {
        /* Same edit as the shell fixture, but with an observable write and close. */
        const char text[] = "[edited]\n value = saved\n";
        int fd = open(argv[1],O_WRONLY|O_APPEND);
        return fd < 0 || write(fd,text,sizeof text-1) != sizeof text-1 || close(fd);
    }
    int fd = open("data",O_CREAT|O_WRONLY|O_TRUNC,0600);
    if (fd < 0) return 2;
    const char *op = argv[1];
    int result = !strcmp(op,"write") ? write(fd,"x",1) :
                 !strcmp(op,"close") ? close(fd) :
                 !strcmp(op,"fsync") ? fsync(fd) :
                 !strcmp(op,"rename") ? rename("data","new") : link("data","new");
    if (result != -1 || errno != atoi(argv[2])) return 3;
    if (!strcmp(op,"close") && (fcntl(fd,F_GETFD) != -1 || errno != EBADF)) return 4;
    return 0;
}
'''


def controls(trace, base):
    exe = base/'control'
    subprocess.run(['cc', '-x', 'c', '-', '-o', exe], input=CONTROL.encode(), check=True)
    for op in ('write', 'fsync', 'rename', 'link', 'close'):
        for error in ERRORS:
            with tempfile.TemporaryDirectory(dir=base) as td:
                root = Path(td)
                path = 'new' if op in ('rename', 'link') else 'data'
                p, _ = run(trace, root, root, [exe, op, str(error)], os.environ, b'', (op, 1, path, error), None)
                if p.returncode or (root/'new').exists() or (root/'data').read_bytes():
                    raise RuntimeError(('failed I/O control', op, error, p.returncode))
    # A crash or a nonzero exit at a different site is not proof of injection.
    with tempfile.TemporaryDirectory(dir=base) as td:
        root = Path(td)
        try:
            run(trace, root, root, [exe, 'write', str(errno.EIO)], os.environ, b'',
                ('write', 2, 'data', errno.EIO), None)
        except RuntimeError as exc:
            if exc.args[0][0] != 'missed or shifted injection':
                raise
        else:
            raise RuntimeError('accepted an unfired injection')
    print('PASS errno controls: write fsync rename link close x ENOSPC EIO; missed site rejected', flush=True)
    return exe


def effects(opts, trial):
    import overlap
    failures = planned = passed = 0
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        opts.trace_env = overlap.build_trace(base, io_errors=True)
        for exe in (opts.upstream, opts.fori):
            overlap.require_dynamic(exe, opts.trace_env, base)
        opts.io_editor = controls(opts.trace_env, base)
        # Reuse the overlap identity and dates: am must reconstruct the exact tip.
        algorithm, refs = opts.kind.split('-')
        opts.io_seed = overlap.Repo(base/'seed', opts.upstream, {}, refs == 'reftable', algorithm=algorithm)
        for writer in opts.effects:
            try:
                candidate = trial(opts, writer)
                if not candidate:
                    raise RuntimeError('no interposed I/O sites')
                if writer == 'reset-hard' and any(op == 'write' and path == 'one' for op, _, path in candidate):
                    raise RuntimeError('unnecessary reset write risks truncating an unchanged file')
                if writer == 'repack-bitmap' and not any(op == 'link' and path.endswith('.bitmap')
                                                        and i >= 2 and candidate[i-2][0] == 'fsync'
                                                        for i, (op, _, path) in enumerate(candidate)):
                    raise RuntimeError('missing bitmap sync before installation')
                if writer == 'graph-expire' and sum(op == 'close' and path.endswith('/commit-graph-chain.lock')
                                                    for op, _, path in candidate) < 2:
                    raise RuntimeError('missing graph publication or cleanup guard close')
            except Exception as exc:
                failures += 1
                print('FAIL', writer, 'baseline', repr(exc), flush=True)
                continue
            print(writer, opts.kind, 'baseline', dict(Counter(s[0] for s in candidate)), flush=True)
            upstream = None
            seen = Counter()
            for op, nth, path in candidate:
                seen[op, path] += 1
                for error in ERRORS:
                    planned += 1
                    site = (op, nth, path, error)
                    try:
                        code, retry_error = trial(opts, writer, io_site=site)
                        if retry_error and code == 0:
                            print('retry failed', writer, site, retry_error, flush=True)
                        if code == 0:
                            # Never infer optionality from a different file or an unfired error.
                            if upstream is None:
                                upstream = trial(opts, writer, oracle=True)
                            matches = [s for s in upstream if s[0] == op and s[2] == path]
                            if len(matches) >= seen[op, path]:
                                peer = (*matches[seen[op, path]-1], error)
                            else:
                                equivalent = EQUIVALENT.get((writer, op, path))
                                if not equivalent:
                                    raise RuntimeError('success without matching Git site')
                                action, target, reason = equivalent
                                match, = [s for s in upstream if s[0] == action and s[2] == target]
                                peer = (*match, error)
                                print('same purpose', writer, site, peer, reason, flush=True)
                            if trial(opts, writer, io_site=peer, oracle=True) != 0:
                                raise RuntimeError(('reported success where Git failed', peer))
                            print('optional in both', writer, site, peer, flush=True)
                        if retry_error:
                            raise RuntimeError(retry_error)
                        passed += 1
                    except Exception as exc:
                        failures += 1
                        print('FAIL', writer, errno.errorcode[error], site, repr(exc), flush=True)
    print('I/O writers', len(opts.effects), 'planned', planned, 'passed', passed, 'failures', failures)
    return int(bool(failures))
