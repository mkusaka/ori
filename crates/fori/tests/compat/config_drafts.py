"""Keep a disputed config reservation or draft, including during a format switch."""
import errno
import os
from pathlib import Path

from index_preimages import trace_close
from io_errors import physical_tree
from marker_reservations import generation
from overlap import FORI, GIT, Repo, check


EDIT = 'config demo.value ours'
MIGRATE = 'refs migrate --ref-format=reftable'
PEER = b'[peer]\n\towner = true\n'


def disputed(r, command, early, action, error):
    lock = r.dot/'config.lock'
    alias = r.base/'peer'
    hit = r.base/'injected'
    original = physical_tree(r.root)
    trace_close(r)
    if error:
        r.trace = dict(r.trace, OV_IO_HIT=str(hit), OV_IO_OP='close', OV_IO_LEAF=str(lock),
                       OV_IO_NTH='1', OV_IO_ERR=str(error))
    expected = {}

    def dispute():
        data = lock.read_bytes()
        if early:
            check(not data, 'reservation was already written')
        else:
            marker = b'reftable' if command == MIGRATE else b'ours'
            check(marker in data, ('missing completed config draft', command))
        if action == 'link':
            os.link(lock, alias)
            expected[alias] = generation(alias)
        elif action == 'edit':
            lock.write_bytes(PEER)
        elif action == 'mode':
            lock.chmod((lock.stat().st_mode & 0o777) ^ 0o100)
        else:
            lock.rename(alias)
            lock.write_bytes(data)
            expected[alias] = generation(alias)
        expected[lock] = generation(lock)

    gate = 'index-close /config' if early else 'index-close /config.lock'
    status = 4 if command == EDIT and (error or (early and action in ('mode', 'replace'))) else 128
    result = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=dispute,
                       success=(False, True), expected_status=status)
    check(result == (status, 0) and not r.errors and r.gated_stderr,
          (command, action, error, result, r.errors, r.gated_stderr))
    if error:
        check(hit.is_dir() and os.strerror(error).encode() in r.gated_stderr, 'missing config close error')
    check(expected and all(generation(path) == stamp for path, stamp in expected.items()),
          ('disputed config changed', command, early, action, error))
    current = physical_tree(r.root)
    del current[Path('.git/config.lock')]
    check(current == original, ('changed repository during config refusal', command, action))
    # The peer, not the failed writer, releases the reservation.
    lock.unlink()
    r.run(command, exe=r.exe).check_returncode()
    if command == MIGRATE:
        check(r.git('rev-parse --show-ref-format') == b'reftable', 'failed migration retry')
    else:
        check(r.git('config demo.value') == b'ours', 'failed config retry')
    check(not lock.exists() and r.oid() == r.b, 'wrong state after config retry')
    r.git('fsck --full --strict')


def new_file(r, symlink):
    target = r.root/'custom'
    if symlink:
        (r.root/'alias').symlink_to(target.name)
    command = 'config --file '+('alias' if symlink else 'custom')+' demo.value ours'
    expected = []

    def arrive():
        check(not target.exists() and b'ours' in (r.root/'custom.lock').read_bytes(), 'wrong config reservation')
        target.write_bytes(PEER)
        expected.append(generation(target))

    result = r.overlap(command, 'before-exclusive /custom', 'rev-parse HEAD', pause_candidate=True,
                       receipt=arrive, success=(False, True), expected_status=4)
    check(result == (4, 0) and not r.errors and os.strerror(errno.EEXIST).encode() in r.gated_stderr,
          ('late config target', symlink, result, r.errors, r.gated_stderr))
    check(expected == [generation(target)] and not (r.root/'custom.lock').exists(), 'replaced late config')
    if symlink:
        check(os.readlink(r.root/'alias') == target.name, 'replaced config symlink')


def check_config_drafts(base, trace):
    seed = Repo(base/'seed', GIT, {}, False, algorithm='sha1')
    (seed.dot/'config').chmod(0o640)
    for exe in dict.fromkeys((GIT, FORI)):
        for i, command in enumerate((EDIT, MIGRATE, 'config --file custom demo.value ours')):
            r = Repo(base/exe.name/str(i), exe, trace, False, seed=seed)
            r.run(command, exe=exe).check_returncode()
            if command == MIGRATE:
                check(r.git('rev-parse --show-ref-format') == b'reftable', 'wrong migrated format')
            else:
                check(r.git(command.removesuffix(' ours')) == b'ours', 'wrong config value')
            check(r.oid() == seed.b and not list(r.root.rglob('*.lock')), 'unexpected config effects')
            r.git('fsck --full --strict')
    if FORI == GIT:
        return
    count = 0
    for command, early in ((EDIT, True), (EDIT, False), (MIGRATE, False)):
        for action in ('edit', 'link', 'mode', 'replace'):
            for error in ((0, errno.EIO) if not early and action == 'edit' else (0,)):
                r = Repo(base/str(count), FORI, trace, False, seed=seed)
                disputed(r, command, early, action, error)
                count += 1
    for symlink in (False, True):
        new_file(Repo(base/f'new-{symlink}', FORI, trace, False, seed=seed), symlink)
    print('PASS config drafts: disputed', count, 'exclusive 2 clean 6', flush=True)
