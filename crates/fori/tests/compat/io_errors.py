"""Error-site replay for faults.py. Never count an unobserved injection."""
from collections import Counter
from contextlib import nullcontext
import errno
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile

import clone_faults
import gc_faults
import late_retry
import linked_sites
import module_guard
import module_retirement
import push_faults
import reset_faults
import retry_tables
import trailer_faults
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


PUSH_CLOSE = ('../source/.git/objects/maintenance.lock', '.git/refs/remotes/origin/published.lock',
              '.git/logs/refs/remotes/origin/published.lock', '.git/logs/refs/remotes/origin/published')
ROLLUP_LOCKS = ('.git/objects/pack/multi-pack-index.lock',
                '.git/objects/pack/multi-pack-index.d/multi-pack-index-chain.lock')
RETIRED = '.git/.fori-stage-#/retired'


def absorption_site(writer, op, path):
    return writer in ('module-absorb', 'module-rm-embedded') and (op, path) in (
        ('write', 'sub/.git/config.lock'), ('close', 'sub/.git/config.lock'),
        ('write', 'sub/tmp'), ('close', 'sub/tmp'), ('unlink', 'sub/tmp'),
        ('rename', '.git/modules/sub'), ('link', 'sub/.git'), ('rename', '.git/modules/sub/config'))


def rerere_record_site(writer, op, path):
    return writer == 'rerere-record' and (op, path) in (
        ('write', '.git/MERGE_RR.lock'), ('close', '.git/MERGE_RR.lock'), ('rename', '.git/MERGE_RR'))


def reset_table_site(opts, writer, path):
    return (writer in ('reset-keep', 'reset-merge') and path.startswith('.git/reftable/')
            and opts.fori != opts.upstream)


def retired_unlink(op, path):
    return op == 'unlink' and (path == RETIRED or path.startswith(RETIRED + '/'))


def unordered_leaf(op, path):
    # Loose publication order follows a hash map; target the actual object.
    if op == 'link' and re.fullmatch(r'[0-9a-f]{38}|[0-9a-f]{62}', path):
        return True
    if op == 'close' and re.fullmatch(r'\.git/reftable/0x[0-9a-f]+-0x[0-9a-f]+-#\.ref\.lock', path):
        return True
    if op == 'close' and path.removesuffix(' (deleted)') in ('.git/refs/stash.lock', '.git/logs/refs/stash.lock'):
        return True
    if op == 'rename' and path == '.git/refs/stash':
        return True
    # Journal retirement walks a directory, after an optional index refresh.
    if op == 'close' and path.startswith(('.git/rebase-merge/', '.git/rebase-apply/', '.git/sequencer/')):
        return path.endswith('.lock')
    if retired_unlink(op, path):
        return True
    # Keep the path-local numbering of maintenance and tracking closes.
    if op == 'close' and (path in PUSH_CLOSE or path == '.git/reftable/tmp'):
        return True
    # Directory enumeration changes with each table's random filename.
    return op == 'unlink' and (path == 'tables.list' or re.fullmatch(r'0x[0-9a-f]+-0x[0-9a-f]+-#\.ref', path))


def push_closes(plans, exe, events, site):
    # The sender can close tables.list.lock twice in succession. A shifted
    # receiver close can leave both the target ordinal and pathname unchanged.
    if site is None:
        closes = [event for event in events if event[0] == 'close']
        maintenance = ('close', 1, PUSH_CLOSE[0])
        remote = push_faults.receiver_close(events)
        sender = [i for i, (_, _, path) in enumerate(closes) if path.startswith('.git/')]
        if (closes.count(maintenance) != 1 or closes.count(remote) != 1
                or closes.index(maintenance) != closes.index(remote) + 1 or not sender
                or sender != list(range(closes.index(maintenance)+1, len(closes)))):
            raise RuntimeError(('unexpected receiver close order', closes))
        if plans.setdefault(exe, closes) != closes:
            raise RuntimeError(('changed push close baseline', plans[exe], closes))
        return
    op, nth, path, _ = site
    if op != 'close':
        return
    expected = plans[exe]
    if unordered_leaf(op, path):
        # The interposer only records matching paths for a leaf-local trial.
        expected = [event for event in expected if event[2] == path]
    if nth < 1 or nth > len(expected) or expected[nth-1] != site[:3] or events[:nth] != expected[:nth]:
        raise RuntimeError(('shifted push close prefix', site, expected[:nth], events[:nth]))


def tracking_trace(client, events, site):
    # Report only closes through the actual hit, never the error cleanup tail.
    prefix = events[:site[1]]
    maintenance, = (i for i, (_, _, path) in enumerate(prefix, 1) if path == PUSH_CLOSE[0])
    locks = [i for i, (_, _, path) in enumerate(prefix, 1) if path == push_faults.LOCK]
    print('tracking close trace', client, site, 'maintenance', maintenance, 'list', locks, flush=True)


def check_module_add(events):
    # A helper-only trace can contain config writes but miss both indexes.
    missing = {'sub/two', '.git/modules/sub/index.lock', '.git/index.lock', '.gitmodules.lock'}
    missing.difference_update(path for op, _, path in events if op == 'write')
    if missing:
        raise RuntimeError(('missing Git submodule writer sites', sorted(missing)))


def records(log, root):
    # The interposer appends fixed-size records across threads and subprocesses.
    raw = log.read_bytes()
    if len(raw) % 1024:
        raise RuntimeError('short I/O trace')
    for i in range(0, len(raw), 1024):
        op, path = os.fsdecode(raw[i:i+1024].rstrip(b'\0')).split(' ', 1)
        yield op, os.path.relpath(path, root) if path.startswith('/') else path


def sites(log, root, writer=None, *, unwind=None):
    counts = Counter()
    for op, path in records(log, root):
        if writer == trailer_faults.WRITER:
            counts[op] += 1
            yield op, counts[op], trailer_faults.target(op, path)
            continue
        if writer == 'gc-full':
            if (re.fullmatch(r'write:(?:format|buffer:[1-9][0-9]*)', op)
                    and re.fullmatch(r'\.git/(?:info/refs|objects/info/packs)_\w{6}', path)):
                op = 'write'
            elif (unwind is not None and unwind <= counts['close'] < 22
                  and re.fullmatch(r'close:unlinked:[1-9][0-9]*', op)
                  and re.fullmatch(r'\.git/objects/pack/tmp_fori_[1-9][0-9]*_[0-9]+', path)):
                op = 'close'
            elif ':' in op:
                if not (re.fullmatch(r'\.git/objects/pack/tmp_(?:fori_\d+_\d+|(?:pack|idx|rev)_\w{6})', path)
                        and re.fullmatch(r'(write|fsync|close):[0-9]+', op)):
                    raise RuntimeError(('invalid GC draft record', op, path))
                op = op.partition(':')[0]
            path = re.sub(r'^(\.git/(?:objects/pack/tmp_(?:pack|idx|rev)|info/refs|objects/info/packs)_)\w{6}$',
                          r'\1#', path)
        path = re.sub(r'/tmp_objdir-incoming-\w+/', '/tmp_objdir-incoming/', path)
        path = re.sub(r'tmp_objdir-(?:fori-\d+-\d+|transaction-\w+)', 'tmp_objdir', path)
        path = re.sub(r'(^|/)(?:tmp_fori_\d+_\d+|tmp_(?:graph|obj)_\w+)(?= \(deleted\)$|$)', r'\1tmp', path)
        path = re.sub(r'^(two_(?:BASE|LOCAL|REMOTE|BACKUP)_)\d+(?= \(deleted\)$|$)', r'\1#', path)
        path = re.sub(r'^\.git/next-index-\d+\.lock$', '.git/next-index-#.lock', path)
        # Keep the reftable update range; only the random suffix varies.
        path = re.sub(r'(0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}(?=\.ref(?:\.lock)?$)', r'\1#', path)
        path = re.sub(r'(0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}\.temp\.\w+$', r'\1#.temp', path)
        # Git's mkdtemp is distinct from the native pid-counter stage. Keep the full child path.
        path = re.sub(r'^\.git/ref_migration\.[A-Za-z0-9]{6}/', '.git/ref_migration.XXXXXX/', path)
        path = re.sub(r'(ref_migration\.|\.fori-stage-|\.fori-retired-)\d+-\d+', r'\1#', path)
        path = re.sub(r'(^|/)(\.fori-(?:apply|resolution|old|new)-)[0-9a-f]+(?:-\d+)?$', r'\1\2#', path)
        path = re.sub(r'^((?:\.git/(?:remotes|branches)/)?\.migrated-)\d+-\d+$', r'\1#', path)
        path = re.sub(r'(^|/)git-blob-[a-zA-Z0-9]{6}/', r'\1git-blob-#/', path)
        path = re.sub(r'(^|/)\.merge_file_[0-9a-z]{6}$', r'\1.merge_file_#', path)
        counts[op] += 1
        if unordered_leaf(op, path):
            counts[op, path] += 1
            yield op, counts[op, path], path
        else:
            yield op, counts[op], path


# Require the distinguishing data write even if the fixture changes.
FULL_DISK = {'clone-local': '../copy/two', 'fetch': '.git/FETCH_HEAD',
             'gc-full': '.git/objects/pack/tmp', 'linked-add': '../.fori-stage-#/.fori-stage-#/two',
             'checkout-merge': 'two', 'merge-autostash': 'two', 'stash-untracked': 'two',
             'pop-untracked': 'extra', 'reset-keep': 'three', 'reset-merge': 'three',
             'smudge': 'three', 'module-absorb': 'sub/.git/config.lock',
             'sparse-dirty': '.git/index.lock', 'push-quiet': 'two', 'pop-quiet': 'extra',
             'pull-auto': 'two', 'rebase-auto': 'two', 'fetch-shallow': '.git/shallow.lock',
             'merge-content': 'two', 'repack-rollup': '.git/objects/pack/multi-pack-index.d/multi-pack-index-chain.lock'}


def check_receiver(events, objects):
    # The local receiver moves each loose object through two quarantine levels.
    incoming = '../source/.git/objects/tmp_objdir-incoming/'
    roots = (incoming + 'tmp_objdir/', incoming, './objects/')
    paths = [path for op, _, path in events if op == 'link' and path.startswith(roots)]
    expected = [root + oid[:2] + '/' + oid[2:] for root in roots for oid in objects]
    if Counter(paths) != Counter(expected) or not any(op == 'send' for op, _, _ in events):
        raise RuntimeError(('incomplete send-pack socket or receiver trace', paths))


def run(trace, base, root, args, env, data, site, writer, *, full=False):
    log, hit = base/'io.log', base/'injected'
    # A helper can exit 125 on a failed mkdir without its parent propagating that status.
    if site and os.path.lexists(hit):
        raise RuntimeError(('preexisting injection marker', site))
    log.write_bytes(b'')
    env = dict(env, **trace, OV_IO_LOG=str(log))
    if writer == 'config-edit':
        # A system shell can strip loader variables before starting the editor.
        env['GIT_EDITOR'] = shlex.join(['env', *(f'{k}={v}' for k, v in trace.items())]) + ' ' + env['GIT_EDITOR']
    if writer in writers.UNLINK_ONLY:
        env['OV_IO_UNLINK'] = '1'
    if writer in ('linked-remove', 'module-rm-populated', 'module-rm-embedded'):
        # Keep pinned private-directory unlinks distinct from live names.
        env['OV_IO_UNLINK_AT'] = '1'
    if writer == 'send-pack':
        env['OV_IO_SEND'] = '1'
    if site:
        op, nth, path, error = site
        if full:
            assert ((op == 'write' and error == errno.ENOSPC)
                    or (writer in ('linked-update', 'merge-relink') and op == 'rename' and error == errno.ENOSPC)
                    or (writer == 'linked-remove' and retired_unlink(op, path))
                    or (writer in ('merge-driver', 'commit-staged') and op == 'unlink'))
            env['OV_IO_FULL'] = '1'
        if unordered_leaf(op, path):
            leaf = path.replace(RETIRED, '.git/.fori-stage-*-*/retired').replace('#', '????????')
            if path == '.git/reftable/tmp':
                leaf = '.git/reftable/tmp_fori_*'
            if op in ('close', 'rename') or retired_unlink(op, path):
                leaf = os.path.normpath(root / leaf)
            env['OV_IO_LEAF'] = leaf
        env.update(OV_IO_OP=op, OV_IO_NTH=str(nth), OV_IO_ERR=str(error), OV_IO_HIT=str(hit))
    if site and sys.platform == 'linux' and module_guard.selected(writer, op, path):
        p = module_guard.run(args, data, root, env, hit, live=path == module_guard.LOCK)
    else:
        p = subprocess.run(args, input=data, cwd=root, env=env, capture_output=True, timeout=60)
    unwind = site[1] if site and env.get('OV_IO_GC_DRAFTS') == 'close' else None
    events = list(sites(log, root, writer, unwind=unwind))
    if not site and not p.returncode and 'DYLD_INSERT_LIBRARIES' in trace:
        if writer in ('push', 'send-pack') and not any(
                op == 'link' and '../source/.git/objects/' in path for op, _, path in events):
            raise RuntimeError('missing receiver object link')
        if writer == 'external-diff' and not any(op == 'write' and 'git-blob-' in path for op, _, path in events):
            raise RuntimeError('missing external diff input write')
    if not site and not p.returncode and writer == 'clone-claimed' and not any(
            op == 'link' and path.endswith('.pack') for op, _, path in events):
        raise RuntimeError('missing clone pack link')
    if site and (hit.is_symlink() or not hit.is_dir() or len(events) < nth or events[nth-1] != site[:3]):
        raise RuntimeError(('missed or shifted injection', site, events[nth-1:nth], p.stderr[:160],
                            'returncode', p.returncode, 'events', len(events)))
    if site and writer == 'linked-remove' and retired_unlink(op, path):
        paths = list(records(log, root))
        if nth != 1 or len(paths) != 2 or paths[0] != paths[1]:
            raise RuntimeError(('expected a single retry of the same retired path', paths))
    if p.returncode < 0 or p.returncode == 125:
        raise RuntimeError(('signal or tracer failure', p.returncode, p.stderr[:160],
                            'events', len(events), 'last', events[-3:]))
    return p, events


def paired_rename(trace, root, args, env, first, second):
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        again = base/'restore-failed'
        result, events = run(trace, base, root, args, dict(env, OV_IO_AGAIN=str(again)), b'',
                             (*second, errno.ENOSPC), 'linked-update', full=True)
        restore = ('rename', second[1] + 1, first[2])
        if not again.is_dir() or events != [first, second, restore]:
            raise RuntimeError(('missed or shifted paired rename', events))
        return result, events


