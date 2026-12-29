#!/usr/bin/env python3
"""Check snapshot and child observations against known upstream fixture facts."""
import argparse
import ast
import hashlib
import os
import struct
from pathlib import Path
import tempfile
import zlib

import mixed_packs
from run import KINDS, Repo, binary, cases
from scenarios import seed
from scenarios._patch_payload import bundle_records, observe
from state import TABLE, index as decode_index


def inode_control(r):
    # Emulate two filesystems which either reuse a removed inode immediately
    # or allocate a new one. Keep every other index byte identical.
    image = bytearray((r.root/'.git/index').read_bytes())
    st = (r.root/'a').lstat()
    sec, ns = divmod(st.st_ctime_ns, 10**9)
    ino = st.st_ino & 0xffffffff
    other = 1 if ino != 1 else 2
    def observed(ctime, inode):
        struct.pack_into('>II', image, 12, sec, ctime)
        struct.pack_into('>I', image, 32, inode)
        n = hashlib.new(r.algo).digest_size
        image[-n:] = hashlib.new(r.algo, image[:-n]).digest()
        return decode_index(bytes(image), r.root, r.algo)[0]['stat']
    assert observed(ns, ino)[3] == 'match' and observed(ns, other)[3] == 'stale'
    stale = (ns+1) % 10**9
    assert observed(stale, 1) == observed(stale, 2)
    assert observed(stale, 0) != observed(stale, other)
    if ino:
        assert observed(stale, ino) == observed(stale, other)
    print('  inode reuse ignored only with mismatched ctime; zero distinct')


def bare_control(r):
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '--ref-format=reftable', '../empty.git')
    folder = r.base/'empty.git/reftable'
    listing = folder/'tables.list'
    old, = listing.read_bytes().splitlines()
    prefix = TABLE.fullmatch(old)[1]
    new = prefix + (b'11111111.ref' if old.endswith(b'00000000.ref') else b'00000000.ref')
    before, raw = r.state(), r.state(raw=True)
    renamed = folder/os.fsdecode(new)
    (folder/os.fsdecode(old)).rename(renamed)
    listing.write_bytes(new+b'\n')
    assert r.state() == before and r.state(raw=True) != raw
    original = renamed.read_bytes()
    renamed.write_bytes(original[:-1]+bytes([original[-1] ^ 1]))
    assert r.state() != before
    renamed.write_bytes(original)
    r.setup('-C', '../empty.git', 'symbolic-ref', 'HEAD', 'refs/heads/changed')
    assert r.state() != before
    print('  bare reftable salt ignored; bad footer and changed HEAD detected')


def delta_control():
    # Two equal-length blob bases, followed by an OFS_DELTA replacing the
    # base with a literal. Changing the base must not disappear even when
    # it leaves the reconstructed bytes identical.
    def sample(level, target=0, literal=b'x', offset=None):
        pack = b'PACK'+struct.pack('>II', 2, 3)
        starts = []
        for char in (b'a', b'b'):
            starts.append(len(pack))
            pack += b'\xb0\x06'+zlib.compress(char*96, level)
        distance = len(pack)-starts[target] if offset is None else offset
        encoded = bytes([distance]) if distance < 128 else bytes([127+(distance >> 7), distance & 127])
        pack += b'\x64'+encoded+zlib.compress(b'\x60\x01\x01'+literal)
        tip = hashlib.sha1(b'blob 96\0'+b'a'*96).hexdigest().encode()
        header = b'# v2 git bundle\n'+tip+b' refs/tags/example\n\n'
        return bundle_records(header+pack+hashlib.sha1(pack).digest(), 'sha1')
    baseline = sample(0)
    assert sample(9) == baseline and sample(9, 1) != baseline and sample(9, literal=b'y') != baseline
    for offset in (0, 1, 500):
        try:
            sample(9, offset=offset)
        except ValueError:
            continue
        raise AssertionError('invalid OFS_DELTA base accepted')
    print('OFS_DELTA verified base, inflated instructions, malformed backreferences')


