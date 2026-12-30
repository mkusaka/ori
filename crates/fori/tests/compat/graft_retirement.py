"""A graft conversion may retire only the input from which it made the refs."""
import errno
import os
import shutil
import stat

import io_errors
from overlap import FORI, GIT, Repo, argv, check


COMMAND = 'replace --convert-graft-file'
SOURCE = '.git/info/grafts'
WARNING = b'warning: replacement refs were published; inspect the graft file before retrying'


def fixture(base, trace, tool, table):
    r = Repo(base, tool, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('config advice.graftFileDeprecated false')
    r.git('commit --allow-empty -qm third')
    replacements = {}
    for oid in (r.b, r.oid()):
        body = r.run('cat-file commit '+oid).stdout
        tree, parent, rest = body.split(b'\n', 2)
        check(parent.startswith(b'parent '), parent)
        replacements[oid] = r.git('hash-object -t commit --stdin', tree+b'\n'+rest).decode()
    source = r.root/SOURCE
    source.write_bytes(b'# roots\n' + '\n'.join(replacements).encode())
    return r, source, replacements


def verify(r, replacements, published):
    # Inspect the actual commits even if the retained input is not readable.
    r.env.update(GIT_GRAFT_FILE=os.devnull, GIT_NO_REPLACE_OBJECTS='1')
    check(r.oid() == list(replacements)[-1], 'conversion moved HEAD')
    actual = r.git('for-each-ref --format=%(refname):%(objectname) refs/replace').splitlines()
    expected = sorted(f'refs/replace/{old}:{new}'.encode() for old, new in replacements.items())
    check(actual == (expected if published else []), ('partial or unexpected graft publication', actual))
    r.git('fsck --full --strict')


def reservation(base, trace, table):
    r, source, replacements = fixture(base, trace, FORI, table)
    source.write_bytes(b'# no edits\n')
    lock = source.with_suffix('.lock')
    lock.write_bytes(b'peer')
    with lock.open('rb') as held:
        refused = r.run(COMMAND, exe=FORI)
        check(refused.returncode == 128 and os.path.samestat(lock.lstat(), os.fstat(held.fileno()))
              and held.read() == b'peer' and source.read_bytes() == b'# no edits\n', 'lost foreign lock or input')
    lock.unlink()
    clean = r.run(COMMAND, exe=FORI)
    check(not clean.returncode and not source.exists() and not lock.exists(), 'empty conversion leaked state')
    verify(r, replacements, False)


def before_lock(base, trace, table):
    r, source, replacements = fixture(base, trace, FORI, table)
    peer = r.base/'peer'
    shutil.copy2(source, peer)

    def swap():
        other = source.with_suffix('.new')
        os.link(peer, other)
        other.replace(source)

    status = r.overlap(COMMAND, 'create info/grafts.lock', 'rev-parse HEAD', pause_candidate=True,
                       receipt=swap, success=(False, True))
    check(status == (128, 0) and not r.errors and source.samefile(peer), (status, r.errors))
    check(not source.with_suffix('.lock').exists(), 'leaked graft lock')
    verify(r, replacements, False)


CHANGES = {
    'same': 'cp -p "$g" peer && ln peer new && mv new "$g"',
    'edit': 'printf "# peer\\n" >"$g"',
    'link': 'mv "$g" peer && ln -s ../../peer "$g"',
    'fifo': 'mv "$g" peer && mkfifo "$g"',
    'directory': 'mv .git/info .git/saved && ln -s saved .git/info',
    'lock': 'touch peer && ln peer new && mv new "$g.lock"',
    'lock-edit': 'printf peer >"$g.lock"',
}


def hook_race(base, trace, table, phase, change):
    r, source, replacements = fixture(base, trace, FORI, table)
    original = source.read_bytes()
    hook = r.dot/'hooks/reference-transaction'
    hook.write_text('#!/bin/sh\nset -e\necho "$1" >>.git/phases\n'
                    f'test "$1" = {phase} || exit 0\ng={SOURCE}\n{CHANGES[change]}\ntouch .git/changed\n')
    hook.chmod(0o755)
    result = r.run(COMMAND, exe=FORI)
    published = phase == 'committed'
    phases = (r.dot/'phases').read_text().splitlines()
    check(result.returncode == 128 and (r.dot/'changed').exists(), (phase, change, result.returncode, result.stderr[:260]))
    check(phases == ['preparing', 'prepared', 'committed' if published else 'aborted'], (change, phases))
    check(result.stderr.splitlines().count(WARNING) == int(published), (change, result.stderr[:240]))
    lock = source.with_suffix('.lock')
    peer = r.root/'peer'
    if change == 'lock':
        check(lock.samefile(peer) and lock.read_bytes() == b'', 'removed peer reservation')
    elif change == 'lock-edit':
        check(lock.read_bytes() == b'peer', 'removed edited reservation')
    else:
        check(not os.path.lexists(lock), 'leaked graft reservation')
    if change == 'fifo':
        check(stat.S_ISFIFO(source.lstat().st_mode) and peer.read_bytes() == original, 'lost FIFO or original')
    elif change == 'link':
        check(source.is_symlink() and source.samefile(peer) and peer.read_bytes() == original, 'lost symlink or original')
    else:
        check(source.read_bytes() == (b'# peer\n' if change == 'edit' else original), 'lost graft input')
        if change == 'same':
            check(source.samefile(peer), 'removed identical peer input')
        if change == 'directory':
            check(source.parent.is_symlink() and source.samefile(r.dot/'saved/grafts'), 'lost redirected parent')
    verify(r, replacements, published)


def io_faults(base, trace, table):
    def run(name, site=None):
        r, source, replacements = fixture(base/name, trace, FORI, table)
        original = source.read_bytes()
        env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        p, events = io_errors.run(trace, r.base, r.root, argv(FORI, COMMAND), env, b'', site, 'replace')
        published = not site or site[0] == 'unlink'
        check(p.returncode == (128 if site else 0), (site, p.returncode, p.stderr[:260]))
        check(p.stderr.splitlines().count(WARNING) == int(bool(site and published)), (site, p.stderr[:240]))
        if not published or (site and site[2] == SOURCE):
            check(source.read_bytes() == original, 'lost interrupted graft file')
        else:
            check(not source.exists(), 'graft file not retired')
        check(not source.with_suffix('.lock').exists(), 'graft lock left after transient error')
        verify(r, replacements, published)
        return events

    events = run('clean')
    selected = [e for e in events if e[2] in (SOURCE, SOURCE+'.lock')]
    check([e[::2] for e in selected] == [('close', SOURCE+'.lock'), ('unlink', SOURCE), ('unlink', SOURCE+'.lock')],
          ('missing retirement boundaries', selected))
    for i, site in enumerate(selected):
        for error in (errno.EIO, errno.ENOSPC):
            run(f'{i}-{error}', (*site, error))


def check_grafts(base, trace):
    for table in (False, True):
        root = base/str(table)
        r, source, replacements = fixture(root/'git', trace, GIT, table)
        result = r.run(COMMAND)
        check(not result.returncode and not source.exists(), result.stderr)
        verify(r, replacements, True)
        if FORI != GIT:
            reservation(root/'reservation', trace, table)
            before_lock(root/'before', trace, table)
            for phase in ('prepared', 'committed'):
                for change in CHANGES:
                    hook_race(root/phase/change, trace, table, phase, change)
            io_faults(root/'io', trace, table)
        print('PASS graft retirement', 'sha256-reftable' if table else 'sha1-files',
              'Git only' if FORI == GIT else 'reservation 1 initial 1 hooks 14 faults 6', flush=True)