def fallback_fault(trace, root, args, env, second, restore, op, leaf, error):
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        again, hit = base/'restore-failed', base/'fallback-failed'
        env = dict(env, OV_IO_AGAIN=str(again), OV_IO_FOLLOW=op, OV_IO_FOLLOW_LEAF=str(leaf),
                   OV_IO_FOLLOW_ERR=str(error), OV_IO_FOLLOW_HIT=str(hit), OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        result, events = run(trace, base, root, args, env, b'', (*second, errno.ENOSPC), 'merge-relink', full=True)
        if (not again.is_dir() or not hit.is_dir() or events[-3:-1] != [second, ('rename', second[1]+1, restore)]
                or events[-1][:2] != (op, 1)):
            raise RuntimeError(('missed compensation or fallback', events))
        return result, events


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
    if (argc == 7 || argc == 6) {
        for (int i = 3; i < argc; i++) {
            int fd = open(argv[i],O_CREAT|O_WRONLY,0600);
            if (fd < 0) return 7;
            int rc = close(fd);
            if (i == atoi(argv[1]) ? (rc != -1 || errno != atoi(argv[2])) : rc != 0) return 8;
        }
        return 0;
    }
    if (argc == 2) {
        /* Same edit as the shell fixture, but with an observable write and close. */
        const char text[] = "[edited]\n value = saved\n";
        int fd = open(argv[1],O_WRONLY|O_APPEND);
        return fd < 0 || write(fd,text,sizeof text-1) != sizeof text-1 || close(fd);
    }
    if (argc == 3 && !strcmp(argv[1],"tracer")) {
        int fd = open(argv[2],O_CREAT|O_WRONLY|O_EXCL,0600);
        if (fd < 0 || write(fd,"x",1) != 1 || close(fd)) return 2;
        return 125;
    }
    if (argc == 3 && (!strcmp(argv[1],"guard") || !strcmp(argv[1],"live-guard"))) {
        int live = !strcmp(argv[1],"live-guard");
        int fd = open(argv[2],O_CREAT|O_WRONLY|O_EXCL,0600);
        if (fd < 0 || (!live && unlink(argv[2]))) return 2;
        if (close(fd) != -1 || errno != EIO) return 3;
        if (fcntl(fd,F_GETFD) != -1 || errno != EBADF) return 4;
        return live && unlink(argv[2]);
    }
    if (argc == 3 && !strcmp(argv[1],"resolve")) {
        /* Statuses 1..128 mean a usable conflict image, not a failed driver. */
        const char text[] = "resolved\n";
        char *output = realpath(argv[2],NULL);
        if (!output || setenv("OV_IO_DRIVER_OUTPUT",output,1)) return 131;
        free(output);
        int fd = open(argv[2],O_WRONLY|O_TRUNC);
        if (fd < 0) return 131;
        if (write(fd,text,sizeof text-1) != sizeof text-1) return 129;
        return close(fd) ? 130 : 0;
    }
    if (argc == 3 && !strcmp(argv[1],"observe")) {
        int input = open(argv[2],O_RDONLY);
        if (input < 0) return 4;
        int fd = open("out/observed",O_WRONLY|O_TRUNC|O_CREAT,0666);
        if (fd < 0) return 4;
        char buf[4096];
        ssize_t n;
        while ((n = read(input,buf,sizeof buf)) > 0)
            if (write(fd,buf,n) != n) return 2;
        if (close(fd)) return 3;
        return n < 0 || close(input);
    }
    if (argc == 3 && !strcmp(argv[1],"writeback")) {
        /* Shell redirection can hide a failed close from the caller. */
        const char text[] = "tool edit\n";
        int fd = open(argv[2],O_WRONLY|O_TRUNC);
        if (fd < 0) return 4;
        if (write(fd,text,sizeof text-1) != sizeof text-1) return 2;
        return close(fd) ? 3 : 0;
    }
    int fd = open("data",O_CREAT|O_WRONLY|O_TRUNC,0600);
    if (fd < 0) return 2;
    if (getenv("OV_IO_AGAIN")) {
        if (close(fd) || rename("data","first")) return 7;
        if (rename("first","second") != -1 || errno != ENOSPC) return 8;
        if (rename("backup","first") != -1 || errno != ENOSPC) return 9;
        const char *next = getenv("OV_IO_FOLLOW");
        if (!next) return 0;
        int result = linkat(AT_FDCWD,"backup",AT_FDCWD,"work",0);
        if (!strcmp(next,"unlink")) {
            if (result) return 10;
            result = unlinkat(AT_FDCWD,"backup",0);
        }
        return result != -1 || errno != atoi(argv[2]);
    }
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


def check_table_inventory(base):
    from types import SimpleNamespace
    r = SimpleNamespace(dot=base)
    tables = base/'reftable'
    tables.mkdir()
    first = '0x000000000001-0x000000000005-11111111.ref'
    other = first.replace('11111111.ref', '22222222.ref')
    (tables/first).touch()
    missing = other.replace('000005-', '000006-')
    for entries in ([first], [first, first], [first, missing], [other], [first, other], [first]):
        if entries == [first, other]:
            (tables/other).touch()
        (tables/'tables.list').write_text(''.join(name + '\n' for name in entries))
        valid = entries == [first] and not (tables/other).exists()
        try:
            writers.check_listed_tables(r)
        except RuntimeError:
            if valid:
                raise
        else:
            if not valid:
                raise RuntimeError(('accepted inconsistent table inventory', entries))
    (tables/other).unlink()
    (tables/'tables.list').write_text(first + '\n')
    for name in (first, 'tables.list'):
        path = tables/name
        saved = path.with_suffix('.saved')
        path.rename(saved)
        path.symlink_to(saved)
        try:
            writers.check_listed_tables(r)
        except RuntimeError:
            pass
        else:
            raise RuntimeError(('accepted redirected table inventory', name))
        saved.replace(path)


def check_retry_tables():
    import retry_tables as rt
    from copy import deepcopy
    from types import SimpleNamespace

    root = '.git/reftable/'
    tmp, lock = root+'tmp', root+'tables.list.lock'
    def table(a, b):
        return f'{root}0x{a:012x}-0x{b:012x}-#.ref'
    append = [('write', 1, tmp), ('link', 1, table(11, 11)), ('rename', 1, root+'tables.list')]
    late = [('close', 1, table(11, 11)+'.lock'), ('close', 1, table(10, 10)+'.lock'),
            ('close', 3, lock), ('write', 2, tmp), ('write', 3, lock), ('write', 4, lock),
            ('write', 5, lock), ('close', 4, lock), ('close', 1, tmp),
            ('link', 2, table(10, 11)), ('rename', 2, root+'tables.list')]
    trace = append + late + [('write', 6, 'three')]
    if rt.final_compaction('merge-pending', trace) != set(late):
        raise RuntimeError('confused merge publication with compaction')
    for i in range(1, len(trace)-1):
        op, n, path = trace[i]
        for replacement in ([], [trace[i]]*2, [(op, n+1, path)], [(op, n, path+'.wrong')]):
            try:
                rt.final_compaction('merge-pending', trace[:i] + replacement + trace[i+1:])
            except RuntimeError:
                continue
            raise RuntimeError(('accepted damaged compaction trace', trace[i], replacement))

    trace = [('write', n, tmp if n <= 2 else lock) for n in range(1, 8)]
    trace += [('close', 1, lock), ('close', 1, tmp), ('link', 1, table(6, 6)),
              ('close', 2, tmp), ('link', 2, table(7, 7)), ('rename', 1, root+'tables.list'),
              ('close', 1, table(6, 6)+'.lock'), ('close', 1, table(5, 5)+'.lock'),
              ('close', 1, table(1, 4)+'.lock'), ('close', 7, lock), ('write', 8, tmp)]
    trace += [('write', n, lock) for n in range(9, 13)]
    trace += [('close', 8, lock), ('close', 3, tmp), ('link', 3, table(1, 6)),
              ('rename', 2, root+'tables.list'), ('close', 10, lock)]
    phases = rt.filter_phases(trace)
    if list(phases.values()) != ['rewrite']*13 + ['compact']*13 + ['guard']:
        raise RuntimeError('confused paired filter publication with compaction')
    for changed in ([], [rt.LIST]):
        for git in (None, (128, None), (128, ('retry', 1)), (0, None)):
            try:
                compare(128, ('filter refusal', 1, changed), None, git, Counter())
            except RuntimeError:
                continue
            raise RuntimeError('accepted a refused paired filter retry')
    invalid = [trace[:i]+trace[i+1:] for i in range(len(trace))]
    invalid += [trace[:11]+[trace[12], trace[11]]+trace[13:], trace+[trace[-1]],
                trace[:7]+[('rename', 3, root+'tables.list')]+trace[7:]]
    for bad in invalid:
        try:
            rt.filter_phases(bad)
        except RuntimeError:
            continue
        raise RuntimeError(('accepted incomplete or split filter trace', bad))

    header = {'version': 1, 'width': 20}
    zero, tip, start, midpoint = (c * 40 for c in '0123')
    good = b'refs/bisect/good-' + start.encode()
    bad, head, target = b'refs/bisect/bad', b'BISECT_HEAD', b'BISECT_EXPECTED_REV'
    main = ('ref', b'refs/heads/main')
    base = header | {'range': (1, 5), main: (3, 1, (tip,))}
    seed = {rt.LIST: (0o100644, b'base\n'), rt.ROOT + 'base': (0o100644, base)}
    refs = {b'HEAD': tip, bad: tip, good: start, head: midpoint, target: midpoint}
    clean = base | {'range': (1, 10)}
    for offset, key in enumerate((bad, good, target, head), 6):
        clean['ref', key] = offset, 1, (refs[key],)
    original = rt.assemble(seed, [clean])
    original['references'] = {key: (b'', oid.encode(), b'') for key, oid in refs.items()}
    first = header | {'range': (6, 6), ('ref', head): (0, 1, (tip,))}
    before = rt.assemble(seed, [base, first])
    after = clean | {'range': (1, 12)}
    for key in (bad, good, target, head):
        offset, tag, value = clean['ref', key]
        after['ref', key] = offset + 2, tag, value
    peer = rt.assemble(seed, [after])
    if rt.expected(original, before, 'bisect-start', peer) != peer:
        raise RuntimeError('missed verified bisect restart')

    candidate = peer | {'references': original['references']}
    split = rt.assemble(seed, [base, first]) | {'references': original['references']}
    for damaged, logs in ((split, b''), (candidate, b'changed'), (candidate | {'repo/.git/index': b'extra'}, b'')):
        try:
            rt.verify(SimpleNamespace(git=lambda _: logs), 'bisect-start', original, damaged, (peer, b''))
        except RuntimeError:
            continue
        raise RuntimeError('accepted a different restart stack, visible log or unrelated file')

    def reject(writer, clean, initial, member, key, value):
        damaged = deepcopy(initial)
        rt.parts(damaged)[member][key] = value
        try:
            rt.expected(clean, damaged, writer, peer)
        except RuntimeError:
            return
        raise RuntimeError(('accepted damaged interrupted stack', writer, key))

    reject('bisect-start', original, before, 0, main, (3, 0, ()))
    reject('bisect-start', original, before, 1, ('ref', head), (0, 1, (midpoint,)))
    reject('bisect-start', original, before, 1, ('log', b'HEAD', 6), None)
    live = {('log', name, i): (zero, tip, b'user', b'', 1, 0, b'create\n') for i, name in enumerate(rt.LOGS, 2)}
    old = header | {'range': (1, 4)} | live
    marker = (zero, zero, b'', b'', 0, 0, b'\n')
    expired = header | {'range': (5, 7)} | dict.fromkeys(live)
    for i, name in enumerate(rt.LOGS, 5):
        expired['log', name, i] = marker
    gc = rt.assemble(seed, [old, expired])
    once = header | {'range': (5, 5), ('log', b'HEAD', 2): None, ('log', b'HEAD', 5): (*marker[:-1], b'')}
    interrupted = rt.assemble(seed, [old, once])
    bottom, top = rt.parts(rt.expected(gc, interrupted, 'gc-full', peer))
    if (bottom['log', b'HEAD', 5] != marker or top['log', b'HEAD', 6] != marker
            or ('log', b'HEAD', 2) in bottom or top['log', rt.LOGS[1], 3] is not None):
        raise RuntimeError('incorrect expiry restart')
    reject('gc-full', gc, interrupted, 1, ('log', b'HEAD', 5), None)
    reject('gc-full', gc, interrupted, 1, ('log', b'HEAD', 2), marker)
    reject('gc-full', gc, interrupted, 1, ('log', b'HEAD', 5), (*marker[:-1], b'changed'))
    original_head = ('ref', b'ORIG_HEAD')
    log = (start, tip, b'user', b'', 1, 0, b'pull --ff-only origin main: Fast-forward\n')
    logs = {('log', name, 7): log for name in (b'HEAD', main[1])}
    previous = header | {'range': (1, 5), main: (2, 1, (start,)), ('log', main[1], 3): (zero, start)}
    saved = header | {'range': (6, 6), original_head: (0, 1, (start,))}
    moved = header | {'range': (7, 7), main: (0, 1, (tip,))} | logs
    merged = previous | {'range': (1, 7), main: (6, 1, (tip,)), original_head: (5, 1, (start,))} | logs
    if rt.before_compaction(rt.assemble(seed, [merged]), 'pull', start, tip) != rt.assemble(seed, [previous, saved, moved]):
        raise RuntimeError('missed pending HEAD compaction')
    for key, wrong in ((main, (5, 1, (tip,))), (original_head, (5, 1, (tip,))),
                       (('log', main[1], 3), (zero, midpoint)), (('log', b'HEAD', 7), (*log[:-1], b'other'))):
        try:
            rt.before_compaction(rt.assemble(seed, [merged | {key: wrong}]), 'pull', start, tip)
        except RuntimeError:
            continue
        raise RuntimeError(('accepted damaged committed HEAD transaction', key))
    amended = (*log[:-1], b'commit (amend): amended\n')
    initial = rt.assemble(seed, [previous])
    tail = header | {'range': (6, 6), main: (0, 1, (tip,)),
                     ('log', b'HEAD', 6): amended, ('log', main[1], 6): amended}
    final = previous | tail | {'range': (1, 6), main: (5, 1, (tip,))}
    if rt.split_publication(initial, rt.assemble(seed, [final]), 'commit-amend', start, tip) != rt.assemble(seed, [previous, tail]):
        raise RuntimeError('lost shadowed main record or transaction offset')
    for change in ({main: (4, 1, (tip,))}, {('log', main[1], 6): log}, {('log', b'HEAD', 6): None},
                   {('log', main[1], 3): (zero, midpoint)}, {original_head: (5, 1, (tip,))}):
        try:
            rt.split_publication(initial, rt.assemble(seed, [final | change]), 'commit-amend', start, tip)
        except RuntimeError:
            continue
        raise RuntimeError(('accepted damaged publication', change))
    print('PASS interrupted table controls: ref, log, expiry marker, committed HEAD and tombstone damage rejected')


def check_fetch_compaction():
    root = 'repo/.git/reftable/'
    stack = root + 'tables.list'
    base = '0x000000000001-0x000000000005-SALT.ref'
    head = '0x000000000006-0x000000000006-SALT.ref'
    both = '0x000000000001-0x000000000006-SALT.ref'
    ref, log = ('ref', b'refs/remotes/origin/HEAD'), ('log', b'refs/remotes/origin/HEAD', 6)
    target = b'refs/remotes/origin/main'
    header = {'version': 1, 'width': 20}
    first = {**header, 'range': (1, 5), ('ref', target): (4, 1, ('incoming',))}
    tail = {**header, 'range': (6, 6), ref: (0, 3, target), log: ('old', 'incoming')}
    combined = {**first, 'range': (1, 6), ref: (5, 3, target), log: tail[log]}
    expected = {stack: (33188, f'{base}\n{head}\n'.encode()), root + base: (33188, first), root + head: (33188, tail)}
    actual = {stack: (33188, (both + '\n').encode()), root + both: (33188, combined)}
    assert writers.compacted_fetch(expected, actual)
    assert not writers.compacted_fetch(expected, dict(actual, extra=b''))
    for edit in ({ref: (4, 3, target)}, {log: None}, {'range': (1, 7)}):
        assert not writers.compacted_fetch(expected, actual | {root + both: (33188, combined | edit)})


def check_pop_compaction():
    root = 'repo/.git/reftable/'
    stack = root + 'tables.list'
    a = '0x00000000000a-0x00000000000a-SALT.ref'
    b = '0x00000000000b-0x00000000000b-SALT.ref'
    ab = '0x00000000000a-0x00000000000b-SALT.ref'
    auto, stash, deleted = ('ref', b'AUTO_MERGE'), ('ref', b'refs/stash'), ('log', b'refs/stash', 7)
    header = {'version': 1, 'width': 20}
    first = {**header, 'range': (10, 10), auto: (0, 1, ('tree',))}
    last = {**header, 'range': (11, 11), stash: (0, 1, ('older',)), deleted: None}
    both = {**first, **last, 'range': (10, 11), stash: (1, 1, ('older',))}
    expected = {stack: (33188, (ab + '\n').encode()), root + ab: (33188, both)}
    actual = {stack: (33188, (a + '\n' + b + '\n').encode()), root + a: (33188, first), root + b: (33188, last)}
    assert writers.uncompacted_pop(expected, actual)
    assert not writers.uncompacted_pop(expected, dict(actual, extra=b''))
    del last[deleted]
    assert not writers.uncompacted_pop(expected, actual)


def build_control(base):
    exe = base/'control'
    subprocess.run(['cc', '-x', 'c', '-', '-o', exe], input=CONTROL.encode(), check=True)
    return exe


def push_close_control(trace, root, exe, tmp):
    # Delaying maintenance until after the two equal lock names changes
    # which close failed without changing the third event's tuple.
    lock = push_faults.LOCK
    clean = [PUSH_CLOSE[0], tmp, lock, lock]
    result, baseline = run(trace, root, root, [exe, '0', '0', *clean], os.environ, b'', None, None)
    result.check_returncode()
    plans = {exe: baseline}
    if baseline[2:] != [('close', n, lock) for n in (3, 4)]:
        raise RuntimeError(('missing consecutive list lock closes', baseline))
    for error in ERRORS:
        site = (*baseline[2], error)
        for order in (clean, clean[1:]+clean[:1]):
            with tempfile.TemporaryDirectory(dir=root) as log:
                args = [exe, '5', str(error), *order]
                result, events = run(trace, Path(log), root, args, os.environ, b'', site, 'push')
                result.check_returncode()
                try:
                    push_closes(plans, exe, events, site)
                except RuntimeError as exc:
                    if order == clean or exc.args[0][0] != 'shifted push close prefix':
                        raise
                else:
                    if order != clean:
                        raise RuntimeError('accepted a different list close at the same ordinal')
    print('PASS push close prefix: same ordinal and path, shifted maintenance rejected x ENOSPC EIO')


def controls(trace, base):
    log = base/'migration-sites'
    paths = ('Ya3q8x/HEAD', 'b92Dc0/HEAD', 'Ya3q8x/refs/heads', '123-4/HEAD', 'foreign/HEAD')
    log.write_bytes(b''.join(f'write .git/ref_migration.{p}'.encode().ljust(1024, b'\0') for p in paths))
    expected = ('XXXXXX/HEAD', 'XXXXXX/HEAD', 'XXXXXX/refs/heads', '#/HEAD', 'foreign/HEAD')
    if list(sites(log, base)) != [('write', n, '.git/ref_migration.' + p) for n, p in enumerate(expected, 1)]:
        raise RuntimeError('lost migration path or ordinal')
    exe = build_control(base)
    with tempfile.TemporaryDirectory(dir=base) as td:
        root = Path(td)/'repo'
        for path in PUSH_CLOSE:
            (root/path).parent.mkdir(parents=True, exist_ok=True)
        p, baseline = run(trace, root, root, [exe, '0', '0', *PUSH_CLOSE], os.environ, b'', None, None)
        assert not p.returncode and baseline == [('close', 1, path) for path in PUSH_CLOSE]
        if 'DYLD_INSERT_LIBRARIES' in trace:
            try:
                run(trace, root, root, [exe, '0', '0', *PUSH_CLOSE], os.environ, b'', None, 'send-pack')
            except RuntimeError as exc:
                if str(exc) != 'missing receiver object link':
                    raise
            else:
                raise RuntimeError('accepted send-pack without receiver instrumentation')
        for op, nth, path in baseline:
            for error in ERRORS:
                # Reverse the order, not the target, and require the exact injected errno.
                order = PUSH_CLOSE[::-1]
                args = [exe, str(3 + order.index(path)), str(error), *order]
                with tempfile.TemporaryDirectory(dir=root) as log:
                    p, events = run(trace, Path(log), root, args, os.environ, b'', (op, nth, path, error), 'push')
                    assert not p.returncode and events == [(op, nth, path)]
        (root/'.git/reftable').mkdir()
        temps = ['.git/reftable/tmp_fori_1_1', '.git/reftable/tmp_fori_1_2']
        push_close_control(trace, root, exe, temps[0])
        p, baseline = run(trace, root, root, [exe, '0', '0', PUSH_CLOSE[0], *temps], os.environ, b'', None, None)
        assert not p.returncode and baseline[1:] == [('close', n, '.git/reftable/tmp') for n in (1, 2)]
        for op, nth, path in baseline[1:]:
            for error in ERRORS:
                args = [exe, str(2 + nth), str(error), *temps, PUSH_CLOSE[0]]
                with tempfile.TemporaryDirectory(dir=root) as log:
                    p, events = run(trace, Path(log), root, args, os.environ, b'', (op, nth, path, error), 'push')
                    assert not p.returncode and events[nth-1] == (op, nth, path)
    print('PASS push: four exact close targets and two table ordinals x ENOSPC EIO')
    for op in ('write', 'fsync', 'rename', 'link', 'close'):
        for error in ERRORS:
            with tempfile.TemporaryDirectory(dir=base) as td:
                root = Path(td)
                path = 'new' if op in ('rename', 'link') else 'data'
                p, _ = run(trace, root, root, [exe, op, str(error)], os.environ, b'', (op, 1, path, error), None)
                if p.returncode or (root/'new').exists() or (root/'data').read_bytes():
                    raise RuntimeError(('failed I/O control', op, error, p.returncode))
                if op == 'close':
                    # A second trial must not count the first trial's hit or erase its trace.
                    log = root/'io.log'
                    previous = log.read_bytes()
                    site = ('write', 1, 'data', error)
                    try:
                        run(trace, root, root, [exe, 'write', str(error)], os.environ, b'', site, None)
                    except RuntimeError as exc:
                        if exc.args[0] != ('preexisting injection marker', site):
                            raise
                    else:
                        raise RuntimeError('reused a previous injection marker')
                    if log.read_bytes() != previous or not (root/'injected').is_dir():
                        raise RuntimeError('discarded evidence from the first injection')
    print('PASS stale injection control: previous hit refused before trace reset x ENOSPC EIO')
    with tempfile.TemporaryDirectory(dir=base) as td:
        root = Path(td)
        p, events = run(trace, root, root, [exe, 'write', 'full'], os.environ, b'',
                        ('write', 2, 'data', errno.ENOSPC), None, full=True)
        if p.returncode or len(events) != 3 or (root/'data').read_bytes() != b'a':
            raise RuntimeError('ENOSPC did not persist after the first successful write')
    print('PASS full disk control: one write succeeded, next two returned ENOSPC')
    with tempfile.TemporaryDirectory(dir=base) as td:
        root = Path(td)
        (root/'backup').write_bytes(b'old')
        p, _ = paired_rename(trace, root, [exe, 'rename', 'full'], os.environ,
                             ('rename', 1, 'first'), ('rename', 2, 'second'))
        if (p.returncode or (root/'first').read_bytes() or (root/'second').exists()
                or (root/'backup').read_bytes() != b'old'):
            raise RuntimeError('paired rename did not block publication and restore')
    print('PASS paired rename control: first moved, second and restore returned ENOSPC')
    for op, leaf in (('link', 'work'), ('unlink', 'backup')):
        for error in ERRORS:
            with tempfile.TemporaryDirectory(dir=base) as td:
                root = Path(td)
                saved, work = root/'backup', root/'work'
                saved.write_bytes(b'old')
                p, events = fallback_fault(trace, root, [exe, 'rename', str(error)], os.environ,
                                           ('rename', 2, 'second'), 'first', op, leaf, error)
                if (p.returncode or events[-1][2] != leaf or saved.read_bytes() != b'old'
                        or (work.exists() if op == 'link' else not work.samefile(saved))):
                    raise RuntimeError(('invalid link fallback control', op, error, events))
    print('PASS failed rename compensation followed by link/unlink ENOSPC and EIO')
    # A crash or a nonzero exit at a different site is not proof of injection.
    with tempfile.TemporaryDirectory(dir=base) as td:
        root = Path(td)
        try:
            run(trace, root, root, [exe, 'write', str(errno.EIO)], os.environ, b'',
                ('write', 2, 'data', errno.EIO), None)
        except RuntimeError as exc:
            if (exc.args[0][0] != 'missed or shifted injection'
                    or exc.args[0][4:] != ('returncode', 3, 'events', 1)):
                raise
        else:
            raise RuntimeError('accepted an unfired injection')
        try:
            run(trace, root, root, [exe, 'tracer', 'receipt'], os.environ, b'', None, None)
        except RuntimeError as exc:
            tail = [('write', 1, 'receipt'), ('close', 1, 'receipt')]
            if exc.args[0] != ('signal or tracer failure', 125, b'', 'events', 2, 'last', tail):
                raise
        else:
            raise RuntimeError('accepted tracer failure on an uninterrupted control')
    log = base/'names'
    log.write_bytes(b''.join(line.ljust(1024, b'\0') for line in (
        b'write out/git-blob-4aa21e/two', b'close out/git-blob-6D5fbF/two', b'link .merge_file_p4tszu')))
    assert list(sites(log, base)) == [('write', 1, 'out/git-blob-#/two'), ('close', 1, 'out/git-blob-#/two'),
                                      ('link', 1, '.merge_file_#')]
    index = '.git/index.lock'
    keys = list(purposes([('write', 1, index), ('write', 2, index), ('rename', 1, '.git/index'),
                          ('close', 1, index), ('write', 3, index)]))
    assert keys[0] == keys[1] != keys[4] and keys[3][2] != keys[4][2]
    apply = [('write', 1, 'two'), ('rename', 1, '.git/index'), ('rename', 2, '.git/index')]
    refresh = [('rename', 1, '.git/index'), *apply]
    for writer in ('am-apply', 'pop-untracked', 'stash-pop'):
        assert list(purposes(refresh, writer))[1:] == list(purposes(apply, writer))
    draft = [('write', 1, '.fori-apply-#'), ('close', 1, '.fori-apply-#')]
    install = ('rename', 1, 'two')
    staged = [refresh[0], *draft, install, *apply[1:]]
    assert list(purposes(staged, 'am-apply'))[-2:] == list(purposes(apply, 'am-apply'))[-2:]
    for prefix in (draft, [install], [draft[0], install], [*draft, ('rename', 1, 'one'), install]):
        assert list(purposes([*prefix, refresh[0]], 'am-apply'))[-1][2] == ('pre', 1)
    assert list(purposes(staged, 'stash-pop'))[-1][2] == ('pre', 3)
    assert list(purposes([('write', 1, FULL_DISK['linked-add'])], 'linked-add')) == [('write', '../linked/two', 1)]
    stage = '.git/.fori-stage-#/'
    adds = [('write', 1, 'sub/one'), ('write', 2, 'sub/one'), ('close', 1, '.git/modules/sub/config.lock'),
            ('rename', 1, 'sub/.git'), ('rename', 2, '.git/modules/sub/config')]
    staged = [(op, n, stage + path) for op, n, path in adds]
    final = [('rename', 3, '.git/modules/sub'), ('rename', 4, 'sub')]
    assert list(purposes(staged + final, 'module-add')) == list(purposes(adds + final, 'module-add'))
    assert list(purposes(staged, 'module-rm-embedded')) != list(purposes(adds, 'module-rm-embedded'))
    for path in ('submarine/one', '.git/modules/other/config', 'sub'):
        assert next(purposes([('rename', 1, stage + path)], 'module-add'))[1] == stage + path
    guard = ('close', 1, '.git/reftable/tables.list.lock')
    held = ('close', 1, '.git/reftable/0x00000000000a-0x00000000000a-#.ref.lock')
    early, _, late = purposes([guard, held, guard])
    assert early != late == list(purposes([held, guard]))[-1]
    config = ('rename', 4, '.git/config')
    close = ('close', 6, '.git/config.lock')
    reservation = ('close', close[2], 'post-switch reservation')
    assert list(purposes([config, close], 'refs-migrate'))[-1] == reservation
    for trace in ([close, config], [config, close, ('write', 7, close[2]), close, config],
                  [config, ('write', 7, close[2]), close]):
        assert reservation not in purposes(trace, 'refs-migrate')
    assert reservation not in purposes([config, close], 'config-set')
    check_pop_compaction()
    check_fetch_compaction()
    check_retry_tables()
    module_guard.controls()
    with tempfile.TemporaryDirectory(dir=base) as td:
        check_table_inventory(Path(td))
    assert list(replays('add-path', [('write', 1, index)])) == [
        (('write', 1, index), ('write', index, 1), full) for full in (True, False)]
    chunks = [('write', n, index) for n in range(1, 5)]
    assert [site for site, _, full in replays('add-path', chunks) if full] == chunks
    try:
        writers.compare_retry({'repo/edit': (33188, b'saved')}, {'repo/edit': (33188, b'')})
    except RuntimeError as exc:
        assert exc.args[0][1] == ['repo/edit']
    else:
        raise RuntimeError('accepted a truncated retry')
    for op in ('write', 'close'):
        assert writers.coupled_log('commit-amend', op, '.git/logs/HEAD') == writers.MAIN
        assert writers.coupled_log('push', op, '.git/logs/' + writers.TRACKING) == writers.TRACKING
        assert not writers.coupled_log('push', op, '../source/.git/logs/refs/heads/published')
        assert not writers.coupled_log('pull', op, '.git/logs/HEAD.lock')
    assert writers.coupled_log('reset-keep', 'rename', '.git/' + writers.MAIN) == writers.MAIN
    log = 'repo/.git/logs/HEAD'
    site = ('write', 1, '.git/logs/refs/heads/main', errno.ENOSPC)
    original = {log: (33188, b'old\nreset\n')}
    repeated = {log: (33188, b'old\nreset\nreset\n')}
    from types import SimpleNamespace
    same = SimpleNamespace(exe='oracle', upstream='oracle')
    native = SimpleNamespace(exe='candidate', upstream='oracle')
    assert writers.retry_difference(same, 'reset-merge', site[2], [log], original, repeated) == 'reset-log'
    for writer, state in [('reset-merge', repeated), ('reset-keep', repeated),
                          ('reset-merge', {log: (33188, b'old\nother\n')}), ('switch', repeated),
                          ('reset-merge', dict(repeated, lost=b''))]:
        try:
            writers.compare_retry(original, state, native, writer, site)
        except RuntimeError:
            continue
        raise RuntimeError('accepted unrelated retry difference')
    assert not retired_unlink('unlink', '.git/worktrees/linked/gitdir.lock')
    assert not retired_unlink('unlink', RETIRED + '-foreign/HEAD')
    try:
        compare(0, None, None, None, Counter())
    except RuntimeError as exc:
        assert str(exc) == 'success without matching Git site'
    else:
        raise RuntimeError('accepted unmatched success')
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
    held = set()
    index = 0
    counts = Counter()
    before_patch = writer in ('am-apply', 'pop-untracked', 'stash-pop')
    for pos, (op, _, path) in enumerate(events):
        if before_patch and path == 'two':
            # The single-file patch is either written directly or installed from a closed draft.
            if op == 'write' or (writer == 'am-apply' and op == 'rename' and pos >= 2
                                 and events[pos-2][::2] == ('write', '.fori-apply-#')
                                 and events[pos-1][::2] == ('close', '.fori-apply-#')):
                before_patch = False
        if before_patch and path in ('.git/index.lock', '.git/index'):
            # Git refreshes before applying. Do not compare that to staging the result.
            counts['pre', op] += 1
            yield op, path, ('pre', counts['pre', op])
            continue
        if (writer in ('module-rm-populated', 'module-rm-embedded') and op == 'unlink'
                and re.fullmatch(r'\.git/objects/(?:tmp_objdir|[0-9a-f]{2})/tmp', path)):
            # Both remove the private copy after linking the sole new blob (.gitmodules).
            path = '.git/objects/tmp_objdir/tmp'
        if writer == 'module-add' and op in ('write', 'close', 'rename') and path.startswith('.git/.fori-stage-#/'):
            # Pair only child files. The two final directory moves are separate publication sites.
            child = path.removeprefix('.git/.fori-stage-#/')
            if child.startswith(('sub/', '.git/modules/sub/')):
                path = child
        if writer == 'linked-add' and path.startswith('../.fori-stage-#/.fori-stage-#/'):
            path = '../linked/' + path.rsplit('/', 1)[-1]
        if writer == 'linked-remove' and op == 'unlink' and path in ('one', 'two', '.git'):
            # unlinkat uses bare names under the pinned checkout directory.
            path = '../linked/' + path
        if op == 'close' and path.startswith('.git/reftable/0x') and path.endswith('.ref.lock'):
            held.add(path)
        if op in ('link', 'rename') and path.startswith('.git/reftable/0x') and path.endswith('.ref'):
            table = path
        if not table and op == 'write' and path == '.git/reftable/tables.list.lock':
            # The native draft is closed before its table is linked into place.
            table = next((p for action, _, p in events[pos+1:] if action == 'link'
                          and p.startswith('.git/reftable/0x') and p.endswith('.ref')), None)
        if path in ('.git/reftable/tables.list.lock', '.git/reftable/tables.list') and table:
            yield op, path, table
            if op == 'rename':
                table = None
        elif op == 'close' and path == '.git/reftable/tables.list.lock' and held:
            # A compaction releases the list guard after locking its input tables.
            # Do not pair that close with an earlier check that found no work.
            yield op, path, frozenset(held)
            held.clear()
        elif (writer == 'refs-migrate' and op == 'close' and path == '.git/config.lock' and pos
              and events[pos-1][::2] == ('rename', '.git/config')
              and not any(p in ('.git/config', path) for _, _, p in events[pos+1:])):
            # The empty reservation after the final switch is not a config writer close.
            yield op, path, 'post-switch reservation'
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


POPS = ('stash-pop', 'pop-quiet', 'pop-untracked')


def compare(code, retry_error, peer, git, counts):
    if retry_error and retry_error[0] == 'filter refusal':
        _, status, changed = retry_error
        reason = 'retry differs from uninterrupted run' if changed else 'filter retry refused after publication'
        raise RuntimeError((reason, changed, 'backup refusal', status, 'Git site', peer, git))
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


def replays(writer, events, *, git_self=False):
    sites = list(zip(events, purposes(events, writer), strict=True))
    writes = [row for row in sites if row[0][0] == 'write']
    # Keep every ordinal: successive writes to one file can fail differently.
    if writer in FULL_DISK:
        if len(writes) < 3:
            raise RuntimeError(('no mid-command write', writer))
        required = [FULL_DISK[writer]]
        if git_self and writer == 'gc-full':
            required = [f'.git/objects/pack/tmp_{ext}_#' for ext in ('pack', 'idx', 'rev')]
        for target in required:
            if not any(row[0][2] == target for row in writes):
                raise RuntimeError(('missing full disk target', writer, target))
    for site, purpose in writes:
        yield site, purpose, True
    for event, purpose in sites:
        yield event, purpose, False


def check_edge_output(opts, base, table):
    import overlap
    # A small import normally unpacks loose objects and never writes the edge file.
    site = None
    for error in (None, *ERRORS):
        r = overlap.Repo(base/str(error), opts.fori, {}, table, seed=opts.io_seed)
        cmd, data = writers.prepare(r, 'import-checkpoint')
        args = overlap.argv(opts.fori, '-c fastimport.unpacklimit=0 ' + cmd + ' --export-pack-edges=../edges')
        result, events = run(opts.trace_env, r.base, r.root, args, r.env, data,
                             (*site, error) if error else None, 'import-checkpoint')
        if not error:
            if result.returncode or not (r.base/'edges').read_bytes():
                raise RuntimeError('missing pack edges')
            site, = [s for s in events if s[0] == 'close' and s[2] == '../edges']
        elif result.returncode != 128 or b'close pack edges' not in result.stderr:
            raise RuntimeError(('ignored pack edges close', result.stderr[:160]))
        writers.check_locks(r)
        r.git('fsck --full --strict')
    print('PASS import-checkpoint pack edges close', flush=True)


def checkout_guard(events):
    # The first list guard after publication belongs to automatic compaction.
    published, = [i for i, (op, _, path) in enumerate(events)
                  if (op, path) == ('rename', '.git/reftable/tables.list')]
    closes = [i for i, (op, _, path) in enumerate(events)
              if op == 'close' and path.removesuffix(' (deleted)') == '.git/reftable/tables.list.lock']
    if not closes or not closes[0] < published < closes[-1]:
        raise RuntimeError('missing checkout list close before or after publication')
    return events[next(i for i in closes if i > published)]


def check_recovery_copy(original, copied, label):
    # The disposable recovery fixtures must differ only in device and inode.
    if copied.keys() != original.keys() or any(
            entry[2:] != original[path][2:] or entry[:2] == original[path][:2] or entry[3] not in (None, 1)
            for path, entry in copied.items()):
        raise RuntimeError('changed or reused '+label+' recovery input')


def physical_tree(root):
    # Compare within one fixture: neither a new inode nor a different table salt is equivalent.
    import stat
    image = {}
    for path in root.rglob('*'):
        meta = path.lstat()
        if not (stat.S_ISREG(meta.st_mode) or stat.S_ISDIR(meta.st_mode)):
            raise RuntimeError(('unexpected physical entry', path))
        data = path.read_bytes() if stat.S_ISREG(meta.st_mode) else None
        # Directory link counts reflect the children already enumerated here.
        image[path.relative_to(root)] = meta.st_dev, meta.st_ino, meta.st_mode, meta.st_nlink if data is not None else None, data
    return image


def damage(path):
    # Keep the inode, length and mtime, so checking only a cached stat cannot pass.
    meta = path.stat()
    with path.open('r+b') as f:
        byte, = f.read(1)
        f.seek(0)
        f.write(bytes([byte ^ 1]))
    os.utime(path, ns=(meta.st_atime_ns, meta.st_mtime_ns))


def migration_peer(opts, change):
    import overlap
    tables = opts.kind.endswith('-reftable')
    with tempfile.TemporaryDirectory() as td, tempfile.TemporaryDirectory() as gates:
        r = overlap.Repo(Path(td).resolve(), opts.fori, opts.trace_env, tables, seed=opts.io_seed)
        cmd, _ = writers.prepare(r, 'refs-migrate')
        committed = change == 'cleanup'
        point = 'after-rename /.git/config' if committed else 'after-exclusive /.git/' + ('refs' if tables else 'reftable')
        original = physical_tree(r.root)
        config = r.dot/'config'
        retained = None
        lock = r.dot/'config.lock'
        owner = None

        def edit():
            nonlocal retained, owner
            if not committed:
                owner = lock.lstat()
            stage, = r.dot.glob('ref_migration.*')
            if change == 'config':
                config.write_bytes(config.read_bytes() + b'\n[peer]\n note = kept\n')
            elif change == 'replace':
                peer = r.dot/'peer'
                peer.write_bytes(config.read_bytes())
                peer.replace(config)
            elif change == 'draft':
                damage(lock)
            elif change == 'adopt':
                config.write_bytes(lock.read_bytes())
            elif change == 'member':
                rel = Path('packed-refs' if tables else 'reftable/tables.list')
                damage(r.dot/rel)
            else:
                (stage/'peer').write_bytes(b'peer')
            now = physical_tree(r.root)
            if change in ('config', 'replace', 'draft'):
                disputed = Path('.git/config.lock' if change == 'draft' else '.git/config')
                original[disputed] = now[disputed]
            if change == 'adopt':
                # An independent format switch owns the installed store. No reverse move is safe.
                retained = stage.relative_to(r.root)
                original.clear()
                original.update(now)
                del original[Path('.git/config.lock')]
            elif committed:
                # The switch already happened: expect the old image in the stage, not a rollback.
                retained = stage.relative_to(r.root)
                before = original.copy()
                original.clear()
                for path, entry in now.items():
                    if path.is_relative_to(retained) and path != retained and path.name != 'peer':
                        if not tables:
                            original[Path('.git')/path.relative_to(retained)] = entry
                    elif len(path.parts) > 1 and path.parts[0] == '.git' and path.parts[1] in (
                            ('reftable',) if tables else ('HEAD', 'refs', 'logs', 'packed-refs')):
                        continue
                    else:
                        original[path] = entry
                for path, entry in before.items():
                    if len(path.parts) > 1 and path.parts[0] == '.git' and path.parts[1] in (
                            'HEAD', 'refs', 'reftable', 'logs', 'packed-refs'):
                        original[retained/path.relative_to('.git')] = entry
            elif change in ('member', 'foreign'):
                # Rollback must keep the entire disputed new image, not the old discovery stubs.
                retained = stage.relative_to(r.root)
                original[retained] = now[retained]
                installed = ('HEAD', 'refs', 'packed-refs', 'logs') if tables else ('reftable',)
                for path, entry in now.items():
                    if path.parts[:1] == ('.git',) and len(path.parts) > 1 and path.parts[1] in installed:
                        original[retained/path.relative_to('.git')] = entry
                    elif path.is_relative_to(retained) and (not tables or path.name == 'peer'):
                        original[path] = entry

        def check_reverse():
            if not os.path.samestat(owner, lock.lstat()):
                raise RuntimeError('lost config reservation during migration rollback')

        reverse = None if committed or change == 'adopt' else ('/refs' if tables else '/reftable', check_reverse)
        codes = r.overlap(cmd, point, '--version', pause_candidate=True, receipt=edit, next_gate=reverse,
                          held=[] if committed else ['config.lock'], success=(False, True), gate_dir=Path(gates))
        current = physical_tree(r.root)
        if retained and os.fsencode(r.root/retained) not in r.gated_stderr:
            raise RuntimeError('unnamed disputed migration stage')
        if codes != (128, 0) or r.errors or current != original:
            raise RuntimeError(('migration failed to preserve store', change, codes, r.errors,
                                [k for k in original.keys() | current.keys() if original.get(k) != current.get(k)]))
        if change == 'draft':
            # Only the peer can release the exact damaged draft verified above.
            lock.unlink()
        writers.check_locks(r)
        r.git('fsck --full --strict')


def linked_prefix(r, original, first, second, phase, *, current=None):
    """Check both stacks at the selected publication boundary, including retained files."""
    from state import TABLE
    from tables import table
    import stat

    if current is None:
        current = physical_tree(r.base)
    expected = original.copy()
    additions = []
    complete = phase == 'complete'

    def draft(path):
        entry = current[path]
        if not stat.S_ISREG(entry[2]) or entry[3] != 1 or path in original:
            raise RuntimeError(('unexpected linked draft', path, entry[:4]))
        expected[path] = entry
        return entry[-1]

    for directory in (first, second):
        root = Path('repo')/directory
        live = root/'tables.list'
        old = original[live]
        if phase == 'split' and directory == second:
            continue
        # Match the new immutable table to the exact draft line, not merely a range or a suffix.
        member, = [p for p in current.keys() - original.keys() if p.parent == root and p.suffix == '.ref']
        additions.append(r.base/member)
        data = table(draft(member))
        private = directory == Path('.git/worktrees/linked/reftable')
        name, n = (b'HEAD', 4) if private else (b'refs/heads/linked', 5)
        prior, = old[-1].splitlines()
        prior_path = root/os.fsdecode(prior)
        previous = table(original[prior_path][-1])
        header = {k: previous[k] for k in ('width', 'version')}
        record = (r.b, r.a, r.env['GIT_COMMITTER_NAME'].encode(), r.env['GIT_COMMITTER_EMAIL'].encode(),
                  int(r.env['GIT_COMMITTER_DATE'].split()[0]), 0, b'inspected\n')
        low = 1 if complete else n
        wanted = (previous if complete else header) | {'range': (low, n), ('log', name, n): record}
        if not private:
            wanted['ref', name] = (n-low, 1, (r.a,))
        match = TABLE.fullmatch(os.fsencode(member.name))
        if (not match or match[1] != f'0x{low:012x}-0x{n:012x}-'.encode() or previous['range'] != (1, n-1)
                or data != wanted):
            raise RuntimeError(('wrong linked addition', member, data))
        line = os.fsencode(member.name) + b'\n'
        if current[member][2] != original[prior_path][2]:
            raise RuntimeError(('wrong linked member mode', member))
        if complete:
            if current[live][2:] != (old[2], 1, line):
                raise RuntimeError(('wrong compacted linked stack', directory))
            del expected[prior_path]
            expected[live] = current[live]
            continue
        manifest = old[-1] + line
        if phase == 'discard':
            # Both generations stay as published: a failed discard compacts neither.
            if current[live][2:] != (old[2], 1, manifest):
                raise RuntimeError(('wrong retained linked stack', directory))
            expected[live] = current[live]
            if directory == first:
                expected[root/'tables.list.prev'] = old
            continue
        lock = root/'tables.list.lock'
        if phase != 'split' and (draft(lock) != manifest or current[lock][2] != old[2]):
            raise RuntimeError(('incorrect paired list lock', directory))
        if directory == first:
            saved = root/'tables.list.prev'
            if phase == 'candidate':
                # Before the first move, the backup and live manifest share the original inode.
                expected[live] = expected[saved] = (*old[:3], 2, old[-1])
                if draft(root/'tables.list.new') != manifest:
                    raise RuntimeError('incorrect paired list candidate')
            else:
                expected[saved] = old
                replacement = current[live]
                if replacement[:2] == old[:2] or replacement[2:] != (old[2], 1, manifest):
                    raise RuntimeError('first paired list not installed as expected')
                expected[live] = replacement
    if current != expected:
        delta = sorted(str(k) for k in expected.keys() | current.keys() if expected.get(k) != current.get(k))
        raise RuntimeError(('unexpected linked publication boundary', phase, delta))
    return additions


def file_error(action, path, code):
    return (b"cannot "+action+b" '"+os.fsencode(path)+b"': "
            +os.strerror(code).encode()+f' (os error {code})'.encode())


def linked_receipts(stderr, paths):
    # Expected generations come from the writer, not a restat after the failed restore.
    import hashlib
    lines = stderr.splitlines()
    warning = b'warning: linked update may be split; do not retry; check linked stack recovery at '
    if [line for line in lines if line.startswith(b'warning: linked update')] != [warning + os.fsencode(paths[0])]:
        raise RuntimeError(('wrong split warning or backup', stderr[:240]))
    expected = []
    for path in paths:
        meta = path.lstat()
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        expected.append(b'warning: expected ' + os.fsencode(path) +
                        f' dev={meta.st_dev} ino={meta.st_ino} sha256={digest}'.encode())
    if [line for line in lines if line.startswith(b'warning: expected ')] != expected:
        raise RuntimeError(('wrong linked recovery generations', stderr[:480]))
    restore = b'warning: rollback failed: '+file_error(b'restore tables.list', paths[1], errno.ENOSPC)
    failure = b'fatal: '+file_error(b'rename to', paths[2], errno.ENOSPC)
    if stderr != b'\n'.join([restore, warning+os.fsencode(paths[0]), *expected, failure, b'']):
        raise RuntimeError('wrong linked rollback or publication error')


def offline_linked_copy(r, original, split, paths, old):
    """Exercise the documented offline steps only on an isolated copy of the tiny fixture."""
    import shutil

    def contents(image):
        # A copy changes device/inode, never the modes, link counts or file contents.
        return {path: entry[2:] for path, entry in image.items()}

    if physical_tree(r.base) != split:
        raise RuntimeError('changed linked recovery source')
    saved, live, other, member = paths
    if ({live, other} != {r.dot/'reftable/tables.list', r.dot/'worktrees/linked/reftable/tables.list'}
            or saved != live.with_name('tables.list.prev') or member.parent != live.parent
            or member.suffix != '.ref' or member.relative_to(r.base) in original
            or live.read_bytes() != saved.read_bytes()+os.fsencode(member.name)+b'\n'):
        raise RuntimeError('not an isolated first-stack append')
    with tempfile.TemporaryDirectory() as td:
        scratch = Path(td).resolve()
        base = shutil.copytree(r.base, scratch/'copy', symlinks=True)
        copied = physical_tree(base)
        check_recovery_copy(split, copied, 'linked')
        # Track each copied generation through relocation, restore and quarantine.
        expected = {base/path: entry for path, entry in copied.items()}
        meta = base.lstat()
        expected[base] = (meta.st_dev, meta.st_ino, meta.st_mode, None, None)

        def unchanged():
            if physical_tree(r.base) != split:
                raise RuntimeError('changed linked recovery source')
            if {scratch/path: entry for path, entry in physical_tree(scratch).items()} != expected:
                raise RuntimeError('changed offline recovery files')

        # Never let a read from the copied worktree resolve back to the source.
        root = base/'repo'
        admin = root/'.git/worktrees/linked'
        gitfile = base/'linked/.git'
        if ((admin/'commondir').read_bytes() != b'../..\n'
                or gitfile.read_bytes() != b'gitdir: '+os.fsencode(r.dot/'worktrees/linked')+b'\n'
                or (admin/'gitdir').read_bytes() != os.fsencode(r.base/'linked/.git')+b'\n'):
            raise RuntimeError('unexpected linked recovery pointers')
        restored = contents(original)
        for pointer, data in ((gitfile, b'gitdir: '+os.fsencode(admin)+b'\n'),
                              (admin/'gitdir', os.fsencode(gitfile)+b'\n')):
            relative = pointer.relative_to(base)
            if split[relative] != original[relative]:
                raise RuntimeError('changed linked recovery pointer')
            unchanged()
            pointer.write_bytes(data)
            expected[pointer] = (*expected[pointer][:-1], data)
            restored[relative] = (*restored[relative][:-1], data)

        saved, live, _, member = [base/path.relative_to(r.base) for path in paths]
        retained = scratch/member.name
        unchanged()
        saved.replace(live)
        expected[live] = expected.pop(saved)
        unchanged()
        member.rename(retained)
        expected[retained] = expected.pop(member)
        unchanged()
        if contents(physical_tree(base)) != restored:
            raise RuntimeError('offline copy differs from original linked checkout')
        for cwd in (root, gitfile.parent):
            if r.git('rev-parse HEAD', cwd=cwd) != r.b.encode():
                raise RuntimeError('wrong offline worktree tip')
            r.git('fsck --full --strict', cwd=cwd)
            unchanged()
        logs = [r.git('reflog --format=%H:%gs '+name, cwd=gitfile.parent) for name in ('HEAD', 'refs/heads/linked')]
        unchanged()
        if logs != old:
            raise RuntimeError('changed linked logs')


def linked_damage(opts, target, change):
    import overlap
    with tempfile.TemporaryDirectory() as td, tempfile.TemporaryDirectory() as gates:
        r = overlap.Repo(Path(td).resolve(), opts.fori, opts.trace_env, True, seed=opts.io_seed)
        r.git('worktree add -q -b linked ../linked main')
        original = physical_tree(r.base)
        first, second = Path('.git/worktrees/linked/reftable'), Path('.git/reftable')
        if target != 'HEAD':
            first, second = second, first
        point = f'after-rename /{first}/tables.list'
        if change == 'candidate':
            point = f'after-link /{first}/tables.list.prev'

        def edit():
            left, right = linked_prefix(r, original, first, second, change)
            if change == 'candidate':
                path = r.root/first/'tables.list.new'
            elif change == 'list':
                path = r.root/second/'tables.list.lock'
            else:
                path = left if change == 'first' else right
            damage(path)

        held = [directory.relative_to('.git')/'tables.list.lock' for directory in (first, second)]
        cmd = f'-C ../linked update-ref -m inspected {target} {r.a}'
        codes = r.overlap(cmd, point, '--version', pause_candidate=True, receipt=edit,
                          held=held, success=(False, True), gate_dir=Path(gates))
        # Never replay over an invalid stack. Inspect both even if the first fsck failed.
        checks = [r.run(prefix + 'fsck --full --strict').returncode for prefix in ('', '-C ../linked ')]
        current = physical_tree(r.base)
        if codes != (128, 0) or r.errors or any(checks) or current != original:
            delta = sorted(str(k) for k in original.keys() | current.keys() if original.get(k) != current.get(k))
            raise RuntimeError(('linked damage', codes, 'fsck', checks, r.errors, delta, r.gated_stderr[:180]))


def linked_trace(target, sync, events, site):
    expected = linked_sites.publication(target, sync)
    if site:
        op, nth, path, _ = site
        local = unordered_leaf(op, path)
        expected = [e for e in expected if e[0] == op and (not local or e[2] == path)][:nth]
        if not expected or expected[-1] != site[:3] or any(e[2] == path for e in expected[:-1]):
            raise RuntimeError(('wrong linked injection site', site))
    if events[:len(expected)] != expected:
        raise RuntimeError(('shifted linked publication', target, site, events[:len(expected)]))


def linked_publications(original, target):
    expected = []
    for op, _, name in linked_sites.publication(target, False):
        if op not in ('link', 'rename'):
            continue
        saved = original[Path('repo')/name.removesuffix('.prev')] if name.endswith('.prev') else None
        expected.append((op, name, saved))
    return expected


def linked_rollback(receipts, root, original, boundary, target, *, restored):
    # The second move failed. The first list is either still installed or
    # was replaced by the original backup, never by the second list.
    expected = linked_publications(original, target)[:-1]
    _, first, _ = expected[-1]
    expected[-1] = 'rename', first, boundary[Path('repo')/first]
    # The second member is still present at the gate, but gone after a split.
    for i in range(2 if restored else 1):
        manifest = Path(expected[i][1]).with_name('tables.list.lock' if i else 'tables.list')
        leaf = boundary[Path('repo')/manifest][-1].splitlines()[-1]
        member = manifest.with_name(os.fsdecode(leaf))
        expected[i] = 'link', str(member), boundary[Path('repo')/member]
    if restored:
        expected.append(('rename', first, original[Path('repo')/first]))
    check_publications(receipts, root, expected, 'linked rollback')


def linked_installed(receipts, root, original, installed, target, *, compacted=True):
    # Compaction consumes the first two additions and replaces both lists again.
    expected = linked_publications(original, target)
    moves = [Path(name) for op, name, _ in expected if op == 'rename']
    for manifest in moves if compacted else ():
        entry = installed[Path('repo')/manifest]
        member = manifest.with_name(os.fsdecode(entry[-1].rstrip(b'\n')))
        expected.extend([('link', str(member), installed[Path('repo')/member]), ('rename', str(manifest), entry)])
    check_publications(receipts, root, expected, 'linked')


def check_publications(receipts, root, expected, label):
    rows = sorted(receipts.iterdir())
    if len(rows) != len(expected):
        raise RuntimeError((f'incomplete {label} publication receipts', len(rows)))
    for i, (row, (op, name, entry)) in enumerate(zip(rows, expected, strict=True)):
        path = os.path.relpath(os.readlink(row), root)
        pattern = '[0-9a-f]{8}'.join(map(re.escape, name.split('#')))
        if not re.fullmatch(pattern, path) or not re.fullmatch(f'{i}-{op}-[0-9]+-[0-9]+', row.name):
            raise RuntimeError((f'wrong {label} publication order', i, path))
        if entry and row.name != f'{i}-{op}-{entry[0]}-{entry[1]}':
            raise RuntimeError((f'wrong installed {label} generation', path))


def linked_failure(root, result, site, path):
    from state import TABLE
    op, _, target, code = site
    action = {'rename': b'rename to', 'close': b'close', 'link': b'link', 'unlink': b'unlink',
              'write': b'write', 'fsync': b'sync'}[op]
    if op in ('write', 'fsync'):
        if target.endswith('/tmp'):
            # The write and barrier errors identify the intended member, not the temp file.
            n = 4 if target == linked_sites.PRIVATE+'tmp' else 5
            name = result.stderr.rpartition(b'/reftable/')[2].partition(b"'")[0]
            match = TABLE.fullmatch(name)
            if not match or match[1] != f'0x{n:012x}-0x{n:012x}-'.encode():
                raise RuntimeError(('wrong linked draft range', site, name))
            path = Path(target).with_name(os.fsdecode(name))
            action += b' reftable'
        else:
            action += b' paired tables.list' if target.endswith('.new') else b' tables.list'
    elif op == 'link' and target.endswith('.prev'):
        action = b'save tables.list'
    expected = b'fatal: '+file_error(action, root/path, code)+b'\n'
    if result.returncode != 128 or result.stdout or result.stderr != expected:
        raise RuntimeError(('wrong linked failure; not replaying', site, result.returncode, result.stderr[:240]))


def linked_discard(result, path, original, target, old, new):
    # The saved list is a hard link to the original, not a copy of its contents.
    if physical_tree(path.parent).get(Path(path.name)) != original:
        raise RuntimeError('replaced retained linked backup')
    error = file_error(b'remove saved tables.list', path, errno.EIO)
    warning = b'warning: both reference stacks were published; do not repeat the update: '+error+b'\n'
    if target == 'HEAD':
        warning += f'warning: HEAD was updated to {new} (previously {old}); do not retry\n'.encode()
    if result.returncode != 128 or result.stdout or result.stderr != warning+b'fatal: '+error+b'\n':
        raise RuntimeError(('unreported committed linked update', result.returncode, result.stderr[:240]))


def linked_update_sites(events):
    # Use only the first addition on each stack, never the later compaction.
    for directory in ('.git/reftable/', '.git/worktrees/linked/reftable/'):
        first = {}
        for event in events:
            op, _, path = event
            if not path.startswith(directory):
                continue
            leaf = path[len(directory):]
            if op == 'link' and leaf.endswith('.ref'):
                leaf = 'table'
            first.setdefault((op, leaf), event)
            if (op, leaf) == ('rename', 'tables.list'):
                break
        for key in (('write', 'tmp'), ('close', 'tmp'), ('write', 'tables.list.lock'),
                    ('close', 'tables.list.lock'), ('link', 'table'), ('rename', 'tables.list')):
            yield first[key]


def linked_barriers(events):
    # The immutable files and both list drafts must be durable before publication.
    first = {}
    for event in events:
        op, _, path = event
        first.setdefault((op, path), event)
        if op == 'rename' and path.endswith('/tables.list'):
            break
    for directory in ('.git/reftable/', '.git/worktrees/linked/reftable/'):
        for op, leaf in (('fsync', 'tmp'), ('fsync', 'tables.list.lock'), ('unlink', 'tmp')):
            yield first[op, directory + leaf]


def linked_compensation(events):
    # Do not silently lose coverage if the temporary names or publication order change.
    moves = [event for event in events if event[0] == 'rename' and event[2].endswith('/tables.list')]
    first, second = moves[:2]
    if first[2] == second[2]:
        raise RuntimeError('compaction before the second list moved')
    draft, saved = first[2] + '.new', first[2] + '.prev'
    positions = []
    for op, path in (('write', draft), ('fsync', draft), ('close', draft), ('link', saved), ('unlink', saved)):
        hits = [s for s in events if s[0] == op and s[2] == path]
        if len(hits) != 1:
            raise RuntimeError(('expected one paired list operation', op, path, hits))
        event, = hits
        positions.append(events.index(event))
        yield event
    if not (positions[0] < positions[1] < positions[2] and max(positions[:-1]) < events.index(first)
            and events.index(second) < positions[-1]):
        raise RuntimeError(('misordered paired publication', events))


def linked_peer(r, trace, cmd, move, site, peer, controls, original, target):
    # A writer targeting either stack must be excluded until the failed move is undone.
    log, hit = controls/'io.log', controls/'injected'
    log.write_bytes(b'')
    op, nth, _, error = site
    r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_OP=op, OV_IO_NTH=str(nth),
                   OV_IO_ERR=str(error), OV_IO_HIT=str(hit))
    held = ('reftable/tables.list.lock', 'worktrees/linked/reftable/tables.list.lock')

    boundary = {}

    def paused():
        boundary.update(physical_tree(r.base))
        first, second = Path(move[2]).parent, Path(site[2]).parent
        linked_prefix(r, original, first, second, 'first', current=boundary)

    def blocked(p):
        check_publications(controls/'peer', r.root, [], 'blocked linked peer')
        if physical_tree(r.base) != boundary:
            raise RuntimeError('blocked linked peer changed the paused checkout')
        name = peer.split()[-2].encode()
        expected = b"fatal: update_ref failed for ref '"+name+b"': cannot lock references\n"
        if p.returncode != 128 or p.stdout or p.stderr != expected:
            raise RuntimeError(('unexpected linked peer refusal', peer, p.returncode, p.stderr[:200]))

    with tempfile.TemporaryDirectory() as td:
        codes = r.overlap(cmd, 'after-rename /' + move[2], peer, pause_candidate=True, held=held,
                          success=(False, False), gate_dir=Path(td), before_peer=paused, failed_peer=blocked,
                          expected_stdout=b'')
    events = list(sites(log, r.root))
    if not hit.is_dir() or codes != (128, 128) or r.errors or events != [move, site[:3], ('rename', nth + 1, move[2])]:
        raise RuntimeError(('missing lock, peer refusal, second failure or restore', codes, r.errors, events))
    linked_rollback(controls/'rollback', r.root, original, boundary, target, restored=True)
    return subprocess.CompletedProcess(cmd, codes[0], b'', r.gated_stderr), events


