"""Stop after index encoding, without relying on a caller's logical image."""
import os
import subprocess as sp

from overlap import FORI, GIT, Repo, argv, check


def checkout(base, trace, sparse, tool=FORI):
    r = Repo(base, tool, trace, False)
    (r.root / 'outside').mkdir()
    r.commit('outside/file')
    r.commit('z')
    r.git('branch target')
    r.git('reset --hard HEAD^')
    if sparse:
        r.git('sparse-checkout set --cone --sparse-index inside')
        check(b'outside/' in r.git('ls-files --sparse').splitlines(), 'missing sparse directory')
    return r


def peer(r, changed):
    path = r.dot / 'peer'
    path.write_bytes((r.dot / 'index').read_bytes())
    if changed:
        sp.run(argv(GIT, 'update-index --assume-unchanged two'), env=dict(r.env, GIT_INDEX_FILE=str(path)),
               cwd=r.root, check=True, timeout=10)
        check(path.read_bytes() != (r.dot / 'index').read_bytes(), 'unchanged peer')
    return path


def image(path):
    return path.stat().st_ino, path.read_bytes()


READ = 'read-tree -mu HEAD HEAD target'


def trace_close(r):
    log = r.base / 'events'
    log.touch()
    r.env.update(OV_IO_LOG=str(log), OV_INDEX_CLOSE='1')


def race(r, action, gate='index-close /index.lock'):
    index = r.dot / 'index'
    trace_close(r)
    other = peer(r, action != 'equal')
    if action == 'absent':
        index.unlink()
    expected = []

    def swap():
        check((r.dot / 'index.lock').stat().st_size > 0, 'empty draft')
        if action == 'edit':
            index.write_bytes(other.read_bytes())
            os.utime(index, (1, 1))  # Distinct even on a coarse filesystem.
        else:
            other.replace(index)
        expected.append(image(index))

    cmd = 'read-tree HEAD' if action == 'absent' else READ
    result = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, receipt=swap,
                       held=['index.lock'], success=(False, True), expected_stdout=b'')
    check(result == (128, 0) and not r.errors and [image(index)] == expected,
          (action, gate, result, [image(index)] == expected, r.errors, r.gated_stderr))
    check(not list(r.dot.rglob('*.lock')), 'lock leak')
    if action != 'absent':
        # Cleanup cannot prove ownership against a changed index. Save the output before recovery.
        check((r.root / 'z').read_bytes() == b'z\n', 'changed materialized path')
        (r.root / 'z').rename(r.base / 'saved')
    check(r.git('ls-files -v two').startswith(b'H ' if action == 'equal' else b'h '), action)
    if action != 'equal':
        r.git('update-index --no-assume-unchanged two')
    p = r.run(cmd, exe=r.exe)
    tree = 'HEAD' if action == 'absent' else 'target'
    check(not p.returncode and r.git('write-tree') == r.git(f'rev-parse {tree}^{{tree}}'), (action, p))


def fifo(r, shared):
    if shared:
        r.git('update-index --split-index')
        path = r.root / r.git('rev-parse --shared-index-path').decode()
    else:
        path = r.dot / 'index'
    original = path.with_suffix('.saved')
    path.rename(original)
    os.mkfifo(path)
    ino = path.stat().st_ino
    p = sp.run(argv(r.exe, 'add one'), cwd=r.root, env=r.env, capture_output=True, timeout=5)
    check(p.returncode == 128 and path.is_fifo() and path.stat().st_ino == ino and
          not (r.dot / 'index.lock').exists(), (shared, p))
    original.replace(path)
    check(not r.run('add one', exe=r.exe).returncode, 'restored input')


def late_fifo(r, gate):
    index = r.dot / 'index'
    trace_close(r)
    waiting = r.dot / 'waiting'
    os.mkfifo(waiting)
    ino = waiting.stat().st_ino
    cmd = 'rm one' if gate == 'create' else READ
    status = r.overlap(cmd, gate + ' /index.lock', 'rev-parse HEAD', pause_candidate=True,
                       receipt=lambda: waiting.replace(index), success=(False, True))
    check(status == (128, 0) and not r.errors and index.is_fifo() and index.stat().st_ino == ino,
          (gate, status, r.errors, r.gated_stderr))
    check(not (r.dot / 'index.lock').exists() and (r.root / 'one').read_bytes() == b'one\n', gate)


