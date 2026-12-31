#!/usr/bin/env python3
"""Damaged repositories: fori must answer with an error, never crash, hang or grow without bound.

Each case copies one small repository, changes one file below .git by a seeded rule (bits, cuts,
sizes, repeated or swapped blocks) and runs commands that only read. A signal, a panic (101), a
time over --limit seconds or an address space over the limit fails. The exit class of upstream is recorded
beside it: where upstream succeeds and fori does not, or the reverse, the case is listed, not failed.
"""
import argparse, collections, concurrent.futures as cf, json, os, random, shutil, subprocess as sp, sys, tempfile, time
from contextlib import nullcontext
from pathlib import Path

READ = [('status', '--porcelain=v2'), ('log', '--oneline', '-5'), ('log', '-p', '-2'), ('show', '--stat', 'HEAD'), ('fsck', '--full'),
        ('diff', 'HEAD~2'), ('for-each-ref',), ('ls-files', '-s'), ('cat-file', '--batch-all-objects', '--batch-check'), ('stash', 'list'),
        ('rev-list', '--objects', '--all', '--count'), ('config', '--list'), ('blame', 'a'), ('reflog',), ('grep', '-n', 'line', 'main'),
        ('commit-graph', 'verify'), ('multi-pack-index', 'verify'), ('branch', '-avv'), ('worktree', 'list'), ('merge-base', 'main', 'side')]
KINDS = [('sha1', 'files'), ('sha256', 'reftable'), ('sha1', 'reftable'), ('sha256', 'files')]
ENV = {'HOME': '/nonexistent', 'GIT_CONFIG_NOSYSTEM': '1', 'GIT_CONFIG_GLOBAL': '/dev/null', 'PATH': os.environ['PATH'], 'LC_ALL': 'C', 'GIT_OPTIONAL_LOCKS': '0',
       **{f'GIT_{r}_{k}': v for r in ('AUTHOR', 'COMMITTER') for k, v in (('NAME', 'Test'), ('EMAIL', 'test@example.org'), ('DATE', '1700000000 +0000'))}}


def build(git, root, algo, refs):
    def g(*args, **kw): sp.run([git, *args], cwd=root, env=ENV, check=True, capture_output=True, **kw)
    root.mkdir(parents=True); g('init', '-q', '-b', 'main', '--object-format='+algo, '--ref-format='+refs)
    for i in range(12):
        (root/'a').write_text(''.join(f'line {n} {n*i % 7}\n' for n in range(60))); (root/f'd{i % 3}').mkdir(exist_ok=True); (root/f'd{i % 3}'/f'f{i}').write_text(f'{i}\n'*i)
        g('add', '-A'); g('commit', '-qm', f'commit {i}')
        if i == 5: g('branch', 'side')
        if i == 8: g('repack', '-adq', '--write-bitmap-index')
    g('tag', '-am', 'tag', 'v1'); g('repack', '-dq'); g('multi-pack-index', 'write', '--bitmap'); g('commit-graph', 'write', '--reachable', '--changed-paths')
    (root/'a').write_text('stashed\n'); g('stash', '-q'); g('pack-refs', '--all'); g('update-ref', 'refs/heads/loose', 'HEAD~1')
    (root/'a').write_text('loose\n'); g('add', 'a'); g('update-index', '--split-index') if algo == 'sha1' and refs == 'files' else g('update-index', '--untracked-cache')


def damage(rng, data):
    b = bytearray(data); n = len(b); rule = rng.randrange(8)
    if not n: return bytes(rng.randrange(256) for _ in range(rng.randrange(1, 64)))
    at = rng.randrange(n)
    if rule == 0: b[at] ^= 1 << rng.randrange(8)
    elif rule == 1: del b[at:]
    elif rule == 2: b[at:at+4] = rng.choice([b'\xff\xff\xff\xff', b'\x7f\xff\xff\xff', b'\0\0\0\0', b'\x80\0\0\0'])
    elif rule == 3: b[at:at] = b[at:at+rng.randrange(1, 200)]*rng.randrange(1, 40)
    elif rule == 4: other = rng.randrange(n); size = rng.randrange(1, 40); b[at:at+size], b[other:other+size] = b[other:other+size], b[at:at+size]
    elif rule == 5: del b[at:at+rng.randrange(1, 100)]
    elif rule == 6:
        for _ in range(rng.randrange(1, 30)): b[rng.randrange(n)] = rng.randrange(256)
    else: at = rng.randrange(min(n, 64)); b[at:at+8] = rng.choice([b'\xff'*8, b'\0'*8, b'\0\0\0\0\xff\xff\xff\xff'])
    return bytes(b)


def seal(rng, path, data, algo):
    """Half of the time repair the trailing checksum, so that the damage gets past it."""
    import hashlib
    size = 20 if algo == 'sha1' else 32
    if rng.random() < .5 and (path.suffix in ('.idx', '.rev', '.bitmap', '.pack', '.graph') or path.name in ('index', 'commit-graph', 'multi-pack-index')) and len(data) > size:
        return data[:-size] + hashlib.new(algo, data[:-size]).digest()
    return data


