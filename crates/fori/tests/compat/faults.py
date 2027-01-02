#!/usr/bin/env python3
"""Crash a writer in a disposable fixture and check upstream recovery."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, nullcontext, suppress
from collections import Counter
import json
import os
from pathlib import Path
import random
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time

import clone_faults
import diagnostic_zip
import filter_files
import gc_faults
import io_errors
import late_retry
import module_guard
import module_retirement
import push_faults
import reset_faults
import retry_tables
import trailer_faults
import writers
from mixed_checks import check, controls
from run import Repo, KINDS, binary
from scenarios import incoming, seed
from mixed_steps import COMMANDS, EXTRA as RECIPES, fixture, invocation, request


CALLS = ('open,openat,openat2,creat,write,writev,pwrite64,pwritev,truncate,ftruncate,'
         'rename,renameat,renameat2,link,linkat,unlink,unlinkat,mkdir,mkdirat,rmdir,'
         'chmod,fchmod,fchmodat,symlink,symlinkat,utimensat,fsync,fdatasync').split(',')
# %file avoids naming legacy syscalls like open and creat on aarch64.
TRACE = '%file,write,writev,pwrite64,pwritev,ftruncate,fchmod,fsync,fdatasync'


def sites(trace, all_fs=False):
    counts = Counter()
    for line in trace.splitlines():
        match = re.match(r'(\w+)\(',line)
        if not match:
            continue
        name = match[1]
        counts[name] += 1
        if all_fs:
            yield name, counts[name]
            continue
        if name not in CALLS:
            continue
        if name.startswith('open') and not re.search('O_(CREAT|TRUNC|RDWR|WRONLY)',line):
            continue
        if ' = -1 ' not in line:
            yield name,counts[name]


EDIT = b'edited before interruption\n'


def linked_edit(repo, cwd, recipe, original):
    if recipe not in DIRTY or recipe == 'checkout -- a':
        return
    # Recovery in main must not mask lost edits in a different worktree.
    # A killed stash may have reset its worktree only after publishing the
    # saved edit. A killed commit may already have advanced its branch.
    branch = 'refs/heads/resolve'
    current = repo.setup('rev-parse', '--verify', branch).strip()
    if current != original:
        if (recipe != 'commit -am tracked%' or repo.setup('rev-parse', branch+'^').strip() != original
                or repo.setup('cat-file', 'blob', branch+':a') != EDIT):
            raise RuntimeError('unexpected linked branch after interruption')
    work = cwd/'a'
    if work.is_file() and not work.is_symlink() and work.read_bytes() == EDIT:
        return
    if (recipe != 'stash push -u -m save%' or repo.setup('cat-file', 'blob', 'refs/stash:a') != EDIT
            or repo.setup('rev-parse', 'refs/stash^').strip() != original):
        raise RuntimeError('lost linked worktree edit')


def linked_control(opts):
    with tempfile.TemporaryDirectory() as tmp:
        r = Repo(Path(tmp).resolve(), opts.upstream, opts.kind)
        seed(r)
        cwd = r.base/'resolve'
        r.setup('worktree', 'add', '-q', '-b', 'resolve', str(cwd), 'HEAD')
        original = r.setup('rev-parse', 'HEAD').strip()
        recipe = 'stash push -u -m save%'
        r.write('../resolve/a', EDIT)
        linked_edit(r, cwd, recipe, original)
        r.setup('-C', str(cwd), 'stash', 'push', '-u', '-m', 'saved')
        linked_edit(r, cwd, recipe, original)
        r.setup('stash', 'drop', '-q')
        try:
            linked_edit(r, cwd, recipe, original)
        except RuntimeError:
            print('caught reset linked edit without its published stash')
        else:
            raise AssertionError('lost linked edit not detected')


def kill_parked(pid):
    # communicate() must keep feeding stdin and draining both pipes. Leave the
    # exit status to it, including when a missed checkpoint exits normally.
    try:
        event = os.waitid(os.P_PID, pid, os.WSTOPPED | os.WEXITED | os.WNOWAIT)
    except ChildProcessError:
        return False  # communicate already reaped a miss
    if event.si_code != os.CLD_STOPPED or event.si_status != signal.SIGSTOP:
        return False
    os.killpg(pid, signal.SIGKILL)
    return True


def timed_kills(opts, rng):
    delays = [rng.uniform(0, .003) for _ in range(opts.trials)]
    killed = sum(attempt(opts, delay=d) for d in delays)
    if delays and not killed:
        # A fast add can finish before even the shortest sampled delay.
        delay = min(delays) / 2
        print('all timed kills missed; retrying once at', delay, flush=True)
        killed = int(attempt(opts, delay=delay))
    if not killed:
        raise SystemExit('no timed kill; increase --trials')
    return killed


def attempt(opts,site=None,delay=None):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        base = Path(tmp).resolve()
        r = Repo(base,opts.upstream,opts.kind)
        # For general recipes, let the interrupted writer own a separate
        # worktree. Recovery still has to see the same shared refs and ODB.
        cwd = r.cwd
        if opts.recipe:
            inputs = fixture(r, opts.kind)
            cwd = r.base/'resolve'
            if opts.recipe in DIRTY:
                r.write('../resolve/a', EDIT)
        else:
            seed(r)
        r.setup('branch', 'anchor')
        original = r.setup('rev-parse', 'HEAD').strip()
        refs = {'refs/heads/anchor': original, 'refs/heads/main': original}
        if opts.recipe:
            for name in ('refs/heads/other', 'refs/tags/initial'):
                refs[name] = r.setup('rev-parse', '--verify', name).strip()
        r.write('keep', b'already staged')
        r.setup('add', 'keep')
        staged = {'keep': r.setup('rev-parse', ':keep').strip()}
        protected = [*refs.values(), *staged.values()]
        r.write('a',b'changed\n'*10000)
        stdin = b''
        ids = []
        args = [opts.fori,'add','--','a']
        if opts.recipe:
            args = [opts.fori, *invocation(opts.recipe, opts.seed)]
            if args[1] == 'merge-one-file':
                args[3] = inputs['ours']
            args[1:], stdin = request(r, args[1:], inputs, stack)
        elif opts.command=='index-pack':
            stdin,ids = incoming(r)
            args = [opts.fori,'index-pack','--stdin']
        elif opts.command=='commit':
            r.setup('add','--','a')
            staged['a'] = r.setup('rev-parse', ':a').strip()
            protected.append(staged['a'])
            args = [opts.fori,'commit','-m','second']
        elif opts.command in EXTRA:
            args = [opts.fori, *EXTRA[opts.command]]
        foreign = r.write('.git/info/exclude.lock', b'held by peer')
        identity = foreign.stat()
        trace = base/'trace'
        interpose = getattr(opts, 'trace_env', None)
        if delay is None and not interpose:
            traced = '%file,%desc' if opts.sample or opts.site else TRACE
            prefix = ['strace','-o',str(base/'trace'),'-e','trace='+traced]
            if site:
                prefix += ['-e',f'inject={site[0]}:signal=SIGKILL:when={site[1]}']
            args = prefix+args
        with (trace.open('wb') if interpose else nullcontext()) as log:
            env, fds = r.env, ()
            if log:
                op, nth = site or ('', 0)
                fds = (log.fileno(),)
                env = dict(env, **interpose, OV_TRACE_FD=str(log.fileno()), OV_OP=op, OV_NTH=str(nth))
            with subprocess.Popen(args, cwd=cwd, env=env, start_new_session=True, pass_fds=fds,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
                if delay is not None:
                    time.sleep(delay)
                    if proc.poll() is None:
                        os.killpg(proc.pid,signal.SIGKILL)
                park = interpose and site
                with (ThreadPoolExecutor(1) if park else nullcontext()) as monitor:
                    stopped = monitor.submit(kill_parked, proc.pid) if park else None
                    try:
                        out,err = proc.communicate(stdin,timeout=60)
                    except BaseException:
                        with suppress(ProcessLookupError):
                            os.killpg(proc.pid, signal.SIGKILL)
                        raise
                    if stopped and stopped.result():
                        print('parked', site, flush=True)
                    elif park and proc.returncode == -signal.SIGKILL:
                        raise RuntimeError(('unobserved stop', site))
        if not os.path.samestat(identity, foreign.stat()) or foreign.read_bytes() != b'held by peer':
            raise RuntimeError('interrupted writer changed a foreign lock')
        foreign.unlink()  # the simulated peer releases its own lock
        if site is None and delay is None:
            if proc.returncode and (not opts.recipe or proc.returncode < 0 or b'not supported by fori yet' in err):
                raise RuntimeError((args,out,err))
            trace = trace.read_text(errors='replace')
            if interpose:
                counts = Counter()
                points = []
                for op in trace.splitlines():
                    counts[op] += 1
                    points.append((op, counts[op]))
                if not points:
                    raise RuntimeError(('no interposed file calls', args))
                return points, [point for point in points if point[0] != 'open']
            mutations = list(sites(trace))
            return (list(sites(trace, True)), mutations) if opts.sample else mutations
        if proc.returncode != -signal.SIGKILL:
            if proc.returncode == 0 or (opts.recipe and proc.returncode == 1):
                print('not injected', site or delay, 'exit', proc.returncode, flush=True)
                return False
            raise RuntimeError((site,proc.returncode,out,err))
        if interpose and trace.read_text().splitlines() != [site[0]]:
            raise RuntimeError(('missing file checkpoint', site))
        # No writer remains in this isolated fixture. Report stale locks before
        # simulating the operator removing them; never remove published data.
        locks = list((r.root/'.git').rglob('*.lock'))
        print('killed',site or delay,'stale locks:',[str(p.relative_to(r.root)) for p in locks])
        for lock in locks:
            lock.unlink()
        if not opts.recipe and opts.command == 'commit':
            current = r.setup('rev-parse', 'HEAD').strip()
            if current != original:
                if r.setup('rev-parse', 'HEAD^').strip() != original:
                    raise RuntimeError('lost parent after interrupted commit')
                for name, expected in staged.items():
                    if r.setup('rev-parse', 'HEAD:'+name).strip() != expected:
                        raise RuntimeError(('wrong published tree', name))
                refs['refs/heads/main'] = current
        check(r, refs, staged, protected)
        linked_edit(r, cwd, opts.recipe, original)
        if (r.root/'a').read_bytes() != b'changed\n'*10000:
            raise RuntimeError('lost original worktree content')
        if ids:
            r.setup('index-pack','--stdin',data=stdin)
            for oid in ids:
                r.setup('cat-file','-e',oid)
        r.setup('status','--porcelain=v2')
        r.setup('add','--','a')
        r.setup('commit','-qm','recovery','--allow-empty')
        if r.setup('cat-file','blob','HEAD:a') != (r.root/'a').read_bytes():
            raise RuntimeError('lost content after recovery')
        if r.setup('rev-parse', 'HEAD^').strip() != refs['refs/heads/main']:
            raise RuntimeError('upstream did not continue the published history')
        refs['refs/heads/main'] = r.setup('rev-parse', 'HEAD').strip()
        check(r, refs, staged, protected)
        if opts.recipe:
            r.setup('-C', str(cwd), 'status', '--porcelain=v2')
            linked_edit(r, cwd, opts.recipe, original)
        if r.setup('rev-parse', 'HEAD:keep').strip() != staged['keep']:
            raise RuntimeError('lost staged content on continuation')
        return True


EXTRA = {'branch': ['branch', 'next'], 'tag': ['tag', 'saved'],
         'update-ref': ['update-ref', 'refs/heads/other', 'HEAD'],
         'pack-refs': ['pack-refs', '--all'], 'status': ['status', '--porcelain=v2'],
         'repack': ['repack', '-ad'], 'gc': ['gc', '--quiet'],
         'write-tree': ['write-tree'], 'config': ['config', 'test.key', 'value'],
         'commit-graph': ['commit-graph', 'write', '--reachable']}
WRITERS = ['add', 'commit', 'index-pack', *EXTRA]
DIRTY = ('add -A', 'stash push -u -m save%', 'checkout -- a', 'commit -am tracked%')
LINKED = [*DIRTY, 'switch -c side%', 'merge --no-edit other', 'cherry-pick other', 'rebase other']


EFFECT_CALLS = set(CALLS) | {'pwritev2', 'copy_file_range', 'sendfile', 'fallocate', 'fchmodat2',
                             'utime', 'utimes', 'futimesat', 'mknod', 'mknodat', 'fchown', 'fchownat'}
EFFECT_TRACE = TRACE + ',pwritev2,copy_file_range,sendfile,fallocate,fchown'


# An index refresh can add read-only opens before the next lock.
RACY_OPENS = ('merge-one-file', 'merge-driver', 'merge-pending', 'sparse-set', 'multi-pick',
              'quiltimport', 'rebase-ff', 'am-apply')


def write_sites(trace, *, transport=False):
    # -y resolves descriptors. Count pipe and terminal calls for strace's
    # occurrence numbering, but do not call a progress message a file write.
    counts = Counter()
    for line in trace.splitlines():
        match = re.match(r'(\w+)\(', line)
        if not match:
            continue
        op = match[1]
        counts[op] += 1
        # ChildInput sends the pack to receive-pack over a Unix socket pair.
        if transport and op == 'sendto':
            sock = re.match(r'sendto\((\d+)<socket:\[\d+\]>', line)
            if sock and int(sock[1]) > 2 and ' = -1 ' not in line:
                yield op, counts[op]
            continue
        if op not in EFFECT_CALLS or ' = -1 ' in line:
            continue
        if op.startswith('open') and not re.search('O_(CREAT|TRUNC|WRONLY|RDWR)', line):
            continue
        if op.startswith(('write', 'pwrite')) and not re.match(r'\w+\(\d+</', line):
            # Never include the stdout/stderr progress pipes.
            pipe = re.match(r'\w+\((\d+)<pipe:\[\d+\]>', line)
            if not (transport and pipe and int(pipe[1]) > 2):
                continue
        if not re.match(r'\w+\(\d+</dev/null>', line):
            yield op, counts[op]


def migration_state(r):
    logs = r.git('reflog list').splitlines()
    return (r.git('show-ref --head'), r.git('symbolic-ref HEAD'),
            {name: r.git(['reflog', 'show', '--date=raw', '--format=%gD:%H:%gn:%ge:%gs', name]) for name in logs})


def migration_errors(trace, keys):
    # Match strace's per-syscall numbering, including calls outside the store.
    counts = Counter()
    writable = set()
    for line in trace.splitlines():
        match = re.match(r'(\w+)\(', line)
        if not match:
            continue
        op = match[1]
        counts[op] += 1
        if op in ('open', 'openat', 'openat2', 'creat'):
            opened = re.search(r' = (\d+)(?:<|$)', line)
            if opened:
                writable.discard(opened[1])
                if op == 'creat' or re.search(r'\bO_(WRONLY|RDWR)\b', line):
                    writable.add(opened[1])
        elif op == 'close':
            fd = re.match(r'close\((\d+)', line)[1]
            if fd not in writable:
                continue
            writable.remove(fd)
        if '.git' not in line or (' = -1 ' in line and '(INJECTED)' not in line):
            continue
        site = (op, counts[op])
        yield (site,), None
        if op in ('rename', 'renameat') and 'config.lock' in line:
            # The first reverse move follows the two exchange probes and installs.
            for i, key in enumerate(reversed(keys), 1):
                yield (site, ('renameat2', counts['renameat2'] + i)), key


def migration_close_control():
    trace = '''openat(AT_FDCWD, ".git/refs", O_RDONLY|O_DIRECTORY) = 3</repo/.git/refs>
fsync(3</repo/.git/refs>) = 0
close(3</repo/.git/refs>) = 0
openat(AT_FDCWD, ".git/config.lock", O_WRONLY|O_CREAT, 0666) = 3</repo/.git/config.lock>
close(3</repo/.git/config.lock>) = 0
openat(AT_FDCWD, ".git/config", O_RDONLY) = 3</repo/.git/config>
close(3</repo/.git/config>) = 0
openat(AT_FDCWD, ".git/HEAD.lock", O_RDWR|O_CREAT, 0666) = 4</repo/.git/HEAD.lock>
close(4</repo/.git/HEAD.lock>) = 0'''
    assert [ops[0] for ops, _ in migration_errors(trace, []) if ops[0][0] != 'openat'] == [
        ('fsync', 1), ('close', 2), ('close', 4)]


def mac_migration_error(r, args, key):
    import overlap
    import stat
    if key in ('cleanup', 'rollback-cleanup'):
        policy = r'(version 1)(allow default)(deny file-write-unlink (regex #"/ref_migration\.[0-9]+-[0-9]+$"))'
        if key == 'rollback-cleanup':
            policy += '(deny file-write-create (regex #"/config$"))'
        return subprocess.run(['sandbox-exec', '-p', policy, *args], cwd=r.root, env=r.env,
                              capture_output=True, timeout=60)
    hit, go = r.base / 'hit', r.base / 'go'
    env = dict(r.env, **overlap.build_trace(r.base), OV_OP='rename', OV_PATH='/config',
               OV_HIT=str(hit), OV_GO=str(go))
    with subprocess.Popen(args, cwd=r.root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        protected = []
        try:
            end = time.monotonic() + 30
            while not hit.exists():
                if proc.poll() is not None or time.monotonic() > end:
                    raise RuntimeError('missed config publication')
                time.sleep(.01)
            for name in (['config', key] if key else ['config']):
                path = r.dot / name
                os.chflags(path, stat.UF_IMMUTABLE)
                protected.append(path)
            go.touch()
            out, err = proc.communicate(timeout=30)
            return subprocess.CompletedProcess(args, proc.returncode, out, err)
        finally:
            if proc.poll() is None:
                proc.kill()
            for path in protected:
                os.chflags(path, 0)


def check_migration_error(r, cmd, p, before, keys, key, original):
    if os.path.lexists(r.dot/'config.lock'):
        raise RuntimeError(('stranded migration config lock', p.stderr[-300:]))
    stages = [path for path in r.dot.glob('ref_migration.*') if path.name != 'ref_migration.foreign']
    current = r.git('rev-parse --show-ref-format')
    if p.returncode < 0 or (not p.returncode and (stages or current == original)):
        raise RuntimeError(('unexpected migration result', p.returncode, current, stages, p.stderr[-600:]))
    if key in ('cleanup', 'rollback-cleanup'):
        if not stages or b'remove migration stage' not in p.stderr:
            raise RuntimeError(('unreported cleanup failure', p.stderr))
        if (current == original) != (key == 'rollback-cleanup'):
            raise RuntimeError('wrong active store after cleanup failure')
        if key == 'rollback-cleanup' and b'rename to' not in p.stderr:
            raise RuntimeError('cleanup hid config failure')
    elif key:
        if not stages or b'rename to' not in p.stderr or b'cannot restore ' + key.encode() not in p.stderr:
            raise RuntimeError(('missing original or undo error', key, p.stderr))
        for name in keys:
            if (stages[0] / name).exists() != (name != key or name in ('HEAD', 'refs')):
                raise RuntimeError(('incomplete independent rollback', name))
        if original == b'reftable':
            if key != 'HEAD' and (r.dot / 'HEAD').read_bytes() != b'ref: refs/heads/.invalid\n':
                raise RuntimeError('HEAD not restored')
            if key != 'refs' and not (r.dot / 'refs/heads').is_file():
                raise RuntimeError('refs not restored')
    elif current == original and stages:
        raise RuntimeError(('stage leaked after rollback', stages, p.stderr))
    if any(os.fsencode(path.name) not in p.stderr for path in stages):
        raise RuntimeError(('unnamed retained stage', p.stderr))
    r.git('fsck --full --strict')
    if current != original and not stages:
        # An optional operation may fail without preventing publication.
        cmd = 'refs migrate --ref-format=' + original.decode()
    retry = r.run(cmd, exe=r.exe)
    if retry.returncode:
        if not stages or any(os.fsencode(path.name) not in retry.stderr for path in stages):
            raise RuntimeError(('retry refused without stage', retry.stderr))
    elif r.git('rev-parse --show-ref-format') == current:
        raise RuntimeError('retry did not switch format')
    if any(not path.is_dir() for path in stages):
        raise RuntimeError('retry removed an earlier stage')
    if migration_state(r) != before:
        raise RuntimeError('retry changed references or logs')


def trace_failed_removal(opts, writer, env):
    # Trace2 writes are themselves interposed. Never enable them in a measured run.
    import overlap
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        r = overlap.Repo(base, opts.upstream, {}, False, seed=opts.io_seed)
        with writers.fixture(r, writer) as (cmd, data):
            r.git('branch keep-tip')
            lock = r.dot/'info/exclude.lock'
            lock.parent.mkdir(exist_ok=True)
            lock.write_bytes(b'held')
            trace, output = base/'trace2', base/'diagnostic.log'
            output.touch()
            child = dict(r.env, **opts.trace_env, GIT_TRACE2_EVENT=str(trace), OV_IO_LOG=str(output),
                         OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
            if 'GIT_EXEC_PATH' in env:
                child['GIT_EXEC_PATH'] = env['GIT_EXEC_PATH']
            result = subprocess.run(overlap.argv(opts.upstream, cmd), input=data, cwd=r.root,
                                    env=child, capture_output=True, timeout=60)
            print('diagnostic-only fresh rm', writer, result.returncode, result.stderr[:512], flush=True)
            with trace.open() as stream:
                for line in stream:
                    row = json.loads(line)
                    if row['event'] in ('child_start', 'child_exit'):
                        print('rm trace2', row['event'], row['sid'].rsplit('-P', 1)[-1], row['child_id'],
                              row.get('code', row.get('argv')), flush=True)


def effect_trial(opts, writer, site=None, *, probe=False, kind=None, fault=None, io_site=None, oracle=False,
                 full=False, diagnostics=None, volume=None, baseline=None, am_phase=None, compacting=False,
                 filter_phase=None, staged_mail=False, reset_phase=None, expiry=None, clone_tracking=None, push_phase=None,
                 late=None, counterpart=False, gc_pack=None, staged_close=None, volume_refusals=None, git_pack=None,
                 gc_stop=False, driver_trace=None, git_filter=None):
    import overlap
    interrupted_io = io_site is not None or volume is not None
    with tempfile.TemporaryDirectory(dir=volume) as td, ExitStack() as stack:
        base = Path(td).resolve()
        io = getattr(opts, 'io_errors', False)
        initial = opts.io_seed if io else None
        if kind:
            initial = Repo(base / 'seed', opts.upstream, kind)
            for name in ('one', 'two'):
                initial.write(name, (name + '\n').encode())
                initial.setup('add', name)
                initial.setup('commit', '-qm', name)
            initial.a, initial.b = initial.setup('rev-parse', 'HEAD^', 'HEAD').decode().splitlines()
        r = overlap.Repo(base, opts.upstream if oracle else opts.fori, {}, False, seed=initial)

        def refresh(*paths):
            # Racy content opens change the ordinal of later lock acquisitions.
            for name in paths:
                os.utime(r.root / name, (1000000000,) * 2)
            r.git('update-index --refresh')
            assert (r.dot / 'index').stat().st_mtime_ns > 1000000000 * 10**9
            cached = r.git('ls-files --debug -- ' + ' '.join(paths))
            assert cached.count(b'mtime: 1000000000:0') == len(paths), cached

        if writer in ('pull', 'merge-one-file'):
            refresh('one', 'two')  # Before installing an unmerged stage.
        cmd, data = stack.enter_context(writers.fixture(r, writer))
        if writer == trailer_faults.WRITER:
            out = r.root/'out'
            originals = [stack.enter_context((out/name).open('rb')) for name, *_ in trailer_faults.MESSAGES]
        if writer == 'sparse-set':
            refresh('one', 'two', 'outside/file')
        elif writer == 'am-apply':
            refresh('one')  # The fixture reset to the parent; the patch adds two.
        elif writer in ('pop-untracked', 'pop-quiet', 'rebase-ff', 'multi-pick', 'merge-driver', 'merge-pending',
                        'quiltimport'):
            refresh('one', 'two')
        tip = r.oid()
        if writer in writers.CHECKOUT_HEAD:
            r.checkout_log = r.git('reflog --format=%H%x20%gs HEAD')
        if am_phase or writer in ('checkout-merge', 'merge-autostash', 'pull-auto', 'rebase-auto'):
            original_index = (r.dot/'index').read_bytes()
        if kind:
            r.git('tag first HEAD^')
            r.git('pack-refs --all')
        r.git('branch keep-tip')
        if kind:
            r.git('symbolic-ref refs/remotes/origin/HEAD refs/heads/main')
            before = migration_state(r)
            original = r.git('rev-parse --show-ref-format')
            keys = ['reftable'] if original == b'files' else ['HEAD', 'logs', 'packed-refs', 'refs']
            foreign = r.dot / 'ref_migration.foreign'
            foreign.mkdir()
            (foreign / 'HEAD').write_bytes(b'untouched')
        stage = r.git('ls-files -s -- one')
        work = (r.root / 'one').read_bytes()
        lock = r.dot / 'info/exclude.lock'
        lock.parent.mkdir(exist_ok=True)
        gc_inputs = gc_faults.Expiry(r, stack) if expiry else None
        gc_initial = gc_case = classified = None
        if gc_inputs and late and writer == 'gc-full':
            import gc_recovery
            gc_case = gc_recovery.classification(io_site, full)
            if gc_case:
                gc_initial = late_retry.state(r, opts.kind.split('-')[0], gc=True)
        loose_filter = None
        if (io and writer == 'filter-branch' and r.exe != opts.upstream and opts.kind.endswith('-files')
                and volume is None):
            loose_filter = filter_files.Rewrite(r, opts.kind.split('-')[0], stack)
        if reset_phase:
            initial_reset = writers.retry_state(r, opts.kind.split('-')[0])
        merge_pair = writer in ('merge-pending', 'merge-driver') and bool(late)
        addition = None
        cleanup = bool(late and not compacting and writer in ('commit-amend', 'pull', 'commit-staged'))
        receiver_close = writer == 'push' and io_site and io_site[::2] == ('close', '../'+push_faults.REMOTE_LOG)
        message_receipt = None
        if staged_close:
            staged_input = io_errors.physical_tree(r.root)
            if not oracle:
                message_dir = Path(stack.enter_context(tempfile.TemporaryDirectory())).resolve()
                message_receipt = message_dir/'initial'
        filter_dir = None
        if filter_phase or (io and writer == 'filter-branch' and r.exe != opts.upstream
                            and opts.kind.endswith('-reftable') and not interrupted_io):
            filter_dir = Path(stack.enter_context(tempfile.TemporaryDirectory())).resolve()
            (filter_dir/'first').mkdir()
            (filter_dir/'retry').mkdir()
            filter_source = io_errors.physical_tree(r.root)
        if receiver_close or filter_dir or push_phase:
            # Compare complete images outside the lifetime of the fixture's foreign lock.
            if filter_phase or opts.kind.endswith('-reftable'):
                writers.check_listed_tables(r)
            initial_stack = writers.retry_state(r, opts.kind.split('-')[0])
        removal = None
        if (io_site and not oracle and opts.fori != opts.upstream
                and module_retirement.selected(writer, io_site[0], io_site[2])):
            removal = module_retirement.Removal(r, writer, io_site)
        lock.write_bytes(b'held')
        inode = lock.stat()
        log = r.base / 'trace'
        args = overlap.argv(r.exe, cmd)
        editor = writer == 'config-edit'
        mac = kind and sys.platform == 'darwin' and not probe
        if not io and not probe and not mac:
            calls = EFFECT_TRACE + (',%desc' if kind else '')
            if writer == 'send-pack':
                calls += ',sendto'
            prefix = ['strace', '-y', '-o', str(log), '-e', 'trace=' + calls]
            if kind:
                prefix.extend(['-s', '4096'])
            if fault:
                for op, nth in fault[0]:
                    prefix.extend(['-e', f'inject={op}:error=EIO:when={nth}'])
            elif site:
                prefix.extend(['-e', f'inject={site[0]}:signal=SIGKILL:when={site[1]}'])
            if editor:
                # --edit delegates the actual writes to the editor, not the
                # waiting client. Trace our deterministic editor directly.
                r.env['GIT_EDITOR'] = shlex.join(prefix) + ' ' + r.env['GIT_EDITOR']
            else:
                args = prefix + args
        if io and writer == 'send-pack':
            # Keep the receiver's unrelated background collector out of the sender trace.
            r.git('-C ../source config receive.autoGC false')
        env = r.env.copy()
        git_drafts = None
        if writer == 'backfill':
            # Only the writer may fetch. Recovery must not heal missing objects.
            env.pop('GIT_NO_LAZY_FETCH')
        if io:
            script = writer in ('module-add', 'module-deinit', 'module-absorb', 'quiltimport', 'filter-branch', 'mergetool')
            git_writer = r.exe == opts.upstream
            if counterpart and writer == 'gc-full':
                env['OV_IO_SERVER_INFO'] = '1'
            if counterpart and writer == 'import-checkpoint' and full:
                env['OV_IO_MARKS'] = str(r.base/'marks.lock')
            if git_writer and script and sys.platform == 'darwin':
                # System sh drops DYLD variables. Keep Git's script, reinject only its Git children.
                helpers = r.git('--exec-path').decode()
                shim = base / 'git'
                # submodule--helper delegates clone, checkout and parent index publication.
                children = ['-u', 'OV_PARENT_ONLY'] if writer == 'module-add' else []
                invoke = shlex.join(['env', '-u', 'GIT_EXEC_PATH', *children,
                                     *(f'{k}={v}' for k, v in opts.trace_env.items()), str(opts.upstream)])
                shim.write_text('#!/bin/sh\nexec ' + invoke + ' "$@"\n')
                shim.chmod(0o755)
                env.update(GIT_EXEC_PATH=str(base), PATH=helpers + os.pathsep + env['PATH'], OV_PARENT_ONLY='1')
            shell = writer in ('difftool', 'difftool-writeback', 'merge-driver', 'smudge', 'mergetool')
            if sys.platform == 'darwin' and (editor or writer == 'external-diff' or (shell and not oracle)
                                              or (writer in ('clone-claimed', 'push', 'send-pack') and git_writer)):
                # Keep system shell tools uninstrumented. io_errors.run reinjects the editor.
                env['OV_PARENT_ONLY'] = '1'
            if git_writer and writer in ('push', 'send-pack') and sys.platform == 'darwin':
                # Skip the system shell, then trace both receive-pack and its object writers.
                receiver = shlex.join(['env', '-u', 'OV_PARENT_ONLY', *(f'{k}={v}' for k, v in opts.trace_env.items()),
                                       'git-receive-pack'])
                if writer == 'send-pack':
                    args.insert(2, '--receive-pack=' + receiver)
                else:
                    args[1:1] = ['-c', 'remote.origin.receivepack=' + receiver]
            if writer in ('difftool', 'difftool-writeback', 'merge-driver') and volume is None:
                # macOS system shells strip loader variables; pass them to the checked child explicitly.
                tool = shlex.join(['env', *(f'{k}={v}' for k, v in opts.trace_env.items()), str(opts.io_editor)])
                if writer == 'merge-driver':
                    r.git(['config', 'merge.mixed.driver', writers.DRIVER_CHECK + tool + ' resolve %A'])
                else:
                    if writer == 'difftool':
                        r.git('config difftool.trustExitCode true')
                        tool += ' observe "$REMOTE"'
                    else:
                        tool += ' writeback "$REMOTE/two" && mkdir -p ../edited'
                    r.git(['config', 'difftool.mixed.cmd', tool])
            if editor:
                env['GIT_EDITOR'] = shlex.quote(str(opts.io_editor))
            receipts = writers.acknowledged(r)
            native_site = io_site and not oracle and opts.fori != opts.upstream
            branch = native_site and writers.coupled_log(writer, io_site[0], io_site[2])
            publication = native_site and retry_tables.publication_site(writer, io_site[0], io_site[2])
            if branch:
                raw = writers.publication_files(r, branch)
            if compacting and not publication:
                original_index = (r.dot/'index').read_bytes()
            if (publication or compacting) and not push_phase:
                writers.check_listed_tables(r)
                initial_stack = writers.retry_state(r, opts.kind.split('-')[0])
            guard = io_site and module_guard.selected(writer, io_site[0], io_site[2])
            if guard:
                child_target = module_guard.symref(r)
            stash_rename = (not oracle and writer in ('stash-drop', 'stash-pop') and io_site
                            and io_site[0] == 'rename' and io_site[2] == '.git/refs/stash')
            if stash_rename:
                stash_log = (r.dot/'logs/refs/stash').read_bytes()
            if writer == 'refs-migrate':
                before = migration_state(r)
            native_site = not oracle and opts.fori != opts.upstream and io_site
            migration_input = None
            if (native_site and writer == 'refs-migrate' and io_site[0] == 'close'
                    and io_site[1] > 1 and io_site[2] == '.git/config.lock'):
                import migration_switch
                migration_input = io_errors.physical_tree(r.root)
            absorb = native_site and io_errors.absorption_site(writer, io_site[0], io_site[2])
            if absorb:
                admin = r.root/'sub/.git'
                config = admin/'config'
                embedded = admin.lstat(), config.lstat(), config.read_bytes()
            if writer == 'diagnose':
                archive_start = int(time.time())
            if volume is not None:
                from full_volume import run_full
                volume_args = args.copy()
                verified_refusal = None
                transition = writer in ('reset-keep', 'reset-merge', 'smudge')
                if transition:
                    volume_index = (r.dot/'index').read_bytes()
                    # Keep the local edit's inode live until all recovery checks finish.
                    edit = stack.enter_context((r.root/'two').open('rb'))
                    volume_input = io_errors.physical_tree(r.root)
                    if (not os.path.samestat(os.fstat(edit.fileno()), (r.root/'two').lstat())
                            or volume_input[Path('two')][3:] != (1, b'local edit\n')):
                        raise RuntimeError('unexpected volume edit')
                    if Path('three') in volume_input:
                        raise RuntimeError('preexisting volume target')
                p = run_full(base, r.root, args, env, data)
                if transition:
                    first_volume = writers.volume_transition(r, volume_index, tip)
                    volume_files = io_errors.physical_tree(r.root)
                    # The fixture releases only its own verified foreign lock before retry.
                    for image in (volume_input, volume_files):
                        image.pop(lock.relative_to(r.root))
                    obstruction = None
                    if oracle and volume_refusals is not None and first_volume['three_bytes'] == 0:
                        obstruction = stack.enter_context((r.root/'three').open('rb'))
                    if not oracle and (p.returncode != 128 or volume_files != volume_input):
                        raise RuntimeError(('unexpected candidate volume interruption', writer, p.returncode, first_volume))
            else:
                if gc_pack is not None or (git_writer and git_pack is not None):
                    unwind = gc_pack is not None and gc_faults.draft_unwind(io_site)
                    env = dict(env, OV_IO_GC_DRAFTS='close' if unwind else '1')
                commit = not git_writer and writer in ('commit-staged', 'commit-amend')
                message_cut = commit and io_site and io_site[2].startswith(late_retry.MESSAGE)
                if message_cut:
                    prior = io_errors.physical_tree(r.root)
                trace = opts.trace_env
                if git_filter is not None:
                    initial = writers.retry_state(r, opts.kind.split('-')[0])
                    del initial['repo/.git/info/exclude.lock']
                    git_expected = retry_tables.git_filter_image(initial, git_filter)
                if filter_dir:
                    trace = dict(trace, OV_LINKED_PUBLICATIONS=str(filter_dir/'first'))
                if message_receipt:
                    trace = dict(trace, OV_IO_MESSAGE=str(message_receipt))
                inputs = nullcontext()
                if filter_dir:
                    action = {None: 'rewrite', 'rewrite': 'unchanged', 'compact': 'append', 'guard': 'rewrite'}[filter_phase]
                    inputs = retry_tables.table_inputs(r.root, filter_source, action)
                if driver_trace is not None:
                    import errno
                    import driver_recovery as driver
                    if not (writer == driver.WRITER and full and compacting and io_site[3] == errno.ENOSPC
                            and opts.kind.endswith('-reftable') and Path(opts.upstream) == driver.GIT != Path(opts.fori)):
                        raise RuntimeError('invalid persistent driver trial')
                    # run.binary returns strings; the recovery controls compare Path identities.
                    r.exe = Path(r.exe)
                    driver_index, driver_files = driver.clean_input(r, initial_stack)
                    inputs = driver.observe(r, driver_files, trace, io_site, existing=True)
                with inputs as observed_trace:
                    if driver_trace is not None:
                        trace = observed_trace
                    p, events = io_errors.run(trace, base, r.root, args, env, data, io_site, writer, full=full)
                if message_cut:
                    late_retry.message_failure(r.root, prior, events, io_site, p)
                elif commit and not io_site and not p.returncode:
                    late_retry.commit_prefix(events)
                if gc_pack is not None and io_site:
                    gc_faults.check_drafts(r, events, gc_pack, io_site)
                if git_writer and git_pack is not None and (io_site or not p.returncode):
                    if not io_site:
                        git_pack.update(gc_faults.pack_image(r))
                    expiry_failure = (counterpart and full and io_site and io_site[0] == 'write'
                                      and io_site[2].startswith(gc_faults.ROOT))
                    git_drafts = gc_faults.git_drafts(r, opts.kind.split('-')[0], events, git_pack, io_site,
                                                      expiry_failure=p if expiry_failure else None)
                if writer == 'push' and (io_site or not p.returncode):
                    io_errors.push_closes(opts.push_closes, r.exe, events, io_site)
                    if io_site and io_site[::2] == ('close', push_faults.LOCK):
                        io_errors.tracking_trace('Git' if git_writer else 'native', events, io_site)
                if writer == 'send-pack' and not io_site and not p.returncode and sys.platform == 'darwin':
                    io_errors.check_receiver(events, (tip, r.oid('HEAD^{tree}'), r.oid('HEAD:three')))
                if writer == trailer_faults.WRITER:
                    if io_site:
                        trailer_faults.failure(out, originals, p, io_site, git_writer, events)
                    else:
                        trailer_faults.inventory(events, io_errors.records(base/'io.log', r.root), git_writer)
                        trailer_faults.success(out, originals, p)
                if staged_mail:
                    import mail_faults
                    mail_faults.before_retry(r.root, writer, io_site, p)
            if absorb:
                if (not p.returncode or not os.path.samestat(embedded[0], admin.lstat())
                        or not os.path.samestat(embedded[1], config.lstat()) or config.read_bytes() != embedded[2]
                        or config.lstat().st_mode != embedded[1].st_mode or os.path.lexists(r.dot/'modules/sub')
                        or r.git('-C sub rev-parse HEAD') != r.private_tip):
                    raise RuntimeError('failed absorption changed embedded repository')
                r.git('-C sub fsck --full --strict')
            if (not oracle and opts.fori != opts.upstream and writer in ('merge-pending', 'merge-driver')
                    and io_site and io_site[0] in ('write', 'close')
                    and io_site[2] in {f'.git/{name}.lock' for name in writers.MERGE_STATE}):
                # One failed write leaves the merged checkout visible, so the whole
                # merge state is then published for --abort; a lasting one leaves none.
                left = [(r.dot/name).read_bytes() if os.path.lexists(r.dot/name) else None for name in writers.MERGE_STATE]
                saved = (b'Merge state was saved' in p.stderr and left[:2] == [r.oid('side').encode()+b'\n', b'no-ff']
                         and (left[2] or b'').startswith(b"Merge branch 'side'"))
                if not p.returncode or any(data is not None for data in left) and (full or not saved):
                    raise RuntimeError('published incomplete merge state after failed draft')
            if (writer == 'merge-driver' and io_site and io_site[2] == 'driver-output'
                    and not oracle and opts.fori != opts.upstream):
                writers.check_driver_failure(r, p, tip, full, events)
            if io_site and io_site[0] in ('close', 'unlink', 'rmdir') and not p.returncode:
                print('successful fault', 'Git' if oracle else 'fori', writer, io_site, flush=True)
            if writer == 'module-add' and git_writer and not io_site and not p.returncode:
                io_errors.check_module_add(events)
            if io_site and writer == 'fetch' and not p.returncode and (
                    (writer, io_site[0], io_site[2]) in io_errors.EQUIVALENT
                    or io_site[2] == '.git/refs/remotes/origin/HEAD'):
                writers.check_publication(r, writer)
                if r.git('for-each-ref refs/remotes/origin/HEAD'):
                    raise RuntimeError('expected only the optional remote HEAD to be absent')
            if oracle and not interrupted_io:
                if p.returncode and writer in ('module-rm-embedded', 'module-rm-populated'):
                    print('failed unforced rm', writer, 'private tip', r.private_tip, 'events', len(events), flush=True)
                    try:
                        trace_failed_removal(opts, writer, env)
                    except (OSError, ValueError, KeyError, RuntimeError, AssertionError, subprocess.SubprocessError) as exc:
                        print('fresh rm diagnostic failed', str(exc)[:512], flush=True)
                    if (r.root/'sub/.git').is_file():
                        # submodule_uses_gitfile suppresses this child's diagnostic. Repeat only the read probe.
                        child = dict(env, **opts.trace_env, GIT_DIR='.git', OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1',
                                     OV_IO_LOG=str(base/'foreach.log'))
                        helper = subprocess.run([opts.upstream, 'submodule', 'foreach', '--quiet', '--recursive',
                                                 'test -f .git'], cwd=r.root/'sub', env=child, input=b'',
                                                capture_output=True, timeout=60)
                        print('traced submodule foreach', helper.returncode, helper.stderr[:512], flush=True)
                    for query in ('rev-parse HEAD:sub :sub', '-C sub rev-parse HEAD', '-C sub status --porcelain=v2',
                                  'diff --raw --ignore-submodules=none -- sub'):
                        diagnostic = r.run(query)
                        print(query, diagnostic.returncode, diagnostic.stdout[:320], diagnostic.stderr[:160], flush=True)
                if p.returncode:
                    raise RuntimeError(('Git baseline', p.returncode, p.stderr[:160]))
                if script and not events:
                    raise RuntimeError('no interposed Git helper sites')
                if baseline is None and not counterpart:
                    return events
        elif mac and fault:
            p = mac_migration_error(r, args, fault[1])
        else:
            p = subprocess.run(args, input=data, env=env, cwd=r.root, capture_output=True, timeout=60)
        if not os.path.samestat(inode, lock.stat()) or lock.read_bytes() != b'held':
            raise RuntimeError('foreign lock changed')
        lock.unlink()
        staged_files = None
        if staged_close:
            prefix, peer_prefix = staged_close
            idle = (tip, r.published) if not oracle and not late else None
            late_retry.staged_guard(r.root, events, prefix, io_site, p, git=oracle, idle=idle)
            staged_files = late_retry.staged_publication(r.root, staged_input, message_receipt)
        if counterpart:
            algorithm = opts.kind.split('-')[0]
            if not io_site:
                return events, late_retry.state(r, algorithm, gc=writer == 'gc-full')
            if writer == 'import-checkpoint' and full:
                if (not any(path == '../marks.lock' for _, _, path in events)
                        or (r.base/'marks').exists() or b'unable to write file' not in p.stderr):
                    raise RuntimeError(('missed buffered marks failure', events, p.stderr[:200]))
            drafts = None
            if gc_stop:
                import gc_recovery
                if gc_stop == gc_recovery.EARLY:
                    gc_recovery.git_diagnostic(p, io_site)
                else:
                    drafts = gc_recovery.draft_fields(p, io_site, git_drafts)
            outcome = late_retry.counterpart(r, algorithm, p, args, data, env, writer, staged=staged_files,
                                             gc_stop=gc_stop)
            if git_drafts is not None:
                gc_faults.check_git_retry(r, git_pack, git_drafts)
                outcome.drafts = drafts
            return outcome
        if filter_dir and not io_site:
            filter_installed = io_errors.physical_tree(r.root)
            retry_tables.filter_publications(filter_dir/'first', r.root, filter_installed)
            retry_tables.filter_preserved(filter_source, filter_installed, 'guard')
            retry_tables.filter_success(p, initial_stack)
        if loose_filter:
            if io_site:
                loose_filter.failed(p, io_site, events)
            else:
                filter_files.inventory(events)
                loose_filter.success(p)
        if removal:
            removal.failed(p, list(io_errors.records(base/'io.log', r.root)), stack)
        trace = '' if probe or mac or io else log.read_text(errors='replace')
        if kind and migration_state(r) != before:
            raise RuntimeError('changed refs or reflogs during migration')
        if interrupted_io:
            writers.check_locks(r)
            if writer.startswith('apply-') and list(r.root.glob('.fori-apply-*')):
                raise RuntimeError('left failed patch draft')
            if writer in ('external-diff', 'merge-driver') and (
                    list(r.base.glob('git-blob-*')) or list(r.root.glob('tmp_fori_*'))):
                raise RuntimeError('left driver temporary')
            if writer == 'refs-migrate' and migration_state(r) != before:
                raise RuntimeError('changed refs or reflogs during migration')
            if migration_input is not None:
                del migration_input[lock.relative_to(r.root)]  # The fixture checked and released its foreign lock.
                retained_store = migration_switch.reservation_failure(r, cmd, migration_input, io_site, p)
        elif fault:
            if not mac and trace.count('(INJECTED)') != len(fault[0]):
                raise RuntimeError(('missed operation error', fault, p.stderr))
            if not mac and any(op == 'close' for op, _ in fault[0]) and fault not in migration_errors(trace, keys):
                raise RuntimeError(('close shifted off writable descriptor', fault))
            check_migration_error(r, cmd, p, before, keys, fault[1], original)
        elif site is None:
            if writer != 'merge-images' and p.returncode:
                raise RuntimeError(('baseline', p.returncode, p.stderr[:200]))
            if kind and r.git('rev-parse --show-ref-format') != cmd.split('=')[-1].encode():
                raise RuntimeError('migration did not switch formats')
            if writer == 'backfill':
                r.git('cat-file -e ' + r.missing)
        else:
            shifted = writer in RACY_OPENS and site[0] == 'openat' and site not in write_sites(trace)
            if (shifted or '+++ killed by SIGKILL +++' not in trace or
                    (not editor and p.returncode != -signal.SIGKILL) or (editor and not p.returncode)):
                raise RuntimeError(('missed kill', site, p.returncode, trace[-150:]))
            stale = sorted(r.base.rglob('*.lock'))
            print(writer, site, 'killed; locks:', [str(path.relative_to(r.base)) for path in stale])
            for path in stale:
                path.unlink()
        # Operator cleanup ends here. Upstream must still see previously
        # acknowledged refs, staged blobs and work, and be able to publish.
        interrupted = site or (interrupted_io and p.returncode)
        if writer in ('remote-http', 'remote-https'):
            received = r.root / 'received'
            if (not interrupted or received.exists()) and received.read_bytes() != r.expected_resource:
                raise RuntimeError('incomplete download published')
        published = r.b if writer == 'am-apply' else getattr(r, 'published', tip)
        observed = r.oid()
        if observed not in ({tip, published} if interrupted else {published}):
            raise RuntimeError(('unexpected tip', observed, tip, published))
        retry_error = retry = None
        committed_reset = committed_checkout = False
        pending = None
        for phase in ('before', 'after'):
            if r.oid('keep-tip') != tip or r.oid() != observed:
                raise RuntimeError(('lost history', phase))
            if r.git('ls-files -s -- one') != stage or (r.root / 'one').read_bytes() != work:
                raise RuntimeError(('lost stage or work', phase))
            writers.check_local(r, writer)
            # Only a failed chain publication keeps the old chain. Input retirement comes after it.
            if (writer == 'repack-rollup' and io_site and io_site[0] == 'rename'
                    and io_site[2].endswith('/multi-pack-index-chain') and (phase == 'before' or retry_error)):
                if (r.packs/'multi-pack-index.d/multi-pack-index-chain').read_text().splitlines() != r.layers:
                    raise RuntimeError('failed rollup changed the chain')
            if writer == 'merge-images' and (phase == 'before' or retry):
                writers.check_images(r, retry or p, interrupted_io and phase == 'before')
            # The oracle supplies retry status, not the client's recovery instructions.
            if not oracle:
                location = writers.recovery(r, writer)
                result = p if phase == 'before' else retry
                if result and result.returncode and diagnostics is not None:
                    writers.check_advice(r, writer, location, result, phase, diagnostics)
                if interrupted_io and writer in ('checkout-merge', 'merge-autostash', 'pull-auto', 'rebase-auto'):
                    if phase == 'before':
                        pending = writers.pending_edit(r, writer)
                        pristine = (not pending and r.oid() == tip and (r.dot/'index').read_bytes() == original_index
                                    and (r.root/'two').read_bytes() == b'local edit\n')
                    elif pending and writer == 'checkout-merge':
                        if not retry.returncode or writers.pending_edit(r, writer) != pending:
                            raise RuntimeError('retry bypassed or changed pending checkout edit')
                    elif pristine and retry_error:
                        raise RuntimeError(('unchanged checkout refused retry', retry_error))
            if full:
                status = p.returncode if phase == 'before' else retry.returncode if retry else 'already committed'
                print('full disk', writer, 'Git' if oracle else 'fori', io_site, phase, 'status', status,
                      writers.disk_state(r, writer), flush=True)
            if io:
                writers.check_acknowledged(r, receipts, writer)
                if am_phase and phase == 'before':
                    writers.check_am_index(r, p, am_phase, baseline, opts.kind.split('-')[0], original_index, tip, data)
                if native_site and phase == 'before' and writers.driver_install_site(writer, io_site[0], io_site[2]):
                    writers.check_driver_install(r, tip, p, io_site, diagnostics)
                if branch and phase == 'before':
                    writers.unpublished(r, writer, p, branch, raw, tip, baseline)
                if reset_phase and phase == 'before':
                    committed_reset = reset_faults.check(r, initial_reset, baseline, opts.kind.split('-')[0],
                                                         p, io_site, reset_phase, tip)
                if receiver_close and phase == 'before':
                    rejected, log_pin = push_faults.rejected(r, stack, initial_stack, baseline, opts.kind.split('-')[0],
                                                            io_site, p, tip)
                if push_phase and phase == 'before':
                    receiver_pins = push_faults.acknowledged(r, stack, initial_stack, baseline, opts.kind.split('-')[0],
                                                            push_phase, io_site, p, tip)
                if clone_tracking and phase == 'before':
                    clone_faults.failed(r, p, io_site)
                if gc_inputs and phase == 'before':
                    gc_inputs.check(r, opts.kind.split('-')[0], expiry, p, io_site)
                if filter_phase and phase == 'before':
                    filter_image, filter_source = retry_tables.check_filter(
                        r, initial_stack, baseline, opts.kind.split('-')[0], p, io_site, filter_phase, events, filter_source,
                        receipts=filter_dir/'first')
                if git_filter is not None and phase == 'before':
                    retry_tables.check_git_filter(r, opts.kind.split('-')[0], git_expected, p, retry=False)
                if cleanup and phase == 'before':
                    late_retry.check_cleanup(io_site, p, baseline, writers.retry_state(r, opts.kind.split('-')[0]))
                if driver_trace is not None and phase == 'before':
                    # The fixture's foreign lock has been checked and removed above.
                    del driver_files[lock.relative_to(r.root)]
                    first = driver.finish(r, opts.kind.split('-')[0], cmd, data, initial_stack, baseline, tip,
                                          driver_index, driver_files, opts.trace_env, p, events, io_site,
                                          driver_trace, Path(opts.fori))
                    writers.check_acknowledged(r, receipts, writer)
                    writers.check_local(r, writer)
                    r.git('status --porcelain=v2')
                    r.git('branch continued keep-tip')
                    if r.oid('continued') != tip:
                        raise RuntimeError('failed driver continuation')
                    writers.check_locks(r)
                    return first
                if compacting and not publication and phase == 'before':
                    merge_before = retry_tables.check_final(r, writer, initial_stack, baseline, opts.kind.split('-')[0],
                                                            p, io_site, tip, original_index, full=full)
                if publication and phase == 'before':
                    retry_tables.check_publication(r, writer, initial_stack, baseline, opts.kind.split('-')[0],
                                                   p, io_site, events, full, tip, compacting, cleanup=cleanup)
                if guard:
                    module_guard.receipts(r, child_target, phase, p if phase == 'before' else retry)
                    if phase == 'before' and not p.returncode and baseline:
                        if writers.retry_state(r, opts.kind.split('-')[0]) != baseline:
                            raise RuntimeError('successful child guard fault changed the pre-retry fetch image')
                        print('verified exact pre-retry fetch image', io_site, flush=True)
                # A pop repeats a failed drop once; success needs no retained entry.
                if stash_rename and (writer == 'stash-drop' and phase == 'before' or writer == 'stash-pop' and p.returncode):
                    if (r.git('rev-parse refs/stash') != receipts[1][b'refs/stash']
                            or (r.dot/'logs/refs/stash').read_bytes() != stash_log):
                        raise RuntimeError('failed stash rename changed the selected entry or its log')
                    if writer == 'stash-pop' and (r.root/'two').read_bytes() != b'saved\n':
                        raise RuntimeError('failed stash rename lost restored work')
                if not interrupted or (phase == 'after' and not retry_error):
                    writers.check_publication(r, writer)
                check_tables = (not oracle and writer in writers.TRACKING_FETCH + writers.CHECKOUT_HEAD and io_site
                                and io_site[2].startswith(('.git/reftable/', '.git/modules/sub/reftable/')))
                if not oracle and interrupted_io and p.returncode and phase == 'before':
                    writers.check_first_failure(r, writer, p, io_site)
                    reset_table = io_site and io_errors.reset_table_site(opts, writer, io_site[2])
                    pull_table = (writer == 'pull' and not compacting and opts.fori != opts.upstream and io_site
                                  and io_site[0] == 'write' and io_site[2].startswith('.git/reftable/'))
                    if (reset_table or pull_table) and writers.check_head_commit(r, writer, p, tip, published):
                        committed_reset = reset_table
                        if io_site[0] == 'write' and (pull_table or p.returncode == 1):
                            retry_tables.maintenance(r, writer, baseline, opts.kind.split('-')[0], tip, published)
                    if check_tables and writer in writers.CHECKOUT_HEAD and opts.fori != opts.upstream:
                        committed_checkout = writers.check_checkout_commit(r, writer, p, tip, published)
                    if reset_table or (io_site and io_site[0] in ('write', 'close')
                                       and io_site[2] == '.git/reftable/tables.list.lock'):
                        check_tables = True
                if (not oracle and writer in writers.STASH_PUSH and io_site and io_site[2] == '.git/index.lock'
                        and opts.kind.endswith('-reftable')):
                    check_tables = True
                    if phase == 'before' and baseline and hasattr(r, 'saved_entry') and opts.fori != opts.upstream:
                        saved = baseline['references'][b'refs/stash'][1]
                        if (r.saved_entry != saved or getattr(r, 'first_stash', None) != saved
                                or r.git('reflog show --format=%H stash').splitlines() != [saved]
                                or r.oid('stash^1') != tip or r.oid('stash^2^{tree}') != r.oid('HEAD^{tree}')
                                or r.git('diff --cached --name-status HEAD')):
                            raise RuntimeError('unexpected saved input or index before stash retry')
                if not oracle and writer in ('gc-full', 'bisect-start', 'filter-branch') and opts.kind.endswith('-reftable'):
                    check_tables = True
                if check_tables:
                    writers.check_listed_tables(r)
                    if writer == 'module-fetch':
                        writers.check_listed_tables(r, 'modules/sub')
                        r.git('-C sub fsck --full --strict')
                if writer == 'graph-expire':
                    r.git('commit-graph verify')
            r.git('fsck --full --strict')
            if phase == 'before':
                paired_stack = None
                if late or staged_close:
                    algorithm = opts.kind.split('-')[0]
                    first, first_image = late_retry.snapshot(r, algorithm, gc=writer == 'gc-full')
                    if staged_close and (first_image != baseline or observed != published):
                        raise RuntimeError('staged commit did not preserve the published image')
                    recovered = late_retry.maintenance(r, algorithm, first, staged=staged_files)
                    if staged_close and recovered != first:
                        raise RuntimeError('maintenance changed staged commit')
                if interrupted_io:
                    writers.check_peer(r, writer, tip, interrupted)
                if committed_checkout:
                    # Repeating checkout appends a second HEAD entry. Demand the exact completed image below.
                    if baseline is None:
                        raise RuntimeError('missing checkout comparison image')
                    print(writer, 'verified committed checkout; no second checkout', flush=True)
                elif committed_reset:
                    # Repeating reset overwrites ORIG_HEAD or duplicates HEAD history.
                    if p.returncode == 1:
                        retry = r.run('pack-refs --auto', exe=r.exe)
                        if retry.returncode or r.oid('ORIG_HEAD') != tip or r.oid() != published:
                            raise RuntimeError(('failed post-reset compaction', retry.stderr[:200]))
                        writers.check_locks(r)
                    print(writer, 'verified committed reset; no second reset', flush=True)
                elif not oracle and writer == 'linked-remove' and io_site and io_errors.retired_unlink(io_site[0], io_site[2]):
                    # The client already retried the failed cleanup. A second remove targets a missing worktree.
                    if p.returncode:
                        raise RuntimeError('transient retirement failure did not recover')
                    writers.check_publication(r, writer)
                # A positional retry after a committed drop would delete the next entry.
                elif interrupted_io and writer in ('stash-drop', 'stash-pop') and r.git('rev-parse refs/stash') == r.older:
                    writers.check_publication(r, writer)
                    if not oracle and p.returncode:
                        if receipts[1][b'refs/stash'] not in p.stderr or b'git stash list' not in p.stderr:
                            raise RuntimeError('missing late deletion warning')
                        if writer == 'stash-pop':
                            r.pop_committed = True
                    print(writer, 'deletion committed; verified surviving stash, no second deletion', flush=True)
                elif interrupted_io and writer in io_errors.POPS and not oracle and not full and not p.returncode:
                    # The pop repeated the failed step and finished. Nothing is left to
                    # run again: the state is compared with the uninterrupted pop below.
                    writers.check_publication(r, writer)
                elif interrupted_io:
                    # Compare a fresh invocation from the very same interrupted state.
                    detached = (not oracle and writer == 'rebase-ff' and io_site
                                and io_site[2].startswith('.git/reftable/') and p.returncode == 128
                                and observed == published and r.oid('main') == r.oid('ORIG_HEAD') == tip
                                and r.run('symbolic-ref -q HEAD').returncode == 1
                                and r.git('reflog -1 --format=%gs HEAD') == b'rebase (start): checkout topic'
                                and b'rebase --continue' in p.stderr and b'rebase --abort' in p.stderr)
                    applied = (not oracle and writer == 'stash-pop' and io_site
                               and io_site[0] == 'close' and io_site[2] == '.git/reftable/tables.list.lock'
                               and (r.root/'two').read_bytes() == b'saved\n' and r.oid(':two') == r.oid('HEAD:two'))
                    if (not oracle and baseline and io_site and io_site[0] == 'write'
                            and (p.returncode == 128 or (opts.fori == opts.upstream and p.returncode == 1))
                            and writer in ('bisect-start', 'gc-full') and opts.kind.endswith('-reftable')):
                        paired_stack = retry_tables.paired(r, writer, cmd, baseline, opts.kind.split('-')[0])
                    if (not oracle and io_site and io_errors.rerere_record_site(writer, io_site[0], io_site[2])):
                        baseline = writers.rerere_retry(r, p, baseline, opts.kind.split('-')[0])
                    if detached or applied:
                        copy = shutil.copytree(r.root, base/'restart', symlinks=True)
                        peer = r.run(cmd, data, cwd=copy)
                    if writer == 'diagnose':
                        archive_start = int(time.time())
                    if gc_inputs:
                        gc_faults.check_source(gc_inputs.interrupted, r.root)
                    if staged_close:
                        late_retry.staged_unchanged(r.root, staged_files)
                    if writer == 'merge-pending':
                        left = r.root/'three'
                        addition = stack.enter_context(left.open('rb')) if left.exists() else None
                    if filter_phase:
                        if io_errors.physical_tree(r.root) != filter_source:
                            raise RuntimeError('changed filter input before retry')
                        env = dict(env, **opts.trace_env, OV_LINKED_PUBLICATIONS=str(filter_dir/'retry'))
                    if volume is not None and transition and io_errors.physical_tree(r.root) != volume_files:
                        raise RuntimeError(('changed volume input before retry', writer))
                    if message_receipt:
                        retry_trace = dict(opts.trace_env, OV_IO_MESSAGE=str(message_dir/'retry'))
                        retry, retry_events = io_errors.run(retry_trace, message_dir, r.root, args, env, data, None, writer)
                        late_retry.message_retry(retry_events)
                    else:
                        inputs = nullcontext()
                        if filter_phase:
                            action = 'rewrite' if filter_phase == 'rewrite' else 'unchanged'
                            inputs = retry_tables.table_inputs(r.root, filter_source, action)
                        with inputs:
                            retry = subprocess.run(args, input=data, env=env, cwd=r.root, capture_output=True, timeout=60)
                    writers.check_locks(r)
                    if migration_input is not None:
                        migration_switch.reservation_retry(r, cmd, retained_store, retry)
                    if volume is not None and transition and not retry.returncode:
                        writers.volume_recovered(r, writer, tip, volume_input, retry)
                    if volume is not None and transition and retry.returncode:
                        last_volume = writers.volume_transition(r, volume_index, tip)
                        if oracle and volume_refusals is not None:
                            writers.volume_refused(writer, p, retry, first_volume, last_volume, volume_input,
                                                   volume_files, io_errors.physical_tree(r.root))
                            if not obstruction or not os.path.samestat(os.fstat(obstruction.fileno()), (r.root/'three').lstat()):
                                raise RuntimeError('lost volume obstruction')
                            verified_refusal = writer, p.returncode, retry.returncode
                        else:
                            print('volume refusal', writer, 'Git' if oracle else 'candidate',
                                  'initial', p.returncode, first_volume, 'retry', retry.returncode,
                                  last_volume, 'names target', b'three' in retry.stderr, flush=True)
                    if gc_inputs:
                        gc_inputs.check_retry(r, opts.kind.split('-')[0], expiry, retry)
                        gc_faults.check_retried(r, expiry[0], gc_pack)
                    if git_drafts is not None and not retry.returncode:
                        gc_faults.check_git_retry(r, git_pack, git_drafts)
                    if push_phase:
                        if retry.returncode:
                            raise RuntimeError(('failed push tracking retry', retry.returncode, retry.stderr[:240]))
                        push_faults.unchanged(receiver_pins, push_phase, io_site)
                    if clone_tracking:
                        if retry.returncode:
                            raise RuntimeError(('clone tracking retry failed', retry.returncode, retry.stderr[:240]))
                        clone_faults.published(r, writer, tip)
                        print('verified clone tracking', writer, clone_tracking, 'full' if full else 'once', io_site, flush=True)
                    if loose_filter:
                        loose_filter.success(retry)
                    if writer == trailer_faults.WRITER:
                        trailer_faults.success(out, originals, retry)
                    if removal:
                        removal.retried(retry)
                        # The retry must not reclaim the failed invocation's pinned directory.
                        if baseline is not None:
                            baseline = baseline | removal.retained
                    if retry.returncode < 0:
                        raise RuntimeError(('retry signal', retry.returncode))
                    if paired_stack and retry.returncode:
                        raise RuntimeError(('same-state Git retry succeeded', writer, retry.returncode))
                    if applied:
                        if retry.returncode != 128 or peer.returncode != retry.returncode:
                            raise RuntimeError(('different retry after stash restoration', peer.returncode, retry.returncode))
                        for tree in (copy, r.root):
                            if ((tree/'two').read_bytes() != b'saved\n' or r.git('rev-parse refs/stash', cwd=tree)
                                    != receipts[1][b'refs/stash']):
                                raise RuntimeError('retry changed restored work or dropped the selected stash')
                    if retry.returncode:
                        reason = 'retry'
                        if (detached and retry.returncode == peer.returncode == 128 and b'rebase-merge' in peer.stderr
                                and b'operation in progress' in retry.stderr and r.oid() == published and r.oid('main') == tip):
                            reason = 'rebase-detached'
                        retry_error = (reason, retry.returncode, retry.stderr[:200], 'initial', p.returncode, p.stderr[:160])
                        if r.oid() not in (observed, published):
                            raise RuntimeError(('unexpected retry tip', r.oid()))
                    elif r.oid() != published:
                        raise RuntimeError('retry did not publish expected tip')
                    observed = r.oid()
                    if writer == 'mergetool' and not retry_error and hasattr(r, 'merge_input'):
                        writers.check_merge_backup(r, retry)
                    if writer == 'refs-migrate' and not retry_error:
                        if migration_state(r) != before or r.git('rev-parse --show-ref-format') != cmd.split('=')[-1].encode():
                            raise RuntimeError('retry changed refs or reflogs or failed to switch formats')
                    if writer == 'backfill' and not retry_error:
                        r.git('cat-file -e ' + r.missing)
                    if writer in ('remote-http', 'remote-https') and (not retry_error or received.exists()) and received.read_bytes() != r.expected_resource:
                        raise RuntimeError('retry did not publish download')
                if io and publication:
                    writers.check_listed_tables(r)
                if git_filter is not None:
                    retry_tables.check_git_filter(r, opts.kind.split('-')[0], git_expected, retry, retry=True)
                if filter_phase:
                    filter_installed = io_errors.physical_tree(r.root)
                    retry_tables.filter_publications(filter_dir/'retry', r.root, filter_installed,
                                                     refused=filter_phase != 'rewrite')
                if filter_phase in ('compact', 'guard'):
                    retry_error = retry_tables.recover_filter(
                        r, filter_image, baseline, opts.kind.split('-')[0], retry, filter_source, opts.trace_env)
                elif filter_phase:
                    if retry_error:
                        raise RuntimeError(('failed filter retry before publication', retry_error))
                    retry_tables.filter_success(retry, initial_stack)
                    # This native rewrite changes only refs, never the checked-out index.
                    retry_tables.filter_preserved(filter_source, filter_installed, 'guard')
                refused_merge = merge_pair and writer == 'merge-pending' and addition is not None
                repeated_merge = merge_pair and writer == 'merge-pending' and addition is None
                if refused_merge:
                    late_retry.check_refusal(retry, r.root/'three', addition)
                if staged_close:
                    late_retry.staged_refusal(retry)
                    late_retry.staged_unchanged(r.root, staged_files, message_dir/'retry')
                elif (late or receiver_close) and retry_error and not refused_merge:
                    raise RuntimeError(('failed late retry', writer, io_site, retry_error))
                if baseline is not None and (not retry_error or refused_merge or staged_close):
                    if writer in writers.STASH_PUSH + ('gc-full', 'bisect-start', 'filter-branch') and opts.kind.endswith('-reftable'):
                        writers.check_listed_tables(r)
                    image = writers.retry_state(r, opts.kind.split('-')[0])
                    if filter_dir and not io_site and image != retry_tables.filter_images(initial_stack)[1]:
                        raise RuntimeError('wrong clean filter publication')
                    if staged_close and image != first_image:
                        raise RuntimeError('refused commit changed the published image')
                    if writer == 'diagnose':
                        end = int(time.time())
                        if not interrupted_io:
                            diagnostic_zip.controls(image[diagnostic_zip.PATH][1], archive_start, end)
                        diagnostic_zip.check(r, image, (retry or p).stdout, archive_start, end)
                    if not interrupted_io:
                        baseline.update(image)
                        if gc_pack is not None:
                            gc_pack.update(gc_faults.pack_image(r))
                            gc_faults.check_drafts(r, events, gc_pack, None)
                    elif receiver_close:
                        push_faults.received_retry(r, baseline, rejected, log_pin, retry, image)
                        if not oracle:
                            expected = push_faults.paired_retry(effect_trial, opts, io_site, initial_stack, baseline, rejected)
                            writers.compare_retry(expected, image, r, writer, io_site)
                            print('verified push receiver retry', io_site, flush=True)
                    elif reset_phase and committed_reset:
                        reset_faults.check_image(baseline, image, reset_phase, io_site)
                        print('verified hard reset final image without replay', reset_phase, io_site, flush=True)
                    elif repeated_merge:
                        # Git still refuses here over the file its rollback left.
                        late_retry.check_repeated_merge(baseline, image)
                        print('verified repeated merge', writer, io_site, flush=True)
                    else:
                        if paired_stack:
                            retry_tables.verify(r, writer, baseline, image, paired_stack)
                        if late:
                            reference, peer = late
                            git = git_site = None
                            if peer is not None:
                                git_site = (*peer, io_site[3])
                                git = effect_trial(opts, writer, io_site=git_site, full=full, oracle=True, counterpart=True,
                                                   staged_close=(peer_prefix, None) if staged_close else None, git_pack=git_pack,
                                                   gc_stop=gc_case and gc_case[0])
                                print('late counterpart', writer, io_site, 'Git', git_site, 'full', full, flush=True)
                            elif not gc_case or gc_case[1] is not None:
                                raise RuntimeError(('no equivalent Git fault', writer, io_site))
                            images = (first_image, image) if cleanup or writer == 'pull' else None
                            if merge_pair:
                                images = late_retry.merge_images(writer, initial_stack, merge_before, image, full)
                            end = late_retry.state(r, algorithm, gc=writer == 'gc-full')
                            native = late_retry.Outcome(p.returncode, first, recovered, retry.returncode, end, images)
                            if gc_case:
                                if not paired_stack:
                                    raise RuntimeError('missing same-state Git GC retry')
                                classified = gc_recovery.check_stop(baseline, reference, gc_initial, expiry[1], native,
                                                                    git, io_site, git_site, full)
                            else:
                                baseline = late_retry.compare(writer, baseline, reference, git, native, io_site, cleanup=cleanup)
                        if not classified and (not paired_stack or writer != 'bisect-start'):
                            writers.compare_retry(baseline, image, r, writer, io_site)
                            if late:
                                print('verified late Git retry', writer, io_site, 'Git', git_site, 'full', full, flush=True)
                if filter_dir and io_errors.physical_tree(r.root) != filter_installed:
                    raise RuntimeError('filter publication changed during inspection')
                r.git('status --porcelain=v2')
                r.git('branch continued keep-tip')
        if r.oid('continued') != tip:
            raise RuntimeError('failed continuation')
        writers.check_peer(r, writer, tip, site or (interrupted and retry_error))
        if io:
            if stash_rename and writer == 'stash-pop' and p.returncode:
                # Only this isolated fixture can safely drop the verified entry by position.
                if p.returncode != 128 or not retry_error or retry_error[1] != 128:
                    raise RuntimeError('expected refused pop retry after restoration')
                drop = r.run('stash drop stash@{0}', exe=r.exe)
                if drop.returncode:
                    raise RuntimeError(('failed explicit stash recovery', drop.returncode, drop.stderr[:160]))
                writers.check_acknowledged(r, receipts, writer)
                writers.check_publication(r, writer)
                r.git('fsck --full --strict')
                print('stash-pop retry refused (128); explicit drop preserved older stash and restored work', flush=True)
            if writer == 'rebase-ff' and retry_error and interrupted and not oracle:
                # Verify explicit recovery separately; keep the identical retry's result.
                writers.check_rebase_restart(r, tip, receipts)
            writers.check_locks(r)
            if receiver_close and oracle:
                return initial_stack, rejected, image
            if volume is not None:
                # Absence of a retry error is not evidence that the writer ran again.
                if retry is None or retry.args != volume_args:
                    raise RuntimeError(('missing or different volume retry', writer))
                if transition and not oracle:
                    branch = b'refs/heads/topic' if writer == 'smudge' else b'refs/heads/main'
                    if (retry.returncode or r.oid() != published or r.git('symbolic-ref HEAD') != branch
                            or r.git('diff --cached --name-only HEAD') or (r.root/'two').read_bytes() != b'local edit\n'):
                        raise RuntimeError(('wrong candidate volume recovery', writer, p.returncode, retry.returncode))
                if verified_refusal:
                    volume_refusals.append(verified_refusal)
                return p.returncode, retry.returncode
            return (p.returncode, retry_error or classified) if interrupted_io else events
        if kind and (foreign / 'HEAD').read_bytes() != b'untouched':
            raise RuntimeError('foreign stage changed')
        sites = list(write_sites(trace, transport=writer == 'send-pack'))
        if kind and not probe and not fault and not site:
            if mac:
                errors = [((), key) for key in [None, *keys, 'cleanup', 'rollback-cleanup']]
            else:
                errors = list(migration_errors(trace, keys))
                closes = sum(ops[0][0] == 'close' for ops, _ in errors)
                if not closes:
                    raise RuntimeError('no writable migration close to inject')
                print(kind, closes, 'writable close sites')
                if not sites or not any(key for _, key in errors):
                    raise RuntimeError('missing migration kill or rollback sites')
            print(kind, len(errors), 'operation error sites')
            sites.extend(errors)
        return sites


def effects(opts):
    # overlap binds its default executable when defining Repo.run.
    os.environ['FORI_GIT'] = str(opts.upstream)
    if opts.io_errors:
        recovery_failed = False
        if opts.kind.endswith('-reftable') and opts.fori != opts.upstream:
            # Keep ordinary failures and their exact site receipts even if a supplement fails.
            for writer, name in (('gc-full', 'gc_recovery.py'), ('merge-driver', 'driver_recovery.py')):
                if writer in opts.effects:
                    script = Path(__file__).with_name(name)
                    result = subprocess.run([sys.executable, '-Bu', script, opts.kind],
                                            env=dict(os.environ, FORI=str(opts.fori)))
                    recovery_failed |= result.returncode != 0
        return io_errors.effects(opts, effect_trial) or int(recovery_failed)
    migration_close_control()
    failures = planned = recovered = 0
    trials = [(w, k) for w in opts.effects for k in (KINDS if w == 'refs-migrate' else [None])]
    for writer, kind in trials:
        label = f'{writer} {kind}' if kind else writer
        began = time.monotonic()
        previous = recovered
        try:
            sites = effect_trial(opts, writer, probe=opts.probe, kind=kind)
            print(label, 'baseline ok', len(sites), 'sites')
            if not sites and not opts.probe:
                raise RuntimeError('no write sites')
        except Exception as exc:
            failures += 1
            print('FAIL', label, 'baseline', repr(exc))
            continue
        planned += len(sites)
        for index, site in enumerate(sites):
            try:
                if isinstance(site[0], tuple):
                    effect_trial(opts, writer, kind=kind, fault=site)
                else:
                    try:
                        effect_trial(opts, writer, site, kind=kind)
                    except RuntimeError as exc:
                        if writer not in RACY_OPENS or site[0] != 'openat' or exc.args[0][0] != 'missed kill':
                            raise
                        fresh = effect_trial(opts, writer)
                        if [op for op, _ in fresh] != [op for op, _ in sites]:
                            raise RuntimeError(('write sites changed', sites, fresh)) from exc
                        replacement = fresh[index]
                        print(label, 'missed kill', site, 'new baseline', replacement)
                        effect_trial(opts, writer, replacement)
                recovered += 1
            except Exception as exc:
                failures += 1
                print('FAIL', label, site, repr(exc))
        what = 'fixture only' if opts.probe else f'{recovered-previous}/{len(sites)} recovered'
        print(f'{label}: {what} in {time.monotonic()-began:.1f}s')
    print('writers', len(opts.effects), 'planned', planned, 'recovered', recovered, 'failures', failures)
    return int(bool(failures))


if __name__=='__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    parser.add_argument('--fori',required=True,type=binary)
    parser.add_argument('--kind',choices=KINDS,default=KINDS[0])
    parser.add_argument('--command', choices=WRITERS)
    parser.add_argument('--controls', action='store_true')
    parser.add_argument('--recipe', help='exact mixed_steps command recipe, used with --sample or --site')
    parser.add_argument('--interpose', action='store_true', help='sample file boundaries with the overlap tracer')
    parser.add_argument('--site', help='Linux: reproduce a particular syscall:occurrence')
    parser.add_argument('--sample', type=int, default=0, help='seeded kills across writers and file calls')
    parser.add_argument('--seed',type=int,default=42)
    parser.add_argument('--trials',type=int,default=3)
    parser.add_argument('--effects', nargs='+', choices=writers.IO_WRITERS,
                        help='Linux writer kills and migration errors; macOS migration errors')
    parser.add_argument('--io-errors', action='store_true', help='replay each --effects I/O site with ENOSPC and EIO')
    parser.add_argument('--probe', action='store_true', help='only run effects fixtures and upstream recovery')
    options = parser.parse_args()
    if options.io_errors and (not options.effects or options.probe):
        parser.error('--io-errors requires --effects without --probe')
    if options.effects:
        if not options.io_errors and set(options.effects) & writers.IO_COMMANDS.keys():
            parser.error('additional I/O fixtures require --io-errors')
        mac = sys.platform == 'darwin' and (options.io_errors or options.effects == ['refs-migrate'])
        if len(set(options.effects)) != len(options.effects) or (not options.probe and sys.platform != 'linux' and not mac):
            parser.error('expected unique writer names and Linux, macOS refs-migrate or --probe')
        sys.exit(effects(options))
    if options.probe:
        parser.error('--probe requires --effects')
    target = options.recipe or options.command
    if options.recipe and options.command:
        parser.error('choose --recipe or --command, not both')
    options.command = options.command or 'add'
    if options.recipe and (options.recipe not in COMMANDS+RECIPES or not (options.sample or options.site)):
        parser.error('--recipe requires a registered invocation and --sample or --site')
    if options.site and (not sys.platform.startswith('linux') or options.sample or
                         not re.fullmatch(r'\w+:[1-9]\d*', options.site)):
        parser.error('--site requires Linux, syscall:occurrence and no --sample')
    if options.interpose and not options.sample:
        parser.error('--interpose requires --sample')
    if options.sample < 0:
        parser.error('--sample must be positive')
    print('fault target:',options.fori,target or ('mixed' if options.sample else 'add'),
          options.kind,'seed:',options.seed,flush=True)
    rng = random.Random(options.seed)
    if options.controls:
        controls(options, check)
        linked_control(options)
        sys.exit(0)
    if options.site:
        name, occurrence = options.site.split(':')
        if not attempt(options, site=(name, int(occurrence))):
            raise SystemExit('not injected: 1; no syscall kill')
        sys.exit(0)
    if options.sample:
        if options.interpose or sys.platform == 'darwin':
            from overlap import build_trace, require_dynamic
            library = tempfile.TemporaryDirectory()
            base = Path(library.name).resolve()
            options.trace_env = build_trace(base)
            require_dynamic(options.fori, options.trace_env, base)
            print('interposed file calls', flush=True)
        traces = {}
        counts = Counter()
        missed = recovered = 0
        for i in range(options.sample):
            options.command = target or rng.choice(WRITERS+LINKED)
            options.recipe = None if options.command in WRITERS else options.command
            print('kill', i, options.command, flush=True)
            if options.command not in traces:
                traces[options.command] = attempt(options)
            # Keep any call eligible, but do not let startup reads drown
            # out the much smaller set of publication boundaries.
            all_sites, mutations = traces[options.command]
            candidates = mutations if mutations and i%2 == 0 else all_sites
            # Call counts may change between the trace and a fresh fixture.
            for retry in range(10):
                site = rng.choice(candidates if retry < 5 else all_sites)
                print('inject', site, flush=True)
                if attempt(options, site=site):
                    counts[options.command, site] += 1
                    recovered += 1
                    break
                missed += 1
            else:
                raise SystemExit(f'not injected: {missed}; only {recovered}/{options.sample} kills')
        for (command, site), count in sorted(counts.items()):
            print('kill count', count, command, site)
        print('not injected:', missed)
        print('recovered', recovered, 'kills')
        sys.exit(0)
    kills = timed_kills(options, rng)
    print('timed kills recovered by upstream with strict fsck:', kills, flush=True)
    if sys.platform.startswith('linux'):
        steps = attempt(options)
        if not steps:
            raise SystemExit('trace had no mutation sites')
        recovered = sum(attempt(options,site=step) for step in steps)
        print('not injected:', len(steps) - recovered)
        if not recovered:
            raise SystemExit('no syscall kill')
        print('syscall kills recovered by upstream with strict fsck:',recovered,flush=True)