def before_remove(r, action):
    trace_close(r)
    index = r.dot / 'index'
    source = r.dot / 'source'
    index.rename(source)
    index.symlink_to('source')
    before = image(source)
    other = peer(r, True)
    lock = r.dot / 'source.lock'
    expected = []

    def swap():
        if action == 'redirect':
            new = r.dot / 'link'
            new.symlink_to('peer')
            new.replace(index)
            expected.append(image(other))
        else:
            lock.write_bytes(b'disputed')
            expected.append(image(lock))

    status = r.overlap('rm one', 'index-close /source.lock', 'rev-parse HEAD', pause_candidate=True,
                       held=['source.lock'], receipt=swap, success=(False, True))
    check(status == (128, 0) and not r.errors and image(source) == before and
          (r.root / 'one').read_bytes() == b'one\n', (action, status, r.errors, r.gated_stderr))
    if action == 'redirect':
        check(index.is_symlink() and [image(index)] == expected and not lock.exists(), action)
    else:
        check([image(lock)] == expected and image(index) == before, action)


def editable(r):
    (r.root / 'one').write_text('edited\n')
    hook = r.dot / 'hooks/pre-commit'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\nset -e\necho hooked >added\ngit add added\n')
    hook.chmod(0o755)
    p = r.run('commit -qam edited', exe=r.exe)
    check(not p.returncode and r.git('show HEAD:added') == r.git('show :added') == b'hooked' and
          not list(r.dot.rglob('*.lock')), p)


def commits(r, phase):
    index = r.dot / 'index'
    old = r.oid()
    other = peer(r, True)
    expected = image(other)
    (r.root / 'one').write_text('new\n')
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\ngrep -q " refs/heads/main$" || exit 0\n'
                    f'test "$1" != {phase} || mv .git/peer .git/index\n')
    hook.chmod(0o755)
    p = r.run('commit -qam new', exe=r.exe)
    check(p.returncode == 128 and image(index) == expected and not list(r.dot.rglob('*.lock')), (phase, p))
    check((r.oid() != old) == (phase == 'committed'), (phase, p))
    check((b'do not retry' in p.stderr) == (phase == 'committed'), p)


def split(r, action):
    r.git('update-index --split-index')
    old = r.root / r.git('rev-parse --shared-index-path').decode()
    if action == 'symlink':
        old.rename(r.dot / 'real')
        old.symlink_to('real')
        p = r.run('update-index --assume-unchanged two', exe=r.exe)
        check(not p.returncode and r.git('ls-files -v two') == b'h two', p)
        return
    r.git('config splitIndex.sharedIndexExpire now')
    r.git('config splitIndex.maxPercentChange 0')
    (r.root / 'one').write_text('new\n')
    expected = []

    def swap():
        if action == 'peer':
            other = r.dot / 'copy'
            other.write_bytes(old.read_bytes())
            other.replace(old)
            expected.append(image(old))

    status = r.overlap('add one', 'after-rename /index', 'rev-parse HEAD', pause_candidate=True, receipt=swap)
    check(status == (0, 0) and not r.errors and r.git('show :one') == b'new', (status, r.errors))
    new = r.root / r.git('rev-parse --shared-index-path').decode()
    check(new != old and new.is_file() and not list(r.dot.rglob('*.lock')), action)
    check(([image(old)] if old.exists() else []) == expected, (action, 'wrong retired base'))


def check_indexes(base, trace):
    for sparse in (False, True):
        for tool in dict.fromkeys((GIT, FORI)):
            r = checkout(base / f'clean-{sparse}-{tool.name}', trace, sparse, tool)
            p = r.run(READ, exe=tool)
            check(not p.returncode and (r.root / 'z').read_bytes() == b'z\n' and
                  r.git('write-tree') == r.git('rev-parse target^{tree}'), p)
        if FORI == GIT:
            continue
        for action in ('equal', 'changed', 'edit'):
            race(checkout(base / f'{sparse}-{action}', trace, sparse), action)
    for tool in dict.fromkeys((GIT, FORI)):
        split(Repo(base / f'symlink-{tool.name}', tool, trace, False), 'symlink')
        editable(Repo(base / f'editable-{tool.name}', tool, trace, False))
    if FORI == GIT:
        print('Index preimages: Git clean full, sparse, symlinked split and editable commit')
        return
    race(Repo(base / 'absent', FORI, trace, False), 'absent', 'before-exclusive /index')
    for shared in (False, True):
        fifo(Repo(base / f'fifo-{shared}', FORI, trace, False), shared)
    for gate in ('create', 'index-close'):
        late_fifo(checkout(base / gate, trace, False), gate)
    for action in ('redirect', 'draft'):
        before_remove(Repo(base / action, FORI, trace, False), action)
    for phase in ('prepared', 'committed'):
        commits(Repo(base / phase, FORI, trace, False), phase)
    for action in ('retire', 'peer'):
        split(Repo(base / action, FORI, trace, False), action)
    print('Index preimages: full and sparse close 6, exclusive 1, FIFO 4, before rm 2, commit hooks 2, split 2, clean 8')
