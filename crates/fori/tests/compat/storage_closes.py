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


def check_release_error(r, result, site):
    check(result.returncode == 128 and not result.stdout, (site, result))
    check(f'os error {site[-1]}'.encode() in result.stderr, ('lost release error', site, result))
    if site[0] == 'unlink':
        records = list(io_errors.records(r.base / 'io.log', r.root))
        failed = records[site[1] - 1]
        check(failed[0] == 'unlink' and Path(failed[1]).name.startswith('tmp_fori_'), failed)
        check(records[site[1]] == failed and records.count(failed) == 2, records)


def trial(base, trace, seed, tool, mode, site=None, published=None):
    r = Repo(base, tool, trace, False, seed)
    cmd, data = prepare(r, mode)
    before = inventory(r)
    env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    result, events = io_errors.run(trace, r.base, r.root, argv(tool, cmd), env, data, site, 'storage')
    if site:
        check_release_error(r, result, site)
        if published is None:
            check(inventory(r) == before, ('published before close', site))
            check(not r.git('for-each-ref refs/heads/imported'), ('advanced ref', site))
        else:
            check(inventory(r) == before | published, ('lost checkpoint objects', site))
            receipt = r.git('rev-parse refs/heads/imported')
            check(receipt in published and r.git('cat-file blob imported:file') == b'example', site)
        check(not list((r.dot / 'objects').glob('tmp*')), ('left staging directory', site))
        check(not list(r.packs.glob('tmp*')), ('left spool', site))
        r.git('fsck --strict --full')
        result = r.run(cmd, data, tool)
        if published is not None:
            check(r.git('rev-parse refs/heads/imported') == receipt, ('changed checkpoint', site))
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


