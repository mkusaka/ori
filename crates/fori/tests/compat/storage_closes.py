"""Inject delayed closes and private cleanup errors around object publication."""
import errno
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic


BATCH = '-c core.fsync=loose-object -c core.fsyncMethod=batch '
IMPORT = b'''blob
mark :1
data <<END
example
END
commit refs/heads/imported
committer A <a@b> 1500000000 +0000
data 3
msg
M 100644 :1 file

done
'''


def inventory(r):
    return set(r.git('cat-file --batch-all-objects --batch-check=%(objectname)').splitlines())


def prepare(r, mode):
    if mode == 'import':
        return BATCH + 'fast-import --quiet', IMPORT
    ids = [r.git('hash-object -w --stdin', data) for data in (b'alpha', b'beta')]
    pack = r.run('pack-objects --stdout', b'\n'.join(ids) + b'\n')
    pack.check_returncode()
    for oid in ids:
        (r.dot / 'objects' / oid[:2].decode() / oid[2:].decode()).unlink()
    return BATCH + 'unpack-objects', pack.stdout


def trial(base, trace, seed, tool, mode, site=None):
    r = Repo(base, tool, trace, False, seed)
    cmd, data = prepare(r, mode)
    before = inventory(r)
    result, events = io_errors.run(trace, r.base, r.root, argv(tool, cmd), r.env, data, site, 'storage')
    if site:
        check(result.returncode == 128, (site, result.returncode, result.stderr))
        check(inventory(r) == before, ('published before close', site))
        check(not r.git('for-each-ref refs/heads/imported'), ('advanced ref', site))
        check(not list((r.dot / 'objects').glob('tmp*')), ('left staging directory', site))
        check(not list(r.packs.glob('tmp*')), ('left spool', site))
        r.git('fsck --strict --full')
        result = r.run(cmd, data, tool)
    result.check_returncode()
    added = inventory(r) - before
    check(len(added) == (3 if mode == 'import' else 2), ('unexpected objects', added))
    if mode == 'import':
        check(r.git('cat-file blob imported:file') == b'example', 'missing imported file')
    else:
        check({r.git('cat-file blob ' + oid.decode()) for oid in added} == {b'alpha', b'beta'}, 'missing blob')
    r.git('fsck --strict --full')
    return added, events


def retirement(base, trace, seed, tool, mode, site=None):
    r = Repo(base, tool, trace, False, seed)
    data = b'published loose object\n'
    oid = r.git('hash-object --stdin', data)
    root = r.dot / 'objects'
    path = root / oid[:2].decode() / oid[2:].decode()
    expected = inventory(r)
    check(oid not in expected, 'fixture object already exists')
    expected.add(oid)
    donors = {}
    if mode == 'loosen':
        r.git('hash-object -w --stdin', data)
        name = r.git('pack-objects .git/objects/pack/pack', oid + b'\n').decode()
        r.git('prune-packed')
        check(not path.exists(), 'fixture retained loose copy')
        for ext in ('pack', 'idx'):
            donor = r.packs / f'pack-{name}.{ext}'
            donors[donor] = donor.stat().st_ino, donor.read_bytes()
        cmd, stdin, stdout = 'repack -Adn', b'', b''
    else:
        cmd, stdin, stdout = 'hash-object -w --stdin', data, oid + b'\n'
    env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    result, events = io_errors.run(trace, r.base, r.root, argv(tool, cmd), env, stdin, site, 'storage')
    check(inventory(r) == expected, ('wrong public object set', site))
    check(path.stat().st_nlink == 1, ('left private hard link', site))
    receipt = path.stat().st_ino, path.read_bytes()
    for reader in (GIT, tool):
        read = r.run('cat-file blob ' + oid.decode(), exe=reader)
        check(not read.returncode and read.stdout == data, ('unreadable publication', reader, site))
    if site:
        check(result.returncode == 128 and not result.stdout, (site, result))
        check(f'os error {site[-1]}'.encode() in result.stderr, ('lost first error', result))
        dirs = list(root.glob('tmp_objdir-*'))
        if site[0] == 'rmdir':
            directory, = dirs
            check(directory.stat().st_mode & 0o777 == 0o700 and not list(directory.iterdir()), directory)
        else:
            check(not dirs, ('private cleanup retry failed', dirs))
        saved = {d: d.stat().st_ino for d in dirs}
        for donor, original in donors.items():
            check((donor.stat().st_ino, donor.read_bytes()) == original, ('retired source on error', donor))
        r.git('fsck --strict --full')
        result = r.run(cmd, stdin, tool)
        check(saved == {d: d.stat().st_ino for d in root.glob('tmp_objdir-*')}, 'retry scavenged old directory')
        check(receipt == (path.stat().st_ino, path.read_bytes()), 'retry replaced published object')
    check(not result.returncode and result.stdout == stdout, result)
    check(not any(donor.exists() for donor in donors), 'did not retire source after success')
    check(inventory(r) == expected, 'wrong final object set')
    r.git('fsck --strict --full')
    return events


