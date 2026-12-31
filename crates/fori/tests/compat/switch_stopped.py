"""Stop either writer while a branch checkout races a destination change."""
import errno
import os
from pathlib import Path
import subprocess
import time
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, TIMEOUT, Repo, argv, build_trace, check, require_dynamic


def paused_list(r, command, peer):
    listing = r.root/'paths'
    os.mkfifo(listing)
    cmd = argv(FORI, command + ' --pathspec-from-file=paths')
    with subprocess.Popen(cmd, cwd=r.root, env=r.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        try:
            deadline = time.monotonic() + TIMEOUT
            while True:
                try:
                    writer = os.open(listing, os.O_WRONLY | os.O_NONBLOCK)
                    break
                except OSError as e:
                    if e.errno != errno.ENXIO or p.poll() is not None or time.monotonic() >= deadline:
                        raise
                    time.sleep(.003)
            with os.fdopen(writer, 'wb') as stream:
                peer()
                stream.write(b'one\n')
            out, err = p.communicate(timeout=TIMEOUT)
            check(p.returncode == 0, (out, err))
        finally:
            if p.poll() is None:
                p.kill()
            listing.unlink()


def previous_list(base, trace, algorithm, table):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    r.git('switch -qc prior')
    (r.root/'one').write_bytes(b'previous version\n')
    r.git('commit -qam previous')
    r.git('switch -q main')

    def move():
        r.git(['reflog', 'write', 'HEAD', r.b, r.b, 'checkout: moving from main to main'])
        check(r.oid('@{-1}') == r.b, 'peer did not change previous checkout')

    paused_list(r, 'checkout -', move)
    check(r.oid() == r.b and r.oid('@{-1}') == r.b, 'lost peer reflog')
    check(r.oid(':one') == r.oid('prior:one') and (r.root/'one').read_bytes() == b'previous version\n',
          'reflog redirected checkout while reading paths')
    r.verify()
    check(not r.errors, r.errors)
    print('previous checkout list', algorithm, 'PASS pinned source')


def filter_source_lists(base, trace, algorithm, table):
    from scenarios.switch import DELAY_DRIVER
    for case in ('branch', 'tag', 'head', 'tree'):
        r = Repo(base/case, FORI, trace, table, algorithm=algorithm)
        r.git('switch -qc prior')
        (r.root/'one').write_bytes(b'prior version\n')
        r.git('commit -qam prior')
        r.git('switch -q main')
        r.git('tag -m marked marked prior')
        r.git('tag tree prior^{tree}')
        cmd, ref = {'branch': ('checkout prior', 'refs/heads/prior'),
                    'tag': ('checkout marked', 'refs/tags/marked'),
                    'head': ('restore -SWs HEAD', 'refs/heads/main'),
                    'tree': ('restore -s tree', 'refs/tags/tree')}[case]
        old = r.oid(ref)
        new = r.oid('prior') if case == 'head' else r.oid('HEAD')
        treeish = r.oid(ref + '^{}')
        blob = r.oid(ref + ':one')
        (r.dot/'info/attributes').write_bytes(b'one filter=test\n')
        (r.dot/'delay.py').write_bytes(DELAY_DRIVER)
        r.git(['config', 'filter.test.process', 'python3 .git/delay.py'])
        r.git('config filter.test.required true')
        (r.root/'one').write_bytes(b'pending\n')

        def move():
            r.git(['update-ref', ref, new, old])
            check(old != new and r.oid(ref) == new, cmd)

        paused_list(r, cmd, move)
        protocol = (r.root/'protocol').read_bytes()
        expected = f'pathname=one\nref={ref}\ntreeish={treeish}\nblob={blob}\n'.encode()
        check(protocol.count(expected) == 2 and protocol.count(b'command=smudge\n') == 2, (cmd, protocol))
        check(r.oid(ref) == new and (r.root/'one').read_bytes() == r.git('cat-file blob ' + blob) + b'\n', cmd)
        check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), cmd)
        r.git('fsck --strict')
        print('filter source list', algorithm, case, 'PASS')


def source_lists(base, trace, algorithm, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm=algorithm)
    seed.git('switch -qc prior')
    (seed.root/'one').write_bytes(b'previous version\n')
    seed.git('commit -qam previous')
    seed.git('switch -q main')
    seed.git('tag -m marked marked prior')
    seed.git('tag tree prior^{tree}')
    cases = [('checkout prior', 'refs/heads/prior', 'both'),
             ('checkout marked', 'refs/tags/marked', 'both'),
             ('checkout HEAD', 'HEAD', 'both'),
             ('restore -s tree', 'refs/tags/tree', 'work'),
             ('restore -SWs prior...prior', 'refs/heads/prior', 'both'),
             ('restore -Ss prior', 'refs/heads/prior', 'index'),
             ('restore -S', 'HEAD', 'index'), ('restore -SW', 'HEAD', 'both')]
    for i, (cmd, ref, target) in enumerate(cases):
        r = Repo(base/str(i), FORI, trace, table, seed=seed)
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'unsaved\n')
        original = one.stat()
        old = r.oid(ref)
        new = r.oid('prior') if ref == 'HEAD' else r.b
        expected = r.oid(ref + ':one')
        contents = one.read_bytes() if target == 'index' else r.git('show ' + ref + ':one') + b'\n'
        if target == 'work':
            expected = r.oid(':one')

        def move():
            r.git(['update-ref', ref, new, old])
            two.write_bytes(b'peer stage\n')
            r.git('add two')
            check(old != new and r.oid(ref) == new and r.git('show :two') == b'peer stage', cmd)

        paused_list(r, cmd, move)
        check(r.oid(ref) == new and r.oid(':one') == expected and one.read_bytes() == contents, cmd)
        if target == 'index':
            check(os.path.samestat(one.stat(), original), cmd)
        check(two.read_bytes() == b'peer stage\n' and r.git('show :two') == b'peer stage', cmd)
        r.verify()
        check(not r.errors, r.errors)
    print('source list', algorithm, len(cases), 'PASS pinned trees and fresh index')


def destination(base, trace, algorithm, table, checkout_first, peer):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    r.git('branch dest HEAD~')
    original = (r.dot / 'index').read_bytes()
    command = 'checkout dest' if '-D' in peer else 'switch dest'
    if checkout_first:
        result = r.overlap(command, 'after-create index.lock', peer, pause_candidate=True,
                           held=['index.lock'], success=(False, True))
    else:
        lock = 'reftable/tables.list.lock' if table else 'refs/heads/dest.lock'
        result = r.overlap(peer, 'after-create ' + lock, command, held=[lock], success=(True, False))
    check((r.dot / 'index').read_bytes() == original, 'checkout changed index')
    check((r.root / 'two').read_bytes() == b'two\n', 'checkout removed tracked file')
    check(r.git('symbolic-ref HEAD') == b'refs/heads/main' and r.oid() == r.b, 'HEAD moved')
    if 'update-ref' in peer:
        check(r.oid('dest') == r.b, 'lost new destination tip')
    else:
        check(r.run('show-ref --verify --quiet refs/heads/dest').returncode == 1, 'destination survived')
        if 'renamed' in peer:
            check(r.oid('renamed') == r.a, 'lost renamed branch')
    r.verify()
    check(not r.errors, r.errors)
    print(algorithm, 'reftable' if table else 'files', command, peer,
          'checkout first' if checkout_first else 'peer first', result)


def before_head(base, trace, algorithm, table):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    r.git('branch dest HEAD~')
    r.overlap('switch dest', 'after-rename /index', 'branch -D dest', pause_candidate=True, success=(False, True))
    check(r.git('symbolic-ref HEAD') == b'refs/heads/main' and r.oid() == r.b, 'published a stale HEAD')
    check(not r.git('diff --cached --name-only HEAD~'), 'unexpected intermediate index')
    check(not (r.root / 'two').exists(), 'worktree not installed')
    r.git('branch dest HEAD~')
    r.run('switch dest', exe=FORI).check_returncode()
    check(r.oid() == r.a and not r.git('status --porcelain'), 'identical retry did not finish checkout')
    r.verify()
    check(not r.errors, r.errors)


def blocked_autostash(base, trace):
    for dispute in ('unchanged', 'moved', 'replaced', 'index'):
        r = Repo(base/dispute, FORI, trace, False)
        r.git('switch -qc topic')
        dirty, directory = r.root/'one', r.root/'three'
        dirty.write_bytes(b'incoming\n')
        directory.write_bytes(b'tracked\n')
        r.git('add three')
        r.git('commit -qam incoming')
        tip = r.oid()
        r.git('rm three')
        dirty.write_bytes(b'dirty\n')
        directory.mkdir()
        child = directory/'child'
        child.write_bytes(b'untracked\n')
        original = child.stat(), dirty.stat()
        index = r.dot/'index'
        receipt = []

        def replace():
            if dispute in ('moved', 'replaced'):
                directory.rename(r.root/'away')
                if dispute == 'replaced':
                    directory.write_bytes(b'peer replacement\n')
            if dispute == 'index':
                (r.root/'two').write_bytes(b'peer stage\n')
                r.git('add two')
            receipt.append((index.stat(), index.read_bytes()))

        cmd = 'checkout -m main'
        r.overlap(cmd, 'rename CHECKOUT_AUTOSTASH_HEAD', 'rev-parse HEAD', pause_candidate=True,
                  receipt=replace, success=(False, True), expected_status=128)
        check(not r.errors and len(receipt) == 1, (dispute, r.errors))
        saved = r.oid('CHECKOUT_AUTOSTASH_HEAD')
        check(r.oid(saved + '^') == tip and r.git('show ' + saved + ':one') == b'dirty', saved)
        check(not r.git('ls-tree ' + saved + '^2 -- three') and not r.git('ls-tree ' + saved + ' -- three'), saved)
        check(saved.encode() in r.gated_stderr and b'could not reset --hard' in r.gated_stderr, r.gated_stderr)
        if dispute == 'index':
            check(os.path.samestat(receipt[0][0], index.stat()) and receipt[0][1] == index.read_bytes(), dispute)
            check(r.git('show :two') == b'peer stage', dispute)
        retry = r.run(cmd, exe=FORI)
        check(retry.returncode == 128 and r.oid('CHECKOUT_AUTOSTASH_HEAD') == saved, retry.stderr)
        check(r.oid() == tip and not r.git('ls-files three'), dispute)
        check(os.path.samestat(original[1], dirty.stat()) and dirty.read_bytes() == b'dirty\n', dispute)
        if dispute in ('moved', 'replaced'):
            child = r.root/'away/child'
            check(not directory.exists() if dispute == 'moved' else directory.read_bytes() == b'peer replacement\n', dispute)
        check(os.path.samestat(original[0], child.stat()) and child.read_bytes() == b'untracked\n', dispute)
        check(not list(r.dot.rglob('*.lock')), dispute)
        r.git('fsck --strict')
        print('blocked checkout autostash', dispute, 'PASS recovery and retry')


