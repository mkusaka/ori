# many writers of one index at once: does anything get lost?
import os,subprocess as s,sys,tempfile,shutil,random,time,collections
P=os.environ['ORI_WORK']+'/';G=P+'upstream-install/bin/git';A=P+'fast-design/proto-20261228/core/target/release/add'
E={'GIT_CONFIG_GLOBAL':'/dev/null','GIT_CONFIG_NOSYSTEM':'1','PATH':'/usr/bin:/bin','V':'1'}
def run(kind,n=40):
    T=tempfile.mkdtemp(prefix='ori-add',dir='/tmp');g=lambda*a:s.run([G,'-C',T,*a],env=E,capture_output=True,text=True)
    g('init','-q')
    for i in range(300):open(f'{T}/f{i}','w').write(str(i))
    g('add','.')
    for i in range(n):open(f'{T}/f{i}','w').write(f'new {i} {random.random()}')
    open(T+'/big','wb').write(os.urandom(60<<20))
    fs=['big']+[f'f{i}' for i in range(n)];t=time.time();q=[]
    for i,f in enumerate(fs):q.append((f,s.Popen(([A,T] if kind=='new' or kind=='mixed' and i%2 else [G,'-C',T,'add'])+[f],env=E,stderr=s.PIPE,text=True)))
    failed=[f for f,p in q if (p.communicate(),p.returncode)[1]];t=time.time()-t
    st=g('status','--porcelain').stdout.splitlines();left=[l for l in st if l[1]!=' ']
    silent=[l[3:] for l in left if l[3:] not in failed];ok=g('fsck','--no-dangling').returncode==0
    shutil.rmtree(T);return t,len(failed),len(silent),ok
for k in('git','new','mixed'):
    r=[run(k) for _ in range(4)];print(k,'41 adds at once: seconds %.2f'%(sum(x[0] for x in r)/4),'failed',[x[1] for x in r],'lost without a word',[x[2] for x in r],'fsck ok',all(x[3] for x in r))
