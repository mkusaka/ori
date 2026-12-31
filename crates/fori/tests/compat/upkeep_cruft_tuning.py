"""Check GC's cruft-only delta settings, pack ages and preflight refusals."""
import argparse
import hashlib
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import locks, receipts, verify
from upkeep_gc_config import GC
from upkeep_gc_then_graph import fixture
from upkeep_worktrees import inventory


TASK = ['maintenance', 'run', '--no-detach', '--quiet', '--task=gc']
CUT = 1750000000


def settings(*values):
    return [arg for value in values for arg in ('-c', 'repack.cruft' + value)]


def sample(r):
    # Separate bases keep each delta decision local to one pack. Neither
    # pair has existing deltas for the writer to reuse.
    live, dead = set(), {}
    for i in range(2):
        payload = hashlib.shake_256(b'live').digest(4096) + bytes([i])
        (r.root / f'live{i}').write_bytes(payload)
        live.add(r.git('hash-object --stdin', payload))
        payload = hashlib.shake_256(b'dead').digest(4096) + bytes([i])
        oid = r.git('hash-object -w --stdin', payload)
        dead[oid] = CUT + 1 + i
        path = r.dot / 'objects' / oid[:2].decode() / oid[2:].decode()
        os.utime(path, (dead[oid], dead[oid]))
    r.git('add live0 live1')
    r.git('commit -qm similar')
    r.git(f'config gc.pruneExpire {CUT}')
    names = r.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    return live, dead, names, receipts(r, GIT, names)


def packs(r, live, dead):
    found = {}
    for idx in r.packs.glob('*.idx'):
        ages = idx.with_suffix('.mtimes')
        cruft = ages.exists()
        check(cruft not in found, ('unexpected extra pack', idx.name))
        ids = set(dead) if cruft else live
        rows = [row.split() for row in r.git(['verify-pack', '-v', str(idx)]).splitlines() if row.split()[0] in ids]
        check(len(rows) == 2 and {row[0] for row in rows} == ids, 'missing similar pair')
        check(all(len(row) == 5 or (len(row) == 7 and row[5] == b'1' and row[6] in ids) for row in rows),
              'unexpected delta base or depth')
        found[cruft] = sum(len(row) == 7 for row in rows)
        if cruft:
            order = [row.split()[1] for row in r.git('show-index', idx.read_bytes()).splitlines()]
            check(set(order) == ids, 'wrong cruft membership')
            data = ages.read_bytes()
            digest = hashlib.sha1 if len(order[0]) == 40 else hashlib.sha256
            width = digest().digest_size
            expected = b'MTME' + (1).to_bytes(4, 'big') + (1 if width == 20 else 2).to_bytes(4, 'big')
            expected += b''.join(dead[oid].to_bytes(4, 'big') for oid in order) + idx.read_bytes()[-2*width:-width]
            check(data == expected + digest(expected).digest(), 'wrong cruft ages or checksum')
    return found


def tuned(base, kind, table):
    source = fixture(base / 'pressure', kind, GIT, {})
    live, dead, names, initial = sample(source)
    for label, window, options, cmd, deltas in (
        ('off', 2, ['Window=0'], GC, 0),
        ('on', 0, ['Window=2'], GC, 1),
        ('depth', 2, ['Depth=0'], TASK, 0),
        ('aggressive', 2, ['Window=0'], [*GC, '--aggressive'], 0),
        ('no-prune', 0, ['Window=2'], [*GC, '--no-prune'], 1),
        ('threads', 2, ['Threads=1'], TASK, 1),
        ('memory', 2, ['WindowMemory=8k'], GC, 1),
        ('combined', 0, ['Window=2', 'Depth=1', 'Threads=1', 'WindowMemory=8k'], TASK, 1),
        ('last', 2, ['Window=bad', 'Window=0'], GC, 0),
        ('auto', 2, ['Window=0'], [*GC, '--auto'], 0),
        ('auto-task', 0, ['Window=2'], [*TASK, '--auto'], 1),
        ('unknown', 2, ['Unrelated=bad'], GC, 1),
    ):
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{label}-{i}', tool, {}, table, seed=source)
            r.env['GIT_CONFIG_COUNT'] = '0'
            old = set(r.packs.glob('*.idx'))
            p = r.run(['-c', f'pack.window={window}', *settings(*options), *cmd], exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (label, tool.name, p.returncode, p.stderr[:120]))
            check(not old.intersection(r.packs.glob('*.idx')), 'full GC did not replace pressure packs')
            actual = packs(r, live, dead)
            check(actual == {False: int(bool(window)), True: deltas}, (label, tool.name, actual))
            check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'left a reservation')
            verify(r, names, initial)
            # Publish a formerly unreachable object and read it back from the new store.
            oid = next(iter(dead)).decode()
            r.git(['update-ref', 'refs/tags/pending', oid])
            for reader in (GIT, FORI):
                blob = r.run('cat-file blob refs/tags/pending', exe=reader)
                check(not blob.returncode and blob.stdout == source.git(['cat-file', 'blob', oid]), 'lost cruft payload')
            r.git('fsck --full --strict')
        print('PASS tuned GC', label, 'ordinary/cruft deltas', int(bool(window)), deltas, flush=True)