def editor(base, trace, algorithm, table):
    r = Repo(base, FORI, trace, table, algorithm=algorithm)
    r.git('branch dest HEAD~')
    original = (r.dot / 'index').read_bytes()
    path = r.root / 'two'
    r.overlap('checkout dest', 'after-create index.lock', 'rev-parse HEAD', pause_candidate=True,
              held=['index.lock'], receipt=lambda: path.write_bytes(b'editor change'), success=(False, True))
    check(path.read_bytes() == b'editor change', 'lost edit after checkout preflight')
    check(r.oid() == r.b and (r.dot / 'index').read_bytes() == original, 'published stale checkout')
    r.verify()
    check(not r.errors, r.errors)


def read_tree_editor(base, trace):
    for name in ('two', 'three'):
        r = Repo(base/name, FORI, trace, False)
        r.git('switch -qc topic')
        for leaf in ('one', 'two', 'three'):
            (r.root/leaf).write_bytes(b'incoming\n')
        r.git('add .')
        r.git('commit -qm incoming')
        r.git('switch -q main')
        before = (r.dot/'index').read_bytes()
        path = r.root/name
        r.overlap('read-tree -mu HEAD HEAD topic', 'after-create index.lock', 'rev-parse HEAD',
                  pause_candidate=True, held=['index.lock'], receipt=lambda: path.write_bytes(b'peer'),
                  success=(False, True))
        check((r.dot/'index').read_bytes() == before and r.oid() == r.b, 'published stale read-tree')
        check(path.read_bytes() == b'peer' and (r.root/'one').read_bytes() == b'one\n', 'lost editor change')
        r.verify()
        check(not r.errors, r.errors)


def guarded_read_tree(base, trace):
    for form, cases in (
            ('plain', ('stage', 'index', 'held', 'head', 'symbolic', 'late', 'same')),
            ('pinned', ('stage', 'held', 'same')),
            ('reset', ('stage', 'symbolic', 'late', 'same')),
            ('full', ('index', 'head', 'same')),
            ('collapsed', ('index', 'symbolic', 'same')),
            ('projected', ('index', 'held', 'same')),
            ('configured', ('stage', 'head', 'same')),
            ('explicit', ('symbolic', 'same')),
            ('disabled', ('head', 'same'))):
        for case in cases:
            table = form in ('pinned', 'collapsed', 'reset')
            r = Repo(base/form/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            index = r.dot/'index'
            lock = r.dot/'index.lock'
            child = form in ('configured', 'explicit', 'disabled')
            sparse = form in ('full', 'collapsed', 'projected')
            if child:
                r.git('clone -q --no-local . ../source')
                r.git('-c protocol.file.allow=always submodule add -q ../source sub')
                r.git('-C sub checkout -q HEAD^')
                r.git('commit -qam older')
                r.git('-C sub checkout -q main')
            if sparse:
                (r.root/'inside').mkdir()
                (r.root/'outside').mkdir()
                path = r.root/'inside/a'
                path.write_bytes(b'inside\n')
                (r.root/'outside/b').write_bytes(b'outside\n')
                r.git('add .')
                r.git('commit -qm sparse')
                if form == 'projected':
                    r.git('switch -qc target')
                    (r.root/'z').write_bytes(b'added\n')
                    (r.root/'outside/c').write_bytes(b'excluded\n')
                    r.git('add .')
                    r.git('commit -qm target')
                    r.git('switch -q main')
                flag = '--no-sparse-index' if form == 'full' else '--sparse-index'
                r.git(f'sparse-checkout set --cone {flag} inside')
                if form != 'projected':
                    (r.dot/'info/sparse-checkout').write_bytes(b'/*\n!/*/\n')
            else:
                path = r.root/'one'
                path.write_bytes(b'incoming\n')
                r.git('commit -qam incoming')
                r.git('read-tree --reset -u HEAD^')
            cmd = 'read-tree --reset -u HEAD' if form == 'reset' else 'read-tree -mu HEAD'
            target = r.oid('target') if form == 'projected' else r.oid()
            if form in ('pinned', 'projected'):
                cmd = f'read-tree -u -m {target}'
            if child:
                r.git('-C sub checkout -q HEAD^')
                child_index = r.dot/'modules/sub/index'
                prior_child = r.git('-C sub rev-parse HEAD'), child_index.read_bytes()
                if form != 'explicit':
                    r.git('config submodule.recurse true')
                if form == 'explicit':
                    cmd += ' --recurse-submodules'
                if form == 'disabled':
                    cmd += ' --no-recurse-submodules'
            r.git('branch other')
            before = index.read_bytes()
            original = path.stat(), path.read_bytes()
            early = case in ('stage', 'index', 'held')
            # Stop on the target commit before the planner selects its snapshot.
            gate = 'open ' + target[2:] if early else 'create one' if case == 'late' else 'after-create index.lock'
            receipt = []

            def edit():
                check(index.read_bytes() == before and lock.exists() != early, (form, case))
                if case == 'stage':
                    path.write_bytes(b'peer staged\n')
                    r.git('add one')
                    check(r.git('show :one') == b'peer staged', case)
                elif case in ('index', 'held'):
                    peer = r.dot/'replacement'
                    peer.write_bytes(before)
                    peer.replace(index)
                    if case == 'held':
                        lock.write_bytes(b'foreign reservation')
                elif case == 'head':
                    r.git('update-ref refs/heads/main HEAD^')
                elif case in ('symbolic', 'late'):
                    r.git('symbolic-ref HEAD refs/heads/other')
                if case == 'late':
                    saved, = r.dot.glob('.fori-stage-*/*')
                    check(not path.exists() and os.path.samestat(original[0], saved.stat()), case)
                work = (path.stat(), path.read_bytes()) if early else original
                receipt.append((index.stat(), index.read_bytes(), work, r.oid(), r.git('symbolic-ref HEAD')))

            success = case == 'same'
            rc = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, held=[] if early else ['index.lock'],
                           receipt=edit, success=(success, True))
            check(rc == (0 if success else 128, 0) and len(receipt) == 1 and not r.errors,
                  (form, case, rc, r.errors, r.gated_stderr))
            st, raw, (work, body), head, name = receipt[0]
            check(r.oid() == head and r.git('symbolic-ref HEAD') == name, (form, case))
            if case == 'held':
                check(lock.read_bytes() == b'foreign reservation', case)
                lock.unlink()
            check(not lock.exists() and not list(r.dot.glob('.fori-stage-*')), (form, case))
            if success:
                check(index.read_bytes() != before, form)
                if form == 'projected':
                    check((r.root/'z').read_bytes() == b'added\n' and not (r.root/'outside').exists(), form)
                else:
                    check(not path.exists() if sparse else path.read_bytes() == b'incoming\n', form)
            else:
                reason = b'index changed' if early else b'HEAD changed during read-tree'
                check(reason in r.gated_stderr, (form, case, r.gated_stderr))
                check(os.path.samestat(st, index.stat()) and index.read_bytes() == raw, (form, case))
                check(os.path.samestat(work, path.stat()) and path.read_bytes() == body, (form, case))
                check(not (r.root/'z').exists(), case)
            if child:
                if success and form != 'disabled':
                    check(r.git('-C sub rev-parse HEAD') == r.git('rev-parse HEAD:sub'), form)
                    check((r.root/'sub/two').read_bytes() == b'two\n', form)
                else:
                    check((r.git('-C sub rev-parse HEAD'), child_index.read_bytes()) == prior_child, (form, case))
                    check(not (r.root/'sub/two').exists(), (form, case))
                check(not (r.dot/'modules/sub/index.lock').exists(), form)
                r.git('-C sub fsck --strict')
            r.git('fsck --strict')