def check_retirement(root, trace, seed, mode):
    retirement(root / (mode + '-git'), trace, seed, GIT, mode)
    print('PASS', mode, 'loose object Git publication')
    if FORI == GIT:
        return
    events = retirement(root / mode, trace, seed, FORI, mode)
    targets = [e for e in events if e[0] in ('unlink', 'rmdir') and e[2].startswith('.git/objects/tmp_objdir')]
    check([(op, path) for op, _, path in targets] == [
        ('unlink', '.git/objects/tmp_objdir/tmp'), ('rmdir', '.git/objects/tmp_objdir')], events)
    for target in targets:
        for error in (errno.ENOSPC, errno.EIO):
            retirement(root / f'{mode}-{target[0]}-{error}', trace, seed, FORI, mode, (*target, error))
            print('PASS', mode, *target, errno.errorcode[error], '128, publication intact, retry 0')


def pack_trial(base, trace, seed, tool, adopt, site=None):
    r = Repo(base, tool, trace, False, seed)
    data = b'pack retirement\n'
    oid = r.git('hash-object -w --stdin', data)
    pack = r.run('pack-objects --stdout', oid + b'\n')
    pack.check_returncode()
    (r.dot / 'objects' / oid[:2].decode() / oid[2:].decode()).unlink()
    digest = pack.stdout[-len(oid) // 2:].hex()
    stem = r.packs / ('pack-' + digest)
    cmd = 'index-pack --stdin --rev-index --keep=protect --promisor=origin'
    if adopt:
        r.git('index-pack --stdin --rev-index --keep=peer --promisor=prior', pack.stdout)

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}

    before = image()
    env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    result, events = io_errors.run(trace, r.base, r.root, argv(tool, cmd), env, pack.stdout, site, 'storage')
    order = ['.pack', '.keep', '.rev', '.idx']
    if not adopt:
        order.insert(2, '.promisor')
    if site:
        check(result.returncode == 128 and not result.stdout, (site, result))
        check(f'os error {site[-1]}'.encode() in result.stderr, ('lost cleanup error', result))
        records = list(io_errors.records(r.base / 'io.log', r.root))
        unlinks = [path for op, path in records if op == 'unlink']
        failed = site[1] - 1
        check(unlinks[failed] == unlinks[failed + 1] and unlinks.count(unlinks[failed]) == 2, records)
        # Fault traces include only the requested operation. The clean trace
        # below binds each ordinal to the immediately preceding public link.
        public_unlinks = [p for p in unlinks if not Path(p).name.startswith('tmp_fori_')]
        removed = [] if adopt or failed == 0 else [str(stem.with_suffix('.keep').relative_to(r.root))]
        check(public_unlinks == removed, ('unexpected public cleanup', public_unlinks, removed))
        published = image()
        if adopt:
            check(published == before, ('changed peer pack', site))
        else:
            # Our unacknowledged keep guard is released on error, not the immutable files.
            expected = {stem.with_suffix(ext) for ext in order[:failed + 1] if ext != '.keep'}
            check(published.keys() == expected, (site, published.keys(), expected))
        check(all(p.stat().st_nlink == 1 for p in published), ('left draft link', site))
        check(stem.with_suffix('.pack').read_bytes() == pack.stdout, 'changed pack')
        r.git('fsck --strict --full')
        result = r.run(cmd, pack.stdout, tool)
        after = image()
        check(all(after.get(p) == prior for p, prior in published.items()), ('retry replaced receipt', site))
    label = 'pack' if adopt else 'keep'
    check(not result.returncode and result.stdout == f'{label}\t{digest}\n'.encode(), result)
    check(set(r.packs.iterdir()) == {stem.with_suffix(ext) for ext in ('.pack', '.keep', '.promisor', '.rev', '.idx')},
          ('unexpected pack files', list(r.packs.iterdir())))
    check(stem.with_suffix('.keep').read_bytes() == (b'peer\n' if adopt else b'protect\n'), 'wrong keep')
    check(stem.with_suffix('.promisor').read_bytes() == (b'prior\n' if adopt else b'origin\n'), 'wrong promise')
    for reader in (GIT, tool):
        blob = r.run('cat-file blob ' + oid.decode(), exe=reader)
        check(not blob.returncode and blob.stdout == data, ('unreadable pack', reader, site))
    r.git(['verify-pack', stem.with_suffix('.idx')])
    r.git('fsck --strict --full')
    return order, events


def check_pack(root, trace, seed, mode):
    adopt = mode == 'adopt'
    pack_trial(root / (mode + '-git'), trace, seed, GIT, adopt)
    print('PASS', mode, 'Git pack publication')
    if FORI == GIT:
        return
    order, events = pack_trial(root / mode, trace, seed, FORI, adopt)
    edges = [(op, n, path) for op, n, path in events if op in ('link', 'unlink')]
    check([(op, Path(path).suffix if op == 'link' else path) for op, _, path in edges] ==
          [row for ext in order for row in [('link', ext), ('unlink', '.git/objects/pack/tmp')]], edges)
    for ext, target in zip(order, edges[1::2]):
        for error in (errno.ENOSPC, errno.EIO, errno.EACCES):
            pack_trial(root / f'{mode}-{ext}-{error}', trace, seed, FORI, adopt, (*target, error))
            print('PASS', mode, ext, *target, errno.errorcode[error], '128, receipts intact, retry 0')