def admission(base, kind, table, native):
    source = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    source.git('config gc.reflogExpire never')
    source.git('config gc.reflogExpireUnreachable never')
    _, _, names, initial = sample(source)
    cases = [(['Window=bad'], GC), (['Depth=2147483648'], GC), (['Threads=2147483648'], TASK),
             (['WindowMemory=-0'], TASK), (['WindowMemory=bad'], GC), (['Window='], TASK),
             (['Window', 'Window=2'], GC), (['Depth'], [*GC, '--no-cruft']), (['Threads'], TASK),
             (['WindowMemory'], [*GC, '--prune=now'])]
    for j, (values, cmd) in enumerate(cases):
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'bad-{j}-{i}', tool, {}, table, seed=source)
            before = inventory(r.dot)
            p = r.run([*settings(*values), *cmd], exe=tool)
            status = 1 if cmd == TASK else 128
            check(p.returncode == status and p.stderr and not p.stdout, (values, tool.name, p.returncode))
            if native and i:
                check(inventory(r.dot) == before, ('published before refusing', values))
            verify(r, names, initial)
            r.git('fsck --full --strict')
    print('PASS invalid GC tuning', len(cases), 'pairs', flush=True)
    if native:
        # These need conversions or clamping that the shared repack writer does not perform.
        r = Repo(base / 'bounds', FORI, {}, table, seed=source)
        r.git('branch loose')
        before = inventory(r.dot)
        count = 0
        for value in ('Window=010', 'Depth=4096', 'Threads=0x2', 'WindowMemory=9223372036854775808'):
            for cmd, status in ((GC, 128), (TASK, 1), ([*TASK, '--task=pack-refs'], 1)):
                p = r.run([*settings(value), *cmd], exe=FORI)
                check(p.returncode == status and b'cruft' in p.stderr and not p.stdout, (value, cmd, p.returncode))
                check(inventory(r.dot) == before, ('published before refusing tuning', value, cmd))
                count += 1
        r.git('fsck --strict --full')
        print('PASS guarded GC tuning', count, 'unchanged including grouped refs', flush=True)
    for label, cmd in (('disabled', [*GC, '--no-cruft']), ('idle', [*GC, '--auto']),
                       ('idle-task', [*TASK, '--auto']), ('configured', ['-c', 'gc.cruftPacks=false', *TASK])):
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{label}-{i}', tool, {}, table, seed=source)
            before = inventory(r.dot)
            p = r.run([*settings('Window=bad', 'Depth=bad', 'Threads=bad', 'WindowMemory=bad'), *cmd], exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (label, tool.name, p.returncode))
            if label.startswith('idle'):
                check(inventory(r.dot) == before, 'idle collection changed repository')
            else:
                check(list(r.packs.glob('*.idx')) and not list(r.packs.glob('*.mtimes')), 'wrong inactive layout')
            verify(r, names, initial)
            r.git('fsck --full --strict')
        print('PASS inactive GC tuning', label, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        table = args.kind.endswith('reftable')
        tuned(base / 'tuned', args.kind, table)
        admission(base / 'admission', args.kind, table, args.native)