def index_stage_refresh(base, trace):
    for table in (False, True):
        for case in ('early', 'late', 'same'):
            r = Repo(base/str(table)/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            index = r.dot/'index'
            resolved = index.read_bytes()
            one, two = r.root/'one', r.root/'two'
            ours, theirs = r.oid(':one'), r.oid(':two')
            r.git('update-index --force-remove one two')
            rows = b''.join(f'100644 {oid} {stage}\t{name}\n'.encode()
                            for name in ('one', 'two') for stage, oid in ((2, ours), (3, theirs)))
            r.git('update-index --index-info', rows)
            before = index.read_bytes()
            for path in (one, two):
                path.write_bytes(b'unsaved edits\n')
            originals = one.stat(), two.stat()
            receipt = []
            success = case == 'same'

            def edit():
                check(index.read_bytes() == before, case)
                if case == 'early':
                    check(one.read_bytes() == two.read_bytes() == b'unsaved edits\n', case)
                else:
                    check(one.read_bytes() == b'two\n' and not two.exists(), case)
                    check(len(list(r.dot.glob('.fori-stage-*/*'))) == 2, case)
                if not success:
                    peer = r.dot/'replacement'
                    peer.write_bytes(resolved if case == 'late' else before)
                    peer.replace(index)
                receipt.append((index.stat(), index.read_bytes()))

            gate = 'after-create index.lock' if case == 'early' else 'create two'
            status = r.overlap('checkout-index -afu --stage=3', gate, 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=edit, success=(success, True))
            check(status == (0 if success else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
            (peer, image), = receipt
            if success:
                check(one.read_bytes() == two.read_bytes() == b'two\n', case)
                check(index.read_bytes() != before and r.git('ls-files -u') == rows.rstrip(), case)
            else:
                check(b'index changed' in r.gated_stderr, r.gated_stderr)
                check(os.path.samestat(peer, index.stat()) and index.read_bytes() == image, case)
                for slot, (path, st) in enumerate(zip((one, two), originals)):
                    if case == 'late':
                        # A different installed index forbids automatic rollback.
                        saved, = r.dot.glob(f'.fori-stage-*/{slot}')
                        check(os.fsencode(saved) in r.gated_stderr and path.read_bytes() == b'two\n', r.gated_stderr)
                        path = saved
                    check(os.path.samestat(st, path.stat()) and path.read_bytes() == b'unsaved edits\n', case)
            if case != 'late':
                check(not list(r.dot.glob('.fori-stage-*')), case)
            check(not (r.dot/'index.lock').exists(), case)
            r.git('fsck --strict')


def index_sparse_refresh(base, trace):
    for collapsed, unmerged in ((False, False), (True, False), (True, True)):
        flag = '--sparse-index' if collapsed else '--no-sparse-index'
        for case in ('early', 'late', 'expect', 'disable', 'same'):
            folder = 'unmerged' if unmerged else flag
            r = Repo(base/folder/case, FORI, trace, collapsed, algorithm='sha256' if collapsed else 'sha1')
            outside = r.root/'outside'
            outside.mkdir()
            (outside/'b').write_bytes(b'cached\n')
            (outside/'c').write_bytes(b'other\n')
            r.git('add .')
            r.git('commit -qm base')
            r.git(f'sparse-checkout set --cone {flag} inside')
            if unmerged:
                rows = b''.join(f'100644 {r.oid(":" + name)} {stage}\tconflict\n'.encode()
                                for stage, name in enumerate(('one', 'two'), 2))
                r.git('update-index --index-info', rows)
                check(r.git('ls-files --sparse -u') == rows.rstrip(), case)
            check((b'outside/' in r.git('ls-files --sparse').splitlines()) == collapsed, flag)
            outside.mkdir()
            one, b = r.root/'one', outside/'b'
            for path in (one, b):
                path.write_bytes(b'local edits\n')
            original = one.stat(), b.stat()
            index, rules = r.dot/'index', r.dot/'info/sparse-checkout'
            before, identity, patterns = index.read_bytes(), index.stat(), rules.read_bytes()
            early = case in ('early', 'disable')
            success = case == 'same'

            def edit():
                check(os.path.samestat(identity, index.stat()) and index.read_bytes() == before, case)
                if early:
                    check(one.read_bytes() == b.read_bytes() == b'local edits\n', case)
                else:
                    check(one.read_bytes() == b'one\n' and not b.exists(), case)
                    check(len(list(r.dot.glob('.fori-stage-*/*'))) == 2, case)
                if case == 'expect':
                    r.git('config sparse.expectFilesOutsideOfPatterns true')
                elif case == 'disable':
                    r.git('config --worktree core.sparseCheckout false')
                else:
                    rules.write_bytes(patterns if success else b'/*\n!/*/\n/outside/\n')

            gate = 'after-create index.lock' if early else 'create b'
            status = r.overlap('checkout-index -afu', gate, 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=edit, success=(success, True))
            check(status == (0 if success else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
            if success:
                check(one.read_bytes() == b'one\n' and b.read_bytes() == b'cached\n', case)
                check(index.read_bytes() != before, case)
                if unmerged:
                    check(r.git('ls-files --sparse -u') == rows.rstrip(), case)
                    check(b'S outside/c' in r.git('ls-files --sparse -t').splitlines(), case)
            else:
                check(b'changed during checkout-index' in r.gated_stderr, r.gated_stderr)
                check(os.path.samestat(identity, index.stat()) and index.read_bytes() == before, case)
                for path, st in zip((one, b), original):
                    check(os.path.samestat(st, path.stat()) and path.read_bytes() == b'local edits\n', case)
                if case == 'expect':
                    check(r.git('config --bool sparse.expectFilesOutsideOfPatterns') == b'true', case)
                elif case == 'disable':
                    check(r.git('config --bool core.sparseCheckout') == b'false', case)
                else:
                    check(rules.read_bytes() == b'/*\n!/*/\n/outside/\n', case)
            check(not (outside/'c').exists() and not (r.dot/'index.lock').exists(), case)
            check(not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')


def read_tree_publication(base, trace):
    r = Repo(base/'search', FORI, trace, False)
    r.git('sparse-checkout set --no-sparse-index in')
    info = r.dot/'info'
    info.chmod(0o311)
    try:
        for tool in (GIT, FORI):
            r.run('read-tree -mu HEAD', exe=tool).check_returncode()
    finally:
        info.chmod(0o755)
    info.rename(r.dot/'original-info')
    info.symlink_to('original-info')
    check(r.run('read-tree -mu HEAD', exe=FORI).returncode == 128, 'redirected sparse directory')

    for i, cmd in enumerate(('read-tree --prefix=vendor/ -u HEAD', 'read-tree -mu HEAD target',
                             'read-tree -mu HEAD HEAD target')):
        r = Repo(base/str(i), FORI, trace, False)
        r.git('switch -qc target')
        paths = [r.root/'one', r.root/'two']
        for f in paths:
            f.write_bytes(b'incoming\n')
        r.git('commit -qam target')
        r.git('switch -q main')
        original = [(f.stat(), f.read_bytes()) for f in paths]
        before = (r.dot/'index').read_bytes()
        status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True, held=['index.lock'],
                           receipt=lambda: r.git('config core.sparseCheckout true'), success=(False, True))
        check(status == (128, 0) and not r.errors and b'sparse settings changed' in r.gated_stderr, cmd)
        check(r.git('config --bool core.sparseCheckout') == b'true' and r.oid() == r.b, cmd)
        check((r.dot/'index').read_bytes() == before and not (r.dot/'index.lock').exists(), cmd)
        for f, (st, data) in zip(paths, original):
            check(os.path.samestat(st, f.stat()) and f.read_bytes() == data, cmd)
        check(not list((r.root/'vendor').glob('*')) and not list(r.dot.glob('.fori-stage-*')), cmd)
        r.git('fsck --strict')

    for layout in ('full', 'collapsed'):
        collapsed = layout == 'collapsed'
        for case in ('patterns', 'disable', 'late', 'case', 'redirect', 'pipe', 'same', 'index', 'flags'):
            r = Repo(base/layout/case, FORI, trace, collapsed, algorithm='sha256' if collapsed else 'sha1')
            r.git('config core.ignoreCase true')
            (r.root/'out').mkdir()
            (r.root/'out/base').write_bytes(b'base\n')
            r.git('add .')
            r.git('commit -qm base')
            r.git('switch -qc target')
            one, y, z = [r.root/name for name in ('one', 'y', 'z')]
            for f in (y, z, r.root/'out/added'):
                f.write_bytes(b'incoming\n')
            if not collapsed:
                one.write_bytes(b'target\n')
            r.git('add .')
            r.git('commit -qm target')
            r.git('switch -q main')
            flag = '--sparse-index' if collapsed else '--no-sparse-index'
            r.git(f'sparse-checkout set {flag} in')
            check((b'out/' in r.git('ls-files --sparse').splitlines()) == collapsed, layout)
            index = r.dot/'index'
            replacement = case in ('index', 'flags')
            if case == 'flags':
                r.git('update-index --assume-unchanged two')
                changed = index.read_bytes()
                r.git('update-index --no-assume-unchanged two')
            rules = r.dot/'info/sparse-checkout'
            original = rules.read_bytes()
            before, held, first, head = index.read_bytes(), index.stat(), one.stat(), r.oid()
            early = case in ('patterns', 'disable')
            receipt = []

            def edit():
                check(not z.exists() and y.exists() != early, (layout, case, 'wrong worktree phase'))
                check(os.path.samestat(held, index.stat()) and index.read_bytes() == before, case)
                if replacement:
                    peer = r.dot/'peer'
                    peer.write_bytes(changed if case == 'flags' else before)
                    peer.replace(index)
                elif case == 'disable':
                    r.git('config --worktree core.sparseCheckout false')
                elif case == 'case':
                    r.git('config core.ignoreCase false')
                elif case in ('redirect', 'pipe'):
                    rules.rename(r.dot/'prior')
                    if case == 'redirect':
                        rules.symlink_to('../prior')
                    else:
                        os.mkfifo(rules)
                else:
                    rules.write_bytes(original if case == 'same' else b'/*\n!/*/\n/out/\n')
                receipt.append(index.stat())

            cmd = 'read-tree -mu HEAD target' if case in ('patterns', 'late', 'index') else 'read-tree -mu HEAD HEAD target'
            success = case == 'same'
            gate = 'after-create index.lock' if early else 'create z'
            status = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, held=['index.lock'],
                               receipt=edit, success=(success, True))
            check(status == (0 if success else 128, 0) and len(receipt) == 1 and not r.errors,
                  (layout, case, status, r.errors, r.gated_stderr))
            check(not (r.dot/'index.lock').exists(), case)
            if case == 'pipe':
                check(rules.is_fifo(), case)
                rules.unlink()
                (r.dot/'prior').rename(rules)
            if case == 'redirect':
                check(rules.is_symlink() and rules.read_bytes() == original, case)
            if case in ('patterns', 'late'):
                check(rules.read_bytes() == b'/*\n!/*/\n/out/\n', case)
            if case == 'disable':
                check(r.git('config --bool core.sparseCheckout') == b'false', case)
            if case == 'case':
                check(r.git('config --bool core.ignoreCase') == b'false', case)
            check(r.oid() == head and not (r.root/'out').exists(), case)
            if not success:
                check(os.path.samestat(receipt[0], index.stat()), case)
                check(index.read_bytes() == (changed if case == 'flags' else before), case)
            if replacement or success:
                check(y.read_bytes() == z.read_bytes() == b'incoming\n', case)
            else:
                check(not y.exists() and not z.exists(), case)
                check(os.path.samestat(first, one.stat()) and one.read_bytes() == b'one\n', case)
            if replacement and not collapsed:
                saved, = r.dot.glob('.fori-stage-*/*')
                check(os.path.samestat(first, saved.stat()) and saved.read_bytes() == b'one\n', case)
                check(os.fsencode(saved) in r.gated_stderr and one.read_bytes() == b'target\n', case)
            else:
                check(not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')


def intent_patch_peers(base, trace):
    commands = ('checkout -p', 'restore -p', 'checkout -p HEAD', 'restore -SWp', 'reset -p', 'restore -Sp')
    for cmd, fallback in [(cmd, False) for cmd in commands] + [('checkout -p HEAD', True), ('restore -SWp', True)]:
        staged = cmd in ('reset -p', 'restore -Sp')
        for dispute in ('index', 'file'):
            if staged and dispute == 'file':
                continue
            r = Repo(base/cmd/str(fallback)/dispute, FORI, trace, staged, algorithm='sha256' if staged else 'sha1')
            index = r.dot/'index'
            clean = index.read_bytes()
            path = r.root/'placeholder'
            data = b'' if not fallback and cmd in ('checkout -p HEAD', 'restore -SWp') else b'new content\n'
            path.write_bytes(data)
            r.git('add -N placeholder')
            before = index.read_bytes()
            stat = path.stat()
            receipt = []

            def replace():
                check(index.read_bytes() == before and path.read_bytes() == data, cmd)
                target = path if dispute == 'file' else index
                peer = r.root/'peer'
                peer.write_bytes(b'peer edits\n' if dispute == 'file' else clean)
                peer.replace(target)
                receipt.append((target, target.stat()))

            r.overlap(cmd + ' -- placeholder', 'after-create index.lock', 'rev-parse HEAD',
                      stdin=b'y\ny\n' if fallback else b'y\n',
                      pause_candidate=True, held=['index.lock'], receipt=replace, success=(False, True),
                      expected_status=128)
            check(not r.errors and len(receipt) == 1, (cmd, dispute, r.errors))
            target, replaced = receipt[0]
            check(os.path.samestat(replaced, target.stat()), cmd)
            if dispute == 'file':
                check(index.read_bytes() == before and path.read_bytes() == b'peer edits\n', cmd)
            else:
                check(index.read_bytes() == clean and os.path.samestat(stat, path.stat()) and path.read_bytes() == data, cmd)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), cmd)
            r.git('fsck --strict')


def resolution_peers(base, trace):
    for cmd, answers in [('checkout -p HEAD', b'y\ny\ny\ny\n'), ('restore -ps HEAD', b'y\ny\n')]:
        for dispute in ('resolution', 'index'):
            table = dispute == 'index'
            r = Repo(base/cmd/dispute, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            index = r.dot/'index'
            clean = index.read_bytes()
            ours, theirs = r.oid(':one'), r.oid(':two')
            r.git('update-index --force-remove one')
            r.git('update-index --index-info', f'100644 {ours} 2\tone\n100644 {theirs} 3\tone\n'.encode())
            before = index.read_bytes()
            one, two = r.root/'one', r.root/'two'
            one.write_bytes(b'pending resolution\n')
            two.write_bytes(b'sibling edit\n')
            original, sibling = one.stat(), two.stat()
            target = index if table else one
            receipt = []

            def replace():
                check(index.read_bytes() == before and one.read_bytes() == b'pending resolution\n', cmd)
                peer = r.root/'peer'
                peer.write_bytes(clean if table else b'newer resolution\n')
                peer.replace(target)
                receipt.append(target.stat())

            r.overlap(cmd + ' -- one two', 'after-create index.lock', 'rev-parse HEAD', stdin=answers,
                      pause_candidate=True, held=['index.lock'], receipt=replace, success=(False, True),
                      expected_status=128)
            check(not r.errors and len(receipt) == 1 and os.path.samestat(receipt[0], target.stat()), (cmd, r.errors))
            check(index.read_bytes() == (clean if table else before), cmd)
            check(one.read_bytes() == (b'pending resolution\n' if table else b'newer resolution\n'), cmd)
            check(not table or os.path.samestat(original, one.stat()), cmd)
            check(os.path.samestat(sibling, two.stat()) and two.read_bytes() == b'sibling edit\n', cmd)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), cmd)
            r.git('fsck --strict')
            print('patch resolution', cmd, dispute, 'PASS peer preserved')


def empty_patch_peers(base, trace):
    for command in ('checkout', 'restore', 'reset'):
        reset = command == 'reset'
        for add in (False, True):
            r = Repo(base/command/str(add), FORI, trace, reset, algorithm='sha256' if reset else 'sha1')
            path = r.root/'empty'
            index = r.dot/'index'
            if not add:
                path.touch()
                r.git('add empty')
                r.git('commit -qm empty')
                path.unlink()
            clean = index.read_bytes()
            if add:
                path.touch()
            if reset or add:
                r.git('add -A')
            before = index.read_bytes()
            receipt = []

            def replace():
                check(index.read_bytes() == before and path.exists() == add, command)
                if add:
                    check(path.read_bytes() == b'', command)
                peer = r.root/'peer'
                peer.write_bytes(clean if reset else b'peer edit\n')
                target = index if reset else path
                peer.replace(target)
                receipt.append(target.stat())

            source = ' HEAD' if command == 'checkout' and add else ' -SW' if command == 'restore' and add else ''
            cmd = f'{command} -p{source} -- empty'
            r.overlap(cmd, 'after-create index.lock', 'rev-parse HEAD', stdin=b'y\n', pause_candidate=True,
                      held=['index.lock'], receipt=replace, success=(False, True), expected_status=128)
            check(not r.errors and len(receipt) == 1, (cmd, r.errors))
            check(os.path.samestat(receipt[0], (index if reset else path).stat()), cmd)
            check(index.read_bytes() == (clean if reset else before), cmd)
            if reset:
                check(path.exists() == add and (not add or path.read_bytes() == b''), cmd)
            else:
                check(path.read_bytes() == b'peer edit\n', cmd)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), cmd)
            r.git('fsck --strict')


