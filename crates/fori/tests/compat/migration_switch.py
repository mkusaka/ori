"""Keep both reference images when the newly published format is disputed."""
import errno
import os
from pathlib import Path

from io_errors import physical_tree, sites
from overlap import FORI, GIT, Repo, check
from writers import prepare


def reservation_failure(r, command, original, site, result):
    target = command.split('=')[-1].encode()
    stage, = r.dot.glob('ref_migration.*')
    message = (b'warning: retained migration stage: '+os.fsencode(stage)+b'\n'
               b"fatal: cannot close '"+os.fsencode(r.dot/'config.lock')+b"': "
               +os.strerror(site[3]).encode()+f' (os error {site[3]})\n'.encode())
    check(result.returncode == 128 and not result.stdout and result.stderr == message
          and r.git('rev-parse --show-ref-format') == target, ('wrong post-switch failure', site, result))
    # The config is published but not one old entry may have been discarded.
    current = physical_tree(r.root)
    for path, entry in original.items():
        if path == Path('.git/config'):
            continue
        if target == b'files' and (path == Path('.git/HEAD') or path.is_relative_to('.git/refs')):
            path = stage.relative_to(r.root)/path.relative_to('.git')
        check(current.get(path) == entry, ('lost pre-migration entry', site, path))
    if target == b'reftable':
        check((stage/'HEAD').read_bytes() == b'ref: refs/heads/.invalid\n'
              and (stage/'refs/heads').read_bytes() == b'this repository uses the reftable format\n',
              'lost staged reftable placeholders')
    r.git('fsck --full --strict')
    return current


def reservation_retry(r, command, image, result):
    stage, = r.dot.glob('ref_migration.*')
    target = command.split('=')[-1].encode()
    message = (b'warning: existing migration path: '+os.fsencode(stage)+b'\n'
               b"error: repository already uses '"+target+b"' format\n")
    check(result.returncode == 255 and not result.stdout and result.stderr == message
          and physical_tree(r.root) == image, ('changed store or stage during refused retry', result))


def switched(r, command, table, change):
    from faults import migration_state
    config, lock = r.dot/'config', r.dot/'config.lock'
    old = config.read_bytes()
    initial = migration_state(r)
    prior = physical_tree(r.dot)
    expected = {}
    late = change.startswith('late-')
    contender = change == 'late-writer'
    if change == 'close':
        log, hit = r.base/'events', r.base/'injected'
        log.touch()
        r.trace = dict(r.trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='close',
                       OV_IO_LEAF=str(lock), OV_IO_NTH='2', OV_IO_ERR=str(errno.EIO))

    def intervene():
        stage, = r.dot.glob('ref_migration.*')
        check(config.read_bytes() != old and lock.exists() == late, 'wrong format switch boundary')
        if late:
            check(not lock.read_bytes() and lock.stat().st_nlink == 1, 'not a private config reservation')
        if contender:
            peer = r.run('config demo.peer pending')
            check(peer.returncode == 255 and not peer.stdout
                  and peer.stderr == b'error: could not lock config file .git/config: File exists\n',
                  ('Git entered migration cleanup', peer))
            return
        if change == 'reselect':
            config.write_bytes(old)
        elif change == 'same':
            peer = r.base/'peer'
            peer.write_bytes(config.read_bytes())
            peer.chmod(config.stat().st_mode)
            peer.replace(config)
        elif change in ('busy', 'late-lock'):
            lock.write_bytes(b'peer\n')
        elif change == 'late-config':
            config.write_bytes(config.read_bytes()+b'\n[peer]\n note = kept\n')
        elif change in ('damage', 'late-damage'):
            (r.dot/('packed-refs' if table else 'reftable/tables.list')).write_bytes(b'')
        elif change == 'source':
            path = r.dot/('reftable/tables.list' if table else 'logs/HEAD')
            path.write_bytes(path.read_bytes()+b'peer\n')
        else:
            check(change == 'close', change)
        expected.update(physical_tree(r.dot))
        if late and change != 'late-lock':
            del expected[Path('config.lock')]
        # When targeting reftable, the last exchange installs the refs placeholder.
        if change == 'late-damage' and not table:
            snapshot = expected.copy()
            expected.clear()
            for path, entry in snapshot.items():
                if path.is_relative_to('refs'):
                    path = Path(stage.name)/path
                elif path.is_relative_to(stage.name+'/refs'):
                    path = path.relative_to(stage.name)
                expected[path] = entry

    point = 'after-rename /.git/config'
    if late:
        point = 'after-exclusive /reftable' if table else 'after-exclusive /logs'
    code = 0 if contender else 128
    result = r.overlap(command, point, '--version', pause_candidate=True, receipt=intervene,
                       success=(contender, True), expected_status=code, expected_stdout=b'')
    check(result == (code, 0) and not r.errors, (change, result, r.errors, r.gated_stderr))
    if contender:
        check(not lock.exists() and not list(r.dot.glob('ref_migration.*')) and not r.gated_stderr,
              'failed clean retirement')
        check(r.git('rev-parse --show-ref-format') == command.split('=')[-1].encode(), 'lost format switch')
        r.run('config demo.peer pending').check_returncode()
        check(r.git('config demo.peer') == b'pending', 'Git writer still blocked')
    else:
        stage, = r.dot.glob('ref_migration.*')
        check(b'warning: retained migration stage: '+os.fsencode(stage)+b'\n' in r.gated_stderr,
              ('missing retained stage', change, r.gated_stderr))
        check(physical_tree(r.dot) == expected, ('changed either store or peer', change))
        if change == 'close':
            check(hit.is_dir() and list(sites(log, r.root)) == [('close', n, '.git/config.lock') for n in (1, 2)]
                  and b'close' in r.gated_stderr and os.strerror(errno.EIO).encode() in r.gated_stderr,
                  ('missed reservation close', r.gated_stderr))
        if change in ('damage', 'source', 'late-damage'):
            # The peer deliberately invalidated one image. Never repair it to get a clean fsck.
            prefix = Path('reftable' if table else 'logs')
            if change != 'source':
                base = stage if late else r.dot
                check(physical_tree(base/prefix) == {p.relative_to(prefix): row for p, row in prior.items()
                                                    if prefix in p.parents}, 'lost old store')
            return
    check(migration_state(r) == initial, ('changed refs or logs', change))
    r.git('fsck --full --strict')


def check_switch(base, trace):
    if FORI == GIT:
        return  # Clean Git migrations and previews are checked by check_migration_drafts.
    for table, algo in ((False, 'sha1'), (True, 'sha256')):
        root = base/algo
        seed = Repo(root/'seed', GIT, {}, table, algorithm=algo)
        command, _ = prepare(seed, 'refs-migrate')
        for change in ('reselect', 'same', 'busy', 'damage', 'source', 'close',
                       'late-config', 'late-lock', 'late-damage', 'late-writer'):
            switched(Repo(root/change, FORI, trace, table, seed=seed), command, table, change)
        print('PASS migration switch', algo, 'retained 9 writer 1', flush=True)
