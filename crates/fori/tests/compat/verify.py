#!/usr/bin/env python3
"""Check snapshot and child observations against known upstream fixture facts."""
import argparse
import ast
import os
from pathlib import Path
import tempfile

from run import KINDS, Repo, binary, cases
from scenarios import seed


def check_state(r):
    seed(r)
    head = r.setup('rev-parse','HEAD').strip()
    tree = r.setup('rev-parse','HEAD^{tree}').strip()
    blob = r.setup('rev-parse','HEAD:a').strip()
    r.setup('tag','-am','tag','v1')
    state = r.state()
    refs = state['references']
    assert refs[b'HEAD'][:2] == (b'refs/heads/main',head)
    assert refs[b'refs/heads/main'][1] == refs[b'refs/tags/v1'][2] == head
    assert 'repo/.git/HEAD' in state
    if 'repo/.git/logs/HEAD' in state:
        assert head in state['repo/.git/logs/HEAD'][1]
    else:
        tables = [item[1] for name,item in state.items() if name.endswith('.ref')]
        assert any(k[:2] == ('log',b'HEAD') and value[1] == head.decode()
                   for table in tables for k,value in table.items() if isinstance(k,tuple))
    index = state['repo/.git/index'][1]
    entry = index[0]
    assert index['checksum'] and entry['path']==b'a' and entry['stage']==0
    assert entry['mode']=='0o100644' and entry['oid']==blob.decode()
    assert entry['flags']==(1,None) and set(entry['stat'])=={'match'}
    assert any(index[k][0][0]==(b'',1,0,tree.decode()) for k in index
               if isinstance(k,tuple) and k[-1]==b'TREE')
    original = state['objects']
    assert original[blob]==(b'blob',b'first\n')
    assert original[head]==(b'commit',r.setup('cat-file','commit','HEAD'))
    assert original[tree]==(b'tree',r.setup('cat-file','tree','HEAD^{tree}'))
    r.setup('repack','-ad')
    assert list((r.root/'.git/objects/pack').glob('*.pack'))
    assert original == r.state()['objects']
    extra = r.setup('hash-object','-w','--stdin',data=b'orphan\0').strip()
    assert r.state()['objects'][extra]==(b'blob',b'orphan\0')
    r.write('a',b'changed content')
    assert 'stale' in r.state()['repo/.git/index'][1][0]['stat']
    r.setup('update-index','--index-info',data=b'0 '+b'0'*len(blob)+b'\ta\n'+b''.join(
        b'100644 '+blob+b' %d\ta\n'%i for i in (1,2,3)))
    conflict = r.state()['repo/.git/index'][1]
    assert [conflict[i]['stage'] for i in range(3)]==[1,2,3]
    r.setup('add','a')
    index = r.state()['repo/.git/index'][1]
    assert any(isinstance(k,tuple) and k[-1]==b'REUC' for k in index)
    files = ['.git/COMMIT_EDITMSG','.git/MERGE_MSG','.git/MERGE_HEAD','.git/ORIG_HEAD',
             '.git/index.lock','.git/scratch','.gitignore','ignored','é"\n']
    for name in files:
        r.write(name,b'ignored\n' if name=='.gitignore' else b'raw\0bytes').chmod(0o755)
    os.symlink('ignored',r.root/'link')
    # These are state-only witnesses, not inputs to another command under test.
    state = r.state()
    for name in files:
        mode,data = state['repo/'+name]
        assert mode & 0o777 == 0o755 and data==(r.root/name).read_bytes()
    assert state['repo/link'][1]=='ignored'
    print('  packed/loose objects, unreachable bytes, HEAD, peeled refs, reflogs, index',
          'stages/flags/stat/TREE/REUC, operation files, lock, ignored bytes, mode and symlink OK')


def check_child(r, name):
    scenario = cases[name](r)
    args,data = next(scenario)
    before = r.state()['repo/.git/index'][1]
    code,_,stderr = r.call(r.git,args,data)
    assert code==0 and b'[[compat-child:' in stderr
    assert next(scenario,None) is None
    lines = (r.base/'events').read_bytes().splitlines()
    child,argv,env,stdin,locked,index = ast.literal_eval(lines[0].decode())
    assert env['GIT_AUTHOR_NAME']=='Test' and env['TZ']=='UTC'
    assert index[0]['oid']==before[0]['oid'] and index['checksum']
    if name=='filter.clean':
        assert child=='filter' and argv==['a'] and stdin==b'second\n' and locked
        assert r.setup('cat-file','blob',':a')==b'SECOND\n'
    else:
        assert child=='reference-transaction' and argv==['preparing'] and not locked
        assert r.setup('rev-parse','HEAD').strip() in stdin
        assert r.setup('rev-parse','HEAD^').strip() in stdin
    print(' ',child,argv,'env fields:',len(env),'input bytes:',len(stdin),
          'index.lock:',locked,'index ID:',index[0]['oid'][:12])


if __name__=='__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    args = parser.parse_args()
    if not __debug__:
        parser.error('run without -O to enable assertions')
    print('Registered scenarios:',len(cases),', '.join(sorted(cases)))
    for kind in KINDS:
        print(kind)
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            check_state(Repo(base/'state',args.upstream,kind))
            for name in ('hook.reference-transaction','filter.clean'):
                check_child(Repo(base/name,args.upstream,kind),name)