def patch_name_peers(base, trace):
    # The first name contains a newline; the second contains a literal escape.
    names = ('a\n b', 'a\\n b')
    for command in ('checkout', 'restore', 'reset'):
        reset = command == 'reset'
        seed = Repo(base/command/'seed', FORI, trace, reset, algorithm='sha256' if reset else 'sha1')
        for name in names:
            (seed.root/name).write_bytes(b'base\n')
        seed.git(['add', '--', *names])
        seed.git('commit -qm names')
        for name in names:
            (seed.root/name).write_bytes(b'local edits\n')
        if reset:
            seed.git(['add', '--', *names])
        cmd = [command, '-p', '--', *names]
        answers = b'y\nn\n'
        reference = Repo(base/command/'reference', GIT, trace, reset, seed=seed)
        prompt = reference.run(cmd, answers, exe=GIT)
        check(not prompt.returncode and prompt.stdout.count(b'diff --git ') == 2, prompt)
        check(b'--- "a/a\\n b"\t\n' in prompt.stdout and b'--- "a/a\\\\n b"\t\n' in prompt.stdout, prompt)
        for dispute in (False, True):
            r = Repo(base/command/str(dispute), FORI, trace, reset, seed=seed)
            first, second = (r.root/name for name in names)
            index = r.dot/'index'
            before = index.read_bytes()
            receipt = []

            def replace():
                check(index.read_bytes() == before and first.read_bytes() == second.read_bytes() == b'local edits\n', cmd)
                target = index if reset and dispute else first if dispute else second
                peer = r.root/'peer'
                if target == index:
                    # A different, valid index image, not just a refreshed timestamp.
                    peer.write_bytes((reference.dot/'index').read_bytes())
                    check(peer.read_bytes() != before, cmd)
                else:
                    peer.write_bytes(b'peer edit\n')
                peer.replace(target)
                receipt.append((target, target.stat(), target.read_bytes()))

            r.overlap(cmd, 'after-create index.lock', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
                      held=['index.lock'], receipt=replace, success=(not dispute, True), expected_stdout=prompt.stdout)
            check(not r.errors and len(receipt) == 1, (cmd, r.errors))
            target, stat, data = receipt[0]
            check(os.path.samestat(target.stat(), stat) and target.read_bytes() == data, cmd)
            if dispute:
                check(second.read_bytes() == b'local edits\n', cmd)
                check(first.read_bytes() == b'local edits\n' if reset else index.read_bytes() == before, cmd)
            else:
                check(first.read_bytes() == (reference.root/names[0]).read_bytes(), cmd)
                check(r.git('ls-files -s -z') == reference.git('ls-files -s -z'), cmd)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), cmd)
            r.git('fsck --strict')


