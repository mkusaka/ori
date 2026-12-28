# fuzz_watch.py SECONDS SEED: random changes, then status by the watcher at once, compared with Git
import os,random,subprocess as s,sys,time,tempfile,shutil,socket,signal,collections
P=os.environ['ORI_WORK']+'/';G=P+'upstream-install/bin/git';B=P+'fast-design/proto-20261228/core/target/release/'
E={'GIT_CONFIG_GLOBAL':'/dev/null','GIT_CONFIG_NOSYSTEM':'1','PATH':'/usr/bin:/bin','GIT_AUTHOR_NAME':'a','GIT_AUTHOR_EMAIL':'a@example.invalid','GIT_COMMITTER_NAME':'a','GIT_COMMITTER_EMAIL':'a@example.invalid'}
E.update({k:v for k,v in os.environ.items() if k.startswith('ORI_BREAK')})
secs,seed=float(sys.argv[1]),int(sys.argv[2]);R=random.Random(seed);T=os.path.realpath(tempfile.mkdtemp(prefix='ori-fw',dir='/tmp'));S=T+'/s';E['ORI_SOCK']=S
git=lambda d,*a:s.run([G,'-C',d,*a],env=E,capture_output=True,text=True)
def ask(*f):
    c=socket.socket(socket.AF_UNIX);c.connect(S);c.sendall(b'\0'.join(x.encode() for x in f)+b'\0');b=b''
    while x:=c.recv(65536):b+=x
    return b.decode()
def daemon():
    p=s.Popen([B+'watchd',S],stderr=s.PIPE,text=True);assert p.stderr.readline()=='ready\n';return p
s.run([G,'init','-q',T+'/r'],env=E,check=True);names=['a','b','c','dd','e e','ü'];d0=T+'/r'
def path(depth=4):return '/'.join(R.choice(names) for _ in range(R.randint(1,depth)))
def wr(w,p):
    f=w+'/'+p
    try:os.makedirs(os.path.dirname(f),exist_ok=True);open(f,'w').write(str(R.random())[:R.randint(3,9)])
    except (NotADirectoryError,IsADirectoryError,FileExistsError):pass
for i in range(150):wr(d0,path())
git(d0,'add','-A');git(d0,'commit','-qm','x');W=[d0]
for i in range(3):git(d0,'worktree','add','-q','--detach',f'{T}/w{i}');W.append(f'{T}/w{i}')
def op(w):
    k=R.random();p=path();f=w+'/'+p
    try:
        if k<.35:wr(w,p);return'write'
        if k<.45:os.path.isdir(f) and shutil.rmtree(f) or os.path.lexists(f) and os.unlink(f);return'delete'
        if k<.6:q=w+'/'+path();os.makedirs(os.path.dirname(q),exist_ok=True);os.rename(f,q);return'rename'
        if k<.64:os.makedirs(f,exist_ok=True);return'mkdir'
        if k<.68:os.path.isfile(f) and not os.path.islink(f) and os.chmod(f,R.choice([0o644,0o755]));return'chmod'
        if k<.71:os.symlink('a',f);return'symlink'
        if k<.80:git(w,'add','--',p);return'add'
        if k<.84:git(w,'add','-A');return'add all'
        if k<.88:git(w,'rm','-rq','--cached','--',p);return'rm cached'
        if k<.92:git(w,'commit','-qam','y');return'commit'
        if k<.94:git(w,'reset','-q','--hard');return'reset'
        if k<.96:git(w,'checkout','-q','--detach',git(d0,'rev-list','--all').stdout.split()[R.randrange(3)]);return'checkout'
        if k<.98:os.utime(f,(1e9,1e9));return'utime'
    except (OSError,IndexError):pass
    return'none'
D=daemon();n=bad=0;C=collections.Counter();end=time.time()+secs
while time.time()<end:
    k=R.random()
    if k<.01:D.kill();D.wait();D=daemon();C['daemon killed']+=1
    elif k<.02:ask('break','','0','0');C['stream silent']+=1
    elif k<.03:ask('lose','','0','0');C['marked lost']+=1
    log=[]
    for w in R.sample(W,R.randint(1,2)):
        for _ in range(R.choice([0,1,1,2,5,20])):x=op(w);log.append(x);C[x]+=1
    for w in R.sample(W,2):
        a=s.run([B+'status','watch','2',w,'v'],env=E,capture_output=True,text=True);b=git(w,'--no-optional-locks','-c','core.quotePath=false','status','--porcelain','--no-renames').stdout;b='\n'.join(l[:2].replace('T','M')+l[2:] for l in b.splitlines())
        C['full' if 'full true' in a.stderr else 'partial']+=1;n+=1;q=lambda t:sorted(l[:3]+l[3:].strip('"') for l in t.splitlines())
        # git joins the two columns of one path
        m=collections.defaultdict(lambda:[' ',' '])
        for l in a.stdout.splitlines():
            if l[0]=='?':m[l[3:]]=['?','?'] if l[3:] not in m else m[l[3:]];m['?'+l[3:]]=1 if m[l[3:]]!=['?','?'] else 0
            else:
                for i in 0,1:
                    if l[i]!=' ':m[l[3:]][i]=l[i]
        x=[]
        for p,v in m.items():
            if p[0]=='?' and v in(0,1):
                if v:x.append('?? '+p[1:])
            elif v:x.append(v[0]+v[1]+' '+p)
        if a.returncode or sorted(set(x))!=q(b):
            bad+=1
            if bad==1 and os.environ.get('SHOW'):
                for l in sorted(set(x)^set(q(b)))[:2]:
                    p=l[3:].rstrip('/');print(s.run(['ls','-laR',w+'/'+p],capture_output=True,text=True).stdout[:700]);print('index',[z for z in git(w,'ls-files','-s').stdout.splitlines() if p in z][:8]);print('git -uall',[z for z in git(w,'-c','core.quotePath=false','status','--porcelain','-uall').stdout.splitlines() if p in z][:8],'own cfg',git(w,'config','-l','--local').stdout.split())
                break
            if bad<4:print('seed',seed,'step',n,log[-8:],a.stderr[-200:],'only new',sorted(set(x)-set(q(b)))[:4],'only git',sorted(set(q(b))-set(x))[:4])
print('seed',seed,'compared',n,'different',bad,dict(C),ask('stats','','0','0'));D.kill();shutil.rmtree(T)
