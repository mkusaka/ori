import os,subprocess as s,time,resource,statistics as st,collections,random
W=os.environ['ORI_WORK']+'/';G=W+'upstream-install/bin/git';B=W+'fast-design/proto-20261228/core/target/release/';Q=W+'fast-design/proto-20261228/quick2/git';S='/tmp/ori-m/sock'
E={'GIT_CONFIG_GLOBAL':'/dev/null','GIT_CONFIG_NOSYSTEM':'1','PATH':'/usr/bin:/bin','HOME':os.path.expanduser('~'),'ORI_SOCK':S}
D=s.Popen([B+'watchd',S],stderr=s.PIPE,text=True)
while D.stderr.readline()!='ready\n':pass
cpu=lambda:sum(float(x)*60**i for i,x in enumerate(reversed(s.run(['ps','-o','time=','-p',str(D.pid)],capture_output=True,text=True).stdout.strip().split(':'))))*1e3
ds=[f'/tmp/ori-m/small/w{i}' for i in range(1,151)]
four=lambda b,d:[[b,'-C',d,'rev-parse','HEAD'],[b,'-C',d,'branch','--show-current'],[b,'-C',d,'log','-10','--format=%H %s'],[b,'--no-optional-locks','-C',d,'status','--porcelain']]
def par(cs):
    q=[s.Popen(c,env=E,stdout=s.DEVNULL) for c in cs]
    for p in q:assert p.wait()==0
def seq(cs):
    for c in cs:par([c])
K={'1 worktree, 4 questions, git':lambda:seq(four(G,ds[7])),'1 worktree, 4 questions, ori quick':lambda:seq(four(Q,ds[7])),'1 worktree, 4 questions, one call':lambda:par([[B+'status','many','1',ds[7]]]),
'150 status at once, git':lambda:par([four(G,d)[3] for d in ds]),'150 status at once, watched':lambda:par([[B+'status','watch','1',d] for d in ds]),
'150 in one call, 4 questions each, 1 thread':lambda:par([[B+'status','many','1',*ds]]),'150 in one call, 4 questions each, 8 threads':lambda:par([[B+'status','many','8',*ds]])}
par([[B+'status','many','8',*ds]]);par([[B+'status','many','8',*ds]])
o=s.run([B+'status','many','1',ds[7]],env=E,capture_output=True,text=True).stdout;r=s.run(four(G,ds[7])[2],env=E,capture_output=True,text=True).stdout
assert [l[7:] for l in o.splitlines() if l.startswith('commit ')]==r.splitlines(),(o,r)
R=collections.defaultdict(list);end=time.time()+50;ks=list(K)
while time.time()<end:
    random.shuffle(ks)
    for k in ks:
        a=resource.getrusage(resource.RUSAGE_CHILDREN);c=cpu();t=time.perf_counter();K[k]();t=time.perf_counter()-t;b=resource.getrusage(resource.RUSAGE_CHILDREN)
        R[k].append((t*1e3,(b.ru_utime+b.ru_stime-a.ru_utime-a.ru_stime)*1e3,cpu()-c))
for k in K:v=R[k];print(f'{k:46} n={len(v):2} median {st.median(x[0] for x in v):7.1f} ms min {min(x[0] for x in v):7.1f} | cpu {st.median(x[1] for x in v):7.1f} + daemon {st.mean(x[2] for x in v):5.1f}')
a=cpu();time.sleep(8);print('daemon while idle for 8 s: %.0f ms of CPU'%(cpu()-a),[round(x) for x in os.getloadavg()]);D.kill()