def linked_peer_append(r, original, current, receipts, name):
    from state import TABLE
    from tables import table
    private = name == 'refs/worktree/peer'
    if not private and name != 'refs/heads/peer':
        raise RuntimeError(('unknown linked peer', name))
    folder = Path(linked_sites.PRIVATE if private else linked_sites.COMMON)
    live = folder/'tables.list'
    manifest = Path('repo')/live
    prior = original[manifest]
    previous, = prior[-1].splitlines()
    base = original[manifest.with_name(os.fsdecode(previous))]
    added = current.keys() - original.keys()
    if len(added) != 1:
        raise RuntimeError(('wrong linked peer additions', sorted(added)))
    member, = added
    entry = current[member]
    leaf = os.fsencode(member.name)
    match = TABLE.fullmatch(leaf)
    n, tip = (5, r.a) if private else (6, r.b)
    if (not match or match[1] != f'0x{n:012x}-0x{n:012x}-'.encode() or member.parent != manifest.parent
            or entry[2:4] != (base[2], 1) or current[manifest][2:] != (prior[2], 1, prior[-1]+leaf+b'\n')):
        raise RuntimeError(('wrong linked peer manifest or member', member))
    # Only the common branch creates a reflog. The private peer records
    # the linked tip, not HEAD in the original checkout.
    old = table(base[-1])
    expected = {'version': old['version'], 'width': old['width'], 'range': (n, n),
                ('ref', name.encode()): (0, 1, (tip,))}
    if not private:
        expected['log', name.encode(), n] = ('0'*len(tip), tip, r.env['GIT_COMMITTER_NAME'].encode(),
                                             r.env['GIT_COMMITTER_EMAIL'].encode(),
                                             int(r.env['GIT_COMMITTER_DATE'].split()[0]), 0, b'\n')
    if table(entry[-1]) != expected or current != original | {manifest: current[manifest], member: entry}:
        raise RuntimeError('linked peer changed other records or files')
    check_publications(receipts, r.root, [('rename', str(folder/member.name), entry),
                                          ('rename', str(live), current[manifest])], 'linked peer')


