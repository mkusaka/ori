"""Check Git's actual use of storage layouts with non-unique encodings."""
import argparse
import hashlib
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic, sleep

from run import Repo
from scenarios import seed


def candidate(repo, tool, *args):
    code, out, err = repo.call(tool, args)
    if code:
        raise RuntimeError((args, code, out, err))


def objects(repo):
    return set(repo.setup('cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())


def check_bitmap(repo, tool, case):
    seed(repo)
    repo.setup('branch', 'base')
    if case == 'multi':
        repo.setup('repack', '-adn')
    # Cross a 64-bit word boundary. An empty blob and an annotated tag also
    # exercise object classes not accounted for by commit counts.
    for i in range(70):
        repo.write(f'dir/f{i}', str(i).encode())
    repo.write('empty', b'')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'many files')
    repo.setup('tag', '-am', 'tag', 'release')
    before = objects(repo)
    if case == 'multi':
        repo.setup('repack', '-dn')
        candidate(repo, tool, 'multi-pack-index', 'write', '--bitmap')
    elif case == 'combined':
        candidate(repo, tool, 'repack', '-adbn', '--write-midx')
    else:
        candidate(repo, tool, 'repack', '-adbn')
    if case != 'pack':
        repo.setup('multi-pack-index', 'verify')
    repo.setup('fsck', '--full')
    assert objects(repo) == before
    for rev in ['HEAD', 'base']:
        repo.setup('rev-list', '--test-bitmap', rev)
    for args in [('--all',), ('base..HEAD',), ('HEAD',), ('release',)]:
        def walk(*flags):
            return sorted(repo.setup('rev-list', *flags, '--objects', '--no-object-names', *args).splitlines())
        assert walk() == walk('--use-bitmap-index'), args


def check_strategy(repo, tool):
    seed(repo)
    before = objects(repo)
    root = repo.root / '.git/objects'
    candidate(repo, tool, 'maintenance', 'run', '--auto', '--no-detach')
    assert not list((root / 'pack').glob('*.pack'))
    for args in [(), ('--task=geometric-repack',)]:
        candidate(repo, tool, 'maintenance', 'run', '--no-detach', *args)
        assert (root / 'pack/multi-pack-index').is_file()
        assert (root / 'info/commit-graphs/commit-graph-chain').is_file()
        assert not (root / 'maintenance.lock').exists()
        repo.setup('multi-pack-index', 'verify')
        repo.setup('commit-graph', 'verify')
        repo.setup('fsck', '--full')
        assert objects(repo) == before


def check_loose(repo, tool):
    seed(repo)
    repo.setup('hash-object', '-w', '--stdin', data=b'unreachable')
    before = objects(repo)
    task = ('maintenance', 'run', '--task=loose-objects', '--no-detach')
    directory = repo.root / '.git/objects/pack'
    candidate(repo, tool, *task, '--auto')
    assert not list(directory.glob('*.pack'))
    repo.setup('config', 'maintenance.loose-objects.auto', '1')
    repo.setup('config', 'maintenance.loose-objects.batchSize', '2')
    candidate(repo, tool, *task, '--auto')
    first, = directory.glob('loose-*.idx')
    assert len(repo.setup('show-index', data=first.read_bytes()).splitlines()) == 2
    assert repo.setup('count-objects', '-v').startswith(b'count: 4\n')
    candidate(repo, tool, *task)
    assert len(list(directory.glob('loose-*.pack'))) == 2
    assert repo.setup('count-objects', '-v').startswith(b'count: 2\n')
    candidate(repo, tool, *task)
    assert repo.setup('count-objects', '-v').startswith(b'count: 0\n')
    assert objects(repo) == before
    repo.setup('fsck', '--full')


def check_detach(repo, tool):
    seed(repo)
    gitdir = repo.root / '.git'
    info = gitdir / 'objects/info'
    log = gitdir / 'gc.log'
    locks = [gitdir / 'gc.pid', gitdir / 'gc.log.lock', gitdir / 'objects/maintenance.lock']

    def wait_for(path):
        end = monotonic() + 60
        while monotonic() < end:
            if path.exists() and not any(p.exists() for p in locks):
                return
            sleep(.05)
        raise AssertionError((path, [p for p in locks if p.exists()]))

    before = objects(repo)
    candidate(repo, tool, 'maintenance', 'run', '--task=commit-graph', '--detach')
    wait_for(info / 'commit-graphs/commit-graph-chain')
    repo.setup('commit-graph', 'verify')
    candidate(repo, tool, 'gc', '--detach')
    wait_for(info / 'commit-graph')
    assert not log.exists()
    repo.setup('commit-graph', 'verify')
    repo.setup('fsck', '--full')
    assert objects(repo) == before
    # Hold a graph lock to make the detached phase report an error. The
    # diagnostic must survive, not leak down the caller's stderr pipe.
    busy = info / 'commit-graph.lock'
    busy.write_bytes(b'ours')
    repo.setup('commit', '--allow-empty', '-qm', 'graph changed')
    candidate(repo, tool, 'gc', '--detach')
    wait_for(log)
    assert log.stat().st_size and busy.read_bytes() == b'ours'
    busy.unlink()
    candidate(repo, tool, 'gc', '--no-detach')
    assert not log.exists()
    repo.setup('fsck', '--full')


def check_cruft(repo, tool):
    seed(repo)
    ages = {}
    for age in [1000000000, 1500000030, 1600000000]:
        oid = repo.setup('hash-object', '-w', '--stdin', data=b'single unreachable blob' + str(age).encode()).strip().decode()
        os.utime(repo.root / '.git/objects' / oid[:2] / oid[2:], (age, age))
        ages[oid] = age
    before = objects(repo)
    for _ in range(2):
        candidate(repo, tool, 'repack', '--cruft', '-dn')
        repo.setup('fsck', '--full')
        assert objects(repo) == before
        sidecar, = (repo.root / '.git/objects/pack').glob('*.mtimes')
        checksum = bytes.fromhex(sidecar.stem.removeprefix('pack-'))
        assert sidecar.with_suffix('.pack').read_bytes().endswith(checksum)
        payload = b'MTME' + (1).to_bytes(4, 'big') + (1 if repo.algo == 'sha1' else 2).to_bytes(4, 'big')
        payload += b''.join(ages[oid].to_bytes(4, 'big') for oid in sorted(ages)) + checksum
        assert sidecar.read_bytes() == payload + hashlib.new(repo.algo, payload).digest()

    # A new, unreachable tree still needs one old, packed blob. The two
    # other old blobs have no users and must expire on the next collection.
    child, *expired = sorted(ages)
    tree = repo.setup('mktree', data=f'100644 blob {child}\tchild\n'.encode()).strip()
    candidate(repo, tool, 'gc', '--no-detach', '--cruft')
    repo.setup('fsck', '--full')
    assert objects(repo) == (before | {tree}) - {oid.encode() for oid in expired}
    candidate(repo, tool, 'gc', '--no-detach', '--prune=now')
    repo.setup('fsck', '--full')
    assert objects(repo) == before - {oid.encode() for oid in ages}


def check_packs(repo, tool, case):
    seed(repo)
    repo.setup('repack', '-adn')
    repo.write('a', b'second\n')
    repo.setup('commit', '-qam', 'second')
    repo.setup('repack', '-dn')
    packdir = repo.root / '.git/objects/pack'
    before = objects(repo)
    assert len(list(packdir.glob('*.pack'))) == 2
    if case == 'geometry':
        candidate(repo, tool, 'repack', '--geometric=2', '-dn')
    elif case == 'index':
        candidate(repo, tool, 'repack', '-adn', '--write-midx')
        repo.setup('multi-pack-index', 'verify')
    else:
        repo.setup('multi-pack-index', 'write')
        candidate(repo, tool, 'multi-pack-index', 'repack')
        repo.setup('multi-pack-index', 'verify')
        assert objects(repo) == before
        candidate(repo, tool, 'multi-pack-index', 'expire')
        repo.setup('multi-pack-index', 'verify')
    assert len(list(packdir.glob('*.pack'))) == 1
    assert not list(packdir.glob('*.keep'))
    repo.setup('fsck', '--full')
    assert objects(repo) == before


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    cases = ['pack', 'multi', 'combined', 'geometry', 'index', 'expire', 'cruft', 'detach', 'loose', 'strategy']
    parser.add_argument('--case', choices=cases, action='append')
    parser.add_argument('--kind', choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'], required=True)
    args = parser.parse_args()
    for case in args.case or cases:
        with TemporaryDirectory() as temp:
            repo = Repo(Path(temp), args.upstream.resolve(), args.kind)
            if case == 'strategy':
                check_strategy(repo, args.fori.resolve())
            elif case == 'loose':
                check_loose(repo, args.fori.resolve())
            elif case == 'detach':
                check_detach(repo, args.fori.resolve())
            elif case == 'cruft':
                check_cruft(repo, args.fori.resolve())
            else:
                check = check_bitmap if case in ('pack', 'multi', 'combined') else check_packs
                check(repo, args.fori.resolve(), case)
            print(args.kind, case, 'ok', flush=True)


if __name__ == '__main__':
    main()
