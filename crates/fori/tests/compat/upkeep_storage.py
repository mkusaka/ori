"""Check Git's actual use of storage layouts with non-unique encodings."""
import argparse
import hashlib
import os
from pathlib import Path
from tempfile import TemporaryDirectory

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
    cases = ['pack', 'multi', 'combined', 'geometry', 'index', 'expire', 'cruft']
    parser.add_argument('--case', choices=cases, action='append')
    parser.add_argument('--kind', choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'], required=True)
    args = parser.parse_args()
    for case in args.case or cases:
        with TemporaryDirectory() as temp:
            repo = Repo(Path(temp), args.upstream.resolve(), args.kind)
            if case == 'cruft':
                check_cruft(repo, args.fori.resolve())
            else:
                check = check_bitmap if case in ('pack', 'multi', 'combined') else check_packs
                check(repo, args.fori.resolve(), case)
            print(args.kind, case, 'ok', flush=True)


if __name__ == '__main__':
    main()