def structural_resolution_peers(base, trace):
    for table in (False, True):
        for case in ('create', 'remove', 'resolve', 'rules'):
            r = Repo(base/str(table)/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            one, two, three = (r.root/name for name in ('one', 'two', 'three'))
            index = r.dot/'index'
            ours, theirs = r.oid(':one'), r.oid(':two')
            one.write_bytes(b'peer resolution\n')
            r.git('add one')
            resolved = index.read_bytes()
            r.git('update-index --force-remove one')
            for name in ('one', 'three'):
                stages = f'100644 {ours} 2\t{name}\n100755 {theirs} 3\t{name}\n'
                r.git('update-index --index-info', stages.encode())
            before = index.read_bytes()
            one.unlink()
            two.write_bytes(b'unsaved sibling\n')
            three.write_bytes(b'pending deletion\n')
            sibling = two.stat()
            receipts = []

            def change():
                check(index.read_bytes() == before and not one.exists(), case)
                if case == 'create':
                    one.write_bytes(b'peer creation\n')
                elif case == 'remove':
                    replacement = r.root/'replacement'
                    replacement.write_bytes(b'peer replacement\n')
                    replacement.replace(three)
                elif case == 'resolve':
                    (r.dot/'peer').write_bytes(resolved)
                    (r.dot/'peer').replace(index)
                else:
                    (r.dot/'info/attributes').write_bytes(b'three text eol=lf\n')
                receipts.append([(path, path.stat(), path.read_bytes()) for path in (one, three, index) if path.exists()])

            cmd = 'restore -SWps HEAD^0' if table else 'checkout -p HEAD'
            r.overlap(cmd + ' -- one three two', 'after-create index.lock', 'rev-parse HEAD',
                      stdin=b'y\n' * 5, pause_candidate=True, held=['index.lock'], receipt=change,
                      success=(False, True), expected_status=128)
            check(not r.errors and len(receipts) == 1, r.errors)
            check(one.exists() == (case == 'create'), case)
            for path, prior, data in receipts[0]:
                check(os.path.samestat(prior, path.stat()) and path.read_bytes() == data, case)
            if case == 'rules':
                check((r.dot/'info/attributes').read_bytes() == b'three text eol=lf\n', case)
            check(os.path.samestat(sibling, two.stat()) and two.read_bytes() == b'unsaved sibling\n', case)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')
            print('structural resolution peer', table, case, 'PASS')


def resolution_mode_peers(base, trace):
    for table in (False, True):
        for binary in (False, True):
            for case in ('chmod', 'replace', 'resolve', 'rules'):
                r = Repo(base/str(table)/str(binary)/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
                r.git('config core.filemode true')
                one, two = r.root/'one', r.root/'two'
                index = r.dot/'index'
                one.write_bytes(b'peer resolution\n')
                r.git('add one')
                resolved = index.read_bytes()
                ours, theirs = r.oid('HEAD:one'), r.oid(':two')
                r.git('update-index --force-remove one')
                r.git('update-index --index-info', f'100644 {ours} 2\tone\n100755 {theirs} 3\tone\n'.encode())
                stages = r.git('ls-files -u')
                check(len(stages.splitlines()) == 2, stages)
                before = index.read_bytes()
                one.write_bytes(b'pending\0binary\n' if binary else b'pending resolution\n')
                one.chmod(0o755)
                two.write_bytes(b'unsaved sibling\n')
                sibling = two.stat()
                receipts = []

                def change():
                    check(index.read_bytes() == before and one.stat().st_mode & 0o100, case)
                    if case == 'chmod':
                        one.chmod(0o644)
                    elif case == 'replace':
                        replacement = r.root/'replacement'
                        replacement.write_bytes(b'new resolution\n')
                        replacement.replace(one)
                    elif case == 'resolve':
                        (r.dot/'peer').write_bytes(resolved)
                        (r.dot/'peer').replace(index)
                    else:
                        (r.dot/'info/attributes').write_bytes(b'one text eol=lf\n')
                    receipts.append((one.stat(), one.read_bytes(), index.read_bytes()))

                cmd = '-c core.abbrev=no restore -SWps HEAD^0' if binary else 'checkout -p HEAD'
                r.overlap(cmd + ' -- one two', 'after-create index.lock', 'rev-parse HEAD',
                          stdin=b'y\n' * 5, pause_candidate=True, held=['index.lock'], receipt=change,
                          success=(False, True), expected_status=128)
                check(not r.errors and len(receipts) == 1, r.errors)
                stat, data, expected = receipts[0]
                check(os.path.samestat(stat, one.stat()) and one.stat().st_mode == stat.st_mode, case)
                check(one.read_bytes() == data and index.read_bytes() == expected, case)
                if case == 'resolve':
                    check(not r.git('ls-files -u') and r.git('show :one') == b'peer resolution', case)
                else:
                    check(r.git('ls-files -u') == stages and not r.git('ls-files --resolve-undo'), case)
                if case == 'rules':
                    check((r.dot/'info/attributes').read_bytes() == b'one text eol=lf\n', case)
                check(os.path.samestat(sibling, two.stat()) and two.read_bytes() == b'unsaved sibling\n', case)
                check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
                r.git('fsck --strict')
                print('resolution mode peer', table, binary, case, 'PASS')


def patch_mode_peers(base, trace):
    for table in (False, True):
        for case in ('chmod', 'replace', 'index', 'split-chmod', 'split-replace', 'split-index',
                     'binary-chmod', 'binary-replace', 'binary-index',
                     'wide-chmod', 'wide-replace', 'wide-index', 'wide-rules'):
            r = Repo(base/str(table)/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            split = case.startswith('split-')
            binary = case.startswith('binary-')
            wide = case.startswith('wide-')
            action = case.rsplit('-', 1)[-1]
            r.git('config core.filemode true')
            one, two = r.root/'one', r.root/'two'
            one.chmod(0o755)
            if wide:
                (r.dot/'info/attributes').write_bytes(b'one working-tree-encoding=UTF-16LE\n')
                one.write_bytes('unsaved wide\n'.encode('utf-16le'))
            two.write_bytes(b'unsaved edit\n')
            r.git('add one two')
            saved = two.stat()
            if action == 'index':
                r.git('update-index --chmod=-x one')
                peer = (r.dot/'index').read_bytes()
                r.git('add one')
            if split or binary:
                staged = b'pending\0binary\n' if binary else b'pending staged bytes\n'
                one.write_bytes(staged)
                r.git('add one')
                one.write_bytes(b'unsaved\0binary\n' if binary else b'one\n')
            before = (r.dot/'index').read_bytes()
            receipts = []

            def change():
                check((r.dot/'index').read_bytes() == before and one.stat().st_mode & 0o100, case)
                if action == 'chmod':
                    one.chmod(0o644)
                elif action == 'replace':
                    replacement = r.root/'replacement'
                    replacement.write_bytes(b'peer bytes\n')
                    replacement.chmod(0o755)
                    replacement.replace(one)
                elif action == 'rules':
                    (r.dot/'info/attributes').write_bytes(b'one text eol=lf\n')
                else:
                    (r.dot/'peer').write_bytes(peer)
                    (r.dot/'peer').replace(r.dot/'index')
                receipts.append((one.stat(), one.read_bytes(), (r.dot/'index').read_bytes()))

            cmd = '-c core.abbrev=no restore -SWps HEAD^0' if binary else 'checkout -p HEAD'
            r.overlap(cmd + ' -- one two', 'after-create index.lock', 'rev-parse HEAD',
                      stdin=b'y\ny\ny\n' if binary or wide else b'y\ny\n', pause_candidate=True, held=['index.lock'], receipt=change,
                      success=(False, True), expected_status=128)
            check(not r.errors and len(receipts) == 1, r.errors)
            stat, data, index = receipts[0]
            check(os.path.samestat(stat, one.stat()) and stat.st_mode == one.stat().st_mode, case)
            check(one.read_bytes() == data and (r.dot/'index').read_bytes() == index, case)
            if split or binary:
                check(r.git('show :one') == (b'one' if action == 'index' else staged.rstrip(b'\n')), case)
            if wide:
                check(r.git('show :one') == b'unsaved wide', case)
            if action == 'rules':
                check((r.dot/'info/attributes').read_bytes() == b'one text eol=lf\n', case)
            check(os.path.samestat(saved, two.stat()) and two.read_bytes() == b'unsaved edit\n', case)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')
            print('patch mode peer', table, case, 'PASS')


def binary_deletion_peers(base, trace):
    for table in (False, True):
        for command, forward, combined in (('checkout -p', False, False), ('restore -ps HEAD^0', True, False),
                                           ('checkout -p HEAD', False, True), ('restore -SWps HEAD^0', True, True)):
            r = Repo(base/str(table)/str(combined)/str(forward), FORI, trace, table,
                     algorithm='sha256' if table else 'sha1')
            one, two = r.root/'one', r.root/'two'
            one.write_bytes(b'original\0binary\n')
            r.git('add one')
            r.git('commit -qm binary')
            if forward:
                r.git('update-index --force-remove one')
                r.git('commit -qm absent')
                r.git('add one')
            else:
                one.unlink()
            two.write_bytes(b'unsaved edit\n')
            if combined:
                r.git('add two')
                if forward:
                    one.write_bytes(b'unstaged\0binary\n')
            before = (r.dot/'index').read_bytes()
            receipts = []

            def replace():
                check(one.exists() == forward and (r.dot/'index').read_bytes() == before, forward)
                peer = r.root/'peer'
                peer.write_bytes(b'peer\0replacement\n')
                peer.replace(one)
                receipts.append(one.stat())

            answers = b'y\ny\ny\n' if combined else b'y\ny\n'
            r.overlap(f'-c core.abbrev=no {command} -- one two', 'after-create index.lock', 'rev-parse HEAD',
                      stdin=answers, pause_candidate=True, held=['index.lock'], receipt=replace,
                      success=(False, True), expected_status=128)
            check(not r.errors and len(receipts) == 1, r.errors)
            check(os.path.samestat(receipts[0], one.stat()) and one.read_bytes() == b'peer\0replacement\n', command)
            check(two.read_bytes() == b'unsaved edit\n' and (r.dot/'index').read_bytes() == before, command)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), command)
            r.git('fsck --strict')
            print('binary deletion', table, command, 'PASS peer preserved')


def binary_patch_peers(base, trace):
    for command in ('checkout', 'reset', 'restore'):
        reset = command == 'reset'
        r = Repo(base/command, FORI, trace, reset, algorithm='sha256' if reset else 'sha1')
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'binary\0edit\n')
        two.write_bytes(b'local edit\n')
        if reset:
            r.git('add one two')
        index = r.dot/'index'
        before = index.read_bytes()
        receipt = []

        def replace():
            check(index.read_bytes() == before and two.read_bytes() == b'local edit\n', command)
            peer = r.root/'peer'
            peer.write_bytes(b'peer\0replacement\n')
            peer.replace(one)
            receipt.append(one.stat())

        r.overlap(f'{command} -p -- one two', 'after-create index.lock', 'rev-parse HEAD',
                  stdin=b'y\n', pause_candidate=True, held=['index.lock'], receipt=replace)
        check(not r.errors and len(receipt) == 1, (command, r.errors))
        check(os.path.samestat(receipt[0], one.stat()) and one.read_bytes() == b'peer\0replacement\n', command)
        check(r.git('show :one') == (b'binary\0edit' if reset else b'one'), command)
        check(two.read_bytes() == (b'local edit\n' if reset else b'two\n') and r.git('show :two') == b'two', command)
        check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), command)
        r.git('fsck --strict')