def spool_trial(base, trace, seed, tool, mode, site=None):
    r = Repo(base, tool, trace, False, seed)
    named = mode == 'named'
    cmd = 'pack-objects --all .git/objects/pack/named' if named else 'maintenance run --no-detach --task=loose-objects'
    before = inventory(r)
    env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    result, events = io_errors.run(trace, r.base, r.root, argv(tool, cmd), env, b'', site, 'storage')
    if site:
        check(result.returncode == 128 and not result.stdout, (site, result))
        check(f'os error {site[-1]}'.encode() in result.stderr, ('lost spool error', result))
        check(not list(r.packs.iterdir()), ('published before spool release', site))
        check(not list((r.dot / 'objects').glob('tmp*')), ('left spool', site))
        check(not (r.dot / 'objects/maintenance.lock').exists(), ('left lock', site))
        check(inventory(r) == before, ('lost loose objects', site))
        result = r.run(cmd, exe=tool)
    result.check_returncode()
    idx, = r.packs.glob('*.idx')
    prefix = 'named-' if named else 'loose-'
    check(idx.stem.startswith(prefix), idx)
    check(result.stdout == ((idx.stem[len(prefix):] + '\n').encode() if named else b''), result)
    check(set(r.packs.iterdir()) == {idx.with_suffix(ext) for ext in ('.idx', '.pack', '.rev')}, idx)
    r.git(['verify-pack', idx])
    check(inventory(r) == before, 'wrong final object set')
    r.git('fsck --strict --full')
    return events


def check_spool(root, trace, seed, mode):
    spool_trial(root / (mode + '-git'), trace, seed, GIT, mode)
    print('PASS', mode, 'Git pack output')
    if FORI == GIT:
        return
    base = root / mode
    events = spool_trial(base, trace, seed, FORI, mode)
    records = list(io_errors.records(base / 'io.log', base / 'repo'))
    # The first private pack writer is the producer, not the receiver's copy.
    path = '.git/objects/tmp' if mode == 'named' else '.git/objects/pack/tmp'
    close = next(i for i, (op, _, p) in enumerate(events) if op == 'close' and p == path)
    unlink = records.index(('unlink', records[close][1]))
    link = next(i for i, (op, _, _) in enumerate(events) if op == 'link')
    check(close < unlink < link and events[unlink][2] == path, ('late spool cleanup', events))
    for target in (events[close], events[unlink]):
        for error in (errno.ENOSPC, errno.EIO):
            spool_trial(root / f'{mode}-{target[0]}-{error}', trace, seed, FORI, mode, (*target, error))
            print('PASS', mode, *target, errno.errorcode[error], '128, no publication, retry 0')


def closes(events, mode):
    # Select by purpose, not a hard-coded ordinal. The empty pack opened
    # for the next checkpoint closes after ref publication and is not input.
    first_link = next(i for i, e in enumerate(events) if e[0] == 'link')
    private = [e for e in events[:first_link] if e[0] == 'close' and e[2].startswith('.git/objects/')]
    paths = [e[2] for e in private]
    check(paths.count('.git/objects/tmp') == 1, ('missing batch barrier', paths))
    check(paths.count('.git/objects/tmp_objdir/tmp') == (3 if mode == 'import' else 2), paths)
    if mode == 'import':
        check(paths.count('.git/objects/pack/tmp') >= 4, ('missing here-document or pack close', paths))
    return private


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root, io_errors=True)
        seed = Repo(root / 'seed', GIT, {}, False, algorithm='sha1')
        require_dynamic(FORI, trace, root)
        for mode in ('publish', 'adopt'):
            check_pack(root, trace, seed, mode)
        for mode in ('named', 'loose'):
            check_spool(root, trace, seed, mode)
        for mode in ('single', 'loosen'):
            check_retirement(root, trace, seed, mode)
        for mode in ('unpack', 'import'):
            expected, _ = trial(root / (mode + '-git'), trace, seed, GIT, mode)
            actual, events = trial(root / mode, trace, seed, FORI, mode)
            check(actual == expected, ('baseline mismatch', mode))
            print('PASS', mode, 'Git object set', len(expected))
            if FORI == GIT:
                continue
            for target in closes(events, mode):
                for error in (errno.EIO, errno.ENOSPC):
                    directory = root / f'{mode}-{target[1]}-{error}'
                    actual, _ = trial(directory, trace, seed, FORI, mode, (*target, error))
                    check(actual == expected, ('retry mismatch', target))
                    print('PASS', mode, *target, errno.errorcode[error], '128, no publication, retry matches Git')