def run(program, args, cwd, opts):
    start = time.time()
    limit = f'ulimit -t {opts.limit*2}; ' + (f'ulimit -v {opts.memory*1024}; ' if sys.platform == 'linux' else '')
    try: r = sp.run(['sh', '-c', limit+'exec "$@"', 'sh', program, *args], cwd=cwd, env=ENV, stdin=sp.DEVNULL, capture_output=True, timeout=opts.limit)
    except sp.TimeoutExpired: return 'hang', time.time()-start, b''
    bad = r.returncode < 0 or r.returncode in (101, 134, 137, 139, 152) or b'panicked at' in r.stderr or b'memory allocation of' in r.stderr
    return ('crash' if bad else 'ok' if r.returncode == 0 else 'error'), time.time()-start, r.stderr[-400:]


def case(opts, base, seed):
    rng = random.Random(seed); algo, refs = KINDS[seed % 4]
    with tempfile.TemporaryDirectory(dir=base) as tmp:
        root = Path(tmp)/'r'; shutil.copytree(base/f'{algo}-{refs}', root, symlinks=True, copy_function=shutil.copy2)
        files = sorted(p for p in (root/'.git').rglob('*') if p.is_file() and 'hooks' not in p.parts and p.suffix != '.sample')
        groups = collections.defaultdict(list)
        for p in files: groups['loose' if len(p.parent.name) == 2 else p.suffix or p.name].append(p)
        path = rng.choice(groups[rng.choice(sorted(groups))]); data = seal(rng, path, damage(rng, path.read_bytes()), algo)
        path.chmod(0o644); path.write_bytes(data)
        target = dict(seed=seed, file=str(path.relative_to(root)))
        found, commands = [], []
        for args in rng.sample(READ, opts.commands):
            kind, took, err = run(opts.fori, args, root, opts)
            other = None
            if kind in ('crash', 'hang'):
                found.append(dict(**target, args=args, result=kind, seconds=round(took, 1), stderr=err.decode(errors='replace')))
            elif opts.compare:
                other = run(opts.upstream, args, root, opts)[0]
                if other != kind and other in ('ok', 'error'):
                    found.append(dict(**target, args=args, result=f'upstream {other}, fori {kind}', stderr=err.decode(errors='replace')))
            commands.append((READ.index(args), other, kind))
        return found, dict(**target, commands=commands)


def main():
    p = argparse.ArgumentParser(); p.add_argument('--fori', required=True); p.add_argument('--upstream', required=True)
    for n, d in (('seconds', 50), ('seed', 0), ('jobs', 4), ('limit', 10), ('memory', 2048), ('commands', 6)): p.add_argument('--'+n, type=int, default=d)
    p.add_argument('--compare', action='store_true'); p.add_argument('--only', type=int); p.add_argument('--out', type=Path)
    p.add_argument('--cases', type=Path, help='save the sampled commands and exit classes for every seed')
    opts = p.parse_args(); found, done = [], 0
    if opts.cases and (not opts.compare or not opts.out or opts.cases.resolve() == opts.out.resolve()):
        p.error('--cases requires --compare and a separate --out')

    def collect(result):
        nonlocal done
        failures, receipt = result
        found.extend(failures)
        if log:
            print(json.dumps(receipt), file=log)
        done += 1

    with tempfile.TemporaryDirectory() as tmp, (opts.cases.open('x') if opts.cases else nullcontext()) as log:
        base = Path(tmp).resolve()
        kinds = KINDS if opts.only is None else [KINDS[opts.only % len(KINDS)]]
        with cf.ThreadPoolExecutor(min(opts.jobs, len(kinds))) as pool:
            list(pool.map(lambda k: build(opts.upstream, base/'-'.join(k), *k), kinds))
        end = time.time()+opts.seconds
        if opts.only is not None: collect(case(opts, base, opts.only))
        else:
            with cf.ThreadPoolExecutor(opts.jobs) as pool:
                seed, waiting = opts.seed, set()
                while time.time() < end or waiting:
                    while time.time() < end and len(waiting) < opts.jobs*2: waiting.add(pool.submit(case, opts, base, seed)); seed += 1
                    ready, waiting = cf.wait(waiting, return_when=cf.FIRST_COMPLETED)
                    for f in ready: collect(f.result())
    hard = [f for f in found if f['result'] in ('crash', 'hang')]
    for f in hard: print(json.dumps(f))
    if opts.out: opts.out.write_text('\n'.join(map(json.dumps, found)))
    if opts.cases:
        print('First damage seed:', opts.seed if opts.only is None else opts.only)
    print(f'{done} damaged repositories, {done*opts.commands} commands: {len(hard)} crashes or hangs, {len(found)-len(hard)} other results than upstream')
    if not done: sys.exit('nothing was tested')
    return bool(hard)


if __name__ == '__main__': sys.exit(main())
