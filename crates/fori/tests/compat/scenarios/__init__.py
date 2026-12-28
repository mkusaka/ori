from dataclasses import dataclass
from importlib import import_module
import os
from pathlib import Path
import shlex
import sys


@dataclass(frozen=True)
class Pipe:
    payload: bytes = b''
    bytewise: bool = False
    stall: bool = False


def step(*args,data=b''):
    return args,data


status = step('status','--porcelain=v2','-z')
diff = step('diff','--cached','--raw','-z','--no-abbrev')
add = step('add','--','a')
commit = step('commit','-m','second')
verify = step('rev-parse','--verify','HEAD')
cat = step('cat-file','-p','HEAD')


def seed(r):
    r.write('a',b'first\n')
    r.setup('add','a')
    r.setup('commit','-qm','first')


def incoming(r):
    ids = [r.setup('hash-object','-w','--stdin',data=data).strip().decode()
           for data in (b'incoming\n',b'other\0blob')]
    pack = r.setup('pack-objects','--stdout',data=('\n'.join(ids)+'\n').encode())
    for oid in ids:
        (r.root/'.git/objects'/oid[:2]/oid[2:]).unlink()
    r.write('../in.pack',pack)
    return pack,ids


def first(r):
    seed(r)
    pack,ids = incoming(r)
    yield verify
    r.write('a',b'second\n')
    yield status
    yield add
    yield diff
    yield commit
    yield cat
    yield status
    yield step('index-pack','--stdin',data=pack)
    for oid in ids:
        r.setup('cat-file','-p',oid)
    r.setup('fsck','--full')
    r.write('b',b'followup')
    r.setup('add','b')
    r.setup('commit','-qm','followup')
    yield status


def odd(r):
    seed(r)
    # Hold the old inode until the replacement directory exists. Otherwise
    # only one fixture may recycle it, changing the cached stat comparison.
    with (r.root/'a').open('rb'):
        (r.root/'a').unlink()
        r.write('a/sub',b'\0binary').chmod(0o755)
    r.write('é"\n',b'odd')
    os.symlink('missing',r.root/'link')
    r.write('.gitignore',b'ignore\n')
    r.write('ignore',b'x')
    r.write('.gitattributes',b'*.txt text\n')
    r.write('line.txt',b'x\r\n')
    yield status
    yield step('add','-A')
    yield diff
    yield commit
    yield status


def single(command, fixture='seed'):
    def scenario(r):
        if fixture!='empty':
            seed(r)
        if fixture=='packed':
            r.setup('pack-refs','--all')
            r.setup('repack','-ad')
        elif fixture=='detached':
            r.setup('checkout','-q','--detach')
        elif fixture=='intent':
            r.write('b',b'new')
            r.setup('add','-N','b')
        elif fixture=='linked':
            r.setup('worktree','add','-q','../linked','-b','linked')
            r.cwd = r.base/'linked'
        elif fixture=='sparse':
            r.write('outside/b',b'outside')
            r.write('inside/c',b'inside')
            r.setup('add','.')
            r.setup('commit','-qm','directories')
            r.setup('sparse-checkout','set','--sparse-index','inside')
        elif fixture=='submodule':
            r.setup('-c','protocol.file.allow=always','submodule','add','-q','./','sub')
            r.setup('commit','-qm','submodule')
            r.write('sub/a',b'dirty')
        elif fixture=='lock':
            r.write('.git/index.lock',b'held')
        elif fixture=='conflict':
            oid = r.setup('rev-parse','HEAD:a').strip()
            r.setup('update-index','--index-info',data=b'0 '+b'0'*len(oid)+b'\ta\n'+b''.join(
                b'100644 '+oid+b' %d\ta\n'%i for i in (1,2,3)))
        r.write('a',b'second\n')
        if fixture=='unreadable':
            path = r.cwd/'a'
            with path.open('rb') as handle:
                r.held[path] = handle
                path.chmod(0)
                yield command
                path.chmod(0o644)
                del r.held[path]
            return
        if command in (diff,commit) and fixture in ('seed','linked','packed','detached','submodule','sparse'):
            r.setup('add','a')
        yield command
    return scenario


def maintenance(r):
    seed(r)
    r.write('a',b'second\n')
    r.setup('add','a')
    # Require synchronous maintenance so commit's exit is the observation
    # barrier. Force a real task even with only two commits.
    for key,value in [('gc.auto','6700'),('maintenance.auto','true'),
                      ('maintenance.autoDetach','false'),('gc.autoDetach','false'),
                      ('maintenance.commit-graph.enabled','true'),
                      ('maintenance.commit-graph.auto','1')]:
        r.setup('config',key,value)
    yield commit
    if not (r.root/'.git/objects/info/commit-graphs/commit-graph-chain').is_file():
        raise RuntimeError('automatic commit-graph maintenance did not run')


def variants(r):
    seed(r)
    r.setup('tag','-a','v1','-m','version')
    yield step('rev-parse','--verify','v1^{commit}')
    yield step('rev-parse','--show-toplevel','--git-dir','--is-inside-work-tree')
    yield step('cat-file','-t','v1')
    yield step('cat-file','-s','HEAD:a')
    yield step('cat-file','-p','HEAD^{tree}')
    yield step('cat-file','--batch',data=b'HEAD\nHEAD:a\nmissing\n')


def changes(r):
    seed(r)
    (r.root/'a').chmod(0o755)
    yield status
    yield add
    yield diff
    yield commit
    (r.root/'a').unlink()
    yield status
    yield add
    yield diff
    yield step('commit','-m','removed')
    yield step('cat-file','-e','HEAD:a')