def linked_trials(events, sync, fixed):
    if sync:
        for plan in (linked_barriers, linked_compensation):
            for event in plan(events):
                yield (*event, errno.EIO), {}
        return
    for event in linked_update_sites(events):
        if not fixed or event[0] == 'rename':
            yield (*event, errno.EIO), {}
    if fixed:
        first, second = [e for e in events if e[0] == 'rename' and e[2].endswith('/tables.list')][:2]
        if first[2] == second[2]:
            raise RuntimeError('first stack compacted before paired update')
        for peer in ('update-ref refs/heads/peer HEAD', '-C ../linked update-ref refs/worktree/peer HEAD'):
            yield (*second, errno.EIO), dict(race=(first, '-c reftable.lockTimeout=0 ' + peer))
        yield (*second, errno.ENOSPC), dict(restore=first)


def linked_records(image):
    # %H:%gs cannot distinguish an old-to-new entry from a new-to-new entry.
    return sorted((path.rsplit('/', 1)[0], key[1], *value[:2])
                  for path, entry in image.items() if path.endswith('.ref') and '/reftable/' in path
                  for key, value in entry[1].items() if key[0] == 'log' and value and value[-1] == b'inspected\n')


def linked_update(opts, target, revision, site=None, clean=None, *, sync=False, race=None, restore=None):
    import overlap
    prefix = '-C ../linked '
    if sync:
        prefix += '-c core.fsync=reference -c core.fsyncMethod=writeout-only '
    cmd = prefix + 'update-ref -m inspected ' + target + ' ' + revision
    algorithm = opts.kind.split('-')[0]
    with tempfile.TemporaryDirectory() as td:
        # Keep the hit marker and trace outside the image checked before replay.
        controls = Path(td).resolve()
        r = overlap.Repo(controls/'fixture', opts.fori, {}, True, seed=opts.io_seed)
        r.git('worktree add -q -b linked ../linked main')

        def logs():
            return [r.git(prefix + 'reflog --format=%H:%gs ' + ref) for ref in ('HEAD', 'refs/heads/linked')]

        def snapshot(*, same_fixture):
            from state import TABLE
            writers.check_locks(r)
            image = writers.retry_state(r, algorithm)
            for admin in ('', 'worktrees/linked'):
                writers.check_listed_tables(r, admin)
                directory = r.dot/admin/'reftable'
                if same_fixture:
                    # A byte-identical peer replacement is not our restored generation.
                    image['raw stack ' + admin] = physical_tree(directory)
                else:
                    manifest = (directory/'tables.list').read_bytes()
                    members = [(directory/os.fsdecode(name)).read_bytes() for name in manifest.splitlines()]
                    # Across fixtures only the random filenames differ. Keep order and encoded bytes.
                    image['raw stack ' + admin] = TABLE.sub(rb'\1SALT.ref', manifest), members
            return image

        def check():
            r.git('fsck --full --strict')
            r.git(prefix + 'fsck --full --strict')
            if r.oid() != r.b or r.git(prefix + 'symbolic-ref HEAD') != b'refs/heads/linked':
                raise RuntimeError('changed main tip or detached linked HEAD')

        old = logs()
        before = snapshot(same_fixture=True)
        discard = site and site[0] == 'unlink' and site[2].endswith('/tables.list.prev')
        physical = physical_tree(r.base)
        first, second = Path(linked_sites.PRIVATE), Path(linked_sites.COMMON)
        if target != 'HEAD':
            first, second = second, first
        receipts = controls/'publications'
        receipts.mkdir()
        observed = dict(opts.trace_env, OV_LINKED_PUBLICATIONS=str(receipts))
        if race or restore:
            rollback = controls/'rollback'
            rollback.mkdir()
            stopped = dict(opts.trace_env, OV_LINKED_PUBLICATIONS=str(rollback))
        if restore:
            prev = r.root/(restore[2] + '.prev')
            original = (r.root/restore[2]).read_bytes()
            result, events = paired_rename(stopped, r.root, overlap.argv(r.exe, cmd), r.env, restore, site[:3])
            linked_trace(target, sync, events, site)
            check()
            current = snapshot(same_fixture=True)
            if (result.returncode != 128 or current != before or logs() != old or r.oid('linked') != r.b
                    or physical_tree(r.base) != physical):
                # Never replay over a visible partial transaction, even with a named backup.
                split = physical_tree(r.base)
                member, = linked_prefix(r, physical, first, second, 'split', current=split)
                linked_rollback(rollback, r.root, physical, split, target, restored=False)
                paths = prev, r.root/restore[2], r.root/site[2], member
                linked_receipts(result.stderr, paths)
                expected = old.copy()
                slot = 0 if target == 'HEAD' else 1
                expected[slot] = r.a.encode()+b':inspected\n'+old[slot]
                tip = r.b if target == 'HEAD' else r.a
                record = ('repo/'+str(first), target.encode(), r.b, r.a)
                if (result.returncode != 128 or result.stdout or prev.read_bytes() != original
                        or logs() != expected or r.oid('linked') != tip or r.git(prefix+'rev-parse HEAD') != tip.encode()
                        or linked_records(current) != [record]):
                    raise RuntimeError(('unexpected linked split state', target, result.returncode))
                offline_linked_copy(r, physical, split, paths, old)
                # The disk refused the restore as well, so the split cannot be undone.
                # The first stack alone is published and its old list is named.
                print('verified linked split', target, 'first stack only; backup and offline copy', flush=True)
                return
            raise RuntimeError('refused restore left no split')
        elif race:
            from copy import copy
            move, peer = race
            peer_receipts = controls/'peer'
            peer_receipts.mkdir()
            child = copy(r)
            child.env = dict(r.env, **opts.trace_env, OV_LINKED_PUBLICATIONS=str(peer_receipts))
            result, events = linked_peer(child, stopped, cmd, move, site, peer, controls, physical, target)
            linked_trace(target, sync, events, site)
        else:
            env = dict(r.env, OV_IO_UNLINK='1') if sync else r.env
            if discard:
                path = r.root/site[2]
                admin = 'worktrees/linked' if target == 'HEAD' else ''
                backup = before['raw stack '+admin][Path('tables.list')]
            # Pin the old list across publication so a replacement cannot reuse its inode.
            with path.with_suffix('').open('rb') if discard else nullcontext() as pin:
                if discard:
                    meta = os.fstat(pin.fileno())
                    if (meta.st_dev, meta.st_ino, meta.st_mode, meta.st_nlink, pin.read()) != backup or meta.st_nlink != 1:
                        raise RuntimeError('changed original linked manifest')
                trace = observed if (not site or discard) and opts.fori != opts.upstream else opts.trace_env
                result, events = run(trace, controls, r.root, overlap.argv(r.exe, cmd), env, b'', site, 'update-ref')
                if site or opts.fori != opts.upstream:
                    linked_trace(target, sync, events, site)
                if discard:
                    linked_discard(result, path, backup, target, r.b, r.a)
        # Both lists moved on a discard failure. Never repeat that update.
        if site and not discard:
            if physical_tree(r.base) != physical:
                raise RuntimeError('linked checkout changed before inspection; not replaying')
            check()
            now = logs()
            tip = r.oid('linked')
            unchanged = snapshot(same_fixture=True) == before
            if tip != r.b or now != old or not unchanged or physical_tree(r.base) != physical:
                raise RuntimeError(('linked update first error; not replaying', result.returncode, tip,
                                    [a != b for a, b in zip(now, old, strict=True)], unchanged))
            path = site[2] if restore else list(records(controls/'io.log', r.root))[site[1]-1][1]
            linked_failure(r.root, result, site, path)
            if physical_tree(r.base) != physical:
                raise RuntimeError('changed linked retry input; not replaying')
            saved_env = r.env
            r.env = dict(saved_env, **observed)
            try:
                result = r.run(cmd, exe=r.exe)
            finally:
                r.env = saved_env
        if not discard and (result.returncode or result.stdout or result.stderr):
            raise RuntimeError(('unexpected linked update output', result.returncode, result.stderr[:240]))
        installed = physical_tree(r.base)
        if opts.fori != opts.upstream:
            linked_prefix(r, physical, first, second, 'discard' if discard else 'complete', current=installed)
            linked_installed(receipts, r.root, physical, installed, target, compacted=not discard)
        check()
        expected = [r.a.encode() + b':inspected\n' + log for log in old]
        image = snapshot(same_fixture=False)
        if discard:
            name = 'repo/' + site[2]
            if image.pop(name) != (backup[2], backup[4]):
                raise RuntimeError('retained backup differs from original manifest')
        changed = sorted(k for k in clean.keys() | image.keys() if clean.get(k) != image.get(k)
                         and not (discard and ('/reftable/' in str(k) or str(k).startswith('raw stack')))) if site else []
        updates = linked_records(image)
        wanted = [('repo/.git/reftable', b'refs/heads/linked', r.b, r.a),
                  ('repo/.git/worktrees/linked/reftable', b'HEAD', r.b, r.a)]
        if (r.oid('linked') != r.a or logs() != expected or updates != wanted or changed
                or physical_tree(r.base) != installed):
            raise RuntimeError(('linked update final error', result.returncode, updates, changed))
        if race:
            released = child.run(peer)
            published = physical_tree(r.base)
            name = peer.split()[-2]
            private = name.startswith('refs/worktree/')
            verify = ('-C ../linked ' if private else '') + 'rev-parse --verify ' + name
            if released.returncode or released.stdout or released.stderr:
                raise RuntimeError(('linked peer failed after release', peer, released.stderr[:200]))
            linked_peer_append(r, installed, published, peer_receipts, name)
            if r.git(verify) != (r.a if private else r.b).encode() or logs() != expected:
                raise RuntimeError(('wrong linked peer tip or logs', name))
            check()
            if physical_tree(r.base) != published:
                raise RuntimeError('linked peer result changed during inspection')
        return events, image


