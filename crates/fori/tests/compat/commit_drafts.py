"""A commit must publish its own message without truncating a peer's draft."""
import os
import stat

from index_preimages import trace_close
from marker_reservations import generation
from overlap import FORI, GIT, Repo, check


COMMAND = 'commit -qm new'


def trial(base, trace, seed, case, exe=FORI):
    r = Repo(base, exe, trace, (seed.dot/'reftable').is_dir(), seed=seed)
    draft = r.dot/'COMMIT_EDITMSG'
    lock = draft.with_suffix('.lock')
    peer = r.dot/'peer'
    (r.dot/'hooks').mkdir(exist_ok=True)
    draft.chmod(0o600)
    if case in ('absent', 'create', 'arrive', 'alias', 'symlink'):
        draft.unlink()
    if case in ('alias', 'symlink'):
        peer.write_bytes(b'private\n')
        peer.chmod(0o600)
        if case == 'alias':
            os.link(peer, draft)
        else:
            draft.symlink_to(peer.name)
    if case == 'readonly':
        draft.chmod(0o400)
    if case == 'held':
        lock.write_bytes(b'held\n')
    if case in ('create', 'replace', 'remove'):
        action = {'remove': 'rm .git/COMMIT_EDITMSG', 'create': 'echo peer >.git/COMMIT_EDITMSG',
                  'replace': 'cp .git/COMMIT_EDITMSG .git/other && mv .git/other .git/COMMIT_EDITMSG'}[case]
        hook = r.dot/'hooks/pre-commit'
        hook.write_text(f'#!/bin/sh\n{action}\n')
        hook.chmod(0o755)
    prepare = r.dot/'hooks/prepare-commit-msg'
    prepare.write_bytes(b'#!/bin/sh\ntouch prepared\n')
    prepare.chmod(0o755)
    before = r.snapshot()
    prior = generation(draft) if draft.is_file() and not draft.is_symlink() else None
    expected = {}
    if case == 'held':
        expected[lock] = generation(lock)
    if case in ('edit', 'arrive', 'tamper', 'link'):
        trace_close(r)
        def dispute():
            path = draft if case in ('edit', 'arrive') else lock
            check(lock.read_bytes() == b'new\n', 'wrong draft at close')
            if case == 'link':
                os.link(path, peer)
            else:
                path.write_bytes(b'peer\n')
            expected[path] = generation(path)

        code, _ = r.overlap(COMMAND, 'index-close /COMMIT_EDITMSG.lock', 'rev-parse HEAD',
                            pause_candidate=True, receipt=dispute, success=(False, True))
        error = r.gated_stderr
    else:
        result = r.run(COMMAND, exe=exe)
        code, error = result.returncode, result.stderr
    success = case in ('clean', 'absent', 'alias')
    check(code == (0 if success else 128) and (r.root/'prepared').exists() == success, (case, code, error))
    check(all(generation(p) == value for p, value in expected.items()), ('damaged peer', case))
    check(set(r.dot.rglob('*.lock')) == {p for p in expected if p == lock}, ('unexpected locks', case))
    if case in ('alias', 'symlink'):
        check(peer.read_bytes() == b'private\n', ('peer overwritten', case))
    if success:
        check(draft.read_bytes() == b'new\n' and draft.stat().st_nlink == 1, ('wrong message', case))
        if prior:
            check(stat.S_IMODE(draft.stat().st_mode) == 0o600, 'private message mode changed')
            if exe != GIT:
                check(generation(draft)[:2] != prior[:2], 'message truncated in place')
        check(r.oid('HEAD^') == seed.oid() and r.git('show -s --format=%s') == b'new', case)
    else:
        check(error and r.snapshot() == before, ('unexpected commit effects', case, error))
        if case == 'remove':
            check(not os.path.lexists(draft), 'recreated removed message')
        elif case == 'symlink':
            check(draft.is_symlink() and os.readlink(draft) == peer.name, 'replaced symbolic link')
        elif case == 'create':
            check(draft.read_bytes() == b'peer\n', 'overwrote new message')
        elif case == 'replace':
            check(generation(draft)[:2] != prior[:2] and draft.read_bytes() == prior[-1], 'lost replacement')
        elif draft not in expected:
            check(generation(draft) == prior, ('lost previous message', case))
    check(not r.errors, r.errors)
    return r.snapshot()


def check_messages(base, trace):
    for table, algo in ((False, 'sha1'), (True, 'sha256')):
        root = base/algo
        seed = Repo(root/'seed', GIT, {}, table, algorithm=algo)
        (seed.root/'two').write_bytes(b'staged\n')
        seed.git('add two')
        seed.git('write-tree')
        for case in ('clean', 'absent'):
            expected = trial(root/('git-'+case), trace, seed, case, GIT)
            if FORI != GIT:
                check(trial(root/case, trace, seed, case) == expected, ('wrong clean commit', case))
        if os.geteuid() != 0:
            trial(root/'git-readonly', trace, seed, 'readonly', GIT)
            if FORI != GIT:
                trial(root/'readonly', trace, seed, 'readonly')
        if FORI != GIT:
            for case in ('alias', 'symlink', 'held', 'create', 'replace', 'remove', 'edit', 'arrive', 'tamper', 'link'):
                trial(root/case, trace, seed, case)
        print('PASS commit drafts', algo, 'Git 2' if FORI == GIT else 'clean 2 peer 10')
