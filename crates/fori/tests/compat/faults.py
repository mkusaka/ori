#!/usr/bin/env python3
"""Crash a writer in a disposable fixture and check upstream recovery."""
import argparse
from collections import Counter
import os
from pathlib import Path
import random
import re
import signal
import subprocess
import sys
import tempfile
import time

from mixed_checks import check, controls
from run import Repo, KINDS, binary
from scenarios import incoming, seed
from mixed_steps import COMMANDS, EXTRA as RECIPES, fixture, INPUT, invocation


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


def attempt(opts,site=None,delay=None):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        r = Repo(base,opts.upstream,opts.kind)
        # For general recipes, let the interrupted writer own a separate
        # worktree. Recovery still has to see the same shared refs and ODB.
        cwd = r.cwd
        if opts.recipe:
            inputs = fixture(r, opts.kind)
            cwd = r.base/'linked'
        else:
            seed(r)
        r.setup('branch', 'anchor')
        refs = {'refs/heads/anchor': r.setup('rev-parse', 'HEAD').strip()}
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
            stdin = inputs.get(args[1], INPUT.get(args[1], '').encode())
        elif opts.command=='index-pack':
            stdin,ids = incoming(r)
            args = [opts.fori,'index-pack','--stdin']
        elif opts.command=='commit':
            r.setup('add','--','a')
            args = [opts.fori,'commit','-m','second']
        elif opts.command in EXTRA:
            args = [opts.fori, *EXTRA[opts.command]]
        if delay is None:
            traced = '%file,%desc' if opts.sample else TRACE
            prefix = ['strace','-o',str(base/'trace'),'-e','trace='+traced]
            if site:
                prefix += ['-e',f'inject={site[0]}:signal=SIGKILL:when={site[1]}']
            args = prefix+args
        with subprocess.Popen(args,cwd=cwd,env=r.env,start_new_session=True,
                              stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE) as proc:
            if delay is not None:
                time.sleep(delay)
                if proc.poll() is None:
                    os.killpg(proc.pid,signal.SIGKILL)
            try:
                out,err = proc.communicate(stdin,timeout=60)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid,signal.SIGKILL)
                raise
        if site is None and delay is None:
            if proc.returncode and (not opts.recipe or proc.returncode < 0 or b'not supported by fori yet' in err):
                raise RuntimeError((args,out,err))
            return list(sites((base/'trace').read_text(errors='replace'), bool(opts.sample)))
        if proc.returncode != -signal.SIGKILL:
            if delay is not None and proc.returncode==0:
                return False
            raise RuntimeError((site,proc.returncode,out,err))
        # No writer remains in this isolated fixture. Report stale locks before
        # simulating the operator removing them; never remove published data.
        locks = list((r.root/'.git').rglob('*.lock'))
        print('killed',site or delay,'stale locks:',[str(p.relative_to(r.root)) for p in locks])
        for lock in locks:
            lock.unlink()
        check(r, refs, staged, protected)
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
        check(r, refs, staged, protected)
        if opts.recipe:
            r.setup('-C', str(cwd), 'status', '--porcelain=v2')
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


if __name__=='__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    parser.add_argument('--fori',required=True,type=binary)
    parser.add_argument('--kind',choices=KINDS,default=KINDS[0])
    parser.add_argument('--command', choices=WRITERS, default='add')
    parser.add_argument('--controls', action='store_true')
    parser.add_argument('--recipe', help='exact mixed_steps command recipe, used with --sample')
    parser.add_argument('--sample', type=int, default=0, help='seeded kills across writers and file calls')
    parser.add_argument('--seed',type=int,default=42)
    parser.add_argument('--trials',type=int,default=3)
    options = parser.parse_args()
    if options.recipe and (options.recipe not in COMMANDS+RECIPES or not options.sample):
        parser.error('--recipe requires a registered invocation and --sample')
    if options.sample < 0:
        parser.error('--sample must be positive')
    print('fault target:',options.fori,options.recipe or options.command,options.kind,'seed:',options.seed,flush=True)
    rng = random.Random(options.seed)
    if options.controls:
        controls(options, check)
        sys.exit(0)
    if options.sample:
        traces = {}
        for i in range(options.sample):
            options.command = options.recipe or rng.choice(WRITERS)
            print('kill', i, options.command, flush=True)
            if sys.platform.startswith('linux'):
                if options.command not in traces:
                    traces[options.command] = attempt(options)
                site = rng.choice(traces[options.command])
                print('inject', site, flush=True)
                attempt(options, site=site)
            elif not any(attempt(options, delay=rng.uniform(0, .003)) for _ in range(5)):
                raise SystemExit('no timed kill')
        print('recovered', options.sample, 'kills')
        sys.exit(0)
    kills = [attempt(options,delay=rng.uniform(0,.003)) for _ in range(options.trials)]
    if not any(kills):
        raise SystemExit('no timed kill; increase --trials')
    print('timed kills recovered by upstream with strict fsck:',sum(kills),flush=True)
    if sys.platform.startswith('linux'):
        steps = attempt(options)
        if not steps:
            raise SystemExit('trace had no mutation sites')
        for step in steps:
            attempt(options,site=step)
        print('syscall kills recovered by upstream with strict fsck:',len(steps),flush=True)
