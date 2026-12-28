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

from run import Repo, KINDS, binary
from scenarios import incoming, seed


CALLS = ('open,openat,openat2,creat,write,writev,pwrite64,pwritev,truncate,ftruncate,'
         'rename,renameat,renameat2,link,linkat,unlink,unlinkat,mkdir,mkdirat,rmdir,'
         'chmod,fchmod,fchmodat,symlink,symlinkat,utimensat,fsync,fdatasync').split(',')
# %file avoids naming legacy syscalls like open and creat on aarch64.
TRACE = '%file,write,writev,pwrite64,pwritev,ftruncate,fchmod,fsync,fdatasync'


def sites(trace):
    counts = Counter()
    for line in trace.splitlines():
        match = re.match(r'(\w+)\(',line)
        if not match:
            continue
        name = match[1]
        if name not in CALLS:
            continue
        counts[name] += 1
        if name.startswith('open') and not re.search('O_(CREAT|TRUNC|RDWR|WRONLY)',line):
            continue
        if ' = -1 ' not in line:
            yield name,counts[name]


def attempt(opts,site=None,delay=None):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        r = Repo(base,opts.upstream,opts.kind)
        seed(r)
        r.write('a',b'changed\n'*10000)
        stdin = b''
        ids = []
        args = [opts.fori,'add','--','a']
        if opts.command=='index-pack':
            stdin,ids = incoming(r)
            args = [opts.fori,'index-pack','--stdin']
        if opts.command=='commit':
            r.setup('add','--','a')
            args = [opts.fori,'commit','-m','second']
        if delay is None:
            prefix = ['strace','-o',str(base/'trace'),'-e','trace='+TRACE]
            if site:
                prefix += ['-e',f'inject={site[0]}:signal=SIGKILL:when={site[1]}']
            args = prefix+args
        with subprocess.Popen(args,cwd=r.cwd,env=r.env,start_new_session=True,
                              stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE) as proc:
            if stdin:
                proc.stdin.write(stdin)
                proc.stdin.close()
                proc.stdin = None
            if delay is not None:
                time.sleep(delay)
                if proc.poll() is None:
                    os.killpg(proc.pid,signal.SIGKILL)
            try:
                out,err = proc.communicate(timeout=30)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid,signal.SIGKILL)
                raise
        if site is None and delay is None:
            if proc.returncode:
                raise RuntimeError((args,out,err))
            return list(sites((base/'trace').read_text(errors='replace')))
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
        r.setup('fsck','--full','--strict')
        if ids:
            r.setup('index-pack','--stdin',data=stdin)
            for oid in ids:
                r.setup('cat-file','-e',oid)
        r.setup('status','--porcelain=v2')
        r.setup('add','--','a')
        r.setup('commit','-qm','recovery','--allow-empty')
        if r.setup('cat-file','blob','HEAD:a') != (r.root/'a').read_bytes():
            raise RuntimeError('lost content after recovery')
        r.setup('fsck','--full','--strict')
        return True


if __name__=='__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    parser.add_argument('--fori',required=True,type=binary)
    parser.add_argument('--kind',choices=KINDS,default=KINDS[0])
    parser.add_argument('--command',choices=['add','commit','index-pack'],default='add')
    parser.add_argument('--seed',type=int,default=42)
    parser.add_argument('--trials',type=int,default=3)
    options = parser.parse_args()
    print('fault target:',options.fori,options.command,options.kind,'seed:',options.seed,flush=True)
    rng = random.Random(options.seed)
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
