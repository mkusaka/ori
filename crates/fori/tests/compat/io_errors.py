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
        path = re.sub(r'(0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}(?=\.ref(?:\.lock)?$)', r'\1#', path)
        path = re.sub(r'(ref_migration\.|\.fori-stage-|\.fori-retired-)\d+-\d+', r'\1#', path)
        path = re.sub(r'(^|/)(\.fori-(?:apply|resolution|old|new)-)[0-9a-f]+(?:-\d+)?$', r'\1\2#', path)
        path = re.sub(r'(^|/)git-blob-[a-zA-Z0-9]{6}/', r'\1git-blob-#/', path)
        counts[op] += 1
        if table_unlink(op, path):
            counts[op, path] += 1
            yield op, counts[op, path], path
        else:
            yield op, counts[op], path


# Exercise both the midpoint and a data write, not just metadata setup.
FULL_DISK = {'clone-local': '../copy/two', 'fetch': '.git/FETCH_HEAD',
             'gc-full': '.git/objects/pack/tmp', 'linked-add': '../linked/two'}


def run(trace, base, root, args, env, data, site, writer, *, full=False):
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
        if full:
            assert op == 'write' and error == errno.ENOSPC
            env['OV_IO_FULL'] = '1'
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
    if (getenv("OV_IO_FULL")) {
        if (write(fd,"a",1) != 1) return 5;
        if (write(fd,"b",1) != -1 || errno != ENOSPC) return 6;
        return write(fd,"c",1) != -1 || errno != ENOSPC;
    }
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
    with tempfile.TemporaryDirectory(dir=base) as td:
        root = Path(td)
        p, events = run(trace, root, root, [exe, 'write', 'full'], os.environ, b'',
                        ('write', 2, 'data', errno.ENOSPC), None, full=True)
        if p.returncode or len(events) != 3 or (root/'data').read_bytes() != b'a':
            raise RuntimeError('ENOSPC did not persist after the first successful write')
    print('PASS full disk control: one write succeeded, next two returned ENOSPC')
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
    index = '.git/index.lock'
    keys = list(purposes([('write', 1, index), ('write', 2, index), ('rename', 1, '.git/index'),
                          ('close', 1, index), ('write', 3, index)]))
    assert keys[0] == keys[1] != keys[4] and keys[3][2] != keys[4][2]
    apply = [('write', 1, 'two'), ('rename', 1, '.git/index'), ('rename', 2, '.git/index')]
    refresh = [('rename', 1, '.git/index'), *apply]
    assert list(purposes(refresh, 'am-apply'))[1:] == list(purposes(apply, 'am-apply'))
    counts = Counter()
    compare(128, ('retry', 1), None, (1, ('retry', 128)), counts)
    assert counts == {'both refused': 1}
    try:
        compare(128, ('retry', 1), None, (1, None), counts)
    except RuntimeError as exc:
        assert exc.args[0][0] == 'Git retry succeeded'
    else:
        raise RuntimeError('accepted a retry regression')
    print('PASS errno controls: write fsync rename link close x ENOSPC EIO; missed site and retry regression rejected', flush=True)
    return exe


def purposes(events, writer=None):
    # One index image can take several writes; a discarded lock is not a
    # publication. For reftable, identify the transaction by its update range.
    table = None
    index = 0
    counts = Counter()
    before_patch = writer == 'am-apply'
    for op, _, path in events:
        if before_patch and op == 'write' and path == 'two':
            before_patch = False
        if before_patch and path in ('.git/index.lock', '.git/index'):
            # Git refreshes before applying. Do not compare that to staging the patch.
            counts['pre', op] += 1
            yield op, path, ('pre', counts['pre', op])
            continue
        if writer == 'linked-remove' and op == 'unlink' and path in ('one', 'two', '.git'):
            # unlinkat uses bare names under the pinned checkout directory.
            path = '../linked/' + path
        if op in ('link', 'rename') and path.startswith('.git/reftable/0x') and path.endswith('.ref'):
            table = path
        if path in ('.git/reftable/tables.list.lock', '.git/reftable/tables.list') and table:
            yield op, path, table
            if op == 'rename':
                table = None
        elif writer == 'remote' and path == '.git/config.lock' and op == 'write':
            # One config replacement can be split over several writes in Git.
            yield op, path, counts['rename', path[:-5]] + 1
        elif path == '.git/index.lock' and op in ('write', 'close'):
            if op == 'write':
                index = counts['index'] + 1
            if index:
                yield op, path, index
            else:
                counts['guard'] += 1
                yield op, path, -counts['guard']
        else:
            if path == '.git/index' and op == 'rename':
                counts['index'] += 1
                index = 0
            counts[op, path] += 1
            yield op, path, counts[op, path]


