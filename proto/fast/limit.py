# limit.py PACK RECV2 GIT MB...: time and memory of receiving, index file compared with Git's
import subprocess as s,time,os,sys,shutil,glob,statistics as st,re,collections,random,tempfile
pack,R,G=sys.argv[1:4];L=sys.argv[4:];E={'GIT_CONFIG_GLOBAL':'/dev/null','GIT_CONFIG_NOSYSTEM':'1','PATH':'/usr/bin:/bin'};T=tempfile.mkdtemp(prefix='ori-lim',dir=os.environ.get('LIMDIR'))
mac=sys.platform=='darwin';D=collections.defaultdict(list);ref=None;K=['git']+L
for i in range(int(os.environ.get('RUNS','3'))):
    for k in(K if i==0 else random.sample(K,len(K))):
        d=T+'/r';s.run([G,'init','-q',d],env=E,check=True);c=[G,'-C',d,'index-pack','--stdin'] if k=='git' else [R,'4',k,d+'/.git/objects/pack']
        t=time.perf_counter();p=s.run((['/usr/bin/time','-l'] if mac else ['/usr/bin/time','-v'])+c,env=E,stdin=open(pack,'rb'),capture_output=True,text=True);t=time.perf_counter()-t;assert p.returncode==0,p.stderr[-800:]
        m=int(re.search(r'(\d+)\s+peak memory footprint',p.stderr)[1])>>20 if mac else int(re.search(r'Maximum resident set size \(kbytes\): (\d+)',p.stderr)[1])>>10
        x=open(glob.glob(d+'/.git/objects/pack/*.idx')[0],'rb').read();ref=ref or x;assert x==ref,'index differs'
        D[k].append((t,m,p.stdout.strip()));shutil.rmtree(d)
print(os.path.basename(pack),'load',[round(x) for x in os.getloadavg()])
for k in K:print(f'  {k:6} median {st.median(x[0] for x in D[k]):6.1f} s min {min(x[0] for x in D[k]):6.1f}  memory {max(x[1] for x in D[k])} MB  {D[k][-1][2] if k!="git" else ""}')
shutil.rmtree(T)
