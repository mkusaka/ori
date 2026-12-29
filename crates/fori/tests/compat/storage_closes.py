"""Inject delayed close errors before loose object publication (dynamic binaries)."""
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