def compare(code, retry_error, peer, git, counts):
    if git is None:
        if not code:
            raise RuntimeError('success without matching Git site')
        counts['unmatched'] += 1
        return
    initial, retry = git
    if not code and initial:
        raise RuntimeError(('reported success where Git failed', peer))
    if retry_error:
        if not initial:
            counts['Git not stopped'] += 1
        elif retry:
            counts['both refused'] += 1
        else:
            raise RuntimeError(('Git retry succeeded', peer, retry_error))


def replays(writer, events):
    sites = list(zip(events, purposes(events, writer), strict=True))
    if writer in FULL_DISK:
        writes = [row for row in sites if row[0][0] == 'write']
        if len(writes) < 3:
            raise RuntimeError(('no mid-command write', writer))
        middle = writes[len(writes) // 2]
        data = next((row for row in writes if row[0][2] == FULL_DISK[writer]), None)
        if not data:
            raise RuntimeError(('missing full disk target', writer, FULL_DISK[writer]))
        for site, purpose in dict.fromkeys([middle, data]):
            yield site, purpose, True
    for event, purpose in sites:
        yield event, purpose, False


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
                trials = list(replays(writer, candidate))
                if writer == 'multi-pick' and sum(
                        op == 'rename' and path == '.git/sequencer/todo' for op, _, path in candidate) != 2:
                    raise RuntimeError('missing initial or advanced sequencer todo')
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
            retries = Counter()
            for (op, nth, path), purpose, full in trials:
                for error in ((errno.ENOSPC,) if full else ERRORS):
                    planned += 1
                    site = (op, nth, path, error)
                    try:
                        code, retry_error = trial(opts, writer, io_site=site, full=full)
                        if retry_error or code == 0:
                            # Never infer optionality from a different file or an unfired error.
                            if upstream is None:
                                events = trial(opts, writer, oracle=True)
                                upstream = list(zip(events, purposes(events, writer), strict=True))
                            match = next((s for s, key in upstream if key == purpose), None)
                            if not match and code and op in ('write', 'close') and path.endswith('.lock'):
                                # Git writes these journals directly. Compare the same revision, not just the name.
                                if ((writer == 'merge-pending' and path in (
                                        '.git/MERGE_HEAD.lock', '.git/MERGE_MODE.lock', '.git/MERGE_MSG.lock'))
                                        or (writer == 'am-apply' and path.startswith('.git/rebase-apply/'))
                                        or (writer == 'bisect-start' and path.startswith('.git/BISECT_'))):
                                    key = (op, path[:-5], purpose[2])
                                    match = next((s for s, k in upstream if k == key), None)
                            if match:
                                peer = (*match, error)
                            else:
                                equivalent = not full and EQUIVALENT.get((writer, op, path))
                                if not equivalent:
                                    compare(code, retry_error, None, None, retries)
                                    passed += 1
                                    continue
                                action, target, reason = equivalent
                                match, = [s for s, _ in upstream if s[0] == action and s[2] == target]
                                peer = (*match, error)
                                print('same purpose', writer, site, peer, reason, flush=True)
                            git = trial(opts, writer, io_site=peer, oracle=True, full=full)
                            compare(code, retry_error, peer, git, retries)
                            if not code:
                                print('optional in both', writer, site, peer, flush=True)
                        passed += 1
                    except Exception as exc:
                        failures += 1
                        print('FAIL', writer, 'full disk' if full else errno.errorcode[error], site, repr(exc), flush=True)
            if retries:
                print(writer, 'retry counts', dict(retries), flush=True)
    print('I/O writers', len(opts.effects), 'planned', planned, 'passed', passed, 'failures', failures)
    return int(bool(failures))