def linked_checkout(opts):
    import overlap
    # The private stack compacts after HEAD publication, while the common branch stays put.
    stack = '.git/worktrees/linked/reftable/tables.list'
    trials = [None]
    for site in trials:
        with tempfile.TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), opts.fori, {}, True, seed=opts.io_seed)
            cmd, data = writers.prepare(r, 'checkout-topic')
            r.git('branch keep-tip')
            r.git('worktree add -q -b linked ../linked main')
            receipts = writers.acknowledged(r)
            old = r.oid()
            linked = '-C ../linked '
            log = r.git(linked + 'reflog --format=%H%x20%gs HEAD')
            result, events = run(opts.trace_env, r.base, r.root, overlap.argv(r.exe, linked + cmd),
                                 r.env, data, site, 'checkout-topic')
            if site is None:
                if result.returncode:
                    raise RuntimeError(('linked checkout baseline', result.stderr[:200]))
                first, last = [i for i, (op, _, path) in enumerate(events) if (op, path) == ('rename', stack)]
                # Release of the input-list guard, then close of the replacement list.
                guard, draft = [e for e in events[first+1:last] if e[0] == 'close'
                                and e[2].removesuffix(' (deleted)') == stack + '.lock']
                trials.extend((*event, error) for event in (guard, draft) for error in ERRORS)
            else:
                warning = b'warning: HEAD was updated to refs/heads/topic; do not retry'
                if (result.returncode != 128 or result.stderr.splitlines().count(warning) != 1
                        or b'fatal: cannot close ' not in result.stderr):
                    raise RuntimeError(('unreported linked checkout', site, result.stderr[:240]))
            expected = r.published.encode() + b' checkout: moving from linked to topic\n' + log
            if (r.oid() != old or r.git('symbolic-ref HEAD') != b'refs/heads/main' or r.oid('main') != old
                    or r.git(linked + 'symbolic-ref HEAD') != b'refs/heads/topic'
                    or r.git(linked + 'reflog --format=%H%x20%gs HEAD') != expected
                    or r.git(linked + 'rev-parse :three') != r.git('rev-parse topic:three')
                    or (r.base/'linked/three').read_bytes() != b'three\n' or (r.root/'three').exists()):
                raise RuntimeError('incomplete linked checkout or changed main worktree')
            writers.check_acknowledged(r, receipts, 'checkout-topic')
            writers.check_locks(r)
            writers.check_listed_tables(r)
            writers.check_listed_tables(r, 'worktrees/linked')
            r.git(linked + 'fsck --full --strict')
            if site:
                retry = r.run(linked + 'pack-refs --auto', exe=r.exe)
                if retry.returncode:
                    raise RuntimeError(('linked compaction failed', retry.stderr[:200]))
                writers.check_locks(r)
                writers.check_listed_tables(r, 'worktrees/linked')
                r.git('fsck --full --strict')
            image = writers.retry_state(r, opts.kind.split('-')[0])
            if site is None:
                baseline = image
            else:
                writers.compare_retry(baseline, image, r, 'linked checkout compaction', site)