def corrected_patch_peers(base, trace):
    # Correction reproduces the original worktree bytes, but must still check the pinned inode.
    for table in (False, True):
        for dispute in ('control', 'file', 'index'):
            r = Repo(base/str(table)/dispute, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            path, index = r.root/'one', r.dot/'index'
            path.write_bytes(b'line \n')
            r.git('add one')
            r.git('commit -qm original')
            clean = index.read_bytes()
            path.write_bytes(b'line\n')
            r.git('add one')
            before = index.read_bytes()
            receipt = []

            def replace():
                check(index.read_bytes() == before and path.read_bytes() == b'line\n', dispute)
                if dispute != 'control':
                    peer = r.root/'peer'
                    peer.write_bytes(clean if dispute == 'index' else b'peer edits\n')
                    peer.replace(index if dispute == 'index' else path)
                receipt.append((path.stat(), index.stat()))

            with path.open('rb'):
                r.overlap('-c apply.whitespace=fix checkout -p HEAD -- one', 'after-create index.lock',
                          'rev-parse HEAD', stdin=b'y\n', pause_candidate=True, held=['index.lock'], receipt=replace,
                          success=(dispute == 'control', True), expected_status=0 if dispute == 'control' else 128)
                check(not r.errors and len(receipt) == 1, (dispute, r.errors))
                file_stat, index_stat = receipt[0]
                check(os.path.samestat(file_stat, path.stat()) == (dispute != 'control'), dispute)
            check(path.read_bytes() == (b'peer edits\n' if dispute == 'file' else b'line\n'), dispute)
            if dispute != 'control':
                check(os.path.samestat(index_stat, index.stat()), dispute)
                check(index.read_bytes() == (clean if dispute == 'index' else before), dispute)
            else:
                check(r.git('show :one') == b'line', dispute)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), dispute)
            r.git('fsck --strict')


def manual_patch_peers(base, trace):
    for command in ('checkout', 'reset'):
        for case in ('index', 'control', 'worktree'):
            if case == 'worktree' and command == 'reset':
                continue
            reset = command == 'reset'
            r = Repo(base/command/case, FORI, trace, reset, algorithm='sha256' if reset else 'sha1')
            index = r.dot/'index'
            one, two = r.root/'one', r.root/'two'
            clean = index.read_bytes()
            for path in (one, two):
                path.write_bytes(b'edited\n')
            r.git('add one two')
            staged = index.read_bytes()
            if not reset:
                r.git('reset -q -- one two')
            before = index.read_bytes()
            original = one.stat(), two.stat()
            receipt = []

            def edit():
                check(index.read_bytes() == before and one.read_bytes() == two.read_bytes() == b'edited\n', case)
                if case == 'index':
                    peer = r.dot/'replacement'
                    peer.write_bytes(clean if reset else staged)
                    peer.replace(index)
                if case == 'worktree':
                    two.write_bytes(b'peer edits\n')
                receipt.append((index.stat(), index.read_bytes(), two.stat()))

            # Initially accept both files, then retract the first selection.
            r.overlap(f'{command} -p --no-auto-advance -- one two', 'after-create index.lock', 'rev-parse HEAD',
                      stdin=b'y\n>\ny\n<\nn\nq\n', pause_candidate=True, held=['index.lock'],
                      receipt=edit, success=(case == 'control', True))
            check(not r.errors and len(receipt) == 1, (command, case, r.errors))
            stat, data, second = receipt[0]
            check(os.path.samestat(one.stat(), original[0]) and one.read_bytes() == b'edited\n', case)
            if case != 'control':
                check(os.path.samestat(index.stat(), stat) and index.read_bytes() == data, case)
                check(os.path.samestat(two.stat(), second), case)
                check(two.read_bytes() == (b'peer edits\n' if case == 'worktree' else b'edited\n'), case)
            elif reset:
                check(r.git('show :one') == b'edited' and r.git('show :two') == b'two', case)
                check(os.path.samestat(two.stat(), original[1]) and two.read_bytes() == b'edited\n', case)
            else:
                check(two.read_bytes() == b'two\n' and r.git('show :one') == b'one', case)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')


def patch_filters(base, trace):
    for case in ('rules', 'new-rule', 'failure', 'peer', 'index', 'process'):
        r = Repo(base/case, FORI, trace, False)
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'first edit\n')
        two.write_bytes(b'second edit\n')
        rules = r.dot/'info/attributes'
        if case != 'new-rule':
            rules.write_text('* filter=view\n')
        r.git('config filter.view.required true')
        r.git('config filter.view.clean cat')
        action = {'failure': 'exit 1', 'peer': 'echo peer >one',
                  'index': 'cp .git/index .git/new && mv .git/new .git/index'}.get(case, ':')
        script = f'echo %f >>.git/calls; if test %f = two; then {action}; fi; cat'
        r.git(['config', 'filter.view.smudge', script])
        before = (r.dot/'index').read_bytes()
        cmd = 'restore -p -- one two'
        answers = b'y\ny\n'
        calls = r.dot/'calls'
        if case in ('rules', 'new-rule'):
            r.overlap(cmd, 'after-create index.lock', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
                      held=['index.lock'], receipt=lambda: rules.write_text('* text eol=crlf\n'), success=(False, True))
            check(not r.errors and not calls.exists(), (case, r.errors))
        else:
            if case == 'process':
                r.git(['config', 'filter.view.process', 'echo started >>.git/calls; exit 1'])
            p = r.run(cmd, answers, exe=FORI)
            check(p.returncode == 128, (case, p.stderr))
            if case == 'process':
                check(not calls.exists() and not p.stdout, case)
            else:
                check(calls.read_text().splitlines() == ['one', 'two'], case)
        check(one.read_bytes() == (b'peer\n' if case == 'peer' else b'first edit\n'), case)
        check(two.read_bytes() == b'second edit\n' and (r.dot/'index').read_bytes() == before, case)
        check(not (r.dot/'index.lock').exists(), case)
        r.git('fsck --strict')


def folded_interruption(base, trace):
    for reverse, obstruct in ((False, False), (True, False), (False, True)):
        r = Repo(base/str(reverse)/str(obstruct), FORI, trace, reverse, algorithm='sha256' if reverse else 'sha1')
        file = r.root/'outer/Fold'
        file.parent.mkdir()
        file.write_bytes(b'file\n')
        direction = 'sha256-reftable file-to-directory' if reverse else 'sha1-files directory-to-file'
        case = 'obstruction' if obstruct else 'SIGKILL'
        if not (r.root/'outer/fold').exists():
            print('folded interruption', direction, case, 'SKIP distinct names', flush=True)
            continue
        check((r.root/'outer/fold').samefile(file), direction)
        r.git('add .')
        r.git('commit -qm file')
        r.git('switch -qc directory')
        r.git('rm outer/Fold')
        child = r.root/'outer/fold/deep/sub/file'
        child.parent.mkdir(parents=True)
        child.write_bytes(b'child\n')
        r.git('add .')
        r.git('commit -qm directory')
        if reverse:
            r.git('switch -q main')
        source = file if reverse else child
        before, body = source.stat(), source.read_bytes()
        head, index = r.oid(), (r.dot/'index').read_bytes()
        cmd = 'switch directory' if reverse else 'checkout main'
        gates = r.base/'moves'
        gates.mkdir()
        env = dict(r.env, **r.trace, OV_MOVE_DIR=str(gates))
        saved = None
        peer = child.parent/'extra'
        with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as proc:
            try:
                deadline = time.monotonic() + TIMEOUT
                while proc.poll() is None and (saved is None or obstruct):
                    check(time.monotonic() < deadline, cmd)
                    for marker in gates.iterdir():
                        if saved is None and marker.name.startswith('rename-after-') and Path(os.readlink(marker)).name.isdigit():
                            saved, = r.dot.glob('.fori-stage-*/*')
                            check(not source.exists() and (r.dot/'index.lock').exists(), cmd)
                            check(os.path.samestat(before, saved.stat()) and saved.read_bytes() == body, cmd)
                            if not obstruct:
                                break
                            peer.write_bytes(b'peer data\n')
                        marker.unlink()
                    time.sleep(.002)
            finally:
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=TIMEOUT)
        check(saved is not None and proc.returncode == (128 if obstruct else -9), (cmd, proc.returncode))
        if obstruct:
            check(peer.read_bytes() == b'peer data\n' and not (r.dot/'index.lock').exists(), cmd)
            check(not list(r.dot.glob('.fori-stage-*')), cmd)
        original = source if obstruct else saved
        check(os.path.samestat(before, original.stat()) and original.read_bytes() == body, cmd)
        check(r.oid() == head and (r.dot/'index').read_bytes() == index, cmd)
        r.git('fsck --strict')
        print('folded interruption', direction, case, 'PASS original preserved', flush=True)


def retirement_editor(r, cmd, edit, link, directory=None):
    # Exclusive descriptor-relative retirement reports a move boundary, not unlink.
    if directory is None:
        first, second, slot = r.root/'one', r.root/'two', '0'
    else:
        first, second = directory/'first', directory/'second'
        slot = '0' if cmd.startswith('sparse-checkout') else '2'
    original = first.lstat()
    head = r.oid('HEAD') if cmd.startswith('sparse-checkout') else r.b
    gates = r.base/'moves'
    gates.mkdir()
    env = dict(r.env, **r.trace, OV_MOVE_DIR=str(gates))
    stopped = False
    with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            proc.stdin.write(b'y\ny\n')
            proc.stdin.close()
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, 'checkout retirement timeout')
                for marker in gates.iterdir():
                    if marker.name.startswith('rename-after-') and Path(os.readlink(marker)).name == slot:
                        check(not stopped and not os.path.lexists(first), 'missed first retirement')
                        saved, = r.dot.glob(f'.fori-stage-*/{slot}')
                        check(os.path.samestat(original, saved.lstat()), cmd)
                        if link:
                            check(os.readlink(saved) == 'two', cmd)
                        else:
                            check(saved.read_bytes() == b'first edit\n', cmd)
                        check(second.read_bytes() == b'second edit\n', cmd)
                        lock = r.dot/'index.lock'
                        held = lock.stat()
                        check(r.git('rev-parse HEAD').decode() == head and os.path.samestat(held, lock.stat()), cmd)
                        edit()
                        stopped = True
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=TIMEOUT)
    check(stopped and proc.returncode == 128 and not list(r.dot.glob('.fori-stage-*')), cmd)
    check(os.path.samestat(original, first.lstat()), (cmd, 'lost original inode'))


