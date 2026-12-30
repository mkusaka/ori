"""Check shared GC defaults before task selection, hooks and destructive collection."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import receipts, verify
from upkeep_gc_then_graph import fixture
from upkeep_worktrees import inventory


GC = ['gc', '--no-detach', '--quiet']
PACK = ['maintenance', 'run', '--no-detach', '--task=pack-refs']
QUERY = ['maintenance', 'is-needed']
AUTO = [*QUERY, '--auto', '--task=gc']
MAX = '18446744073709551615'


def admission(r, tool):
    r.env['GIT_CONFIG_COUNT'] = '0'
    r.git('branch other')
    pending = r.git('hash-object -w --stdin', b'pending publication\n').decode()
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho ran >>calls\n')
    hook.chmod(0o755)
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    before = inventory(r.dot)
    count = 0

    def unchanged(args, status=128):
        nonlocal count
        p = r.run(args, exe=tool)
        check(p.returncode == status and not p.stdout and bool(p.stderr) == (status >= 128),
              (tool.name, args, 'expected', status, 'got', p.returncode))
        check(not (r.root / 'calls').exists() and inventory(r.dot) == before, ('changed repository', args))
        count += 1

    for setting in ('gc.packRefs=NOTBARE', 'gc.packRefs=unknown', 'gc.aggressiveWindow=2147483648',
                    'gc.aggressiveWindow=2G', 'gc.aggressiveDepth=-2147483649', 'gc.aggressiveDepth',
                    'gc.aggressiveDepth=bad', 'gc.autoDetach=bad', 'gc.cruftPacks=bad', 'gc.maxCruftSize',
                    'gc.maxCruftSize=', 'gc.maxCruftSize=-0', 'gc.maxCruftSize=-1',
                    'gc.maxCruftSize=18446744073709551616', 'gc.maxCruftSize=17179869184G'):
        for command in ([*GC, '--prune=now'], [*GC, '--no-cruft', '--max-cruft-size=0'], PACK, QUERY,
                        [*QUERY, '--auto', '--task=pack-refs']):
            unchanged(['-c', setting, *command])
    for setting in ('gc.auto=2147483648', 'gc.autoPackLimit=bad', 'gc.autoPackLimit=-2147483649'):
        for cmd in (AUTO, [*GC, '--auto']):
            unchanged(['-c', 'gc.auto=0', '-c', setting, *cmd])
    for setting in ('maintenance.strategy', 'maintenance.strategy=bad', 'maintenance.pack-refs.enabled=bad'):
        unchanged(['-c', setting, *QUERY])
        unchanged(['-c', setting, *QUERY, '--task=gc'], 0)
    unchanged(['-c', 'maintenance.strategy=geometric', '-c', 'maintenance.pack-refs.schedule',
               'maintenance', 'run', '--schedule=daily', '--no-detach'])
    unchanged(['maintenance', 'run', '--no-schedule'])
    unchanged(['-c', 'gc.maxCruftSize=1', *QUERY], 0)
    for cmd in (QUERY, ['maintenance', 'run']):
        for option in ('--task', '--task=unknown'):
            unchanged(['-c', 'gc.cruftPacks=bad', *cmd, option], 129)
    for option in ('--max-cruft-size', '--max-cruft-size=', '--max-cruft-size=-0',
                   '--max-cruft-size=17179869184G', '--no-max-cruft-size'):
        unchanged([*GC, option], 129)
    for flag in ('--max-cruft-size=', '--max-pack-size='):
        for value in ('', '-0', '-1', 'bad', '18446744073709551616', '17179869184G'):
            unchanged(['repack', '-ad', '--cruft', flag + value], 129)
    # A subsequent writer must still be able to publish the formerly unreachable object.
    r.git(f'update-ref refs/tags/pending {pending}')
    check(r.git('cat-file blob refs/tags/pending') == b'pending publication', 'lost pending object')
    (r.dot / 'info/exclude.lock').unlink()
    r.git('fsck --full --strict')
    print('PASS GC configuration', tool.name, count, 'unchanged and pending publication', flush=True)


def automatic(r, tool):
    # The two-pack fixture is genuinely due. A veto proves that the hook is reachable.
    hook = r.dot / 'hooks/pre-auto-gc'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\necho ran >>calls\nexit 1\n')
    hook.chmod(0o755)
    calls = r.root / 'calls'
    before = inventory(r.dot)
    for cmd in ([*GC, '--auto'], ['maintenance', 'run', '--auto', '--quiet', '--no-detach', '--task=gc']):
        for key in ('gc.aggressiveDepth=bad', 'gc.maxCruftSize=-0', 'gc.autoDetach=bogus'):
            p = r.run(['-c', key, *cmd], exe=tool)
            check(p.returncode == 128 and p.stderr and not p.stdout and not calls.exists(), ('ran hook', key, cmd))
            check(inventory(r.dot) == before, ('changed before hook', key, cmd))
        p = r.run(cmd, exe=tool)
        check(not p.returncode and calls.read_bytes() == b'ran\n' and inventory(r.dot) == before, 'missed veto')
        calls.unlink()
    print('PASS GC configuration before automatic hooks and veto', tool.name, flush=True)


def run(base, kind):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    # The fixed-date commits should not age out while testing unrelated GC settings.
    seed.git('config gc.reflogExpire never')
    seed.git('config gc.reflogExpireUnreachable never')
    for i, tool in enumerate((GIT, FORI)):
        admission(Repo(base / f'admit-{i}', tool, {}, table, seed=seed), tool)
        automatic(fixture(base / f'auto-{i}', kind, tool, {}), tool)
    # Include a real cruft candidate so the minimum-size warning is observable.
    seed.git('hash-object -w --stdin', b'not yet referenced')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    for label, args in (
        ('signed', ['-c', 'gc.aggressiveDepth=-2147483648', '-c', 'gc.aggressiveWindow=2147483647', *GC]),
        ('scaled', ['-c', 'gc.aggressiveDepth=0x32', '-c', 'gc.aggressiveWindow=010', *GC]),
        ('notbare', ['-c', 'gc.packRefs=notbare', *GC]),
        ('maximum', ['-c', 'gc.maxCruftSize=' + MAX, '-c', 'gc.bigPackThreshold=' + MAX, *GC]),
        ('separate', [*GC, '--max-cruft-size', '0x100000']),
        ('override', ['-c', 'gc.maxCruftSize=1m', *GC, '--max-cruft-size=' + MAX]),
        ('last', ['-c', 'gc.autoDetach=bad', '-c', 'gc.autoDetach=false', *GC]),
        ('repack', ['repack', '-ad', '--cruft', '--max-cruft-size=' + MAX]),
        ('minimum-gc', [*GC, '--max-cruft-size=1']),
        ('minimum-repack', ['repack', '-ad', '--cruft', '--max-cruft-size=1']),
        ('zero', ['repack', '-ad', '--cruft', '--max-cruft-size=0', '--max-pack-size=0']),
    ):
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{label}-{i}', tool, {}, table, seed=seed)
            p = r.run(args, exe=tool)
            warning = label.startswith('minimum-')
            check(not p.returncode and not p.stdout and bool(p.stderr) == warning, (label, tool.name, p.returncode))
            if warning:
                check(b'warning:' in p.stderr and b'1 MiB' in p.stderr, 'missing pack size warning')
            check(list(r.packs.glob('*.idx')) and not list(r.dot.rglob('*.lock')), ('missing pack or lock', label))
            verify(r, names, initial)
            r.git('fsck --strict --full')
        print('PASS GC valid setting', label, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), parser.parse_args().kind)