def reverse(r):
    r.write('dir/sub',b'old')
    r.setup('add','dir')
    r.setup('commit','-qm','dir')
    (r.root/'dir/sub').unlink()
    (r.root/'dir').rmdir()
    r.write('dir',b'new')
    yield status
    yield step('add','--','dir')
    yield diff
    yield commit


def broken(r):
    seed(r)
    oid = r.setup('rev-parse','HEAD:a').strip().decode()
    path = r.root/'.git/objects'/oid[:2]/oid[2:]
    body = path.read_bytes()
    path.chmod(0o644)
    path.write_bytes(b'broken')
    yield step('cat-file','-p',oid)
    path.write_bytes(body)
    path.chmod(0o444)


def stalled(r):
    # The output exceeds a pipe buffer even when the kernel grows it.
    blob = bytes(range(256))*8192
    oid = r.setup('hash-object','-w','--stdin',data=blob).strip().decode()
    yield step('cat-file','blob',oid,data=Pipe(stall=True))


def root_commit(r):
    r.write('a',b'first\n')
    r.setup('add','a')
    yield step('commit','-m','first')
    yield verify
    yield cat


def pack_case(r):
    pack,_ = incoming(r)
    yield step('index-pack','--stdin',data=pack)
    yield step('index-pack','--stdin',data=pack)


def pack_variant(case):
    def scenario(r):
        pack,ids = incoming(r)
        if case=='bytewise':
            yield step('index-pack','--stdin',data=Pipe(pack,bytewise=True))
        elif case=='file':
            yield step('index-pack','../in.pack')
        elif case=='checksum':
            yield step('index-pack','--stdin',data=pack[:-1]+bytes([pack[-1]^1]))
        elif case=='header':
            yield step('index-pack','--stdin',data=b'not a pack')
        elif case=='empty':
            yield step('index-pack','--stdin',data=r.setup('pack-objects','--stdout'))
        elif case=='strict':
            yield step('index-pack','--stdin','--strict',data=pack)
            for oid in ids:
                r.setup('cat-file','-e',oid)
        elif case=='keep':
            yield step('index-pack','--stdin','--keep=compat',data=pack)
    return scenario


def truncated(r):
    pack,_ = incoming(r)
    yield step('index-pack','--stdin',data=pack[:-5])


def observed(name, action='record'):
    def scenario(r):
        seed(r)
        observer = Path(__file__).resolve().parents[1]/'observe.py'
        implicit = '' if 'GIT_EXEC_PATH' in r.env else os.fsdecode(r.setup('--exec-path').rstrip(b'\n'))
        command = shlex.join([sys.executable,'-B',str(observer),name,r.algo,action,implicit])
        r.write('a',b'second\n')
        if name=='filter':
            r.setup('config','filter.record.clean',command+' %f')
            if action=='reject':
                r.setup('config','filter.record.required','true')
            r.write('.gitattributes',b'a filter=record\n')
            yield add
        else:
            r.setup('add','a')
            r.write('.git/hooks/'+name,('#!/bin/sh\nexec '+command+' "$@"\n').encode()).chmod(0o755)
            yield step('commit','--amend','-m','second') if name=='post-rewrite' else commit
        if not (r.base/'events').exists():
            raise RuntimeError('observer was not invoked')
    return scenario


cases = {'cat-file.broken':broken,'index-pack.repeat':pack_case,'first':first,'odd':odd,'index-pack.truncated':truncated,
         'rev-parse.tree':single(step('rev-parse','--verify','HEAD^{tree}')),
         'cat-file.tree':single(step('cat-file','-p','HEAD^{tree}')),
         'rev-parse.unknown':single(step('rev-parse','--verify','unknown')),
         'cat-file.unknown':single(step('cat-file','-p','unknown'))}
cases.update(variants=variants, changes=changes, reverse=reverse)
cases['commit.maintenance'] = maintenance
cases['commit.root'] = root_commit
cases['cat-file.stalled'] = stalled
for case in ('file','checksum','header','empty','strict','keep','bytewise'):
    cases['index-pack.'+case] = pack_variant(case)
for hook in ('pre-commit','prepare-commit-msg','commit-msg','post-commit','post-rewrite',
             'reference-transaction','post-index-change'):
    cases['hook.'+hook] = observed(hook)
cases['hook.edit'] = observed('pre-commit','edit')
cases['hook.veto'] = observed('reference-transaction','veto')
cases['filter.clean'] = observed('filter','clean')
cases['filter.required'] = observed('filter','reject')
for hook in ('pre-commit','prepare-commit-msg','commit-msg'):
    cases['hook.reject.'+hook] = observed(hook,'reject')
for fixture in ('seed','empty','packed','intent','linked','detached','lock','conflict','sparse','submodule','unreadable'):
    for cmd in (verify,status,add,diff,commit,cat):
        cases[cmd[0][0]+'.'+fixture] = single(cmd,fixture)


# Scenario modules export a mapping from unique names to generators.
for path in sorted(Path(__file__).parent.glob('*.py')):
    if path.stem.startswith('_'):
        continue
    additions = import_module('.'+path.stem, __package__).cases
    for name,scenario in additions.items():
        if name in cases:
            raise ValueError(f'duplicate scenario: {name}')
        if Path(name).name != name or name in ('','..') or not callable(scenario):
            raise ValueError(f'invalid scenario in {path.name}: {name!r}')
        cases[name] = scenario