def path_editor(base, trace):
    for i, (cmd, change) in enumerate((
        ('restore .', 'replace'),
        ('checkout HEAD -- one two', 'create'),
        ('checkout-index -fu one two', 'link'),
        ('restore -m -- one two', 'conflict'),
        ('reset --hard HEAD', 'create'),
        ('reset --hard HEAD', 'retired'),
        ('switch -f main', 'retired'),
        ('checkout -f main', 'retired'),
        ('read-tree --reset -u HEAD', 'retired'),
        ('restore -- one two', 'retired'),
        ('restore -p -- one two', 'retired'),
        ('checkout -- one two', 'retired'),
        ('restore .', 'retired'),
        ('checkout-index -fu one two', 'retired'),
        ('checkout-index -f one two', 'retired-unlocked'),
        ('restore -m -- one two', 'retired-conflict'),
        ('checkout --conflict=diff3 -- one two', 'retired-link'),
    )):
        r = Repo(base/str(i), FORI, trace, False)
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'first edit\n')
        two.write_bytes(b'second edit\n')
        if change == 'create':
            two.unlink()
        elif change in ('conflict', 'retired-conflict', 'retired-link'):
            if change == 'retired-link':
                one.unlink()
                one.symlink_to('two')
            a, b = r.oid(':one'), r.oid(':two')
            r.git('update-index --force-remove two')
            r.git('update-index --index-info', f'100644 {a} 2\ttwo\n100644 {b} 3\ttwo\n'.encode())
        before = (r.dot/'index').read_bytes()

        def edit():
            if change == 'link':
                two.unlink()
                two.symlink_to('one')
            else:
                two.write_bytes(b'editor after planning\n')

        if change == 'retired-unlocked':
            lock = r.dot/'index.lock'
            lock.write_bytes(b'foreign')
            held = lock.stat()
            retirement_editor(r, cmd, edit, False)
            check(os.path.samestat(held, lock.stat()) and lock.read_bytes() == b'foreign', cmd)
            lock.unlink()
        elif change.startswith('retired'):
            retirement_editor(r, cmd, edit, change == 'retired-link')
        else:
            r.overlap(cmd, 'after-create index.lock', 'rev-parse HEAD', stdin=b'y\ny\n', pause_candidate=True,
                      held=['index.lock'], receipt=edit, success=(False, True))
        check(two.is_symlink() if change == 'link' else two.read_bytes() == b'editor after planning\n', cmd)
        if change == 'retired-link':
            check(os.readlink(one) == 'two', (cmd, 'lost link'))
        else:
            check(one.read_bytes() == b'first edit\n', (cmd, 'partial removal'))
        check((r.dot/'index').read_bytes() == before and r.oid() == r.b, cmd)
        r.verify()
        check(not r.errors, r.errors)


def reset_patterns(base, trace):
    for form in ('--sparse-index', '--no-sparse-index'):
        r = Repo(base/form, FORI, trace, False)
        outside = r.root/'outside'
        outside.mkdir()
        (outside/'file').write_bytes(b'original\n')
        r.git('add .')
        r.git('commit -qm base')
        (outside/'file').write_bytes(b'new\n')
        r.git('commit -qam update')
        r.git(f'sparse-checkout set --cone {form} inside')
        rules = r.dot/'info/sparse-checkout'
        peer = b'/*\n!/*/\n/outside/\n'
        before = (r.dot/'index').read_bytes()
        head = r.oid()
        r.overlap('reset HEAD^ -- outside/file', 'after-create index.lock', 'rev-parse HEAD',
                  pause_candidate=True, held=['index.lock'], receipt=lambda: rules.write_bytes(peer),
                  success=(False, True))
        check((r.dot/'index').read_bytes() == before and r.oid() == head, form)
        check(rules.read_bytes() == peer and not outside.exists(), form)
        r.verify()
        check(not r.errors, r.errors)


def read_tree_patterns(base, trace):
    for change in ('rules', 'edit', 'addition'):
        r = Repo(base/change, FORI, trace, False)
        inside, outside = r.root/'inside', r.root/'outside'
        inside.mkdir()
        outside.mkdir()
        a, b, c = inside/'a', inside/'b', outside/'c'
        for path in (a, b, c):
            path.write_bytes(b'tracked\n')
        r.git('add .')
        r.git('commit -qm sparse')
        flag = '--no-sparse-index' if change == 'addition' else '--sparse-index'
        r.git(f'sparse-checkout set --cone {flag} inside')
        rules = r.dot/'info/sparse-checkout'
        original = rules.read_bytes()
        rules.write_bytes(b'/*\n!/*/\n' + (b'/outside/\n' if change == 'addition' else b''))
        before = (r.dot/'index').read_bytes()

        def edit():
            if change == 'rules':
                rules.write_bytes(original)
            elif change == 'edit':
                b.write_bytes(b'peer')
            else:
                outside.mkdir()
                c.write_bytes(b'peer')

        r.overlap('read-tree -mu HEAD', 'after-create index.lock', 'rev-parse HEAD',
                  pause_candidate=True, held=['index.lock'], receipt=edit, success=(False, True))
        check((r.dot/'index').read_bytes() == before and a.read_bytes() == b'tracked\n', change)
        check(b.read_bytes() == (b'peer' if change == 'edit' else b'tracked\n'), change)
        if change == 'rules':
            check(rules.read_bytes() == original, change)
        if change == 'addition':
            check(c.read_bytes() == b'peer', change)
        r.verify()
        check(not r.errors, r.errors)


def sparse_exclusions(base, trace):
    seed = Repo(base/'seed', FORI, trace, True, algorithm='sha256')
    for name in ('p/out', 'p/in', 'incoming'):
        d = seed.root/name
        d.mkdir(parents=True)
        (d/'tracked').write_bytes(name.encode() + b'\n')
    seed.git('add p incoming')
    seed.git('commit -qm sparse')
    seed.git('sparse-checkout set --no-sparse-index p/in')
    for kind in ('info', 'global', 'ancestor', 'new', 'config', 'patterns', 'absent', 'symlink', 'retired'):
        for early in (True, False):
            r = Repo(base/f'{kind}-{early}', FORI, trace, True, seed=seed)
            d = r.root/'p/out'
            d.mkdir()
            local = d/'local'
            local.write_bytes(b'private\n')
            original = local.lstat()
            before = (r.dot/'index').read_bytes()
            info, patterns = r.dot/'info/exclude', r.dot/'info/sparse-checkout'
            ancestor = r.root/'p/.gitignore'
            source = info
            peer = b'!local\n'
            cmd = 'sparse-checkout reapply'
            if kind in ('patterns', 'absent', 'symlink'):
                cmd = 'sparse-checkout add incoming' if kind == 'patterns' else 'sparse-checkout set incoming p/in'
                info.write_bytes(b'local\n')
                source, peer = patterns, b'/*\n'
                if kind == 'absent':
                    patterns.unlink()
            else:
                patterns.write_bytes(b'/*\n!/*/\n/p/\n!/p/*/\n/p/in/\n/incoming/\n')
                if kind in ('global', 'config'):
                    source = r.dot/'global-ignore'
                    r.git('config core.excludesFile .git/global-ignore')
                elif kind == 'ancestor':
                    source = ancestor
                source.write_bytes(b'local\n')
                if kind == 'new':
                    source = ancestor
                if kind == 'retired':
                    source = d/'.gitignore'
                    source.write_bytes(b'*\n')
                if kind == 'config':
                    source = r.dot/'config'
                    peer = source.read_bytes() + b'\n[core]\n excludesFile = .git/other-ignore\n'

            def edit():
                check(local.exists() == early, (kind, early))
                if kind == 'symlink':
                    source.rename(source.with_name('saved'))
                    source.symlink_to('saved')
                else:
                    if kind == 'retired' and not early:
                        d.mkdir()
                    source.write_bytes(peer)

            point = 'after-create index.lock' if early else 'create tracked'
            held = ['index.lock']
            if not early and kind in ('patterns', 'absent', 'symlink'):
                held.append('info/sparse-checkout.lock')
            status = r.overlap(cmd, point, 'rev-parse HEAD', pause_candidate=True,
                               held=held, receipt=edit, success=(False, True))
            check(status == (128, 0) and not r.errors, (kind, early, status, r.errors))
            check(source.is_symlink() if kind == 'symlink' else source.read_bytes() == peer, kind)
            if kind == 'retired' and not early:
                saved = list(r.dot.glob('.fori-stage-*/*'))
                check(not local.exists() and sorted(f.read_bytes() for f in saved) == [b'*\n', b'private\n'], kind)
                check(all(os.fsencode(f) in r.gated_stderr for f in saved), kind)
            else:
                check(local.read_bytes() == b'private\n' and os.path.samestat(original, local.lstat()), kind)
                check(not list(r.dot.glob('.fori-stage-*')), kind)
            check((r.dot/'index').read_bytes() == before and not (r.root/'incoming/tracked').exists(), kind)
            r.verify()
            check(not r.errors, r.errors)