def tag_return_trial(base, trace, seed, tool, site=None):
    r = Repo(base, tool, trace, False, seed)
    blob = r.git('hash-object -w --stdin', b'tagged')
    r.git('tag -a inner -m inner ' + blob.decode())
    inner = r.git('rev-parse inner')
    r.git('tag -a outer -m outer inner')
    outer = r.git('rev-parse outer')
    pack = r.run('pack-objects --stdout', outer + b'\n' + blob + b'\n')
    pack.check_returncode()
    digest = pack.stdout[-len(blob)//2:].hex()
    main = r.packs / f'pack-{digest}.idx'
    cmd = 'index-pack --stdin --rev-index --promisor=tag'
    env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    result, events = io_errors.run(trace, base, r.root, argv(tool, cmd), env, pack.stdout, site, 'storage')
    if site:
        check_release_error(r, result, site)
        # The index link succeeded. On retry the protected tag is now a
        # marked root, so its previously published pack must stand on its own.
        before = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
        check(main.exists() == (site[1] == 9), ('wrong publication stage', site))
        check(not list(r.packs.glob('*.keep')) and not list(r.packs.glob('tmp*')), before.keys())
        check(all(p.stat().st_nlink == 1 for p in before), ('unreleased draft', site))
        r.git('fsck --strict --full')
        result = r.run(cmd, pack.stdout, tool)
        check(all((p.stat().st_ino, p.read_bytes()) == image for p, image in before.items()), 'lost tag receipt')
    check(not result.returncode and result.stdout == f'pack\t{digest}\n'.encode(), result)
    dependency, = set(r.packs.glob('*.idx')) - {main}
    check(main.with_suffix('.pack').read_bytes() == pack.stdout, 'changed incoming pack')
    for path, ids, marker in ((main, {outer, blob}, b'tag\n'), (dependency, {inner, blob}, b'')):
        check(path.with_suffix('.promisor').read_bytes() == marker, 'changed promise')
        rows = r.git('show-index', path.read_bytes()).splitlines()
        check(len(rows) == len(ids) and {row.split()[1] for row in rows} == ids, 'wrong tag membership')
        r.git(['verify-pack', path])
    check(not list(r.packs.glob('*.keep')), 'left temporary tag guard')
    r.git('fsck --strict --full')
    return events


def check_tag_return(root, trace, seed):
    tag_return_trial(root / 'tag-git', trace, seed, GIT)
    print('PASS tag-return Git pack membership')
    if FORI == GIT:
        return
    events = tag_return_trial(root / 'tag', trace, seed, FORI)
    edges = [event for event in events if event[0] in ('link', 'unlink')]
    targets = [second for first, second in zip(edges, edges[1:])
               if first[0] == 'link' and first[2].endswith('.idx') and second[0] == 'unlink']
    check(targets == [('unlink', n, '.git/objects/pack/tmp') for n in (5, 9)], edges)
    for target in targets:
        for error in (errno.EIO, errno.ENOSPC, errno.EACCES):
            tag_return_trial(root / f'tag-{target[1]}-{error}', trace, seed, FORI, (*target, error))
            print('PASS tag-return', *target, errno.errorcode[error], '128, receipts intact, retry 0')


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


def split_trial(base, trace, seed, tool, mode, site=None):
    r = Repo(base, tool, trace, False, seed)
    r.git('repack -adn')
    # Tiny loose encodings fit the initial estimate. Stored deflate blocks
    # plus the pack header and trailer must exceed the minimum split limit.
    blobs = {r.git('hash-object -w --stdin', bytes([n]) * (1 << 19)) for n in (65, 66)}
    output = r.packs
    data = b''
    if mode == 'split-named':
        cmd = 'pack-objects --window=0 --compression=0 --max-pack-size=1m .git/objects/pack/part'
        data = b'\n'.join(sorted(blobs)) + b'\n'
    else:
        cmd = '-c pack.compression=0 repack --window=0 -dn '
        if mode == 'split-cruft':
            cmd += '--cruft --max-cruft-size=1m'
        else:
            for n, oid in enumerate(sorted(blobs)):
                r.git(f'update-index --add --cacheinfo 100644,{oid.decode()},blob-{n}')
            r.git('commit -qm filtered')
            r.git('read-tree --empty')
            r.git('repack -adn')
            output = r.dot / 'other/pack'
            output.mkdir(parents=True)
            cmd += '-aF --filter=blob:limit=5k --filter-to=.git/other/pack/pack --max-pack-size=1m'
    before = inventory(r)
    head = r.oid()
    donor = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
    env = dict(r.env, OV_IO_CREATE='1', OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    result, events = io_errors.run(trace, r.base, r.root, argv(tool, cmd), env, data, site, 'storage')
    if site:
        check_release_error(r, result, site)
        check(not list((r.dot / 'objects').rglob('tmp*')), ('left split input', site))
        check(not list(r.packs.glob('*.keep')), ('left split pin', site))
        check(not list(output.glob('*.mtimes')), ('published split cruft', site))
        check(set(output.iterdir()) == (set(donor) if output == r.packs else set()), ('split output', site))
        for path, stamp in donor.items():
            check((path.stat().st_ino, path.read_bytes()) == stamp, ('retired donor', site, path))
        check(r.oid() == head and inventory(r) == before, ('lost input', mode, site))
        r.git('fsck --strict --full')
        result = r.run(cmd, data, tool)
    result.check_returncode()
    indexes = sorted(p for p in output.glob('*.idx') if p not in donor)
    check(len(indexes) == 2, (mode, indexes))
    if mode == 'split-named':
        check(sorted(result.stdout.decode().splitlines()) == [p.stem.removeprefix('part-') for p in indexes], result)
    else:
        check(not result.stdout, result)
    seen = []
    for idx in indexes:
        r.git(['verify-pack', idx])
        check(idx.with_suffix('.pack').stat().st_size <= 1 << 20, idx)
        check(idx.with_suffix('.mtimes').exists() == (mode == 'split-cruft'), idx)
        rows = r.git('show-index', idx.read_bytes()).splitlines()
        check(len(rows) == 1, rows)
        seen.append(rows[0].split()[1])
    check(sorted(seen) == sorted(blobs), (seen, blobs))
    if output != r.packs:
        r.env = dict(r.env, GIT_ALTERNATE_OBJECT_DIRECTORIES=str(output.parent))
    check(r.oid() == head and inventory(r) == before, ('wrong final inventory', mode))
    r.git('fsck --strict --full')
    return events


def check_split(root, trace, seed, mode):
    split_trial(root / (mode + '-git'), trace, seed, GIT, mode)
    print('PASS', mode, 'Git split output')
    if FORI == GIT:
        return
    base = root / mode
    events = split_trial(base, trace, seed, FORI, mode)
    records = list(io_errors.records(base / 'io.log', base / 'repo'))
    # Only the discarded attempt is created, closed and removed in isolation.
    # The following draft is a fresh producer, not the first draft's receiver.
    edges = [i for i, (op, _) in enumerate(records) if op in ('create', 'link', 'close', 'unlink')]
    matches = []
    for a, b, c in zip(edges, edges[1:], edges[2:]):
        op, name = records[a]
        if op == 'create' and records[b] == ('close', name) and records[c] == ('unlink', name):
            matches.append((b, c))
    check(len(matches) == 1, (mode, matches, records))
    close, unlink = matches[0]
    path = '.git/objects/tmp' if mode == 'split-named' else '.git/objects/pack/tmp'
    check(events[close][2] == events[unlink][2] == path, (mode, events))
    for target in (events[close], events[unlink]):
        for error in (errno.EIO, errno.ENOSPC):
            directory = root / f'{mode}-{target[0]}-{error}'
            split_trial(directory, trace, seed, FORI, mode, (*target, error))
            print('PASS', mode, *target, errno.errorcode[error], '128, donor intact, retry split')


def check_input_release(root, trace, seed, mode, expected, events):
    first_link = next(i for i, e in enumerate(events) if e[0] == 'link')
    targets = [(i, e) for i, e in enumerate(events) if e[0] == 'unlink' and e[2] == '.git/objects/pack/tmp']
    # The final empty import pack is discarded only after the checkpoint ref is visible.
    check([i > first_link for i, _ in targets] == ([False] * 4 + [True] if mode == 'import' else [False]), events)
    if mode == 'import':
        late_close, = [(i, e) for i, e in enumerate(events) if i > first_link and e[0] == 'close'
                       and e[2] == '.git/objects/pack/tmp']
        targets.append(late_close)
    for i, target in targets:
        late = i > first_link
        for error in (errno.ENOSPC, errno.EIO, errno.EACCES):
            directory = root / f'{mode}-{target[0]}-{target[1]}-{error}'
            actual, _ = trial(directory, trace, seed, FORI, mode, (*target, error), expected if late else None)
            check(actual == expected, ('retry mismatch', target))
            state = 'checkpoint intact' if late else 'no publication'
            print('PASS', mode, *target, errno.errorcode[error], '128,', state, 'retry matches Git')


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
        check_tag_return(root, trace, seed)
        for mode in ('named', 'loose'):
            check_spool(root, trace, seed, mode)
        for mode in ('split-named', 'split-cruft', 'split-filter'):
            check_split(root, trace, seed, mode)
        for mode in ('single', 'loosen'):
            check_retirement(root, trace, seed, mode)
        for mode in ('unpack', 'import'):
            expected, _ = trial(root / (mode + '-git'), trace, seed, GIT, mode)
            actual, events = trial(root / mode, trace, seed, FORI, mode)
            check(actual == expected, ('baseline mismatch', mode))
            print('PASS', mode, 'Git object set', len(expected))
            if FORI == GIT:
                continue
            check_input_release(root, trace, seed, mode, expected, events)
            for target in closes(events, mode):
                for error in (errno.EIO, errno.ENOSPC):
                    directory = root / f'{mode}-{target[1]}-{error}'
                    actual, _ = trial(directory, trace, seed, FORI, mode, (*target, error))
                    check(actual == expected, ('retry mismatch', target))
                    print('PASS', mode, *target, errno.errorcode[error], '128, no publication, retry matches Git')
