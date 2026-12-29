"""Independent upstream checks shared by mixed schedules, including negative controls."""
from pathlib import Path
import tempfile

from run import Repo
from scenarios import seed
from state import cache_tree


class Loss(Exception):
    pass


def check(repo, refs, staged, objects=()):
    locks = sorted(p.relative_to(repo.root) for p in (repo.root/'.git').rglob('*.lock'))
    if locks:
        raise Loss(('lock', locks))
    actual = dict(line.split(b' ', 1) for line in repo.setup(
        'for-each-ref', '--format=%(refname) %(objectname)').splitlines())
    for name, oid in refs.items():
        if actual.get(name.encode()) != oid:
            raise Loss(('reference', name, oid, actual.get(name.encode())))
    entries = {}
    for line in repo.setup('ls-files', '--stage', '-z').split(b'\0')[:-1]:
        fields, path = line.split(b'\t', 1)
        entries.setdefault(path, []).append(fields)
    for path, oid in staged.items():
        if entries.get(path.encode()) != [b'100644 '+oid+b' 0']:
            raise Loss(('index', path, oid, entries.get(path.encode())))
    if objects:
        found = repo.setup('cat-file', '--batch-check=%(objectname)', data=b'\n'.join(objects)+b'\n')
        if found.splitlines() != list(objects):
            raise Loss(('object', found))
    repo.setup('fsck', '--full', '--strict')


def tree_control(r, compare):
    r.write('sub/file', b'body')
    r.setup('add', 'sub/file')
    root = r.setup('write-tree').strip()
    child = r.setup('rev-parse', root.decode()+':sub').strip()
    state = r.state()
    path = 'repo/.git/index'
    mode, index = state[path]
    key, = (k for k in index if isinstance(k, tuple) and k[-1] == b'TREE')
    def variant(payload):
        entries = index.copy()
        entries[key] = cache_tree(payload, len(root)//2)
        return {**state, path: (mode, entries)}
    raw = index[key][1]
    oid = bytes.fromhex(child.decode())
    assert raw.endswith(b'sub\0' + b'1 0\n' + oid)
    invalid = variant(raw[:-len(oid)-4]+b'-1 0\n')
    wrong = variant(raw[:-len(oid)]+bytes.fromhex(root.decode()))
    assert not compare(invalid, state), 'verified retained subtree rejected'
    assert compare(state, invalid), 'candidate invalidation hidden'
    assert compare(invalid, wrong), 'wrong valid subtree ID hidden'
    missing = state['objects'].copy()
    del missing[child]
    assert compare({**invalid, 'objects': missing}, {**state, 'objects': missing}), 'absent tree accepted'
    print('caught wrong valid TREE ID, missing tree and reverse invalidation')


def controls(opts, verify, compare=None):
    if compare:
        with tempfile.TemporaryDirectory() as tmp:
            r = Repo(Path(tmp).resolve(), opts.upstream, opts.kind)
            seed(r)
            tree_control(r, compare)
    for fault, expected in [('lost', 'index'), ('rollback', 'reference'), ('stale', 'index'),
                            ('leftover', 'lock'), ('missing', 'object')]:
        with tempfile.TemporaryDirectory() as tmp:
            r = Repo(Path(tmp).resolve(), opts.upstream, opts.kind)
            seed(r)
            r.setup('commit', '--allow-empty', '-qm', 'second')
            refs = {'refs/heads/main': r.setup('rev-parse', 'HEAD').strip()}
            r.write('b', b'old')
            r.setup('add', 'b')
            index = r.root/'.git/index'
            stale = index.read_bytes()
            r.write('b', b'new')
            r.setup('add', 'b')
            oid = r.setup('rev-parse', ':b').strip()
            args = (r, refs, {'b': oid}, [oid])
            verify(*args)
            before = r.state() if compare else None
            if fault == 'lost':
                r.setup('rm', '--cached', 'b')
            elif fault == 'rollback':
                r.setup('update-ref', 'refs/heads/main', 'HEAD^')
            elif fault == 'stale':
                index.write_bytes(stale)
            elif fault == 'leftover':
                r.write('.git/index.lock', b'')
            else:
                (r.root/'.git/objects'/oid[:2].decode()/oid[2:].decode()).unlink()
            if compare and not compare(before, r.state()):
                raise AssertionError('state comparison missed '+fault)
            try:
                verify(*args)
            except Loss as exc:
                if exc.args[0][0] != expected:
                    raise
                print('caught', fault, expected)
            else:
                raise AssertionError('missed '+fault)