def sparse_clean_config(base, trace):
    for kind, setting in [('force', b'[clean]\nrequireForce = true'), ('case', b'[core]\nignoreCase = false'),
                          ('cone', b'[core]\nsparseCheckoutCone = false'), ('disable', b'[core]\nsparseCheckout = false')]:
        r = Repo(base/kind, FORI, trace, False)
        d = r.root/'outside'
        d.mkdir()
        (d/'tracked').write_bytes(b'tracked\n')
        r.git('add outside')
        r.git('commit -qm outside')
        r.git('sparse-checkout set --no-sparse-index inside')
        r.git('config core.ignoreCase true')
        r.git('config clean.requireForce false')
        d.mkdir()
        for name in ('first', 'second'):
            (d/name).write_bytes(name.encode() + b' edit\n')
        config = r.dot/'config.worktree'
        peer = config.read_bytes() + b'\n' + setting + b'\n'
        before = (r.dot/'index').read_bytes()
        retirement_editor(r, 'sparse-checkout clean', lambda: config.write_bytes(peer), False, d)
        check(config.read_bytes() == peer and (r.dot/'index').read_bytes() == before, kind)
        check((d/'first').read_bytes() == b'first edit\n' and (d/'second').read_bytes() == b'second edit\n', kind)
        r.verify()
        check(not r.errors, r.errors)


def sparse_patterns(base, trace):
    for i, cmd in enumerate(('sparse-checkout clean -f', 'sparse-checkout reapply')):
        for late in (False, True):
            r = Repo(base/f'{i}-{late}', FORI, trace, False)
            d = r.root/'outside'
            d.mkdir()
            (d/'tracked').write_bytes(b'tracked\n')
            r.git('add outside')
            r.git('commit -qm outside')
            r.git('sparse-checkout set --no-sparse-index inside')
            (r.dot/'info/exclude').write_bytes(b'outside/\n')
            d.mkdir()
            first, second = d/'first', d/'second'
            first.write_bytes(b'first edit\n')
            second.write_bytes(b'second edit\n')
            original = first.lstat(), second.lstat()
            before = (r.dot/'index').read_bytes()
            patterns = r.dot/'info/sparse-checkout'

            def edit():
                patterns.write_bytes(b'/*\n')

            if late:
                retirement_editor(r, cmd, edit, False, d)
            else:
                status = r.overlap(cmd, 'after-create index.lock', 'rev-parse HEAD', pause_candidate=True,
                                   held=['index.lock'], receipt=edit, success=(False, True))
                check(status == (128, 0), (cmd, status))
            check(patterns.read_bytes() == b'/*\n' and (r.dot/'index').read_bytes() == before, cmd)
            check(first.read_bytes() == b'first edit\n' and second.read_bytes() == b'second edit\n', cmd)
            check(all(os.path.samestat(old, f.lstat()) for old, f in zip(original, (first, second))), cmd)
            r.verify()
            check(not r.errors, r.errors)


def checkout_exclusions(base, trace):
    for kind in ('file', 'directory', 'parent'):
        for source in ('info', 'root', 'config', 'peer', 'equivalent'):
            r = Repo(base/kind/source, FORI, trace, False)
            r.git('switch -qc target')
            target = r.root/('incoming/deep/file' if kind == 'parent' else 'incoming')
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(b'target\n')
            two = r.root/'two'
            two.write_bytes(b'target two\n')
            r.git('add .')
            r.git('commit -qm target')
            r.git('switch -q main')
            path = r.root/('incoming/sub/private' if kind == 'directory' else 'incoming')
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b'ignored edit\n')
            if source not in ('root', 'peer'):
                two.write_bytes(b'local two\n')
            before = (r.dot/'index').read_bytes(), two.read_bytes(), path.stat()
            rules = {'root': r.root/'.gitignore', 'config': r.dot/'global'}.get(source, r.dot/'info/exclude')
            rules.write_bytes(b'incoming\n')
            if source == 'config':
                r.git('config core.excludesFile .git/global')

            def peer():
                check(os.path.samestat(before[2], path.stat()) and path.read_bytes() == b'ignored edit\n', kind)
                if source == 'config':
                    r.git('config --unset core.excludesFile')
                elif source == 'peer':
                    path.write_bytes(b'peer replacement\n')
                elif source == 'equivalent':
                    rules.write_bytes(b'incoming\n# still ignored\n')
                else:
                    rules.write_bytes(b'!incoming\n')

            success = source == 'equivalent'
            cmd = 'switch target' if source in ('root', 'peer') else 'switch --discard-changes target'
            status = r.overlap(cmd, 'after-create index.lock', 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=peer, success=(success, True))
            check(status == (0 if success else 128, 0) and not r.errors, (kind, source, status, r.errors))
            if success:
                check(r.oid() == r.oid('target') and target.read_bytes() == b'target\n', kind)
            else:
                check(r.oid() == r.b and (r.dot/'index').read_bytes() == before[0], kind)
                check(two.read_bytes() == before[1] and os.path.samestat(before[2], path.stat()), kind)
                check(path.read_bytes() == (b'peer replacement\n' if source == 'peer' else b'ignored edit\n'), kind)
                if source in ('info', 'root'):
                    check(rules.read_bytes() == b'!incoming\n', kind)
                if source == 'config':
                    check(r.run('config --get core.excludesFile').returncode == 1, kind)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), kind)
            r.git('fsck --strict')


def directory_editor(base, trace):
    for i, cmd in enumerate(('reset --hard HEAD', 'checkout-index -fu two',
                             'sparse-checkout clean -f', 'sparse-checkout reapply')):
        r = Repo(base/str(i), FORI, trace, False)
        if cmd.startswith('sparse-checkout'):
            directory = r.root/'outside'
            directory.mkdir()
            (directory/'tracked').write_bytes(b'tracked\n')
            r.git('add outside')
            r.git('commit -qm outside')
            r.git('sparse-checkout set --no-sparse-index inside')
            (r.dot/'info/exclude').write_bytes(b'outside/\n')
        else:
            directory = r.root/'two'
            directory.unlink()
        directory.mkdir()
        (directory/'first').write_bytes(b'first edit\n')
        (directory/'second').write_bytes(b'second edit\n')
        before = (r.dot/'index').read_bytes()
        def edit():
            (directory/'second').write_bytes(b'peer')

        retirement_editor(r, cmd, edit, False, directory)
        check((directory/'first').read_bytes() == b'first edit\n', cmd)
        check((directory/'second').read_bytes() == b'peer', cmd)
        check((r.dot/'index').read_bytes() == before, cmd)
        r.verify()
        check(not r.errors, r.errors)


def main():
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        trace = build_trace(root)
        for exe in (FORI, GIT):
            require_dynamic(exe, trace, root)
        sparse_clean_config(root/'clean-config', trace)
        sparse_exclusions(root/'exclusions', trace)
        print('Sparse cleanup rechecked ignore sources and preserved concurrent pattern edits')
        sparse_patterns(root/'patterns', trace)
        print('Sparse cleanup kept excluded files when patterns changed before or during removal')
        checkout_exclusions(root/'checkout-exclusions', trace)
        print('Checkout preserved ignored inputs when peers withdrew exclusion rules or edited files')
        for algorithm, table in [('sha1', False), ('sha256', True)]:
            previous_list(root/f'previous-list-{algorithm}', trace, algorithm, table)
            source_lists(root/f'source-lists-{algorithm}', trace, algorithm, table)
            filter_source_lists(root/f'filter-source-{algorithm}', trace, algorithm, table)
        directory_editor(root/'directories', trace)
        print('Forced replacements and sparse cleanup kept late directory edits')
        blocked_autostash(root/'blocked-autostash', trace)
        intent_patch_peers(root/'intent-patch', trace)
        print('Interactive intent-to-add selections preserved peer indexes and worktree edits')
        empty_patch_peers(root/'empty-patch', trace)
        print('Interactive empty additions and deletions preserved disputed paths and indexes')
        resolution_peers(root/'resolution', trace)
        patch_name_peers(root/'patch-names', trace)
        print('Interactive patch labels distinguished escaped names while preserving peer edits')
        binary_patch_peers(root/'binary-patch', trace)
        structural_resolution_peers(root/'structural-resolution', trace)
        resolution_mode_peers(root/'resolution-mode', trace)
        patch_mode_peers(root/'patch-mode', trace)
        binary_deletion_peers(root/'binary-deletion', trace)
        print('Interactive patches left peer replacements of skipped binary files intact')
        corrected_patch_peers(root/'corrected-patch', trace)
        manual_patch_peers(root/'manual-patch', trace)
        print('Manual checkout and reset preserved disputed files and indexes after revisiting hunks')
        patch_filters(root/'patch-filters', trace)
        print('Interactive conversion refused stale rules and preserved peer edits before removal')
        folded_interruption(root/'folded', trace)
        path_editor(root/'paths', trace)
        print('Path checkout kept peer changes before and during removals')
        reset_patterns(root/'reset-patterns', trace)
        print('Sparse reset kept late pattern changes and the original index')
        read_tree_patterns(root/'patterns', trace)
        print('Sparse read-tree kept late rule changes, edits and additions')
        read_tree_editor(root/'read-tree', trace)
        print('Three-tree checkout kept late edits and additions')
        guarded_read_tree(root/'guarded-read', trace)
        print('One-tree updates kept peer index and HEAD changes before planning and under reservation')
        index_stage_refresh(root/'index-stage-refresh', trace)
        print('Conflict stage refresh preserved peer indexes and unsaved files under reservation')
        index_sparse_refresh(root/'index-sparse-refresh', trace)
        print('Sparse checkout-index refresh preserved peer settings and local files')
        read_tree_publication(root/'read-publication', trace)
        print('Read-tree preserved peer index and sparse settings through materialization')
        for algorithm in ('sha1', 'sha256'):
            for table in (False, True):
                base = root / f'{algorithm}-{table}'
                before_head(base / 'late', trace, algorithm, table)
                editor(base / 'editor', trace, algorithm, table)
                for first in (True, False):
                    peers = ('branch -D dest', 'branch -m dest renamed', 'update-ref refs/heads/dest HEAD')
                    for i, peer in enumerate(peers):
                        destination(base / f'{first}-{i}', trace, algorithm, table, first, peer)
        print('Stopped checkouts passed in all four formats')


if __name__ == '__main__':
    main()
