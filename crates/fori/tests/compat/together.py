#!/usr/bin/env python3
"""Seeded interoperation and concurrent, disjoint add operations."""
import argparse
import concurrent.futures
import os
from pathlib import Path
import random
import shlex
import sys
import time
import tempfile
import threading

from run import binary, Repo, difference, KINDS, observable
from scenarios import seed, status, diff, cat, commit, step, verify, incoming


def alternating(base, opts, start):
    rng = random.Random(opts.seed)
    repos = [Repo(base/side,opts.upstream,opts.kind) for side in ('oracle','mixed')]
    for r in repos:
        seed(r)
    packs = [incoming(r)[0] for r in repos]
    if packs[0] != packs[1]:
        raise RuntimeError('unequal input packs')
    pack = step('index-pack','--stdin',data=packs[0])
    for i in range(opts.steps):
        path = 'file'+str(rng.randrange(4))
        command,data = rng.choice([status,diff,cat,commit,step('add','--',path),verify,pack])
        for r in repos:
            r.write(path,f'{i}\n'.encode())
        outputs = []
        for j,r in enumerate(repos):
            tool = opts.fori if j and i%2 == start else opts.upstream
            outputs.append((observable(command,r.normalize(r.call(tool,command,data))),r.state()))
        delta = difference(*outputs)
        if delta:
            raise RuntimeError((i,command,delta))
    for r in repos:
        r.setup('fsck','--full','--strict')


GATE = '''import sys, time
from pathlib import Path
payload = sys.stdin.buffer.read()
Path('../entered').touch()
deadline = time.monotonic()+15
while not Path('../release').exists():
    if time.monotonic() > deadline:
        sys.exit('filter timed out')
    time.sleep(.01)
sys.stdout.buffer.write(payload)
'''


def refresh_race(base,opts):
    # Pause a stat refresh inside a clean filter, after reading the index.
    # A writer then stages b. A stale refresh must not overwrite that entry.
    results = []
    for side,tool in [('oracle',opts.upstream),('mixed',opts.fori)]:
        r = Repo(base/side,opts.upstream,opts.kind)
        seed(r)
        r.write('b',b'concurrent')
        r.write('.gitattributes',b'a filter=gate\n')
        r.setup('config','filter.gate.clean',shlex.join([sys.executable,'-c',GATE]))
        r.setup('config','filter.gate.required','true')
        os.utime(r.root/'a',(1000000000,1000000000))
        with concurrent.futures.ThreadPoolExecutor(1) as pool:
            pending = pool.submit(r.call,tool,status[0])
            try:
                deadline = time.monotonic()+10
                while not (r.base/'entered').exists():
                    if pending.done() or time.monotonic()>deadline:
                        raise RuntimeError(('status missed filter',pending.result() if pending.done() else 'timeout'))
                    time.sleep(.01)
                r.setup('add','--','b')
            finally:
                (r.base/'release').touch()
            output = pending.result()
        if output[0] or r.setup('cat-file','blob',':b') != b'concurrent':
            raise RuntimeError(('lost concurrent add',output))
        results.append((observable(status[0],r.normalize(output)),r.state()))
        r.setup('fsck','--full','--strict')
    delta = difference(*results)
    if delta:
        raise RuntimeError(('status refresh race',delta))
    print('concurrent add preserved during refresh')


def simultaneous(base,opts):
    mixed,oracle = [Repo(base/side,opts.upstream,opts.kind) for side in ('mixed','oracle')]
    names = [f'writer-{i}' for i in range(opts.writers)]
    for r in (mixed,oracle):
        seed(r)
        for name in names:
            r.write(name,name.encode())
    barrier = threading.Barrier(opts.writers)

    def write(i):
        tool = opts.fori if i%2 else opts.upstream
        barrier.wait(timeout=20)
        return mixed.call(tool,['add','--',names[i]])

    with concurrent.futures.ThreadPoolExecutor(opts.writers) as pool:
        results = list(pool.map(write,range(opts.writers)))
    successes = []
    for name,actual in zip(names,results):
        args = ['add','--',name]
        if actual[0] == 0:
            successes.append(name)
            expected = oracle.call(opts.upstream,args)
        else:
            # Reproduce contention, including the exit status, rather than
            # accepting any failure whose message mentions index.lock.
            lock = oracle.write('.git/index.lock',b'held')
            try:
                expected = oracle.call(opts.upstream,args)
            finally:
                lock.unlink()
        delta = difference(observable(args,expected),observable(args,actual))
        if delta:
            raise RuntimeError((name,delta))
    if not successes:
        raise RuntimeError('no successful writer')
    # Disjoint writes commute; losers seeing the lock before reading the index
    # are equivalent to no effect. Replay all winners in one serial order.
    delta = difference(oracle.state(),mixed.state())
    if delta:
        raise RuntimeError((successes,delta))
    mixed.setup('fsck','--full','--strict')
    print('serial witness:',successes)


if __name__=='__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    parser.add_argument('--fori',required=True,type=binary)
    parser.add_argument('--seed',type=int,default=41)
    parser.add_argument('--steps',type=int,default=10)
    parser.add_argument('--writers',type=int,default=2)
    parser.add_argument('--kind',choices=KINDS,default=KINDS[0])
    options = parser.parse_args()
    if options.writers < 2:
        parser.error('--writers must include both clients')
    with tempfile.TemporaryDirectory() as tmp:
        for start in (0,1):
            alternating(Path(tmp).resolve()/str(start),options,start)
        simultaneous(Path(tmp).resolve()/'race',options)
        refresh_race(Path(tmp).resolve()/'refresh',options)
    print('equal, seed',options.seed)
