"""start.py NAME=PROGRAM...: time from start to end of small commands."""
import collections, os, random, statistics as st, subprocess as s, sys, time
E = {'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1', 'PATH': os.environ['PATH'], 'HOME': '/tmp'}
K = {}
for a in sys.argv[1:]:
    n, p = a.split('=')
    K[n] = [p] if n.startswith('empty') else [p, 'version']
    if not n.startswith('empty'): K[n + ' rev-parse'] = [p, 'rev-parse', 'HEAD']
D = collections.defaultdict(list); nul = os.open('/dev/null', os.O_WRONLY); k = list(K)
for _ in range(400):
    random.shuffle(k)
    for x in k:
        t = time.perf_counter(); p = os.posix_spawn(K[x][0], K[x], E, file_actions=[(os.POSIX_SPAWN_DUP2, nul, 1)]); _, c, r = os.wait4(p, 0); assert c == 0
        D[x].append(((time.perf_counter() - t) * 1e3, (r.ru_utime + r.ru_stime) * 1e3))
for x in K: print(f'{x:24} median {st.median(a[0] for a in D[x]):.2f} ms, cpu {st.median(a[1] for a in D[x]):.2f}')
