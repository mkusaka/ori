"""A lost vacant install must distinguish a clean collision from failed cleanup."""
import errno
import os

from io_errors import physical_tree, sites
from marker_reservations import generation
from overlap import FORI, GIT, Repo, check


MAIL = 'mailsplit -b -oout'
CONFIG = 'config --file custom demo.value ours'


def collision(r, config, change, error=None):
    log, hit = r.base/'events', r.base/'injected'
    log.touch()
    r.trace = dict(r.trace, OV_IO_LOG=str(log), OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    if error:
        r.trace.update(OV_IO_OP='unlink', OV_IO_NTH='1', OV_IO_ERR=str(error), OV_IO_HIT=str(hit))
    if config:
        command, data, status = CONFIG, b'', 4
        target, gate, action = r.root/'custom', 'before-exclusive /custom', b'rename to'
        draft, op, dest = 'custom.lock', 'rename', 'custom'
    else:
        command, data, status = MAIL, b'mail\n', 128
        (r.root/'out').mkdir()
        target, gate, action = r.root/'out/0001', 'link /0001', b'link'
        draft, op, dest = 'out/tmp', 'link', 'out/0001'
    expected = {}
    witness = r.base/'saved'
    observed = []

    def arrive():
        if config:
            path = r.root/'custom.lock'
        else:
            path, = target.parent.glob('tmp_fori_*')
        check(not target.exists() and path.read_bytes() == (b'[demo]\n\tvalue = ours\n' if config else data),
              ('wrong publication boundary', command))
        # Matching bytes are intentional: the consumer could accept a concurrent winner.
        target.write_bytes(path.read_bytes())
        if change == 'edit':
            path.write_bytes(b'peer edit\n')
        elif change == 'alias':
            os.link(path, witness)
        elif change == 'replace':
            path.rename(witness)
            path.write_bytes(b'peer replacement\n')
        elif change == 'mode':
            path.chmod(path.stat().st_mode ^ 0o100)
        expected.update(physical_tree(r.root))
        if change == 'clean':
            del expected[path.relative_to(r.root)]
        observed.append((path, generation(target), generation(witness) if witness.exists() else None))

    code = r.overlap(command, gate, '--version', pause_candidate=True, stdin=data, receipt=arrive,
                     success=(False, True), expected_status=status, expected_stdout=b'')
    check(code == (status, 0) and not r.errors, (command, change, code, r.errors, r.gated_stderr))
    (path, winner, saved), = observed
    check(physical_tree(r.root) == expected and generation(target) == winner
          and (generation(witness) if witness.exists() else None) == saved, ('lost peer or draft', command, change))
    expected_events = [('write', 1, draft), ('close', 1, draft), (op, 1, dest)]
    unlink = ('unlink', 1, draft)
    if error:
        expected_events = [unlink]  # OV_IO_OP selects only the failed syscall.
    elif change == 'clean':
        expected_events.append(unlink)
    check(hit.is_dir() == bool(error) and list(sites(log, r.root)) == expected_events,
          ('unexpected cleanup attempt', command, change, error, list(sites(log, r.root))))
    exists = f'{os.strerror(errno.EEXIST)} (os error {errno.EEXIST})\n'.encode()
    message = b"cannot "+action+b" '"+os.fsencode(target)+b"': "+exists
    if change != 'clean':
        why = (os.strerror(error).encode()+f' (os error {error})'.encode() if error
               else b'file changed after editing; leaving it in place')
        message = b"cannot unlink '"+os.fsencode(path)+b"': "+why+b'; '+message
    prefix = b'error: ' if config else b'fatal: '
    check(r.gated_stderr == prefix+message, ('lost install or cleanup error', command, change, r.gated_stderr))


def check_collisions(base, trace):
    seed = Repo(base/'seed', GIT, {}, False, algorithm='sha1')
    for exe in dict.fromkeys((GIT, FORI)):
        r = Repo(base/exe.name, exe, trace, False, seed=seed)
        (r.root/'out').mkdir()
        result = r.run(MAIL, b'mail\n', exe=exe)
        check((result.returncode, result.stdout, result.stderr) == (0, b'1\n', b'')
              and (r.root/'out/0001').read_bytes() == b'mail\n', ('clean mailsplit', result))
        r.run(CONFIG, exe=exe).check_returncode()
        check(r.git('config --file custom demo.value') == b'ours', 'clean config')
    if FORI == GIT:
        return
    for config in (False, True):
        for change in ('clean', 'edit', 'alias', 'replace', 'mode'):
            collision(Repo(base/f'{config}-{change}', FORI, trace, False, seed=seed), config, change)
        for error in (errno.EIO, errno.ENOSPC, errno.EACCES):
            collision(Repo(base/f'{config}-{error}', FORI, trace, False, seed=seed), config, 'error', error)
    print('PASS install collisions clean 2 disputed 8 unlink 6', flush=True)