def sidecar_control(r):
    seed(r)
    r.setup('repack', '-ad')
    r.setup('multi-pack-index', 'write')
    folder = r.base/mixed_packs.PREFIX
    width = hashlib.new(r.algo).digest_size

    def observed(path, data, mode=0o444):
        image = {mixed_packs.PREFIX+path.name: (mode, data)}
        mixed_packs.normalize(r, image)
        return image

    def changed(data, pos):
        body = bytearray(data[:-width])
        body[pos] ^= 1
        return bytes(body)+hashlib.new(r.algo, body).digest()

    path = folder/'multi-pack-index'
    data = path.read_bytes()
    expected = observed(path, data)
    assert isinstance(next(iter(expected.values()))[1], tuple)
    for bad in (data+b'x', data[:-1], changed(data, 77), changed(data, -1)):
        assert next(iter(observed(path, bad).values()))[1] == bad
    path.unlink()
    r.setup('hash-object', '-w', '--stdin', data=b'unreachable')
    r.setup('repack', '--cruft', '-d')
    r.setup('multi-pack-index', 'write')
    data = path.read_bytes()
    header, groups = next(iter(observed(path, data).values()))[1]
    assert header == data[:12] and len(groups) == 2 and groups[0] != groups[1]
    # Change the final pack selector or offset, then repair the checksum.
    for pos in (-5, -1):
        bad = changed(data, pos)
        assert next(iter(observed(path, bad).values()))[1] == bad
    path, = folder.glob('*.mtimes')
    names = [b'P '+p.name.encode()+b'\n' for p in folder.glob('pack-*.pack')]
    first, second = names
    a, b = [mixed_packs.advertised_subset(r, line+b'\n', names) for line in names]
    assert a[0] == b[0] == 'advertised subset' and a != b
    # An unchanged, formerly complete listing may have either original
    # order, but reordering it or losing a member is still observable.
    expanded = names + [b'P pack-new.pack\n']
    ab, ba = first+second+b'\n', second+first+b'\n'
    retained = mixed_packs.advertised_subset(r, ab, expanded, ab)
    assert retained[0] == 'retained subset'
    assert retained == mixed_packs.advertised_subset(r, ba, expanded, ba)
    assert retained != mixed_packs.advertised_subset(r, ba, expanded, ab)
    assert retained != mixed_packs.advertised_subset(r, first+b'\n', expanded, ab)
    for bad in (first, first+first+b'\n', second+b'x\n\n', first+second+b'\n'):
        assert mixed_packs.advertised_subset(r, bad, names) == bad
    data = path.read_bytes()
    expected = observed(path, data)
    key = ('verified', 'cruft packs')
    assert key in expected and observed(path, data, 0o644) != expected
    aged = observed(path, changed(data, 12))
    assert key in aged and aged != expected
    for bad in (data+b'x', data[:-1], changed(data, 7), changed(data, -1)):
        assert next(iter(observed(path, bad).values()))[1] == bad
    print('  MIDX member/offset, MTME mode/age/header/trailer and extra bytes checked')


def bundle_control(r):
    args = ('bundle', 'create', '-', '--all')
    raw = r.setup(*args)
    header, pack, entries = bundle_records(raw, r.algo)
    assert all(isinstance(record, bytes) for record, _ in entries)

    def image(records):
        data = pack[:8] + struct.pack('>I', len(records))
        data += b''.join(record + zlib.compress(body) for record, body in records)
        return header + data + hashlib.new(r.algo, data).digest()

    expected = observe(r, args, raw)
    assert isinstance(expected, tuple) and expected == observe(r, args, image(entries[::-1]))
    # Even objects not needed for HEAD must be compared, at equal pack count.
    left, right = [observe(r, args, image(entries + ((b'\x31', value),))) for value in (b'x', b'y')]
    assert isinstance(left, tuple) and isinstance(right, tuple) and left != right
    assert observe(r, args, raw + b'x') == raw + b'x'


def module_control(r, blob):
    oid = blob.decode()
    tail = f'objects/{oid[:2]}/{oid[2:]}'
    module = 'copy/.git/modules/group/a'
    key = f'{module}/{tail}'
    raw = b'blob 6\0first\n'
    plain, packed = (zlib.compress(raw, level) for level in (0, 9))
    assert plain != packed
    r.write('../'+module+'/HEAD', b'ref: refs/heads/main\n')
    path = r.write('../'+key, plain)
    other = f'copy/.git/modules/scratch/{tail}'
    r.write('../'+other, plain)
    state = r.state()
    assert state[key] == (path.stat().st_mode, ('loose', raw))
    assert state[other][1] == plain
    path.write_bytes(packed)
    assert r.state()[key] == state[key] and r.state(raw=True)[key][1] == packed
    for bad in (packed[:-1], packed+b'trailing', zlib.compress(b'blob 6\0other\n')):
        path.write_bytes(bad)
        assert r.state()[key][1] == bad
    path.write_bytes(packed)
    print('  absorbed module compression checked; wrong OID, truncated and trailing bytes stay raw')


def check_state(r):
    seed(r)
    inode_control(r)
    bundle_control(r)
    head = r.setup('rev-parse','HEAD').strip()
    tree = r.setup('rev-parse','HEAD^{tree}').strip()
    blob = r.setup('rev-parse','HEAD:a').strip()
    module_control(r, blob)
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
    delta_control()
    print('Registered scenarios:',len(cases),', '.join(sorted(cases)))
    for kind in KINDS:
        print(kind)
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            check_state(Repo(base/'state',args.upstream,kind))
            if kind.endswith('-reftable'):
                bare_control(Repo(base/'bare',args.upstream,kind))
            else:
                sidecar_control(Repo(base/'packs',args.upstream,kind))
            for name in ('hook.reference-transaction','filter.clean'):
                check_child(Repo(base/name,args.upstream,kind),name)
