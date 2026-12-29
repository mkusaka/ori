import os,subprocess as s,time,resource,statistics as st,collections,random,socket
P=os.environ['ORI_WORK']+'/';G=P+'upstream-install/bin/git';B=P+'fast-design/proto-20261228/core/target/release/';S='/tmp/ori-m/sock'
E={'GIT_CONFIG_GLOBAL':'/dev/null','GIT_CONFIG_NOSYSTEM':'1','PATH':'/usr/bin:/bin','HOME':os.path.expanduser('~'),'ORI_SOCK':S}
D=s.Popen([B+'watchd',S],stderr=s.PIPE,text=True);D.stderr.readline()
ps=lambda:s.run(['ps','-o','rss=,time=','-p',str(D.pid)],capture_output=True,text=True).stdout.split()
g=lambda d:[G,'--no-optional-locks','-C',d,'status','--porcelain'];w=lambda d:[B+'status','watch','4',d]
def go(f,ds):
    a=resource.getrusage(resource.RUSAGE_CHILDREN);t=time.perf_counter();q=[s.Popen(f(d),env=E,stdout=s.DEVNULL) for d in ds]
    for p in q:assert p.wait()==0
    t=time.perf_counter()-t;b=resource.getrusage(resource.RUSAGE_CHILDREN);return t*1e3,(b.ru_utime+b.ru_stime-a.ru_utime-a.ru_stime)*1e3
def show(n,v):print(f'{n:48} n={len(v):2} median {st.median(x[0] for x in v):7.1f} ms min {min(x[0] for x in v):7.1f} | cpu {st.median(x[1] for x in v):7.1f}',flush=True)
big=['/tmp/ori-m/lw'];small=[f'/tmp/ori-m/small/w{i}' for i in range(1,151)]
print('first time, linux',go(w,big),'150 small',go(w,small),'daemon rss KB, cpu',ps())
def same(ds):
    for d in ds:
        a=s.run(w(d),env=E,capture_output=True,text=True).stdout;b=s.run(g(d),env=E,capture_output=True,text=True).stdout;assert sorted(a.splitlines())==sorted(b.splitlines()),(d,a[:200],b[:200])
same(big+random.sample(small,10))
R=collections.defaultdict(list);c0=ps()
for i in range(9):
    for n,ds in(('linux',big),('150 small at once',small)):
        for k,f in random.sample([('git',g),('watched',w)],2):R[n+', '+k].append(go(f,ds))
for i in range(5):
    for n,ds,fn in(('linux',big,'Makefile'),('150 small at once',small,'d1/e1/f111')):
        for k,f in random.sample([('git',g),('watched',w)],2):
            for d in ds:open(d+'/'+fn,'a').write('x')
            R[n+', one file changed in each, '+k].append(go(f,ds))
same(big+random.sample(small,10))
for n,v in R.items():show(n,v)
print('daemon before, after',c0,ps(),[round(x) for x in os.getloadavg()])
c=socket.socket(socket.AF_UNIX);c.connect(S);c.sendall(b'stats\0\x000\x000\0');print(c.recv(200).decode())
a=ps();time.sleep(5);print('10 s idle',a,ps());D.kill()
