"""No caller may write through or clean up a disputed exclusive creation."""
from contextlib import ExitStack
import errno
import os
import stat

import io_errors
from overlap import FORI, GIT, Repo, check
from state import snapshot


# A writable lock, an index, a fixed staging name, an empty reservation and a generated draft.
CASES = {
    'config': ('config demo.value ours', 'config.lock'),
    'index': ('add one', 'index.lock'),
    'packed': ('pack-refs --all', 'packed-refs.new'),
    'grafts': ('replace --convert-graft-file', 'info/grafts.lock'),
    'table': ('update-ref refs/heads/peer HEAD', 'reftable/tmp_fori_*'),
}


def fixture(base, trace, exe, case):
    table = case == 'table'
    r = Repo(base, exe, trace, table, algorithm='sha256' if table else 'sha1')
    if case == 'index':
        (r.root/'one').write_bytes(b'changed\n')
        r.git('hash-object -w one')
    if case == 'grafts':
        r.git('config advice.graftFileDeprecated false')
        (r.dot/'info/grafts').write_bytes(b'# empty\n')
    return r


def image(r, case):
    raw = snapshot(GIT, r.base, r.env, 'sha256' if case == 'table' else 'sha1', raw=True)
    # Creating and removing a draft changes parent timestamps, not directory identity.
    for key, mode in raw.items():
        if isinstance(mode, int) and stat.S_ISDIR(mode):
            raw[key, 'identity'] = raw[key, 'identity'][0]
    return raw


def completed(r, case):
    command, pattern = CASES[case]
    r.run(command, exe=r.exe).check_returncode()
    check(not list(r.dot.glob(pattern)), ('leftover draft', case))
    if case == 'config':
        check(r.git('config demo.value') == b'ours', case)
    elif case == 'index':
        check(r.run('cat-file blob :one').stdout == b'changed\n', case)
    elif case == 'packed':
        check(not (r.dot/'refs/heads/main').exists() and (r.dot/'packed-refs').is_file(), case)
    elif case == 'grafts':
        check(not (r.dot/'info/grafts').exists() and not r.git('for-each-ref refs/replace'), case)
    elif case == 'table':
        check(r.oid('refs/heads/peer') == r.b, case)
    check(r.oid() == r.b, 'moved HEAD')
    result = r.verify()
    check(not r.errors, r.errors)
    return result


def disputed(base, trace, case, linked, error, expected):
    r = fixture(base/'case', trace, FORI, case)
    command, pattern = CASES[case]
    gate = 'after-create ' + ('_0' if case == 'table' else pattern.split('/')[-1])
    initial = image(r, case)
    if error:
        log, hit = base/'io.log', base/'injected'
        log.touch(exist_ok=False)
        r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='close',
                       OV_IO_LEAF=str(r.dot/pattern), OV_IO_NTH='1', OV_IO_ERR=str(error))
    alias, witness = base/'peer', base/'draft-name'
    if linked and error:
        r.trace.update(OV_IO_DRAFT_ALIAS=str(alias), OV_IO_DRAFT_NAME=str(witness))
    with ExitStack() as stack:
        def change():
            nonlocal path, held, stamp
            path, = r.dot.glob(pattern)
            check(not path.read_bytes() and path.stat().st_nlink == 1, ('not a fresh draft', case))
            if linked:
                os.link(path, alias)
            else:
                path.write_bytes(b'peer\n')
            held = stack.enter_context(path.open('rb'))
            stamp = os.fstat(held.fileno())
            if linked and error:
                witness.symlink_to(path)
                # Look up the peer last: F_GETPATH can now name it instead of the draft.
                check(os.path.samestat(stamp, alias.stat()), 'wrong disputed alias')

        path = held = stamp = None
        # Config distinguishes a failed write to an acquired lock from a fatal refusal.
        code = 4 if case == 'config' and error else 128
        status = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=change,
                           gate_dir=base, success=(False, True), expected_status=code)
        check(status == (code, 0) and not r.errors, (case, linked, error, status, r.errors, r.gated_stderr))
        current = path.lstat()
        check(os.path.samestat(stamp, current) and stamp.st_nlink == current.st_nlink
              and stamp.st_mode == current.st_mode and stamp.st_ctime_ns == current.st_ctime_ns
              and held.read() == (b'' if linked else b'peer\n'), ('changed disputed draft', case))
        if linked:
            check(os.path.samestat(stamp, alias.lstat()), 'changed peer alias')
        if error:
            name = '.git/reftable/tmp' if case == 'table' else '.git/'+pattern
            check(hit.is_dir() and not hit.is_symlink() and list(io_errors.sites(log, r.root)) == [('close', 1, name)]
                  and b'close disputed draft' in r.gated_stderr and os.strerror(error).encode() in r.gated_stderr,
                  ('missed disputed close', case, r.gated_stderr))
        else:
            check(b'new draft changed' in r.gated_stderr, ('wrong refusal', case, r.gated_stderr))
    # Only the peer releases the disputed name. No other file may have changed.
    path.unlink()
    check(image(r, case) == initial, ('changed repository before retry', case))
    check(completed(r, case) == expected, ('different retry', case))


def reject_alias(base, trace, symlink):
    r = fixture(base/'case', trace, FORI, 'config')
    path, alias, witness = r.dot/'config.lock', base/'peer', base/'draft-name'
    log, hit = base/'io.log', base/'injected'
    log.touch(exist_ok=False)
    r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='close', OV_IO_LEAF=str(path),
                   OV_IO_NTH='1', OV_IO_ERR=str(errno.ENOSPC), OV_IO_DRAFT_ALIAS=str(alias),
                   OV_IO_DRAFT_NAME=str(witness))

    def change():
        witness.symlink_to(path)
        os.link(path, base/'other')
        if symlink:
            alias.symlink_to(path)
        else:
            alias.touch(exist_ok=False)
            os.link(alias, base/'second')
        check(path.stat().st_nlink == 2, 'missing disputed link')

    status = r.overlap(CASES['config'][0], 'after-create config.lock', 'rev-parse HEAD', pause_candidate=True,
                       receipt=change, gate_dir=base, success=(False, True), expected_status=125)
    check(status == (125, 0) and not r.errors and not os.path.lexists(hit) and not log.read_bytes(),
          ('accepted false draft alias', symlink, status, r.errors))


def check_drafts(base, trace):
    for case in CASES:
        root = base/case
        expected = completed(fixture(root/'clean', trace, GIT, case), case)
        if FORI == GIT:
            continue
        for label, linked, error in [('edit', False, None), ('link', True, None),
                                     ('eio', False, errno.EIO), ('full', True, errno.ENOSPC)]:
            disputed(root/label, trace, case, linked, error, expected)
    if FORI == GIT:
        print('PASS draft creation Git only', len(CASES))
    else:
        reject_alias(base/'wrong-inode', trace, False)
        reject_alias(base/'symlink', trace, True)
        print('PASS draft creation edit', len(CASES), 'link', len(CASES), 'close', 2*len(CASES))
