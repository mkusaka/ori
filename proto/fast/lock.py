# how long is the index locked while a 60 MB file is added?
import os,subprocess as s,time,tempfile,shutil,statistics as st
P=os.environ['ORI_WORK']+'/';G=P+'upstream-install/bin/git';A=P+'fast-design/proto-20261228/core/target/release/add';E={'GIT_CONFIG_GLOBAL':'/dev/null','GIT_CONFIG_NOSYSTEM':'1','PATH':'/usr/bin:/bin'}
T=tempfile.mkdtemp(prefix='ori-lock',dir='/tmp');g=lambda*a:s.run([G,'-C',T,*a],env=E,check=True);g('init','-q')
for i in range(2000):open(f'{T}/f{i}','w').write(str(i))
g('add','.');time.sleep(1);R={'git':[],'new':[]};W={'git':[],'new':[]};L=T+'/.git/index.lock'
for n in range(7):
    for k in R:
        open(T+'/big','wb').write(os.urandom(60<<20));t0=time.perf_counter();p=s.Popen([G,'-C',T,'add','big'] if k=='git' else [A,T,'big'],env=E);seen=0;last=time.perf_counter()
        while p.poll() is None:
            now=time.perf_counter()
            if os.path.exists(L):seen+=now-last
            last=now;time.sleep(.0002)
        assert p.returncode==0;R[k].append(seen*1e3);W[k].append((time.perf_counter()-t0)*1e3)
for k in R:print(k,'locked: median %.1f ms max %.1f; whole command %.0f ms'%(st.median(R[k]),max(R[k]),st.median(W[k])))
shutil.rmtree(T)
