"""linux.py REPO GIT BIN: status and reading of files on Linux, with warm and cold caches."""
import collections, os, random, resource, statistics as st, subprocess as s, sys, time
R, G, B = sys.argv[1:4]
E = dict(os.environ, GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_NOSYSTEM='1')
g = lambda *c, d=R: [G, '--no-optional-locks', *c, '-C', d, 'status', '--porcelain']
n = lambda *m, d=R: [B + '/status', *m, d]
def one(a):
    c = resource.getrusage(resource.RUSAGE_CHILDREN); t = time.perf_counter(); p = s.run(a, env=E, capture_output=True, text=True); t = time.perf_counter() - t
    assert p.returncode == 0, (a, p.stderr[-500:]); d = resource.getrusage(resource.RUSAGE_CHILDREN)
    return t * 1e3, (d.ru_utime + d.ru_stime - c.ru_utime - c.ru_stime) * 1e3, p.stdout
def table(title, K, secs, cold=False):
    D = collections.defaultdict(list); end = time.time() + secs; k = list(K)
    while time.time() < end or not D:
        random.shuffle(k)
        for x in k:
            if cold: s.run(['sudo', 'sh', '-c', 'sync; echo 3 > /proc/sys/vm/drop_caches'], check=True)
            D[x].append(one(K[x]))
    print('\n' + title)
    for x in K: v = D[x]; print(f'  {x:28} n={len(v):3} median {st.median(a[0] for a in v):8.1f} ms min {min(a[0] for a in v):8.1f} | cpu {st.median(a[1] for a in v):8.1f}', flush=True)
print(s.run([G, 'version'], capture_output=True, text=True).stdout, os.uname().release, os.cpu_count(), 'processors')
want = one(g())[2]
for m in (('cached', '4'), ('uring', '256'), ('stat', '4')): assert one(n(*m))[2] == want, m
print('answers equal, lines:', len(want.splitlines()))
K = {'git default': g('-c', 'core.untrackedCache=false'), 'git untracked cache': g(), 'git same, no threads': g('-c', 'core.preloadIndex=false')}
for m in ('cached 1', 'cached 2', 'cached 4', 'cached 8', 'cached 16', 'uring 64', 'uring 256', 'uring 1024', 'stat 4', 'none 1'): K['new ' + m] = n(*m.split())
table('status, warm', K, 50)
c = ('git untracked cache', 'new cached 1', 'new cached 4', 'new cached 16', 'new cached 64', 'new uring 256', 'new uring 1024', 'new none 1'); K['new cached 64'] = n('cached', '64')
table('status, cold', {k: K[k] for k in c}, 100, True)
F = {f'{m} {k}': [B + '/files', m, str(k), R] for m, k in (('thread', 1), ('thread', 4), ('thread', 16), ('thread', 64), ('uring', 32), ('uring', 128), ('uring', 512))}
table('read all files, warm', F, 40); table('read all files, cold', F, 100, True)
w = sorted(x for x in os.listdir(R + '/../w')) if os.path.isdir(R + '/../w') else []
for k in range(1, len(w) + 1):
    t = [[one(g(d=f'{R}/../w/{x}'))[0] for x in w[:k]] for _ in range(6)][2:]
    print(f'{k} worktrees in turn: median {st.median(sum(t, [])):.1f} ms each')
