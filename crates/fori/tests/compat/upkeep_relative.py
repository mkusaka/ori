"""Compare relative collection and reflog boundaries at an exact reference clock."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_cutoffs import collect_objects, physical
from upkeep_faults import locks, private_stamp, receipts, verify


CUT = 1750000100
DAY = 86400
GC = ['gc', '--no-detach', '--quiet']
TASK = ['maintenance', 'run', '--no-detach', '--quiet']
EXPIRE = ['reflog', 'expire', '--expire-unreachable=never', 'main']


def objects(base, seed, table):
    # A prune cutoff is inclusive. The youngest object must remain publishable.
    stamps = [CUT - 1, CUT, CUT + 1]
    for case, age, command in (
        ('numeric', 9 * DAY, ['prune', '--expire=9.days.ago']),
        ('words', 9 * DAY, ['prune', '--expire=one week two days ago']),
        ('last', 7 * DAY, ['prune', '--expire', 'last.week']),
        ('caps', 2 * DAY, ['prune', '--expire=TWO DAYS AGO']),
        ('yesterday', DAY, ['prune', '--expire=yesterday']),
        ('hours', 3600, ['prune', '--expire=10 Minutes 50 minutes ago']),
        ('gc', 9 * DAY, [*GC, '--prune=one.week.2.days.ago']),
        ('gc-config', 9 * DAY, ['-c', 'gc.pruneExpire=Nine Days Ago', *GC]),
        ('task', 9 * DAY, ['-c', 'gc.pruneExpire=LAST WEEK TWO DAYS', *TASK, '--task=gc']),
    ):
        results = [collect_objects(base / f'{case}-{i}', seed, table, tool, command, stamps, clock=CUT + age)
                   for i, tool in enumerate((GIT, FORI))]
        check(results[0] == results[1], (case, 'different late publication'))
        print('PASS relative collection', case, flush=True)


def logs(base, seed, table, names, before):
    # Expiry retains equal timestamps. Date deletion removes the first older row.
    for case, age, cmd in (
        ('numeric', 9 * DAY, [*EXPIRE, '--expire=9 days ago']),
        ('clock-zero', 0, [*EXPIRE, '--expire=0']),
        ('clock-at-zero', 0, [*EXPIRE, '--expire=@00']),
        ('absolute', -DAY, [*EXPIRE, '--expire=' + str(CUT)]),
        ('absolute-header', DAY, [*EXPIRE, '--expire=@' + str(CUT) + ' +0000']),
        ('yesterday', DAY, [*EXPIRE, '--expire=Yesterday']),
        ('word', 10, [*EXPIRE, '--expire=ten seconds ago']),
        ('mixed', 9 * DAY, [*EXPIRE, '--expire=1 WEEK two DAYS ago']),
        ('last', 9 * DAY, [*EXPIRE, '--expire=Last.Week.Two.Days.Ago']),
        ('pattern', 9 * DAY, ['-c', 'gc.refs/heads/main.reflogExpire=nine days', 'reflog', 'expire', '--all']),
        ('task', DAY, ['-c', 'gc.reflogExpire=yesterday', *TASK, '--task=reflog-expire']),
        ('gc', 9 * DAY, ['-c', 'gc.reflogExpire=one week two days ago', *GC, '--no-prune']),
        ('delete-last', 60, ['reflog', 'delete', '--rewrite', 'main@{last minute}']),
        ('delete-mixed', 61, ['reflog', 'delete', '--rewrite', 'main@{one MINUTE 1 second ago}']),
        ('delete-yesterday', DAY, ['reflog', 'delete', '--rewrite', 'main@{yesterday}']),
    ):
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=seed)
            r.env['GIT_TEST_DATE_NOW'] = str(CUT + age)
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode))
            check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'leaked reservation')
            messages = r.git('reflog show --format=%gs main').splitlines()
            expected = [b'commit: young', b'commit: equal']
            if case.startswith('delete-'):
                expected.append(b'commit (initial): one')
            check(messages == expected, (case, tool.name, 'wrong log boundary', messages))
            state = receipts(r, GIT, names)
            check(state[:2] == before[:2] and state[3] == before[3], 'changed objects or tips')
            verify(r, names, state)
            r.git('fsck --strict --full')
            states.append((state, physical(r, table)))
        check(states[0] == states[1], (case, 'different log images'))
        print('PASS relative log', case, flush=True)


def refusals(base, seed, table, names, initial):
    r = Repo(base, FORI, {}, table, seed=seed)
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    oid = r.git('hash-object -w --stdin', data=b'pending relative age\n').decode()

    def image():
        return {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}

    before = image()
    count = 0
    for clock, age in [(str(CUT), value) for value in (
        'eleven days ago', 'one two days', 'one month two days', 'last day ago two seconds',
        'one week 500000000 seconds', 'last week 0002 days', 'Yesterday 2 days', 'one day 99999999 weeks',
    )] + [('2147483648', 'one second'), ('-1', 'yesterday'), ('10', 'last week'), ('bad', 'two hours')]:
        r.env['GIT_TEST_DATE_NOW'] = clock
        for cmd in (
            ['prune', '--expire=' + age, '--expire=now'],
            [*EXPIRE, '--expire=' + age, '--expire=all'],
            ['reflog', 'delete', 'main@{0}', 'main@{' + age + '}'],
            ['-c', 'gc.reflogExpire=' + age, *TASK, '--task=gc'],
        ):
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and p.stderr and not p.stdout, ('unsafe relative cutoff', cmd, p.returncode))
            check(image() == before, 'mutation before refusal')
            count += 1
    del r.env['GIT_TEST_DATE_NOW']
    verify(r, names, initial)
    r.git(['update-ref', 'refs/pending', oid])
    for reader in (GIT, FORI):
        p = r.run(['cat-file', 'blob', 'refs/pending'], exe=reader)
        check(not p.returncode and p.stdout == b'pending relative age\n', 'lost late object')
    r.git('fsck --strict --full')
    print('PASS relative refusals', count, 'and late publication')


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    objects(base / 'objects', seed, table)
    for stamp, message in [(CUT, 'equal'), (CUT + 1, 'young')]:
        seed.env['GIT_COMMITTER_DATE'] = f'@{stamp} +0000'
        seed.commit(message)
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    logs(base / 'logs', seed, table, names, initial)
    if native:
        refusals(base / 'refusals', seed, table, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