def late_commit_index(opts, unborn):
    import overlap
    # With -a the held index is published after HEAD, unlike an ordinary refresh.
    for error in (None, *ERRORS):
        with tempfile.TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), opts.fori, {}, False, seed=opts.io_seed)
            r.git('branch keep-tip')
            old = r.oid()
            branch = 'initial' if unborn else 'main'
            if unborn:
                r.git('symbolic-ref HEAD refs/heads/initial')
            receipts = writers.acknowledged(r)
            original = (r.dot/'index').read_bytes()
            (r.root/'two').write_bytes(b'edited\n')
            args = overlap.argv(r.exe, 'commit -aqm edited')
            result, events = run(opts.trace_env, r.base, r.root, args, r.env, b'',
                                 (*site, error) if error else None, 'commit-staged')
            if not error:
                site, = (e for e in events if e[0] == 'rename' and e[2] == '.git/index')
                if result.returncode:
                    raise RuntimeError(('failed commit -a baseline', result.stderr[:200]))
                new = r.oid()
                if r.oid(':two') != r.oid('HEAD:two'):
                    raise RuntimeError('commit -a baseline did not update index')
            else:
                prior = '' if unborn else f' (previously {old})'
                warning = f'warning: HEAD was updated to {new}{prior}; do not retry'.encode()
                warnings = [line for line in result.stderr.splitlines() if line.startswith(b'warning: HEAD')]
                if (result.returncode != 128 or b'fatal: cannot rename ' not in result.stderr
                        or warnings != [warning] or (r.dot/'index').read_bytes() != original):
                    raise RuntimeError(('unreported late index failure', result.returncode, result.stderr[:240]))
            if (r.oid() != new or r.oid(branch) != new or r.git('symbolic-ref HEAD') != f'refs/heads/{branch}'.encode()
                    or r.git('show -s --format=%P HEAD') != (b'' if unborn else old.encode())
                    or r.run('show HEAD:two').stdout != b'edited\n' or (r.root/'two').read_bytes() != b'edited\n'
                    or r.run('show :two').stdout != (b'two\n' if error else b'edited\n')):
                raise RuntimeError('incorrect committed state after index publication')
            for ref in ('HEAD', branch):
                expected = [new.encode()] if unborn and ref == branch else [new.encode(), old.encode()]
                if r.git(f'reflog -2 --format=%H {ref}').splitlines() != expected:
                    raise RuntimeError(('wrong receipt after commit -a', ref))
            writers.check_acknowledged(r, receipts, 'commit-staged')
            writers.check_locks(r)
            if opts.kind.endswith('-reftable'):
                writers.check_listed_tables(r)
            r.git('fsck --full --strict')
    print('PASS commit -a late index rename: committed IDs, original index, ENOSPC and EIO', branch, flush=True)


def checkout_peer(opts, writer, guard):
    import overlap
    # The committed hook changes HEAD again before the failing transaction returns.
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), opts.fori, {}, True, seed=opts.io_seed)
        cmd, data = writers.prepare(r, writer)
        r.git('branch keep-tip')
        receipts = writers.acknowledged(r)
        old = r.oid()
        target = 'refs/heads/topic' if writer == 'checkout-topic' else r.published
        hook = r.dot/'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        git = shlex.quote(str(opts.upstream))
        hook.write_text(f'''#!/bin/sh
[ "$1" = committed ] || exit 0
unset LD_PRELOAD DYLD_INSERT_LIBRARIES
{git} rev-parse HEAD >../observed &&
exec {git} -c core.hooksPath=/dev/null symbolic-ref -m peer HEAD refs/heads/main
''')
        hook.chmod(0o755)
        result, _ = run(opts.trace_env, r.base, r.root, overlap.argv(r.exe, cmd), r.env, data,
                        (*guard, errno.EIO), writer)
        warnings = [line for line in result.stderr.splitlines() if line.startswith(b'warning: HEAD was updated to ')]
        if (result.returncode != 128 or b'fatal: cannot close ' not in result.stderr
                or warnings != [f'warning: HEAD was updated to {target}; do not retry'.encode()]
                or (r.base/'observed').read_text() != r.published + '\n'
                or r.oid() != old or r.git('symbolic-ref HEAD') != b'refs/heads/main'
                or r.oid('HEAD@{1}') != r.published or r.git('reflog -1 --format=%gs HEAD') != b'peer'):
            raise RuntimeError(('lost or misreported checkout after committed hook', result.returncode, result.stderr[:240]))
        writers.check_acknowledged(r, receipts, writer)
        writers.check_locks(r)
        writers.check_listed_tables(r)
        r.git('fsck --full --strict')
        print('PASS checkout warning retained original target after peer move', writer, flush=True)


def merge_retirement(opts, suffix=None, error=None, clean=None, *, full=False):
    import overlap
    algorithm, backend = opts.kind.split('-')
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), opts.fori, {}, backend == 'reftable', seed=opts.io_seed)
        cmd, data = writers.prepare(r, 'merge-driver')
        r.git('branch keep-tip')
        original = (r.root/'two').lstat()
        env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        stage = '.git/.fori-stage-#'
        site = None
        if suffix is not None:
            env['OV_IO_LEAF'] = str(r.dot/'.fori-stage-*-*') + suffix
            site = ('unlink', 1, stage + suffix, error)
        result, events = run(opts.trace_env, r.base, r.root, overlap.argv(r.exe, cmd), env, data, site, 'merge-driver',
                             full=full)
        writers.check_locks(r)
        if backend == 'reftable':
            writers.check_listed_tables(r)
        r.git('fsck --full --strict')
        image = writers.retry_state(r, algorithm)
        if not site:
            writers.check_publication(r, 'merge-driver')
            keys = [event[::2] for event in events]
            move, = [n for n, key in enumerate(keys) if key == ('rename', '0')]
            publish = max(n for n, key in enumerate(keys) if key == ('rename', '.git/index'))
            if not (result.returncode == 0 and move < publish < keys.index(('unlink', stage + '/0'))
                    < keys.index(('unlink', stage)) < keys.index(('rename', '.git/MERGE_HEAD'))):
                raise RuntimeError(('unexpected merge retirement order', result.returncode, events))
            return image
        if not full:
            # One failed removal is repeated: the merge ends as if nothing had happened.
            if result.returncode or events != [site[:3], (site[0], 2, site[2])] or image != clean:
                raise RuntimeError(('one cleanup failure was not repeated', site, result.returncode, events,
                                    [k for k in image.keys() | clean.keys() if image.get(k) != clean.get(k)]))
            print('verified repeated merge cleanup', site, flush=True)
            return
        clean = {k: v for k, v in clean.items() if k not in {'repo/.git/' + m for m in writers.MERGE_STATE}}
        # The index is installed, but the pending merge markers must not be. Inspect, never replay.
        directory, = r.dot.glob('.fori-stage-*')
        path = directory/'0' if suffix else directory
        warning = b'warning: merge index was installed; inspect the worktree before retrying'
        if (result.returncode != 128 or events[:1] != [site[:3]] or {e[::2] for e in events} != {site[:3:2]}
                or warning not in result.stderr.splitlines()
                or os.fsencode(path) not in result.stderr or directory.lstat().st_mode != 0o40700):
            raise RuntimeError(('unreported merge cleanup failure', site, result.returncode, result.stderr[:240]))
        key = str(directory.relative_to(r.base))
        expected = clean | {key: 0o40700}
        if suffix:
            if not os.path.samestat(original, path.lstat()) or path.lstat().st_nlink != 1:
                raise RuntimeError('retained merge input is not the original inode')
            expected[key + suffix] = original.st_mode, b'main\n'
        if image != expected:
            raise RuntimeError(('unexpected post-index merge state', site,
                                [k for k in image.keys() | expected.keys() if image.get(k) != expected.get(k)]))
        print('verified merge cleanup without replay', site, flush=True)


def persistent_retirement(opts, site):
    import overlap
    # Git has no private retirement stage. Prove that success on a transient
    # error required the retry, and that the same permanent error is reported.
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), opts.fori, {}, False, seed=opts.io_seed)
        cmd, data = writers.prepare(r, 'linked-remove')
        r.git('branch keep-tip')
        receipts = writers.acknowledged(r)
        directory = (r.dot/'worktrees/linked').stat()
        (r.root/'two').write_bytes(b'unrelated edit\n')
        result, _ = run(opts.trace_env, r.base, r.root, overlap.argv(r.exe, cmd), r.env, data,
                        site, 'linked-remove', full=True)
        retained, = r.dot.glob('.fori-stage-*/retired')
        failed = r.root / next(records(r.base/'io.log', r.root))[1]
        if (result.returncode != 128 or os.fsencode(retained) not in result.stderr
                or not os.path.samestat(directory, retained.lstat()) or (r.root/'two').read_bytes() != b'unrelated edit\n'
                or not failed.is_relative_to(retained) or not failed.exists() or r.oid() != r.b
                or os.path.lexists(r.base/'linked') or os.path.lexists(r.dot/'worktrees/linked')):
            raise RuntimeError(('unreported or incomplete retirement', result.returncode, result.stderr[:200]))
        if any(not p.is_relative_to(retained) for p in r.base.rglob('*.lock')):
            raise RuntimeError('live lock after failed retirement')
        writers.check_acknowledged(r, receipts, 'linked-remove')
        r.git('fsck --full --strict')


def descriptor_free(writer, events):
    # Replacing a symlink publishes by rename without opening a file.
    if writer == 'apply-link':
        return events == [('rename', 1, 'pointer')]
    # Pruning can also remove empty fanout directories.
    ops = {event[0] for event in events}
    return writer in writers.UNLINK_ONLY and 'unlink' in ops and ops <= {'unlink', 'rmdir'}


def effects(opts, trial):
    import overlap
    failures = planned = passed = classified = 0
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        opts.trace_env = overlap.build_trace(base, io_errors=True)
        for exe in (opts.upstream, opts.fori):
            overlap.require_dynamic(exe, opts.trace_env, base)
        opts.io_editor = controls(opts.trace_env, base)
        opts.push_closes = {}
        if 'module-fetch' in opts.effects:
            root = base/'guard-control'
            path = root/module_guard.LOCK
            path.parent.mkdir(parents=True)
            leaf = module_guard.LOCK + (' (deleted)' if sys.platform == 'linux' else '')
            site = ('close', 1, leaf, errno.EIO)
            result, events = run(opts.trace_env, root, root, [opts.io_editor, 'guard', path],
                                 os.environ, b'', site, 'module-fetch')
            if result.returncode or events != [site[:3]] or path.exists():
                raise RuntimeError(('failed child lock control', result.returncode, events))
            print('PASS child lock close control: unlinked exclusive guard, EIO, descriptor consumed')
            # Keep the literal '/./' in both syscalls, not the decoded descriptor name.
            root = base/'live-guard-control'
            path = root/module_guard.LOCK
            path.parent.mkdir(parents=True)
            site = ('close', 1, module_guard.LOCK, errno.EIO)
            result, events = run(opts.trace_env, root, root,
                                 [opts.io_editor, 'live-guard', str(root) + '/' + module_guard.CHILD_LOCK],
                                 os.environ, b'', site, 'module-fetch')
            if result.returncode or events != [site[:3]] or os.path.lexists(path):
                raise RuntimeError(('failed live child lock control', result.returncode, events))
            print('PASS child lock close control: live dotted guard, EIO, descriptor consumed before unlink')
        # Reuse the overlap identity and dates: am must reconstruct the exact tip.
        algorithm, refs = opts.kind.split('-')
        opts.io_seed = overlap.Repo(base/'seed', opts.upstream, {}, refs == 'reftable', algorithm=algorithm)
        import checkpoint_marks
        import commit_retirement
        import index_retirement
        import mail_faults
        import midx_faults
        import pending_merge
        import resolution_retirement
        if 'sparse-set' in opts.effects:
            import sparse_metadata
            try:
                sparse_metadata.controls(opts, base/'sparse-metadata')
            except Exception as exc:
                failures += 1
                print('FAIL sparse metadata', repr(exc), flush=True)
        from retirement import LEGACY, gitfile_trials, legacy_trials, relink_trials
        for writer, cases, trials in (('commit-staged', commit_retirement.CASES, commit_retirement.trials),
                                      ('commit-staged', index_retirement.CASES, index_retirement.trials),
                                      ('push-quiet', ('reservations',), index_retirement.stash_trials),
                                      ('import-checkpoint', ('marks',), checkpoint_marks.trials),
                                      ('merge-pending', ('markers',), pending_merge.trials),
                                      ('merge-pending', ('bare', 'merge'), resolution_retirement.trials),
                                      ('cherry-pick', ('pick', 'revert', 'range'), resolution_retirement.trials),
                                      ('module-rm-embedded', ('module-rm-embedded',), gitfile_trials),
                                      ('module-rm-populated', ('module-rm-populated',), gitfile_trials),
                                      ('refs-migrate', LEGACY, legacy_trials),
                                      ('merge-driver', (True, False), relink_trials),
                                      ('repack-rollup', ('write', 'detached', 'compact'), midx_faults.trials)):
            if writer not in opts.effects or (writer == 'merge-driver' and opts.fori == opts.upstream):
                continue
            group = 'MIDX' if writer == 'repack-rollup' else 'retirement'
            for case in cases:
                try:
                    for label, check in trials(opts, case):
                        planned += 1
                        try:
                            check()
                            passed += 1
                            print('verified', group, writer, case, label, flush=True)
                        except Exception as exc:
                            failures += 1
                            print('FAIL', group, writer, case, label, repr(exc), flush=True)
                except Exception as exc:
                    failures += 1
                    label = 'MIDX setup' if group == 'MIDX' else 'retirement baseline'
                    print('FAIL', label, writer, case, repr(exc), flush=True)
        if 'refs-migrate' in opts.effects and opts.fori != opts.upstream:
            for change in ('config', 'replace', 'draft', 'member', 'foreign', 'adopt', 'cleanup'):
                planned += 1
                try:
                    migration_peer(opts, change)
                    passed += 1
                    print('verified migration peer', change, flush=True)
                except Exception as exc:
                    failures += 1
                    print('FAIL migration peer', change, repr(exc), flush=True)
        if 'update-ref' in opts.effects and refs == 'reftable':
            for target in ('HEAD', 'refs/heads/linked'):
                if opts.fori != opts.upstream:
                    for change in ('candidate', 'first', 'second', 'list'):
                        planned += 1
                        try:
                            linked_damage(opts, target, change)
                            passed += 1
                            print('verified linked draft check', target, change, flush=True)
                        except Exception as exc:
                            failures += 1
                            print('FAIL linked draft check', target, change, repr(exc), flush=True)
                # Also replay a fixed id: HEAD~ may no longer resolve after a split move.
                for revision, sync in (('HEAD~ HEAD', False), (opts.io_seed.a, False), ('HEAD~ HEAD', True)):
                    try:
                        events, clean = linked_update(opts, target, revision, sync=sync)
                        if opts.fori == opts.upstream:
                            print('verified linked update-ref Git baseline', target, revision, sync, flush=True)
                            continue  # Native staging uses private temporary files and hard links.
                        for site, extra in linked_trials(events, sync, revision == opts.io_seed.a):
                            planned += 1
                            try:
                                linked_update(opts, target, revision, site, clean, sync=sync, **extra)
                                passed += 1
                                print('verified linked update-ref', target, revision, site, extra, flush=True)
                            except Exception as exc:
                                failures += 1
                                print('FAIL linked update-ref', target, revision, site, extra, repr(exc), flush=True)
                    except Exception as exc:
                        failures += 1
                        print('FAIL linked update-ref', target, revision, 'baseline or coverage', repr(exc), flush=True)
        if 'merge-driver' in opts.effects and opts.fori != opts.upstream:
            try:
                clean = merge_retirement(opts)
            except Exception as exc:
                failures += 1
                print('FAIL merge-driver retirement baseline', repr(exc), flush=True)
            else:
                for suffix in ('/0', ''):
                    for error in ERRORS:
                        planned += 1
                        try:
                            merge_retirement(opts, suffix, error, clean)
                            merge_retirement(opts, suffix, error, clean, full=True)
                            passed += 1
                        except Exception as exc:
                            failures += 1
                            print('FAIL merge-driver retirement', suffix, error, repr(exc), flush=True)
        for writer in opts.effects:
            try:
                if writer == 'commit-staged' and opts.fori != opts.upstream:
                    late_commit_index(opts, False)
                    late_commit_index(opts, True)
                if writer == 'import-checkpoint':
                    check_edge_output(opts, base/'edges', refs == 'reftable')
                if writer in mail_faults.OUTPUTS and opts.fori == opts.upstream:
                    mail_faults.controls(opts, base/writer, writer)
                baseline = {}
                gc_pack = {} if writer == 'gc-full' and refs == 'reftable' and opts.fori != opts.upstream else None
                git_pack = {} if writer == 'gc-full' and refs == 'reftable' else None
                candidate = trial(opts, writer, baseline=baseline, gc_pack=gc_pack, git_pack=git_pack)
                if not candidate:
                    raise RuntimeError('no interposed I/O sites')
                if writer in module_retirement.WRITERS and opts.fori != opts.upstream:
                    module_retirement.inventory(writer, candidate)
                tracking = {}
                if writer in clone_faults.WRITERS and opts.fori != opts.upstream:
                    tracking = clone_faults.tracking(writer, candidate)
                resets = {}
                if writer == 'reset-hard' and opts.fori != opts.upstream:
                    resets = reset_faults.phases(candidate, refs == 'reftable')
                expiry = None
                if gc_pack is not None:
                    expiry = gc_faults.phases(candidate)
                    storage = gc_faults.storage_plan(candidate, baseline, gc_pack)
                filters = {}
                if writer == 'filter-branch' and refs == 'reftable' and opts.fori != opts.upstream:
                    filters = retry_tables.filter_phases(candidate)
                final = set()
                if refs == 'reftable' and opts.fori != opts.upstream:
                    if writer == 'push' and len(retry_tables.parts(baseline)) == 2:
                        retry_tables.check_split_push(candidate, baseline)
                    elif writer in retry_tables.FINAL or writer in ('merge-pending', 'merge-driver', 'pull'):
                        final = retry_tables.final_compaction(writer, candidate)
                late = {}
                staged = {}
                if writer == 'commit-staged' and refs == 'reftable' and opts.fori != opts.upstream:
                    git_events, reference = trial(opts, writer, oracle=True, counterpart=True)
                    native = late_retry.staged_closes(candidate, False)
                    git = late_retry.staged_closes(git_events, True)
                    idle, cleanup = native
                    peer, = git
                    staged = {idle: (native[idle], None), cleanup: (native[cleanup], git[peer])}
                    late = {cleanup: peer}
                elif final or expiry:
                    git_events, reference = trial(opts, writer, oracle=True, counterpart=True, git_pack=git_pack)
                    late = late_retry.plan(writer, candidate, git_events, final)
                push = {}
                if writer == 'push':
                    push_faults.receiver_close(candidate)
                    if opts.fori != opts.upstream:
                        push = push_faults.phases(candidate, refs == 'reftable', final)
                if writer in writers.CHECKOUT_HEAD and refs == 'reftable' and opts.fori != opts.upstream:
                    guard = checkout_guard(candidate)
                    if writer != 'smudge':
                        checkout_peer(opts, writer, guard)
                    if writer == 'checkout-topic':
                        linked_checkout(opts)
                if writer == 'am-apply':
                    phases = [key[2] for key in purposes(candidate, writer) if key[:2] == ('rename', '.git/index')]
                    if phases not in ([1, 2], [('pre', 1), 1, 2]):
                        raise RuntimeError(('missing staged or cache-tree index publication', phases))
                staged_mail = opts.fori != opts.upstream and mail_faults.staged(writer, candidate)
                trials = list(replays(writer, candidate, git_self=opts.fori == opts.upstream))
                driver_pairs = {}
                if writer == 'merge-driver' and refs == 'reftable' and opts.fori != opts.upstream:
                    import driver_recovery
                    driver_pairs = driver_recovery.ordinary_plan(candidate, git_events, trials, late, baseline, reference)
                events = [event for event, _, _ in trials]
                if not any(op == 'close' for op, _, _ in events) and not descriptor_free(writer, events):
                    raise RuntimeError('no writable close to inject')
                if writer == 'multi-pick' and sum(
                        op == 'rename' and path == '.git/sequencer/todo' for op, _, path in candidate) != 2:
                    raise RuntimeError('missing initial or advanced sequencer todo')
                required = {
                    'archive': ('close', 'out/head.tar'),
                    'archive-remote': ('close', 'out/head.tar') if opts.fori == opts.upstream else ('link', 'out/head.tar'),
                    'gc-full': ('fsync', '.git/objects/info/commit-graph.lock'),
                    'write-tree': ('write', '.git/index.lock'),
                }.get(writer)
                if required and not any((op, path) == required for op, _, path in candidate):
                    raise RuntimeError(('missing mandatory publication site', required))
                staged_archive = writer == 'archive-remote' and opts.fori != opts.upstream
                if staged_archive:
                    output = [(op, path) for op, _, path in candidate if path in ('out/tmp', 'out/head.tar')]
                    if (output[-2:] != [('close', 'out/tmp'), ('link', 'out/head.tar')]
                            or ('write', 'out/tmp') not in output or ('write', 'out/head.tar') in output):
                        raise RuntimeError(('missing staged remote archive write, close or exclusive link', output))
                if writer == 'rerere-record' and opts.fori != opts.upstream:
                    operations = {op for op, _, path in candidate if rerere_record_site(writer, op, path)}
                    if operations != {'write', 'close', 'rename'}:
                        raise RuntimeError(('missing rerere record publication site', operations))
                if writer == 'reset-hard' and any(op == 'write' and path == 'one' for op, _, path in candidate):
                    raise RuntimeError('unnecessary reset write risks truncating an unchanged file')
                if writer in ('merge-pending', 'merge-driver') and opts.fori != opts.upstream:
                    drafts = {(op, path) for op, _, path in candidate}
                    if not all((op, f'.git/{name}.lock') in drafts for name in writers.MERGE_STATE for op in ('write', 'close')):
                        raise RuntimeError('missing pending merge draft write or close')
                tool_path = {'difftool': 'out/observed', 'difftool-writeback': writers.TOOL_OUTPUT,
                             'merge-driver': 'driver-output'}.get(writer)
                if tool_path and opts.fori != opts.upstream:
                    if not {'write', 'close'} <= {op for op, _, path in candidate if path == tool_path}:
                        raise RuntimeError('missing tool output write or close')
                if writer == 'linked-remove' and opts.fori != opts.upstream:
                    if ('unlink', 1, RETIRED + '/gitdir.lock') not in candidate:
                        raise RuntimeError('missing private registration cleanup')
                if writer == 'repack-rollup' and opts.fori != opts.upstream:
                    closes = Counter(path.removesuffix(' (deleted)') for op, _, path in candidate if op == 'close')
                    if any(closes[path] != 2 for path in ROLLUP_LOCKS):
                        raise RuntimeError(('missing rollup publication or cleanup guard', closes))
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
            print('site targets', writer, json.dumps(candidate, separators=(',', ':')))
            print('site trials', writer, sum(1 if full else len(ERRORS) for _, _, full in trials))
            if staged_mail:
                # A supplemental failure must not hide the ordinary site inventory.
                try:
                    mail_faults.controls(opts, base/writer, writer)
                except Exception as exc:
                    failures += 1
                    print('FAIL mail body', writer, repr(exc), flush=True)
            upstream = None
            guard_image = {} if writer == 'module-fetch' else None
            retries = Counter()
            late_counts = Counter()
            for (op, nth, path), purpose, full in trials:
                paired = (reference, late[op, nth, path]) if (op, nth, path) in late else None
                for error in ((errno.ENOSPC,) if full else ERRORS):
                    planned += 1
                    site = (op, nth, path, error)
                    label = 'full disk' if full else errno.errorcode[error]
                    try:
                        if full and site in driver_pairs:
                            peer = driver_pairs[site]
                            driver_recovery.ordinary(opts, trial, site, peer, baseline, candidate, git_events)
                            print('persistent ENOSPC merge-driver', site, 'Git', peer,
                                  'status 128/128 retry 2/2 preserved output', flush=True)
                            classified += 1
                            late_counts['classified'] += 1
                            continue
                        diagnostics = []
                        retirement = writer == 'linked-remove' and retired_unlink(op, path)
                        reset_table = reset_table_site(opts, writer, path)
                        tool_output = path == tool_path and op in ('write', 'close')
                        checkout_table = (writer in writers.CHECKOUT_HEAD and path.startswith('.git/reftable/')
                                          and opts.fori != opts.upstream)
                        record = rerere_record_site(writer, op, path)
                        absorb = opts.fori != opts.upstream and absorption_site(writer, op, path)
                        guard = module_guard.selected(writer, op, path)
                        publication = opts.fori != opts.upstream and (
                            writers.coupled_log(writer, op, path) or writers.driver_install_site(writer, op, path)
                            or retry_tables.publication_site(writer, op, path))
                        # Fault traces contain only the injected operation; derive the phase from the full trace.
                        am_index = writer == 'am-apply' and path in ('.git/index', '.git/index.lock')
                        compacting = (op, nth, path) in final
                        filter_phase = filters.get((op, nth, path))
                        clone_tracking = tracking.get((op, nth, path))
                        push_phase = push.get((op, nth, path))
                        compare_image = (op == 'write' or paired or clone_tracking or push_phase or staged_mail or staged_archive
                                         or site[:3] in staged or retirement or reset_table
                                         or checkout_table or publication or resets or filter_phase or compacting
                                         or writer == trailer_faults.WRITER
                                         or (writer == 'filter-branch' and refs == 'files' and opts.fori != opts.upstream)
                                         or tool_output or record or absorb or guard
                                         or (writer in POPS and opts.fori != opts.upstream)
                                         or (opts.fori != opts.upstream and module_retirement.selected(writer, op, path))
                                         or writer == 'diagnose' or am_index or (writer == 'push' and op == 'close'))
                        code, retry_error = trial(opts, writer, io_site=site, full=full, diagnostics=diagnostics,
                                                  baseline=baseline if compare_image else None,
                                                  am_phase=purpose if am_index else None, compacting=compacting,
                                                  filter_phase=filter_phase, staged_mail=staged_mail,
                                                  reset_phase=resets.get((op, nth, path)),
                                                  gc_pack=gc_pack, git_pack=git_pack,
                                                  expiry=(baseline, expiry[site[:3]], storage[site[:3]]) if expiry else None,
                                                  clone_tracking=clone_tracking, push_phase=push_phase,
                                                  staged_close=staged.get(site[:3]), late=paired)
                        if filter_phase in ('compact', 'guard'):
                            if upstream is None:
                                events = trial(opts, writer, oracle=True)
                                upstream = list(zip(events, purposes(events, writer), strict=True))
                            peer = retry_tables.filter_peer(site, full, filter_phase)
                            matches = [(*event, error) for event, key in upstream if key == purpose]
                            if (code != 128 or diagnostics or retry_error != ('filter recovered', filter_phase)
                                    or matches != ([peer] if peer else [])):
                                raise RuntimeError(('invalid filter recovery', site, code, retry_error, matches))
                            verdict = 'filter-branch published with its backup'
                            if peer:
                                git = trial(opts, writer, io_site=peer, oracle=True, full=full, git_filter=baseline)
                                if git != (1, None):
                                    raise RuntimeError(('unexpected Git filter retry', peer, git))
                                print(verdict, label, site, 'Git', peer, 'status 128/1 retry 1/0 recovery 0 fsck clean',
                                      flush=True)
                            else:
                                print(verdict+', no Git counterpart', label, site,
                                      'status 128 retry 1 recovery 0 fsck clean', flush=True)
                            classified += 1
                            continue
                        if expiry:
                            import gc_recovery
                            case = gc_recovery.classification(site, full)
                            if case:
                                decision, stop = case
                                if (code != 128 or diagnostics or not paired or paired[1] != (stop and stop[:3])
                                        or retry_error != case):
                                    raise RuntimeError(('invalid GC stop verdict', site, retry_error))
                                classified += 1
                                late_counts['classified'] += 1
                                if stop is None:
                                    print(decision, writer, label, site, 'status 128 retry 0 fsck clean', flush=True)
                                else:
                                    status = '128/0' if decision == gc_recovery.EARLY else '128/128'
                                    print(decision, writer, label, site, 'Git', stop, 'status', status,
                                          'retry 0/0 fsck clean', flush=True)
                                continue
                        if resets and (not code or retry_error):
                            raise RuntimeError(('ignored hard reset failure or failed recovery', code, retry_error))
                        if staged_archive and (not code or retry_error):
                            raise RuntimeError(('ignored remote archive error or failed retry', code, retry_error))
                        if writer == trailer_faults.WRITER and (code != 128 or retry_error):
                            raise RuntimeError(('trailer failure or retry not verified', code, retry_error))
                        if staged_mail and retry_error:
                            raise RuntimeError(('staged mail retry failed', retry_error))
                        if (writer == 'merge-driver' and opts.fori != opts.upstream and op == 'rename'
                                and path == '0' and retry_error):
                            raise RuntimeError(('merge input retirement retry failed', retry_error))
                        if writer == 'diagnose' and opts.fori != opts.upstream and op in ('write', 'close'):
                            if code != 128 or retry_error:
                                raise RuntimeError(('ignored diagnostic archive error or failed retry', code, retry_error))
                        if record and (not code or retry_error):
                            raise RuntimeError(('ignored rerere record error or failed retry', code, retry_error))
                        if tool_output and (not code or retry_error):
                            raise RuntimeError(('ignored child failure or failed tool retry', code, retry_error))
                        if checkout_table and op in ('write', 'close', 'link', 'rename') and not code:
                            raise RuntimeError('ignored checkout transaction error')
                        if reset_table and op == 'write' and not code:
                            raise RuntimeError('ignored reset table write failure')
                        if (not code and opts.fori != opts.upstream and writer == 'repack-rollup' and op == 'close'
                                and path.removesuffix(' (deleted)') in ROLLUP_LOCKS):
                            raise RuntimeError('ignored rollup lock close')
                        if not code and (op, path) == required:
                            raise RuntimeError('ignored mandatory publication error')
                        if not code and writer == 'clone-claimed' and op == 'close' and path.endswith('/ä'):
                            raise RuntimeError('ignored pathname probe close')
                        if not code and writer == 'clone-claimed' and op == 'link' and '/modules/sub/objects/' in path:
                            raise RuntimeError('ignored child object link I/O error')
                        if writer in ('merge-index', 'merge-one-file') and path in ('.git/index', '.git/index.lock'):
                            if not code or retry_error:
                                raise RuntimeError(('stage-three retry failed', code, retry_error))
                        if not code and op == 'close' and writer in (
                                'mailsplit', 'mailinfo', 'mergetool', 'difftool', 'pack-objects', 'import-checkpoint',
                                'maintenance-pack', 'pack-branches', 'write-tree'):
                            raise RuntimeError('ignored output or guard close')
                        if (not code and op == 'close' and path.endswith('.lock')
                                and path.startswith(('.git/sequencer/', '.git/rebase-apply/', '.git/rebase-merge/'))):
                            raise RuntimeError('ignored journal close')
                        if writer == 'module-add' and path in ('.git/index', '.git/index.lock') and (not code or retry_error):
                            raise RuntimeError(('submodule registration retry failed', code, retry_error))
                        if retirement:
                            if code or retry_error:
                                raise RuntimeError('transient retirement failure did not recover')
                            persistent_retirement(opts, site)
                            retries['retirement retry and permanent failure verified'] += 1
                        elif retry_error and retry_error[0] == 'rebase-detached':
                            # check_rebase_restart already verified the original branch and explicit continuation.
                            retries[writers.ACCEPTED_RETRY['rebase-detached']] += 1
                        elif writer in POPS and opts.fori != opts.upstream and not full and not code:
                            # A pop repeats one failed index publication or drop. The trial
                            # compared the result with the uninterrupted pop, and the full
                            # disk trials cover the same writes failing for good.
                            if retry_error:
                                raise RuntimeError(('incomplete repeated pop', site, retry_error))
                            retries['repeated publication'] += 1
                        elif writer in ('stash-drop', 'stash-pop') and op == 'rename' and path == '.git/refs/stash':
                            if not code or (writer == 'stash-drop' and retry_error):
                                raise RuntimeError(('stash rollback failed', code, retry_error))
                            retries['stash rollback verified'] += 1
                        elif writer == 'repack-rollup' and op == 'rename' and path.endswith('/multi-pack-index-chain'):
                            # The old chain must still name both inputs until the replacement is visible.
                            if not code:
                                raise RuntimeError('ignored chain publication failure')
                            retries['rollup refused' if retry_error else 'rollup completed'] += 1
                        elif writer in ('module-move', 'module-move-dir') and (op, path) == ('rename', '.gitmodules'):
                            # Publication follows the worktree rename. Require a native failure,
                            # a named recovery path for every module and a non-destructive retry.
                            if code != 128 or not retry_error or retry_error[1] != 128:
                                raise RuntimeError(('expected failed publication and refused retry', code, retry_error))
                            retries['manifest refusal'] += 1
                        elif writer == 'merge-images':
                            # check_images verifies an I/O fatal followed by a complete stage-two refusal.
                            retries['inspection files verified'] += 1
                        elif writer in writers.NATIVE_RECOVERY:
                            if not code:
                                raise RuntimeError('ignored saved-work I/O error')
                            retries['native refusal' if retry_error else 'native success'] += 1
                        elif site[:3] in staged:
                            # The idle compaction guard has no Git site. Never consume
                            # Git's cleanup close twice or credit a failed publication.
                            if code != (0 if paired else 128) or not retry_error or retry_error[:2] != ('retry', 1):
                                raise RuntimeError(('unexpected staged guard outcome', site, code, retry_error))
                            retries['paired cleanup refusal' if paired else 'unmatched idle guard'] += 1
                        elif writer == 'push' and paired:
                            # effect_trial already matched the exact Git compaction range and both images.
                            if push_phase != 'compact' or code != 0 or retry_error:
                                raise RuntimeError(('unconfirmed tracking compaction', push_phase, code, retry_error))
                        elif paired and writer == 'merge-pending':
                            # After one failed write the trial repeated the merge and compared
                            # its result. On a full disk the added file stays, as with Git.
                            if not code or (retry_error[:2] != ('retry', 2) if full and retry_error else full != bool(retry_error)):
                                raise RuntimeError(('unexpected pending merge retry', code, retry_error))
                            retries['paired merge refusal' if full else 'repeated merge'] += 1
                        elif paired and not code and writer in ('commit-amend', 'pull'):
                            if compacting or retry_error:
                                raise RuntimeError(('unexpected successful transaction fault', site, retry_error))
                            retries['paired cleanup warning'] += 1
                        elif retry_error or code == 0:
                            # Never infer optionality from a different file or an unfired error.
                            if upstream is None:
                                events = trial(opts, writer, oracle=True, baseline=guard_image)
                                upstream = list(zip(events, purposes(events, writer), strict=True))
                            match = next((s for s, key in upstream if key == purpose), None)
                            if guard and sys.platform == 'linux' and opts.fori != opts.upstream:
                                match = module_guard.counterpart(candidate, [s for s, _ in upstream])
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
                                    if diagnostics:
                                        raise RuntimeError(('missing recovery location', diagnostics))
                                    passed += 1
                                    print('verified site', writer, label, site)
                                    continue
                                action, target, reason = equivalent
                                match, = [s for s, _ in upstream if s[0] == action and s[2] == target]
                                peer = (*match, error)
                                print('same purpose', writer, site, peer, reason, flush=True)
                            git = trial(opts, writer, io_site=peer, oracle=True, full=full,
                                        baseline=guard_image if guard else None)
                            if guard and (retry_error or git[1]):
                                raise RuntimeError(('discarded guard retry failed', retry_error, git[1]))
                            compare(code, retry_error, peer, git, retries)
                            if not code:
                                print('optional in both', writer, site, peer, flush=True)
                        if diagnostics:
                            reason = 'failed merge recovery' if writer == 'merge-driver' else 'missing recovery location'
                            raise RuntimeError((reason, diagnostics))
                        passed += 1
                    except Exception as exc:
                        failures += 1
                        if paired:
                            late_counts['failed'] += 1
                        print('FAIL', writer, label, site, repr(exc), flush=True)
                    else:
                        if paired:
                            late_counts['verified'] += 1
                        print('verified site', writer, label, site)
            if late:
                print(writer, 'late retry counts', dict(late_counts), flush=True)
            if retries:
                print(writer, 'retry counts', dict(retries), flush=True)
    extra = ('classified', classified) if classified else ()
    print('I/O writers', len(opts.effects), 'planned', planned, 'passed', passed, 'failures', failures, *extra)
    return int(bool(failures))
