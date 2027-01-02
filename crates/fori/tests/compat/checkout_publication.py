"""Reproduce a blocked retry after checkout wrote files but not the index."""
import errno
import os
import stat
import subprocess
from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
import writers
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic


def path_inputs(base, trace, kind):
    table = kind in ('linked', 'delete', 'checkout-list', 'checkout-optional', 'overlay-both', 'selection-both',
                     'force-tree', 'checkout-source-list', 'cleared-source-list', 'patch-resolution-both',
                     'patch-mode-both', 'patch-mode-text', 'patch-mode-retry', 'patch-mode-wide', 'patch-mode-copy',
                     'patch-mode-empty', 'patch-resolution-binary')
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    names = ('one', 'two')
    if kind == 'patch-names':
        names = ('one "name"', 'two\\name')
        for old, name in zip(('one', 'two'), names):
            seed.git(['mv', old, name])
        seed.git('commit -qm names')
    cmd = {'work': 'restore --source=HEAD -- one two', 'linked': 'checkout -- one two',
           'index': 'restore .', 'delete': 'restore -SW --source=HEAD^ -- dir',
           'restore-list': 'restore --source=HEAD --pathspec-from-file=-',
           'restore-optional': 'restore --source=HEAD --pathspec-fr=:(optional)list --pathspec-fr=:(optional)missing',
           'checkout-optional': 'checkout --pathspec-fi --pathspec-fr=:(optional)list --no-pathspec-fr',
           'overlay-work': 'restore --overlay --source=HEAD .', 'overlay-both': 'restore --overlay -SW .',
           'checkout-list': 'checkout --pathspec-file-nul --pathspec-from-file=-',
           'checkout-source-list': 'checkout marked --pathspec-from-file=-',
           'cleared-source-list': 'checkout --pathspec-fr=- marked one --pathspec-fr= two',
           'missing-source-list': 'checkout marked one two --pathspec-fr=:(optional)missing',
           'restore-source-list': 'restore -SWs marked --pathspec-from-file=-',
           'patch': 'checkout -p -- one two', 'patch-unlock': 'restore -p --source=HEAD -- one two',
           'patch-options': 'checkout -p one -U1 two',
           'patch-list': 'checkout --pathspec-fr -- -p --pathspec-from-file= -- one two',
           'selection-both': 'restore -qSWsabsent --no-source -- one two',
           'force-path': 'checkout one -qf two --no-guess',
           'force-tree': 'checkout HEAD one --force two',
           'patch-selection': 'restore -qSWp --no-st --so HEAD --no-source -- one two',
           'patch-resolution-work': 'restore -ps HEAD -- one two',
           'patch-resolution-both': 'checkout -p HEAD -- one two',
           'patch-resolution-mode': 'restore -ps HEAD -- one two',
           'patch-resolution-binary': '-c core.abbrev=no restore -SWps HEAD^0 -- one two',
           'patch-side': 'checkout -qf2p --no-force -- one two',
           'patch-style': 'restore --conflict diff3 --no-merge -W3p -- one two',
           'patch-manual': 'checkout -p one --no-auto-advance two',
           'patch-mode': 'checkout -p -- one two',
           'patch-mode-both': 'restore -SWp -- one two',
           'patch-mode-filter': ['-c', 'color.ui=always', '-c',
                                 'interactive.diffFilter=echo hit >>.git/runs; sed "s/100644/100755/g"',
                                 'checkout', '-p', 'HEAD', '--', 'one', 'two'],
           'patch-mode-pending': 'checkout -p HEAD -- one two',
           'patch-mode-text': 'restore -SWps HEAD^0 -- one two',
           'patch-mode-binary': '-c core.abbrev=no checkout -p HEAD -- one two',
           'patch-mode-wide': '-c core.abbrev=no checkout -p HEAD -- one two',
           'patch-mode-crlf': 'checkout -p HEAD -- one two',
           'patch-mode-smudge': 'checkout -p HEAD -- one two',
           'patch-mode-inactive': 'checkout -p HEAD -- one two',
           'patch-mode-empty': '-c core.abbrev=no checkout -p HEAD -- one two',
           'patch-mode-copy': '-c core.abbrev=no restore -SWps HEAD^0 -- one two',
           'patch-mode-retry': '-c core.abbrev=no restore -SWps HEAD^0 -- one two',
           'patch-binary': 'restore -p -- one picture two',
           'patch-binary-delete': '-c core.abbrev=no restore -ps HEAD^0 -- one two',
           'patch-binary-both': '-c core.abbrev=no checkout -p HEAD^0 -- one two',
           'patch-binary-fallback': '-c core.abbrev=no restore -SWps HEAD^0 -- one two',
           'patch-binary-wide': '-c core.abbrev=no restore -SWps HEAD^0 -- one two',
           'patch-names': ['checkout', '-p', '--', *names],
           'hard': 'reset --hard HEAD'}[kind]
    if kind.endswith('-optional'):
        (seed.root/'list').write_bytes(b'one\0two\0' if table else b'one\ntwo\n')
        (seed.root/':(optional)list').write_bytes(b'one\n')
    writer = 'reset-hard' if kind == 'hard' else 'restore'
    args = argv(FORI, cmd)
    answers = {'patch': b'y\ny\n', 'patch-unlock': b'y\ny\n', 'patch-options': b'y\ny\ny\n',
               'patch-mode': b'y\ny\n', 'patch-mode-both': b'y\ny\ny\n',
               'patch-mode-binary': b'y\ny\n', 'patch-mode-retry': b'y\ny\ny\n',
               'patch-mode-wide': b'y\ny\n', 'patch-mode-crlf': b'y\ny\ny\n',
               'patch-mode-smudge': b'y\nn\ny\n', 'patch-mode-copy': b'y\ny\n',
               'patch-mode-inactive': b'y\ny\ny\n', 'patch-mode-empty': b'y\ny\n',
               'patch-mode-pending': b'y\ny\n', 'patch-mode-text': b'n\ny\ny\n', 'patch-mode-filter': b'y\ny\ny\n',
               'patch-binary': b'y\ny\n', 'patch-binary-delete': b'y\ny\n',
               'patch-binary-both': b'y\ny\n', 'patch-binary-fallback': b'y\ny\ny\n',
               'patch-binary-wide': b'y\ny\ny\n', 'patch-names': b'y\ny\n', 'patch-list': b'y\ny\n', 'patch-selection': b'y\ny\n',
               'patch-resolution-work': b'y\ny\n', 'patch-resolution-both': b'y\ny\ny\ny\n',
               'patch-resolution-mode': b'y\ny\ny\n', 'patch-resolution-binary': b'y\ny\ny\ny\n',
               'patch-side': b'y\ny\n', 'patch-style': b'y\ny\n',
               'patch-manual': b'n\n>\ny\n<\ny\nq\n', 'restore-list': b'two\r\n"\\157ne"\n',
               'checkout-list': b'two\0one\0'}.get(kind, b'')
    if kind.endswith('-source-list'):
        seed.git('tag -m marked marked')
        answers = b'two\none\n'
    if kind == 'delete':
        names = ('dir/a', 'dir/b')
        (seed.root/'dir').mkdir()
        for name in names:
            (seed.root/name).write_bytes(b'tracked\n')
        seed.git('add dir')
        seed.git('commit -qm additions')
    if kind in ('index', 'hard'):
        (seed.dot/'info/attributes').write_bytes(b'* text eol=crlf\n')
    extra = {'patch-options': '-U1', 'patch-manual': '--no-auto-advance', 'patch-binary': 'picture'}.get(kind)
    if kind == 'patch-binary':
        (seed.dot/'info/attributes').write_bytes(b'picture -diff\n')
    binary_delete = kind in ('patch-binary-delete', 'patch-binary-both', 'patch-binary-fallback', 'patch-binary-wide')
    if binary_delete:
        seed.git('update-index --force-remove one')
        seed.git('commit -qm absent')
        if kind == 'patch-binary-wide':
            (seed.dot/'info/attributes').write_bytes(b'one -diff working-tree-encoding=UTF-16LE\n')
            (seed.root/'one').write_bytes('one\n'.encode('utf-16le'))
        if kind == 'patch-binary-both':
            (seed.root/'one').write_bytes(b'unsaved\0binary\n')
        seed.git('add one')
        if kind != 'patch-binary-delete':
            (seed.root/'two').write_bytes(b'unsaved second\n')
            seed.git('add two')
    if kind.startswith('overlay-'):
        extra = 'added'
    if kind == 'patch-selection':
        extra = '--no-st'
    if kind in ('force-path', 'force-tree'):
        extra = '-qf' if kind == 'force-path' else '--force'
    resolution_mode = kind in ('patch-resolution-mode', 'patch-resolution-binary')
    if kind.startswith('patch-resolution-'):
        ours, theirs = seed.oid(':one'), seed.oid(':two')
        seed.git('update-index --force-remove one')
        seed.git('update-index --index-info', f'100644 {ours} 2\tone\n100644 {theirs} 3\tone\n'.encode())
        stages = seed.git('ls-files -u')
        check(len(stages.splitlines()) == 2, stages)
    if kind in ('patch-side', 'patch-style'):
        extra = '--no-force' if kind == 'patch-side' else 'diff3'
    if extra:
        (seed.root/extra).write_bytes(b'staged addition\n')
        seed.git(f'add -- {extra}')
        (seed.root/extra).write_bytes(b'unsaved addition\n')
    if kind in ('patch-unlock', 'selection-both', 'force-tree') or kind.endswith('-source-list'):
        for name in names:
            (seed.root/name).write_bytes(b'other staged content\n')
        seed.git('add one two')

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        a, b = [r.root/n for n in names]
        r.env.update(OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        if kind == 'patch-binary-wide':
            a.write_bytes('unsaved wide edit\n'.encode('utf-16le'))
        else:
            a.write_bytes(b'unsaved\0binary\n' if binary_delete else b'unsaved first\n')
        if kind in ('linked', 'checkout-list', 'checkout-optional', 'overlay-both', 'selection-both', 'force-tree',
                    'cleared-source-list'):
            b.unlink()
            os.link(a, b)
        else:
            b.write_bytes(b'unsaved second\n')
        if resolution_mode or kind.startswith('patch-mode'):
            r.git('config core.filemode true')
            if kind == 'patch-mode':
                a.write_bytes(b'one\n')
            a.chmod(0o755)
            if kind in ('patch-mode-binary', 'patch-mode-retry', 'patch-resolution-binary'):
                a.write_bytes(b'pending\0binary\n')
            if kind == 'patch-mode-inactive':
                (r.dot/'info/attributes').write_bytes(b'one filter=view\n')
            if kind == 'patch-mode-empty':
                (r.dot/'info/attributes').write_bytes(b'one filter=view -diff\n')
                r.git(['config', 'filter.view.smudge', ''])
                a.write_bytes(b'pending\0binary\n')
            if kind in ('patch-mode-copy', 'patch-mode-smudge'):
                copy = kind == 'patch-mode-copy'
                attrs = b'one filter=view -diff\n' if copy else b'one filter=view text eol=crlf\n'
                (r.dot/'info/attributes').write_bytes(attrs)
                body = 'cat' if copy else 'sed "s/^/view:/"'
                r.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tee .git/input | ' + body])
                a.write_bytes(b'pending\0binary\n' if copy else b'unsaved first\r\n')
            if kind == 'patch-mode-wide':
                (r.dot/'info/attributes').write_bytes(b'one -diff working-tree-encoding=UTF-16LE\n')
                a.write_bytes('pending wide\n'.encode('utf-16le'))
            if kind == 'patch-mode-crlf':
                (r.dot/'info/attributes').write_bytes(b'one text eol=crlf\n')
                a.write_bytes(b'unsaved first\r\n')
            if not resolution_mode and kind != 'patch-mode':
                r.git('add one two')
            if kind == 'patch-mode-retry':
                a.write_bytes(b'unsaved\0edit\n')
            if kind == 'patch-mode-pending':
                a.write_bytes(b'one\n')
            if kind == 'patch-mode-text':
                r.git('update-index --chmod=-x one')
        return r, (a, b)

    control, outputs = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, writer)
    check(not p.returncode and not list(control.dot.glob('.fori-stage-*')), (cmd, p.stderr))
    if kind == 'delete':
        check(not (control.root/'dir').exists(), cmd)
    elif binary_delete:
        check(not outputs[0].exists() and outputs[1].read_bytes() == b'two\n', cmd)
        if kind == 'patch-binary-both':
            check(not control.git('ls-files one') and not p.stderr, p)
        else:
            check(control.git('show :one') == b'one', cmd)
        if kind in ('patch-binary-fallback', 'patch-binary-wide'):
            check(b'Apply them to the worktree anyway?' in p.stdout and b'does not match' in p.stderr, p)
        check(control.git('show :two') == b'two', cmd)
    elif kind in ('patch-mode-smudge', 'patch-mode-copy'):
        copy = kind == 'patch-mode-copy'
        expected = b'one\n' if copy else b'view:unsaved first\r\n'
        check([path.read_bytes() for path in outputs] == [expected, b'two\n'], cmd)
        check((control.dot/'calls').read_bytes() == b'one\n', p)
        check((control.dot/'input').read_bytes() == (b'one\n' if copy else b'unsaved first\r\n'), p)
        check(control.git('diff-files --name-only') == (b'' if copy else b'one'), cmd)
    elif kind in ('patch-mode-wide', 'patch-mode-crlf'):
        expected = 'one\n'.encode('utf-16le') if kind == 'patch-mode-wide' else b'one\r\n'
        check([path.read_bytes() for path in outputs] == [expected, b'two\n'], cmd)
        check(not control.git('diff-files --name-only'), cmd)
    else:
        ending = b'\r\n' if kind in ('index', 'hard') else b'\n'
        check([path.read_bytes() for path in outputs] == [b'one' + ending, b'two' + ending], cmd)
    first, second = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    if kind.startswith('patch-mode'):
        if kind == 'patch-mode-retry':
            check(b'Apply them to the worktree anyway?' in p.stdout and b'does not match' in p.stderr, p)
            check(b'Apply mode change' in p.stdout and not outputs[0].stat().st_mode & 0o111, p)
        elif kind == 'patch-mode-copy':
            check(b'Apply mode change' in p.stdout and not outputs[0].stat().st_mode & 0o111, p)
        elif kind == 'patch-mode-text':
            check(b'Apply mode change' in p.stdout and outputs[0].stat().st_mode & 0o100, p)
        else:
            check(b'Discard mode change' in p.stdout and not outputs[0].stat().st_mode & 0o111, p)
        if kind == 'patch-mode-filter':
            check((control.dot/'runs').read_bytes() == b'hit\n' and b'old mode 100755' in p.stdout, p)
        staged = {'patch-mode-pending': b'unsaved first', 'patch-mode-smudge': b'unsaved first',
                  'patch-mode-retry': b'pending\0binary'}.get(kind, b'one')
        mode = b'100755 ' if kind == 'patch-mode-retry' else b'100644 '
        check(control.git('ls-files -s one').startswith(mode) and control.git('show :one') == staged, cmd)
    # A mixed batch retires the replacement before the pure deletion.
    order = ('1', '0') if binary_delete else ('0', '1')
    check((first[2], second[2]) == order, sites)
    targets = [second]
    if kind != 'delete':
        written = names[1] if binary_delete else names[0]
        targets.extend(next(s for s in sites if s[0] == op and s[2] == name)
                       for op, name in [('write', written), ('close', names[1])])
    if kind in ('selection-both', 'force-tree') or kind.endswith('-source-list'):
        check([control.git('show :' + name) for name in names] == [b'one', b'two'], cmd)
    if kind.startswith('patch-resolution-'):
        check(control.git('ls-files -u') == stages and not control.git('ls-files --resolve-undo'), cmd)
    if resolution_mode:
        check(not outputs[0].stat().st_mode & 0o111, cmd)
        if kind == 'patch-resolution-binary':
            check(b'one: does not exist in index' in p.stderr and b'Apply them to the worktree anyway?' in p.stdout, p)
    if binary_delete or resolution_mode or kind.startswith('patch-mode') or kind in (
                                 'patch', 'patch-options', 'patch-manual', 'patch-binary', 'patch-names',
                                 'patch-list', 'patch-selection', 'patch-side', 'patch-style',
                                 'patch-resolution-work', 'patch-resolution-both'):
        # Fully restored files publish refreshed stats; mismatched staged blobs still require checked unlock.
        targets.extend(next(s for s in sites if s[0] == op and s[2] == '.git/index.lock') for op in ('write', 'close'))
        targets.append(next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index'))
    elif kind in ('work', 'patch-unlock', 'restore-list', 'restore-optional', 'overlay-work'):
        targets.extend(next(s for s in sites if s[0] == op and s[2] == '.git/index.lock') for op in ('close', 'unlink'))
    else:
        targets.append(next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index'))
    for i, site in enumerate(targets):
        r, paths = prepare(str(i))
        before = (r.dot/'index').read_bytes()
        original = [(path.stat(), path.read_bytes()) for path in paths]
        retained = r.root/extra if extra else None
        identity = retained.stat() if retained else None
        full = site[0] == 'write'
        error = errno.ENOSPC if full else errno.EIO
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), writer, full=full)
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (cmd, site, p.stderr))
        for path, (stat, data) in zip(paths, original):
            check(os.path.samestat(stat, path.stat()) and stat.st_nlink == path.stat().st_nlink, (cmd, site, path))
            check(path.read_bytes() == data, (cmd, site, path))
            if resolution_mode or kind.startswith('patch-mode'):
                check(path.stat().st_mode == stat.st_mode, (cmd, site, path))
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), (cmd, site))
        if identity:
            check(os.path.samestat(identity, retained.stat()) and retained.read_bytes() == b'unsaved addition\n', site)
        if kind in ('patch-mode-smudge', 'patch-mode-copy'):
            check((r.dot/'calls').read_bytes() == b'one\n', site)
            check((r.dot/'input').read_bytes() == (control.dot/'input').read_bytes(), site)
        if kind == 'patch-mode-filter':
            check((r.dot/'runs').read_bytes() == b'hit\n', site)
        r.run(cmd, answers, exe=FORI).check_returncode()
        if kind in ('patch-mode-smudge', 'patch-mode-copy'):
            check((r.dot/'calls').read_bytes() == b'one\none\n', site)
            check((r.dot/'input').read_bytes() == (control.dot/'input').read_bytes(), site)
        if kind == 'patch-mode-filter':
            check((r.dot/'runs').read_bytes() == b'hit\nhit\n', site)
        check(r.git('ls-files -s') == control.git('ls-files -s'), (cmd, site, 'index retry'))
        if identity:
            check(os.path.samestat(identity, retained.stat()) and retained.read_bytes() == b'unsaved addition\n', site)
            check(r.git(f'show :{retained.name}') == b'staged addition', site)
        for path, output in zip(paths, outputs):
            check(path.read_bytes() == output.read_bytes() if output.exists() else not path.exists(), (cmd, site, path))
            if resolution_mode or kind.startswith('patch-mode'):
                check(path.stat().st_mode == output.stat().st_mode, (cmd, site, path))
        r.git('fsck --strict')

    if kind == 'hard':
        closes = [s for s in sites if s[0] == 'close' and s[2] == '.git/AUTO_MERGE.lock']
        check(len(closes) >= 2, sites)
        # These closes follow HEAD publication. Compare the installed state, never replay.
        for site in closes:
            for error in (errno.ENOSPC, errno.EIO):
                r, paths = prepare(f'published-{site[1]}-{error}')
                head = r.oid()
                p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), writer)
                warning = f'warning: HEAD was updated to {head} (previously {head}); do not retry'.encode()
                check(p.returncode == 128 and warning in p.stderr and b'cannot close' in p.stderr, (site, p.stderr))
                check(r.oid() == r.oid('ORIG_HEAD') == head and not list(r.dot.glob('.fori-stage-*')), site)
                for name in ('HEAD', 'ORIG_HEAD', 'refs/heads/main', 'logs/HEAD', 'logs/refs/heads/main'):
                    check((r.dot/name).read_bytes() == (control.dot/name).read_bytes(), (site, name))
                check(r.git('for-each-ref') == control.git('for-each-ref'), site)
                check(r.git('ls-files -st') == control.git('ls-files -st'), site)
                check(r.git('reflog --format=%gs HEAD') == control.git('reflog --format=%gs HEAD'), site)
                check([f.read_bytes() for f in paths] == [b'one\r\n', b'two\r\n'], site)
                check(not (r.dot/'AUTO_MERGE').exists() and not r.git('--no-optional-locks status --porcelain'), site)
                writers.check_locks(r)
                r.git('fsck --strict')
    if kind not in ('index', 'hard'):
        return
    r, outputs = prepare('installed')
    site = next(s for s in sites if s[0] == 'unlink' and s[2] == '.git/.fori-stage-#/0')
    # One failure is retried after the same checks; only a lasting one leaves the file.
    p, _ = io_errors.run(trace, r.base, r.root, args, dict(r.env, OV_IO_FULL='1'), answers, (*site, errno.EIO), writer)
    saved = sorted(r.dot.glob('.fori-stage-*/*'))
    check(p.returncode == 128 and b'checkout index was installed' in p.stderr, p.stderr)
    check(len(saved) == 2 and all(os.fsencode(x) in p.stderr for x in saved), p.stderr)
    check([x.read_bytes() for x in saved] == [b'unsaved first\n', b'unsaved second\n']
          and [x.read_bytes() for x in outputs] == [b'one\r\n', b'two\r\n'], site)
    check(r.git('ls-files -s') == control.git('ls-files -s'), site)
    writers.check_locks(r)
    r.git('fsck --strict')

    for case in ('editor', 'index'):
        r, (one, two) = prepare(case)
        index = r.dot/'index'
        before = index.read_bytes()
        old = one.stat(), two.stat()
        log, hit = r.base/'events', r.base/'injected'
        log.touch()
        r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                       OV_IO_NTH='1', OV_IO_LEAF=str(index), OV_IO_ERR=str(errno.EIO))

        peer_stat = None

        def edit():
            nonlocal peer_stat
            check(one.read_bytes() == b'one\r\n' and not two.exists(), 'missed first output')
            if case == 'editor':
                one.write_bytes(b'peer edit\n')
            else:
                peer = r.dot/'peer'
                peer.write_bytes(before)
                peer_stat = peer.stat()
                peer.replace(index)

        status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True,
                           held=['index.lock'], receipt=edit, success=(False, True))
        if kind in ('index', 'hard') and case == 'editor':
            check_early_stop(r, status, hit)
        else:
            check_index_stop(r, status, hit, peer_stat)
        saved = sorted(r.dot.glob('.fori-stage-*/*'))
        check(len(saved) == (1 if case == 'editor' else 2) and index.read_bytes() == before, case)
        check(os.path.samestat(old[0], saved[0].stat()) and saved[0].read_bytes() == b'unsaved first\n', case)
        sibling = two if case == 'editor' else saved[1]
        check(os.path.samestat(old[1], sibling.stat()) and sibling.read_bytes() == b'unsaved second\n', case)
        if case == 'editor':
            check(one.read_bytes() == b'peer edit\n', case)
        else:
            check(one.read_bytes() == b'one\r\n' and two.read_bytes() == b'two\r\n', case)
        writers.check_locks(r)
        r.git('fsck --strict')


def partial_checkout_inputs(base, trace, table):
    from scenarios.switch import DELAY_DRIVER
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    names = ('one', 'two', 'good.delayed', 'omit.delayed')
    for name in names[2:]:
        (seed.root/name).write_bytes(name.encode() + b'\n')
    seed.git('add good.delayed omit.delayed')
    seed.git('commit -qm delayed')
    (seed.dot/'delay.py').write_bytes(DELAY_DRIVER)
    seed.git(['config', 'filter.test.process', 'python3 .git/delay.py'])
    seed.git('config filter.test.required true')
    rules = b'*.delayed filter=test\n'
    (seed.dot/'info/attributes').write_bytes(rules)
    for name in names:
        (seed.root/name).write_bytes(b'pending ' + name.encode() + b'\n')
    before = (seed.dot/'index').read_bytes()

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        return r, {n: (r.root/n).stat() for n in names}

    def original(r, old, name, path=None):
        path = path or r.root/name
        check(os.path.samestat(old[name], path.stat()) and path.read_bytes() == (seed.root/name).read_bytes(), name)

    def receipts(r, count):
        log = (r.root/'protocol').read_bytes()
        check(log.count(b'pathname=good.delayed\n') == 2 * count, log)
        check(log.count(b'pathname=omit.delayed\n') == count, log)
        check(log.count(b'command=list_available_blobs\n') == 2 * count, log)

    def partial(r, old, p):
        check(p.returncode == 1 and b'Updated 3 paths from the index' in p.stderr, p)
        check(b"'omit.delayed' was not filtered properly" in p.stderr, p)
        original(r, old, 'omit.delayed')
        for name in names[:-1]:
            check((r.root/name).read_bytes() == name.encode() + b'\n', name)
        check(not list(r.dot.glob('.fori-stage-*')), p)
        writers.check_locks(r)
        r.git('fsck --strict')

    cmd = 'checkout ' + ' '.join(names)
    args = argv(FORI, cmd)
    control, old = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'restore')
    partial(control, old, p)
    receipts(control, 1)
    for op, leaf in (('write', '.git/index.lock'), ('close', '.git/index.lock'), ('rename', '.git/index')):
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r, old = prepare(op)
        full = op == 'write'
        failure = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', failure, 'restore', full=full)
        check(p.returncode == 128 and b'Updated ' not in p.stderr and (r.dot/'index').read_bytes() == before, p)
        for name in names:
            original(r, old, name)
        check(not list(r.dot.glob('.fori-stage-*')), p.stderr)
        writers.check_locks(r)
        receipts(r, 1)
        partial(r, old, r.run(cmd, exe=FORI))
        receipts(r, 2)
        print('partial checkout retry', table, op, 'PASS')

    for kind, command in (('checkout', cmd), ('restore', 'restore -s HEAD -- ' + ' '.join(names)),
                          ('both', 'restore -SW -- ' + ' '.join(names)), ('plain', 'checkout-index -f missing one two'),
                          ('refresh', 'checkout-index -fu missing one two')):
        delayed = kind not in ('plain', 'refresh')
        targets = names if delayed else names[:2]
        for case in ('edit', 'held', 'rules', 'control', *(('fill', 'missing') if delayed else ())):
            r, old = prepare(f'{kind}-{case}')
            one, two, omitted = r.root/'one', r.root/'two', r.root/'omit.delayed'
            if case == 'missing':
                for name in names:
                    (r.root/name).unlink()
            with one.open('r+b', buffering=0) if case == 'held' else nullcontext() as held:
                def edit():
                    check(one.read_bytes() == b'one\n' and not two.exists(), command)
                    check((r.dot/'index.lock').exists() == (kind != 'plain'), command)
                    if case == 'held':
                        held.write(b'edited through descriptor\n')
                    elif case in ('edit', 'missing'):
                        one.write_bytes(b'peer edit\n')
                    elif case == 'fill':
                        check(not omitted.exists(), command)
                        omitted.write_bytes(b'peer creation\n')
                    else:
                        attr = b'one text eol=crlf\n' if case == 'rules' else b'other ident\n'
                        (r.dot/'info/attributes').write_bytes(rules + attr)

                status = r.overlap(command, 'create two', 'rev-parse HEAD', pause_candidate=True,
                                   held=[] if kind == 'plain' else ['index.lock'], receipt=edit, success=(False, True))
            check(status == (1 if case == 'control' else 128, 0) and not r.errors,
                  (command, case, status, r.errors, r.gated_stderr))
            if delayed:
                receipts(r, 1)
                check(b"'omit.delayed' was not filtered properly" in r.gated_stderr, r.gated_stderr)
            else:
                check(b'missing' in r.gated_stderr, r.gated_stderr)
            saved = list(r.dot.glob('.fori-stage-*/*'))
            if case != 'control' or kind != 'checkout':
                check((r.dot/'index').read_bytes() == before and b'Updated ' not in r.gated_stderr, command)
            if case == 'control':
                if kind == 'checkout':
                    check(b'Updated 3 paths from the index' in r.gated_stderr, r.gated_stderr)
                for name in targets:
                    if name == 'omit.delayed':
                        original(r, old, name)
                    else:
                        check((r.root/name).read_bytes() == name.encode() + b'\n', command)
                check(len(saved) == (3 if kind == 'both' else 0), saved)
                for path in saved:
                    check(os.fsencode(path) in r.gated_stderr, path)
                    original(r, old, next(n for n in names if os.path.samestat(old[n], path.stat())), path)
            else:
                if case == 'rules':
                    check(b'attributes changed during path checkout' in r.gated_stderr, r.gated_stderr)
                    check((r.dot/'info/attributes').read_bytes() == rules + b'one text eol=crlf\n', command)
                elif case == 'held':
                    check(b'verify saved checkout input' in r.gated_stderr, r.gated_stderr)
                else:
                    check(b'changed before checkout publication' in r.gated_stderr, r.gated_stderr)
                if case in ('edit', 'missing'):
                    check(one.read_bytes() == b'peer edit\n', command)
                if case == 'fill':
                    check(omitted.read_bytes() == b'peer creation\n', command)
                disputed = 'omit.delayed' if case == 'fill' else 'one' if case in ('edit', 'held') else None
                check(len(saved) == int(disputed is not None), (case, saved, r.gated_stderr))
                for name in targets:
                    if case == 'missing':
                        check(name == 'one' or not (r.root/name).exists(), name)
                    elif name != disputed:
                        original(r, old, name)
                    else:
                        path, = saved
                        check(os.fsencode(path) in r.gated_stderr and os.path.samestat(old[name], path.stat()), path)
                        expected = b'edited through descriptor\n' if case == 'held' else (seed.root/name).read_bytes()
                        check(path.read_bytes() == expected, case)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('partial checkout peer', table, kind, case, 'PASS')


def streamed_filter_inputs(base, trace, table, delayed):
    from scenarios.switch import DELAY_DRIVER
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    names = ('one', 'two')
    (seed.dot/'info/attributes').write_bytes(b'one filter=test\ntwo filter=test\n')
    if delayed:
        (seed.dot/'delay.py').write_bytes(DELAY_DRIVER)
        seed.git(['config', 'filter.test.process', 'python3 .git/delay.py'])
        seed.git('config filter.test.required true')
    else:
        seed.git(['config', 'filter.test.smudge', 'echo %f >>.git/calls; sed s/^/view:/'])
    for name in names:
        (seed.root/name).write_bytes(b'unsaved ' + name.encode() + b'\n')
    before = (seed.dot/'index').read_bytes()
    cmd = 'checkout HEAD one two' if table else 'checkout one two'
    args = argv(FORI, cmd)

    def calls(r, count):
        if delayed:
            protocol = (r.root/'protocol').read_bytes()
            for name in names:
                check(protocol.count(b'pathname=' + name.encode() + b'\n') == 2 * count, protocol)
        else:
            check((r.dot/'calls').read_bytes() == b'one\ntwo\n' * count, cmd)

    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'restore')
    check(not p.returncode and p.stderr.startswith(b'Updated 2 paths from '), p)
    calls(control, 1)
    for n, (op, leaf) in enumerate((('write', 'two'), ('close', 'two'), ('write', '.git/index.lock'),
                                    ('close', '.git/index.lock'), ('rename', '.git/index'))):
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/str(n), FORI, trace, table, seed=seed)
        originals = [(path, path.stat(), path.read_bytes()) for path in (r.root/'one', r.root/'two')]
        full = op == 'write'
        failure = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', failure, 'restore', full=full)
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p))
        check(b'Updated ' not in p.stderr and b'checkout left' not in p.stderr, p.stderr)
        for path, stat, data in originals:
            check(os.path.samestat(stat, path.stat()) and path.read_bytes() == data, (site, p.stderr))
        check(not list(r.dot.glob('.fori-stage-*')), site)
        calls(r, 1)
        writers.check_locks(r)
        retry = r.run(cmd, exe=FORI)
        check(not retry.returncode and retry.stderr.startswith(b'Updated 2 paths from '), retry)
        calls(r, 2)
        for name in names:
            check((r.root/name).read_bytes() == (control.root/name).read_bytes(), site)
        check(r.git('ls-files -s') == control.git('ls-files -s'), site)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('streamed filter retry', table, delayed, op, leaf, 'PASS')

    for case in ('editor', 'index'):
        r = Repo(base/case, FORI, trace, table, seed=seed)
        index, one, two = r.dot/'index', r.root/'one', r.root/'two'
        old = one.stat(), two.stat()
        log, hit = r.base/'events', r.base/'injected'
        log.touch()
        r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                       OV_IO_NTH='1', OV_IO_LEAF=str(index), OV_IO_ERR=str(errno.EIO))
        peer_stat = None

        def edit():
            nonlocal peer_stat
            check(one.read_bytes() == (control.root/'one').read_bytes() and not two.exists(), case)
            if case == 'editor':
                one.write_bytes(b'peer edit\n')
            else:
                peer = r.dot/'peer'
                peer.write_bytes(before)
                peer_stat = peer.stat()
                peer.replace(index)

        status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True,
                           held=['index.lock'], receipt=edit, success=(False, True))
        if case == 'editor':
            check_early_stop(r, status, hit)
        else:
            check_index_stop(r, status, hit, peer_stat)
        check(index.read_bytes() == before and b'Updated ' not in r.gated_stderr, case)
        saved = sorted(r.dot.glob('.fori-stage-*/*'))
        check(len(saved) == (1 if case == 'editor' else 2), r.gated_stderr)
        for i, path in enumerate(saved):
            check(os.fsencode(path) in r.gated_stderr and os.path.samestat(old[i], path.stat()), case)
            check(path.read_bytes() == (seed.root/names[i]).read_bytes(), case)
        if case == 'editor':
            check(one.read_bytes() == b'peer edit\n' and os.path.samestat(old[1], two.stat()), case)
        else:
            check(all((r.root/name).read_bytes() == (control.root/name).read_bytes() for name in names), case)
        calls(r, 1)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('streamed filter peer', table, delayed, case, 'PASS')


def check_early_stop(r, status, hit):
    # An editor dispute now stops publication before the armed index rename.
    check(status == (128, 0) and not r.errors, (status, r.errors))
    check(not hit.exists() and b"path 'one' changed before checkout publication" in r.gated_stderr, r.gated_stderr)


def path_conversion_peers(base, trace, table):
    from scenarios.switch import DELAY_DRIVER
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    (seed.root/'extra').write_bytes(b'staged\n')
    seed.git('add extra')
    for name in ('one', 'two', 'extra'):
        (seed.root/name).write_bytes(b'unsaved ' + name.encode() + b'\n')
    (seed.dot/'delay.py').write_bytes(DELAY_DRIVER)
    seed.git(['config', 'filter.test.process', 'python3 .git/delay.py'])
    seed.git('config filter.test.required true')
    seed.git(['config', 'filter.other.smudge', 'echo unexpected >.git/called; cat'])
    seed.git('config core.autocrlf false')
    for late in (False, True):
        for case in ('required', 'process', 'auto', 'global', 'driver', 'disabled', 'lf', 'crlf', 'ident',
                     'encoding', 'combined', 'work', 'plain', 'missing', 'same', 'unrelated', 'override', 'inactive'):
            r = Repo(base/str(late)/case, FORI, trace, table, seed=seed)
            one, two, extra = (r.root/name for name in ('one', 'two', 'extra'))
            rules = r.dot/'info/attributes'
            attrs = b'' if case == 'plain' else b'two filter=test\n'
            if case in ('disabled', 'inactive'):
                attrs += b'one filter=absent\n'
            rules.write_bytes(attrs)
            if case == 'missing':
                one.unlink()
            cmd = 'restore -s HEAD -- extra one two' if case == 'work' else 'checkout --no-overlay HEAD extra one two'
            if case == 'override':
                cmd = '-c core.autocrlf=false ' + cmd
            originals = {p: (p.stat(), p.read_bytes()) for p in (one, two, extra) if p.exists()}
            index = (r.dot/'index').read_bytes()
            protocol = r.root/'protocol'
            settings = {'required': ('filter.test.required', 'false'),
                        'process': ('filter.test.process', 'echo unexpected >.git/called; exit 1'),
                        'auto': ('core.autocrlf', 'true'), 'override': ('core.autocrlf', 'true'),
                        'global': ('core.attributesfile', '.git/new-rules'),
                        'disabled': ('filter.absent.smudge', 'echo unexpected >.git/called; cat'),
                        'same': ('filter.test.required', 'yes'), 'unrelated': ('filter.unused.required', 'true')}
            changes = {'driver': b'filter=other', 'lf': b'text eol=lf', 'crlf': b'text eol=crlf',
                       'encoding': b'working-tree-encoding=UTF-16LE', 'ident': b'ident',
                       'combined': b'filter=new', 'inactive': b'filter=another'}

            def change():
                if late:
                    check(one.read_bytes() == b'one\n' and not two.exists(), case)
                else:
                    check(all(os.path.samestat(p.stat(), old) for p, (old, _) in originals.items()), case)
                if case in settings:
                    r.git(['config', *settings[case]])
                else:
                    if case == 'combined':
                        r.git(['config', 'filter.new.smudge', 'echo unexpected >.git/called; cat'])
                    rules.write_bytes(attrs + b'one ' + changes.get(case, b'text eol=crlf') + b'\n')

            ok = case in ('same', 'unrelated', 'override', 'inactive')
            status = r.overlap(cmd, 'create two' if late else 'after-create index.lock', 'rev-parse HEAD',
                               pause_candidate=True, held=['index.lock'], receipt=change, success=(ok, True))
            check(status == (0 if ok else 128, 0) and not r.errors, (case, status, r.errors, r.gated_stderr))
            check(not (r.dot/'called').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            if case != 'plain' and (late or ok):
                check(protocol.read_bytes().count(b'pathname=two\n') == 2, case)
            else:
                check(not protocol.exists(), case)
            if case in settings:
                key, value = settings[case]
                check(r.git(['config', key]) == value.encode(), case)
            else:
                check(rules.read_bytes() == attrs + b'one ' + changes.get(case, b'text eol=crlf') + b'\n', case)
            if ok:
                check(one.read_bytes() == b'one\n' and two.read_bytes() == b'two\n' and not extra.exists(), case)
                check(b'Updated 2 paths' in r.gated_stderr and not r.git('ls-files extra'), case)
            else:
                check(b'changed during path checkout' in r.gated_stderr and b'Updated ' not in r.gated_stderr,
                      (case, r.gated_stderr))
                check(index == (r.dot/'index').read_bytes() and one.exists() == (case != 'missing'), case)
                for path, (old, data) in originals.items():
                    check(os.path.samestat(old, path.stat()) and path.read_bytes() == data, (case, path))
            writers.check_locks(r)
            r.git('fsck --strict')
            print('path conversion peer', table, late, case, 'PASS')


def selection_peers(base, trace, table):
    commands = {'both': 'restore -pSW -s HEAD -- one two', 'work': 'checkout -p -- one two',
                'source': 'restore -ps HEAD -- one two', 'merge': 'checkout -m one two',
                'side': 'restore --theirs -- one two',
                'index': 'checkout-index -fu one two', 'stage': 'checkout-index -fu --stage=3 one two'}
    for kind, cmd in commands.items():
        seed = Repo(base/kind/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
        answers = b'y\ny\n' if kind in ('both', 'work', 'source') else b''
        if kind in ('merge', 'side', 'stage'):
            names = ('one', 'two') if kind == 'stage' else ('one',)
            a, b = seed.oid(':one'), seed.oid(':two')
            rows = ''.join(f'100644 {a} 2\t{n}\n100644 {b} 3\t{n}\n' for n in names)
            seed.git('update-index --force-remove ' + ' '.join(names))
            seed.git('update-index --index-info', rows.encode())
        for name in ('one', 'two'):
            (seed.root/name).write_bytes(b'pending ' + name.encode() + b'\n')
        if kind in ('both', 'source'):
            seed.git('add one two')
        if kind == 'merge':
            seed.git('add one')
            check(seed.git('ls-files --resolve-undo'), kind)
        if kind == 'index':
            (seed.dot/'info/attributes').write_bytes(b'* filter=view\n')
            seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])
        index = (seed.dot/'index').read_bytes()
        stages = seed.git('ls-files --stage --resolve-undo')
        for case in ('edit', 'replace', 'link', 'held', 'missing', 'control'):
            if case == 'missing' and kind == 'both':
                # Combined checkout requires the worktree to match the staged preimage.
                continue
            r = Repo(base/kind/case, FORI, trace, table, seed=seed)
            one, two, peer = (r.root/n for n in ('one', 'two', 'peer'))
            old, sibling = one.stat(), two.stat()
            if case == 'missing':
                one.unlink()
                two.unlink()
            expected = b'two\n' if kind in ('stage', 'side') else b'one\n'
            if kind == 'index':
                expected = expected.upper()
            with one.open('r+b', buffering=0) if case == 'held' else nullcontext() as held:
                def edit():
                    check(not two.exists(), (cmd, case))
                    body = one.read_bytes()
                    check(b'<<<<<<<' in body if kind == 'merge' else body == expected, (cmd, body))
                    if case == 'held':
                        held.write(b'peer edit through descriptor\n')
                    elif case == 'link':
                        os.link(one, peer)
                    elif case == 'replace':
                        peer.write_bytes(b'peer replacement\n')
                        peer.replace(one)
                    elif case == 'control':
                        peer.write_bytes(b'unrelated\n')
                    else:
                        one.write_bytes(b'peer edit\n')

                ok = case == 'control'
                status = r.overlap(cmd, 'create two', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
                                   held=['index.lock'], receipt=edit, success=(ok, True))
            check(status == (0 if ok else 128, 0) and not r.errors, (cmd, case, status, r.errors, r.gated_stderr))
            saved = list(r.dot.glob('.fori-stage-*/*'))
            if kind == 'index':
                check((r.dot/'calls').read_bytes() == b'one\ntwo\n', (cmd, case))
            if ok:
                check(not saved and peer.read_bytes() == b'unrelated\n', cmd)
                check(two.read_bytes() == (b'TWO\n' if kind == 'index' else b'two\n'), cmd)
                if kind == 'merge':
                    check(r.git('ls-files -u') and b'Recreated 1 merge conflict' in r.gated_stderr, cmd)
                elif kind == 'both':
                    check(r.git('show :one') == b'one' and r.git('show :two') == b'two', cmd)
                elif kind == 'source':
                    check((r.dot/'index').read_bytes() == index, cmd)
                else:
                    check(r.git('ls-files --stage --resolve-undo') == stages, cmd)
            else:
                error = b'verify saved checkout input' if case == 'held' else b"path 'one' changed before checkout publication"
                check(error in r.gated_stderr and b'Updated ' not in r.gated_stderr and b'Recreated ' not in r.gated_stderr,
                      (cmd, case, r.gated_stderr))
                check((r.dot/'index').read_bytes() == index and r.git('ls-files --stage --resolve-undo') == stages, cmd)
                if case == 'missing':
                    check(not two.exists() and not saved, (cmd, saved))
                else:
                    original, = saved
                    check(os.fsencode(original) in r.gated_stderr and os.path.samestat(old, original.stat()), cmd)
                    data = b'peer edit through descriptor\n' if case == 'held' else b'pending one\n'
                    check(original.read_bytes() == data, cmd)
                    check(os.path.samestat(sibling, two.stat()) and two.read_bytes() == b'pending two\n', cmd)
                if case == 'link':
                    check(peer.samefile(one), cmd)
                elif case != 'held':
                    check(one.read_bytes() == (b'peer replacement\n' if case == 'replace' else b'peer edit\n'), cmd)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('selection peer', table, kind, case, 'PASS')


def held_checkout_inputs(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    (seed.root/'.gitattributes').write_bytes(b'one -text\n')
    seed.git('add .gitattributes')
    seed.git('commit -qm source')
    (seed.root/'extra').write_bytes(b'staged\n')
    seed.git('add extra')
    names = ('one', 'two', 'extra', '.gitattributes')
    for name in names:
        (seed.root/name).write_bytes(b'unsaved ' + name.encode() + b'\n')
    before = (seed.dot/'index').read_bytes()
    for cmd in ('checkout --no-overlay HEAD .', 'restore -s HEAD -- .'):
        for name in ('one', 'extra', '.gitattributes'):
            for linked in (False, True):
                r = Repo(base/cmd.split()[0]/name/str(linked), FORI, trace, table, seed=seed)
                path, peer = r.root/name, r.root/'peer'
                if linked:
                    os.link(path, peer)
                originals = {r.root/n: (r.root/n).stat() for n in names}
                with (peer if linked else path).open('r+b', buffering=0) as editor:
                    def edit():
                        check((r.root/'one').read_bytes() == b'one\n' and not (r.root/'two').exists(), cmd)
                        check(not (r.root/'extra').exists() and (r.root/'.gitattributes').read_bytes() == b'one -text\n', cmd)
                        editor.write(b'peer edit through the retired input\n')

                    status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True,
                                       held=['index.lock'], receipt=edit, success=(False, True))
                check(status == (128, 0) and not r.errors, (status, r.errors, r.gated_stderr))
                check(b'verify saved checkout input' in r.gated_stderr and b'Updated ' not in r.gated_stderr,
                      r.gated_stderr)
                check(b'index was installed' not in r.gated_stderr and (r.dot/'index').read_bytes() == before, cmd)
                saved, = r.dot.glob('.fori-stage-*/*')
                check(os.fsencode(saved) in r.gated_stderr and os.path.samestat(originals[path], saved.stat()), cmd)
                check(saved.read_bytes() == b'peer edit through the retired input\n', cmd)
                if linked:
                    check(saved.samefile(peer), cmd)
                for other, old in originals.items():
                    if other != path:
                        check(os.path.samestat(old, other.stat()) and other.read_bytes() == (seed.root/other.name).read_bytes(),
                              (cmd, name, other))
                writers.check_locks(r)
                r.git('fsck --strict')
                print('held checkout input', table, cmd.split()[0], name, linked, 'PASS')


def displaced_rule_peers(base, trace, table):
    from scenarios.switch import DELAY_DRIVER
    for layer in ('remove', 'replace', 'nested', 'absent', 'link', 'linked'):
        seed = Repo(base/layer/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
        prefix = 'dir' if layer == 'nested' else '.'
        folder = seed.root/prefix
        folder.mkdir(exist_ok=True)
        attrs = folder/'.gitattributes'
        for name in ('!first', 'one', 'two'):
            (folder/name).write_bytes(name.encode() + b'\n')
        remove = layer in ('remove', 'nested')
        if not remove:
            attrs.write_bytes(b'one -text\n')
        seed.git('add .')
        seed.git('commit -qm source')
        attrs.write_bytes(b'one text eol=lf\n')
        seed.git('add .')
        for name in ('!first', 'one', 'two'):
            (folder/name).write_bytes(b'unsaved ' + name.encode() + b'\n')
        (seed.dot/'delay.py').write_bytes(DELAY_DRIVER)
        seed.git(['config', 'filter.test.process', 'python3 .git/delay.py'])
        seed.git('config filter.test.required true')
        seed.git(['config', 'filter.other.smudge', 'echo unexpected >.git/called; cat'])
        (seed.dot/'info/attributes').write_bytes(b'two filter=test\n')
        before = (seed.dot/'index').read_bytes()
        cmd = ('restore -s HEAD -- ' if table else 'checkout --no-overlay HEAD ') + prefix
        for case in ('driver', 'eol', 'other', 'same', 'editor'):
            if case == 'editor' and layer != 'linked':
                continue
            r = Repo(base/layer/case, FORI, trace, table, seed=seed)
            folder = r.root/prefix
            attrs, first, one, two = (folder/name for name in ('.gitattributes', '!first', 'one', 'two'))
            rules, peer = r.dot/'info/attributes', r.root/'peer'
            fallback = layer in ('absent', 'link')
            if fallback:
                attrs.unlink()
                if layer == 'link':
                    peer.write_bytes(b'one filter=other\n')
                    attrs.symlink_to('peer')
            else:
                attrs.write_bytes(b'one text eol=crlf\n')
                if layer == 'linked':
                    os.link(attrs, peer)
            original = {p: (p.lstat(), p.read_bytes()) for p in (attrs, first, one, two) if p.exists()}
            expected = b'one\n' if fallback else b'one\r\n'
            change = {'driver': b'one filter=other\n', 'eol': b'one -text\n', 'other': b'other ident\n',
                      'same': b'one text eol=lf\n' if fallback else b'one text eol=crlf\n'}

            def edit():
                check(one.read_bytes() == expected and not two.exists(), (cmd, layer, case))
                check(attrs.exists() != remove, (cmd, layer))
                if case == 'editor':
                    peer.write_bytes(b'peer edit\n')
                else:
                    rules.write_bytes(b'two filter=test\n' + change[case])

            ok = case in ('other', 'same')
            status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True, held=['index.lock'],
                               receipt=edit, success=(ok, True))
            check(status == (0 if ok else 128, 0) and not r.errors, (status, r.errors, r.gated_stderr))
            check(not (r.dot/'called').exists(), layer)
            receipt = b'pathname=' + os.fsencode(two.relative_to(r.root)) + b'\n'
            check((r.root/'protocol').read_bytes().count(receipt) == 2, layer)
            if case != 'editor':
                check(rules.read_bytes() == b'two filter=test\n' + change[case], layer)
                check(not list(r.dot.glob('.fori-stage-*')), r.gated_stderr)
            if ok:
                check(attrs.exists() != remove and one.read_bytes() == expected and two.read_bytes() == b'two\n', layer)
                check(first.read_bytes() == b'!first\n', layer)
                check((b'Updated ' in r.gated_stderr) != table, r.gated_stderr)
                if not remove:
                    check(not attrs.is_symlink() and attrs.read_bytes() == b'one -text\n', layer)
            else:
                check(b'Updated ' not in r.gated_stderr and (r.dot/'index').read_bytes() == before, cmd)
                if case == 'editor':
                    saved, = r.dot.glob('.fori-stage-*/*')
                    check(b'open saved attributes' in r.gated_stderr and os.fsencode(saved) in r.gated_stderr, r.gated_stderr)
                    check(saved.samefile(peer) and peer.read_bytes() == b'peer edit\n', layer)
                else:
                    check(b'attributes changed during path checkout' in r.gated_stderr, r.gated_stderr)
                    check(attrs.exists() == (layer != 'absent'), layer)
                for path, (old, data) in original.items():
                    if case != 'editor' or path != attrs:
                        check(os.path.samestat(old, path.lstat()) and path.read_bytes() == data, (layer, case, path))
            if layer == 'link':
                check(peer.read_bytes() == b'one filter=other\n', case)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('displaced rule peer', table, layer, case, 'PASS')


def path_output_peers(base, trace, table):
    from scenarios.switch import DELAY_DRIVER
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    (seed.root/'extra').write_bytes(b'staged\n')
    seed.git('add extra')
    for name in ('one', 'two', 'extra'):
        (seed.root/name).write_bytes(b'unsaved ' + name.encode() + b'\n')
    (seed.dot/'delay.py').write_bytes(DELAY_DRIVER)
    seed.git(['config', 'filter.test.process', 'python3 .git/delay.py'])
    seed.git('config filter.test.required true')
    for route, cmd in [('checkout', 'checkout --no-overlay HEAD extra one two'),
                       ('restore', 'restore -s HEAD -- extra one two'),
                       ('both', 'restore -SW -- extra one two'), ('index', 'checkout one two')]:
        for case in ('edit', 'replace', 'unlink', 'link', 'chmod', 'recreate', 'missing', 'close', 'control'):
            if case == 'recreate' and route == 'index' or case == 'close' and route == 'restore':
                continue
            r = Repo(base/route/case, FORI, trace, table, seed=seed)
            one, two, extra, peer = (r.root/name for name in ('one', 'two', 'extra', 'peer'))
            delayed = route in ('checkout', 'restore')
            if delayed:
                (r.dot/'info/attributes').write_bytes(b'one filter=test\ntwo filter=test\n')
            if case == 'missing':
                one.unlink()
                two.unlink()
                extra.unlink()
            originals = {p: (p.stat(), p.read_bytes()) for p in (one, two, extra) if p.exists()}
            before = (r.dot/'index').read_bytes()
            if case == 'close':
                log, hit = r.base/'events', r.base/'injected'
                log.touch()
                r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='close',
                               OV_IO_NTH='1', OV_IO_LEAF=str(r.dot/'index.lock'), OV_IO_ERR=str(errno.EIO))

            def edit():
                check(one.read_bytes() == b'one\n' and not two.exists(), (route, case))
                if route != 'index':
                    check(not extra.exists(), (route, case))
                if case == 'replace':
                    peer.write_bytes(b'replacement\n')
                    peer.replace(one)
                elif case == 'unlink':
                    one.unlink()
                elif case == 'link':
                    os.link(one, peer)
                elif case == 'chmod':
                    one.chmod(0o755)
                elif case == 'recreate':
                    extra.write_bytes(b'peer creation\n')
                elif case == 'control':
                    peer.write_bytes(b'unrelated\n')
                else:
                    one.write_bytes(b'peer edit\n')

            ok = case == 'control'
            status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=edit, success=(ok, True))
            check(status == (0 if ok else 128, 0) and not r.errors, (route, case, status, r.errors))
            saved = list(r.dot.glob('.fori-stage-*/*'))
            if ok:
                check(not saved and peer.read_bytes() == b'unrelated\n', cmd)
                check(one.read_bytes() == b'one\n' and two.read_bytes() == b'two\n', cmd)
                check(extra.exists() == (route == 'index'), cmd)
                check((b'Updated 2 paths' in r.gated_stderr) == cmd.startswith('checkout'), r.gated_stderr)
            else:
                check((r.dot/'index').read_bytes() == before and b'Updated ' not in r.gated_stderr, cmd)
                disputed = extra if case == 'recreate' else one
                if case == 'close':
                    check(hit.is_dir(), 'missed index close fault')
                else:
                    expected = f"path '{disputed.name}' changed before checkout publication".encode()
                    check(expected in r.gated_stderr, (cmd, case, r.gated_stderr))
                if case == 'missing':
                    check(not saved and not two.exists() and not extra.exists(), cmd)
                else:
                    original, = saved
                    check(os.fsencode(original) in r.gated_stderr, r.gated_stderr)
                    for path, (old, data) in originals.items():
                        target = original if path == disputed else path
                        check(os.path.samestat(old, target.stat()) and target.read_bytes() == data, (cmd, case, path))
                if case == 'unlink':
                    check(not one.exists(), cmd)
                elif case == 'link':
                    check(one.samefile(peer) and one.read_bytes() == b'one\n', cmd)
                elif case == 'chmod':
                    check(one.stat().st_mode & 0o777 == 0o755 and one.read_bytes() == b'one\n', cmd)
                else:
                    data = {'replace': b'replacement\n', 'recreate': b'peer creation\n'}.get(case, b'peer edit\n')
                    check(disputed.read_bytes() == data, cmd)
            if delayed:
                protocol = (r.root/'protocol').read_bytes()
                for name in (b'one', b'two'):
                    check(protocol.count(b'pathname=' + name + b'\n') == 2, protocol)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('path output peer', table, route, case, 'PASS')


def check_index_stop(r, status, hit, peer_stat):
    check(status == (128, 0) and not r.errors, (status, r.errors))
    if peer_stat is None:
        check(hit.is_dir(), 'missed index rename fault')
    else:
        # A replaced index must stop publication before the armed rename.
        check(not hit.exists() and b'fatal: index changed while locked' in r.gated_stderr, r.gated_stderr)
        check(os.path.samestat(peer_stat, (r.dot/'index').stat()), 'replaced peer index')


def intent_patch_guards(base, trace):
    for case in ('skip', 'assume', 'protect', 'sparse', 'recursive', 'converted', 'both', 'source', 'stash', 'tree',
                 'symlink', 'replaced'):
        r = Repo(base/case, FORI, trace, False)
        name = 'two' if case == 'source' else 'new'
        path = r.root/name
        if case == 'source':
            r.git('rm --cached two')
        if case == 'symlink':
            path.symlink_to('one')
        else:
            path.write_bytes(b'local content\n')
        r.git(f'add -N {name}')
        if case == 'replaced':
            path.unlink()
            path.symlink_to('one')
        (r.root/'one').write_bytes(b'first edit\n')
        if case == 'skip':
            r.git('update-index --skip-worktree two')
        if case == 'assume':
            r.git('update-index --assume-unchanged two')
        if case in ('converted', 'both'):
            (r.dot/'info/attributes').write_bytes(b'new text eol=crlf\n')
        cmd = {'protect': '-c core.protectNTFS=false checkout -p',
               'sparse': '-c core.sparseCheckout=true restore -p',
               'recursive': '-c submodule.recurse=true restore -p',
               'both': 'checkout -p HEAD', 'source': 'reset -p',
               'stash': 'stash push -p', 'tree': 'read-tree --prefix=copy/ -u HEAD'}.get(case, 'checkout -p')
        if case not in ('tree', 'stash'):
            cmd += f' -- one {name}'
        before = (r.dot/'index').read_bytes()
        head = r.oid()
        original = [(p, p.lstat(), p.read_bytes()) for p in (r.root/'one', path)]
        p = r.run(cmd, b'y\ny\ny\n', exe=FORI)
        check(p.returncode == 128 and not p.stdout and b'not supported' in p.stderr, (case, p))
        check(r.oid() == head and (r.dot/'index').read_bytes() == before, case)
        for file, stat, data in original:
            check(os.path.samestat(file.lstat(), stat) and file.read_bytes() == data, case)
        if case in ('symlink', 'replaced'):
            check(os.readlink(path) == 'one', case)
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.root/'copy').exists(), case)
        writers.check_locks(r)
        r.git('fsck --strict')


def patch_fallback_inputs(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    (seed.root/'new').write_bytes(b'local content\n')
    seed.git('add -N new')
    (seed.root/'one').write_bytes(b'first edit\n')
    cmd = 'checkout -p HEAD -- one new'
    answers = b'y\ny\ny\n'
    before = (seed.dot/'index').read_bytes()
    for i, decline in enumerate((b'y\nn\nn\n', b'y\n', b'y\ninvalid\nno\nn\n')):
        oracle = Repo(base/f'decline-{i}', GIT, trace, False, seed=seed)
        expected = oracle.run(cmd, decline, exe=GIT)
        original = [(path, path.stat(), path.read_bytes()) for path in (seed.root/'new', seed.root/'one')]
        p = seed.run(cmd, decline, exe=FORI)
        check(not p.returncode and (p.stdout, p.stderr) == (expected.stdout, expected.stderr), (cmd, p))
        check((seed.dot/'index').read_bytes() == before, cmd)
        for file, stat, data in original:
            check(os.path.samestat(file.stat(), stat) and file.read_bytes() == data, cmd)
        writers.check_locks(seed)

    # The first y selects the addition. Only the second y authorizes worktree-only removal.
    reference = Repo(base/'reference', GIT, trace, False, seed=seed)
    expected = reference.run(cmd, answers, exe=GIT)
    check(not expected.returncode and not (reference.root/'new').exists(), cmd)
    check((reference.root/'one').read_bytes() == b'first edit\n', cmd)
    args = argv(FORI, cmd)
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    control.env.update(OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')
    check(not p.returncode and (p.stdout, p.stderr) == (expected.stdout, expected.stderr), p)
    check(not (control.root/'new').exists() and (control.dot/'index').read_bytes() == before, cmd)
    for op, leaf in (('rename', '0'), ('close', '.git/index.lock'), ('unlink', '.git/index.lock')):
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/op, FORI, trace, False, seed=seed)
        r.env.update(OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        new, one = r.root/'new', r.root/'one'
        original, retained = new.stat(), one.stat()
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, errno.EIO), 'restore')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        check(os.path.samestat(new.stat(), original) and new.read_bytes() == b'local content\n', site)
        check(not list(r.dot.glob('.fori-stage-*')), site)
        writers.check_locks(r)
        r.run(cmd, answers, exe=FORI).check_returncode()
        check(not new.exists() and (r.dot/'index').read_bytes() == before, site)
        check(os.path.samestat(one.stat(), retained) and one.read_bytes() == b'first edit\n', site)
        writers.check_locks(r)
        r.git('fsck --strict')


def empty_patch_inputs(base, trace, intent=None):
    # Restore a deleted empty path, remove another and replace a regular file together.
    seed = Repo(base/'seed', FORI, trace, False)
    (seed.root/'absent').touch()
    seed.git('add absent')
    seed.git('commit -qm empty')
    (seed.root/'absent').unlink()
    (seed.root/'extra').write_bytes(b'unsaved addition\n' if intent == 'work' else b'')
    (seed.root/'one').write_bytes(b'staged text\n')
    if intent:
        if intent == 'both':
            seed.git('add -u')
        seed.git('add -N extra')
        prior = seed.git('ls-files --debug extra')
        check(b'20004000' in prior, 'missing intent flag')
    else:
        seed.git('add -A')
    cmd = 'restore -p -- absent extra one' if intent == 'work' else 'checkout -p HEAD -- absent extra one'
    args = argv(FORI, cmd)
    answers = b'y\ny\ny\n'
    reference = Repo(base/'reference', GIT, trace, False, seed=seed)
    expected = reference.run(cmd, answers, exe=GIT)
    check(not expected.returncode and expected.stdout.count(b'(1/1)') == 3, expected)

    def restored(r):
        check((r.root/'absent').read_bytes() == b'' and not (r.root/'extra').exists(), cmd)
        check((r.root/'one').read_bytes() == b'one\n', cmd)
        if intent == 'work':
            check(r.git('ls-files --debug extra') == prior, cmd)
        check(r.git('ls-files -s -z') == reference.git('ls-files -s -z'), cmd)
        check(not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
        r.git('fsck --strict')

    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')
    check(not p.returncode and p.stdout == expected.stdout, (cmd, p.stdout, p.stderr))
    restored(control)
    for n, (op, leaf) in enumerate((('rename', '1'), ('close', 'absent'), ('write', 'one'),
                                    ('write', '.git/index.lock'), ('close', '.git/index.lock'),
                                    ('rename', '.git/index'))):
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/str(n), FORI, trace, False, seed=seed)
        before = (r.dot/'index').read_bytes()
        originals = [(path, path.stat(), path.read_bytes()) for path in (r.root/'extra', r.root/'one')]
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), 'restore', full=op == 'write')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        check(not (r.root/'absent').exists() and not list(r.dot.glob('.fori-stage-*')), site)
        for path, stat, data in originals:
            check(os.path.samestat(stat, path.stat()) and path.read_bytes() == data, (site, path))
        writers.check_locks(r)
        r.run(cmd, answers, exe=FORI).check_returncode()
        restored(r)


def patch_editor_inputs(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    index = seed.dot/'index'
    peer = index.read_bytes()
    for name in ('one', 'two'):
        (seed.root/name).write_bytes(b'local edits\n')
    seed.git('add one two')
    before = index.read_bytes()
    cmd = 'checkout -p HEAD -- one two'
    answers = b'y\ne\ny\n'
    script = b'''set -e
if test -f .git/calls; then
    grep -q 'local edits' "$1"
    sed 's/two/edited/' "$1" >.git/out
    %s
else
    sed 's/local edits/wrong preimage/' "$1" >.git/out
fi
echo edit >>.git/calls
cat .git/out >"$1"
'''

    def prepare(label, action=b':'):
        r = Repo(base/label, FORI, trace, table, seed=seed)
        r.env['GIT_EDITOR'] = 'sh .git/editor'
        (r.dot/'editor').write_bytes(script % action)
        (r.dot/'peer').write_bytes(peer)
        return r

    def unchanged(r, files, dispute):
        check((r.dot/'calls').read_bytes() == b'edit\nedit\n', dispute)
        check((r.dot/'index').read_bytes() == (peer if dispute == 'index' else before), dispute)
        check(r.oid() == seed.oid(), dispute)
        for path, stat in files:
            check(os.path.samestat(path.stat(), stat), dispute)
            check(path.read_bytes() == (b'peer' if dispute == path.name else b'local edits\n'), dispute)
        check(not list(r.dot.glob('.fori-stage-*')), dispute)
        writers.check_locks(r)
        r.git('fsck --strict')

    for case, action in [('index', b'mv .git/peer .git/index'), ('one', b'printf peer >one'),
                         ('two', b'printf peer >two')]:
        r = prepare(case, action)
        files = [(r.root/n, (r.root/n).stat()) for n in ('one', 'two')]
        p = r.run(cmd, answers, exe=FORI)
        check(p.returncode == 128 and p.stdout.count(b'Edit again') == 1, (case, p))
        unchanged(r, files, case)

    args = argv(FORI, cmd)
    r = prepare('control')
    p, sites = io_errors.run(trace, r.base, r.root, args, r.env, answers, None, 'restore')
    check(not p.returncode and p.stdout.count(b'Edit again') == 1, p)
    check((r.dot/'calls').read_bytes() == b'edit\nedit\n', p)
    for name, data in (('one', b'one'), ('two', b'edited')):
        check(r.git('show :' + name) == data and (r.root/name).read_bytes() == data + b'\n', p)
    writers.check_locks(r)
    for op, leaf in [('rename', '1'), ('write', 'two'), ('rename', '.git/index')]:
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = prepare('failure-' + leaf.replace('/', '-'))
        files = [(r.root/n, (r.root/n).stat()) for n in ('one', 'two')]
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), 'restore', full=op == 'write')
        check(p.returncode == 128 and p.stdout.count(b'Edit again') == 1, (site, p))
        unchanged(r, files, site)


def patch_policy_inputs(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    (seed.root/'one').write_bytes(b'original \n')
    seed.git('add one')
    seed.git('commit -qm original')
    for name in ('one', 'two'):
        (seed.root/name).write_bytes(b'local edits\n')
    seed.git('add .')
    command = 'checkout -p HEAD -- one two'
    before = (seed.dot/'index').read_bytes()
    for policy in ('error', 'error-all'):
        # The fallback answer must not turn a failed whitespace check into permission to delete edits.
        for label, answer in (('yes', b'y\nn\n'), ('no', b'n\nn\n'), ('eof', b'')):
            r = Repo(base/policy/label, FORI, trace, table, seed=seed)
            one = r.root/'one'
            original = one.stat()
            p = r.run(f'-c apply.whitespace={policy} ' + command, b'y\n' + answer, exe=FORI)
            check(not p.returncode and p.stdout.count(b'Apply them to the worktree anyway?') == 1, p)
            check(p.stderr.count(b'trailing whitespace') == (3 if label == 'yes' else 2), p.stderr)
            check(os.path.samestat(original, one.stat()) and one.read_bytes() == b'local edits\n', p)
            check((r.dot/'index').read_bytes() == before and not list(r.dot.glob('.fori-stage-*')), p)
            writers.check_locks(r)

    cmd = '-c apply.whitespace=fix ' + command
    answers = b'y\ny\n'
    args = argv(FORI, cmd)
    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')

    def verify(r, result):
        check(not result.returncode, (cmd, result.stderr))
        for name, data in (('one', b'original'), ('two', b'two')):
            check(r.git('show :' + name) == data and (r.root/name).read_bytes() == data + b'\n', name)
        check(not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
        r.git('fsck --strict')

    verify(control, p)
    for i, (op, leaf) in enumerate((('rename', '1'), ('write', 'two'), ('write', '.git/index.lock'),
                                    ('close', '.git/index.lock'), ('rename', '.git/index'))):
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/str(i), FORI, trace, table, seed=seed)
        originals = [(path, path.stat()) for path in (r.root/'one', r.root/'two')]
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), 'restore', full=op == 'write')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before and r.oid() == seed.oid(), (site, p))
        for path, original in originals:
            check(os.path.samestat(original, path.stat()) and path.read_bytes() == b'local edits\n', site)
        check(not list(r.dot.glob('.fori-stage-*')), site)
        writers.check_locks(r)
        verify(r, r.run(cmd, answers, exe=FORI))


def patch_smudge_creation(base, trace):
    for table in (False, True):
        seed = Repo(base/str(table)/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
        (seed.dot/'info/attributes').write_bytes(b'one -diff filter=view\n')
        (seed.root/'one').unlink()
        (seed.root/'two').write_bytes(b'local edit\n')
        seed.git('add -A')
        args = argv(FORI, '-c core.abbrev=no restore -SWp -- one two')
        answers = b'y\ny\n'

        def prepare(case):
            r = Repo(base/str(table)/case, FORI, trace, table, seed=seed)
            actions = {'file': 'printf peer >one', 'sibling': 'printf peer >two',
                       'index': 'mv .git/peer .git/index', 'rules': 'printf "one -diff\\n" >.git/info/attributes'}
            script = 'echo %f >>.git/calls; sed "s/^/view:/"'
            if case in actions:
                script += '; ' + actions[case]
            if case == 'index':
                (r.dot/'peer').write_bytes((r.dot/'index').read_bytes())
            r.git(['config', 'filter.view.smudge', script])
            return r

        def installed(r):
            check((r.root/'one').read_bytes() == b'view:one\n' and r.git('show :one') == b'one', r.base)
            check((r.root/'two').read_bytes() == b'two\n' and r.git('show :two') == b'two', r.base)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), r.base)
            r.git('fsck --strict')

        control = prepare('control')
        p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')
        check(not p.returncode and (control.dot/'calls').read_bytes() == b'one\n', p)
        installed(control)
        targets = [('write', 'one'), ('close', 'two'), ('write', '.git/index.lock'),
                   ('close', '.git/index.lock'), ('rename', '.git/index')]
        for i, (op, target) in enumerate(targets):
            site = next(s for s in sites if s[0] == op and s[2] == target)
            r = prepare(str(i))
            before, sibling = (r.dot/'index').read_bytes(), (r.root/'two').stat()
            error = errno.ENOSPC if op == 'write' else errno.EIO
            p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), 'restore', full=op == 'write')
            check(p.returncode == 128 and (r.dot/'calls').read_bytes() == b'one\n', (site, p))
            check((r.dot/'index').read_bytes() == before and not (r.root/'one').exists(), site)
            check(os.path.samestat(sibling, (r.root/'two').stat()) and (r.root/'two').read_bytes() == b'local edit\n', site)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), site)
            r.run(args[1:], answers, exe=FORI).check_returncode()
            check((r.dot/'calls').read_bytes() == b'one\none\n', site)
            installed(r)
        for case in ('before', 'after', 'unrelated', 'override'):
            r = prepare(case)
            config = r.dot/'config'
            swap = 'mv .git/changed .git/config'
            show = 'printf display >>.git/events; cat'
            smudge = 'printf smudge >>.git/events; cat'
            if case == 'after':
                smudge += '; ' + swap
            else:
                show += '; ' + swap
            r.git(['config', 'filter.view.smudge', smudge])
            extra = b'\n[unrelated]\n\tkey = yes\n' if case == 'unrelated' else b'\n[filter "view"]\n\tsmudge = false\n'
            changed = config.read_bytes() + extra
            (r.dot/'changed').write_bytes(changed)
            before, sibling = (r.dot/'index').read_bytes(), (r.root/'two').stat()
            options = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + show]
            if case == 'override':
                options += ['-c', 'filter.view.smudge=' + smudge]
            p = r.run([*options, *args[1:]], answers, exe=FORI)
            check(config.read_bytes() == changed, case)
            check((r.dot/'events').read_bytes() == (b'display' if case == 'before' else b'displaysmudge'), case)
            if case in ('unrelated', 'override'):
                check(not p.returncode and (r.root/'one').read_bytes() == b'one\n', p)
                check((r.root/'two').read_bytes() == b'two\n' and r.git('show :two') == b'two', case)
            else:
                check(p.returncode == 128 and b'filter settings changed' in p.stderr, p)
                check((r.dot/'index').read_bytes() == before and not (r.root/'one').exists(), case)
                check(os.path.samestat(sibling, (r.root/'two').stat()) and (r.root/'two').read_bytes() == b'local edit\n', case)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')
            print('patch smudge config', table, case, 'PASS')
        for case in ('file', 'sibling', 'index', 'rules'):
            r = prepare(case)
            before = (r.dot/'index').read_bytes()
            identity = (r.dot/('peer' if case == 'index' else 'index')).stat()
            p = r.run(args[1:], answers, exe=FORI)
            check(p.returncode == 128 and (r.dot/'calls').read_bytes() == b'one\n', (case, p))
            check(os.path.samestat(identity, (r.dot/'index').stat()) and (r.dot/'index').read_bytes() == before, case)
            if case == 'file':
                check((r.root/'one').read_bytes() == b'peer', case)
            else:
                check(not (r.root/'one').exists(), case)
            check((r.root/'two').read_bytes() == (b'peer' if case == 'sibling' else b'local edit\n'), case)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')
        print('patch smudge creation', table, 'PASS five faults and four peers')


def patch_conversion_stats(base, trace):
    for table in (False, True):
        for case in ('canonical', 'raw', 'other'):
            r = Repo(base/str(table)/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            path = r.root/'one'
            path.write_bytes(b'original\r\n' if case == 'raw' else b'original\n')
            os.utime(path, (1577880000,) * 2)
            r.git('add one')
            r.git('commit -qm original')
            # A blob stored before the rule was installed need not survive a clean round trip.
            (r.dot/'info/attributes').write_bytes(b'one -diff text eol=crlf\n')
            if case == 'other':
                path.write_bytes(b'different\r\n')
                r.git('add one')
            staged = r.git('ls-files -s one')
            index = (r.dot/'index').read_bytes()
            with path.open('rb'):
                path.unlink()
                p = r.run('-c core.abbrev=no restore -ps HEAD -- one', b'y\n', exe=FORI)
                check(not p.returncode and path.read_bytes() == b'original\r\n', (case, p))
                check(staged == r.git('ls-files -s one'), case)
                check(((r.dot/'index').read_bytes() != index) == (case == 'canonical'), case)
                check(not (r.dot/'index.lock').exists(), case)
            r.git('fsck --strict')


def patch_removal_rules(base, trace):
    for table in (False, True):
        for case in ('display', 'late', 'plain', 'only', 'same', 'driver', 'smudge', 'clean', 'required', 'process'):
            r = Repo(base/str(table)/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
            one, two = r.root/'one', r.root/'two'
            rules = r.dot/'info/attributes'
            r.git('rm -q one')
            r.git('commit -qm absent')
            plain = case in ('plain', 'only')
            initial = b'one -diff' if plain else b'one -diff text eol=crlf'
            blocked = case in ('clean', 'required', 'process')
            if blocked or case in ('driver', 'smudge'):
                initial += b' filter=view'
            rules.write_bytes(initial + b'\ntwo filter=view\n')
            one.write_bytes(b'local\n' if plain else b'local\r\n')
            two.write_bytes(b'sibling edit\n')
            r.git('add one two')
            if plain:
                one.write_bytes(b'unsaved local\r\n')
            before = (r.dot/'index').read_bytes()
            files = [(p, p.stat(), p.read_bytes()) for p in (one, two)]
            equivalent = case in ('same', 'smudge')
            changed = initial if equivalent else b'one -diff text eol=lf'
            (r.dot/'replacement').write_bytes(changed + b'\ntwo filter=view\n')
            swap = 'mv .git/replacement .git/info/attributes'
            display = 'printf display >>.git/events; cat'
            smudge = 'printf smudge >>.git/events; cat'
            if case == 'late':
                smudge += '; ' + swap
            else:
                display += '; ' + swap
            r.git(['config', 'filter.view.smudge', smudge])
            if case == 'clean':
                r.git('config filter.view.clean cat')
            if case == 'required':
                r.git('config filter.view.required true')
            if case == 'process':
                r.git(['config', 'filter.view.process', 'printf process >>.git/events; exit 1'])
            args = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + display,
                    '-c', 'core.abbrev=no', 'restore', '-SWps', 'HEAD^0', '--', 'one']
            if case != 'only':
                args.append('two')
            p = r.run(args, b'y\ny\ny\n' if plain else b'y\ny\n', exe=FORI)
            events = r.dot/'events'
            if blocked:
                check(not events.exists() and not p.stdout and p.stderr, p)
                if case == 'clean':
                    check(b'driver-filtered' in p.stderr, p)
            else:
                check(events.read_bytes() == (b'display' if case == 'only' else b'displaysmudge'), (case, p))
                check(rules.read_bytes() == changed + b'\ntwo filter=view\n', case)
            if equivalent:
                check(not p.returncode and not one.exists() and not r.git('ls-files one'), p)
                check(two.read_bytes() == b'two\n' and r.git('show :two') == b'two', p)
            else:
                check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (case, p))
                if not blocked:
                    check(b'attributes changed before patch removal' in p.stderr, p)
                for path, stat, data in files:
                    check(os.path.samestat(stat, path.stat()) and path.read_bytes() == data, (case, path))
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')
            print('patch removal rules', table, case, 'PASS')


def patch_display_inputs(base, trace):
    for command in ('checkout', 'restore', 'reset'):
        for case in ('clean', 'legacy', 'binary', 'file', 'index', 'failed',
                     'binary-legacy', 'binary-file', 'binary-index', 'binary-failed', 'binary-short',
                     'mode-legacy', 'mode-file', 'mode-index', 'mode-failed', 'mode-short'):
            action = case.removeprefix('binary-').removeprefix('mode-')
            if command == 'reset' and action == 'file':
                continue
            r = Repo(base/command/case, FORI, trace, command == 'reset',
                     algorithm='sha256' if command == 'reset' else 'sha1')
            index = r.dot/'index'
            peer = index.read_bytes()
            one, two = r.root/'one', r.root/'two'
            if case != 'clean':
                one.write_bytes(b'local edits\n')
                two.write_bytes(b'new\0bytes' if case.startswith('binary') else b'other edits\n')
            if case.startswith('mode-'):
                r.git('config core.filemode true')
                two.chmod(0o755)
            if command == 'reset' and case != 'clean':
                r.git('add .')
            original = [(p, p.stat(), p.read_bytes()) for p in (one, two)]
            before = index.read_bytes()
            (r.dot/'peer').write_bytes(peer)
            script = 'printf hit >>.git/runs; cat'
            if action == 'file':
                script += '; printf peer >one' if case == 'binary-file' else '; printf peer >two'
            if action == 'index':
                script += '; mv .git/peer .git/index'
            if action == 'failed':
                script += '; exit 1'
            if action == 'short':
                label = 'old mode ' if case == 'mode-short' else 'Binary files '
                script = f'printf hit >>.git/runs; sed "/{label}/d"'
            paint = 'diff.color=always' if action == 'legacy' else 'color.ui=always'
            args = ['-c', paint, '-c', 'interactive.diffFilter=' + script, command, '-p', '--', 'one', 'two']
            p = r.run(args, b'y\ny\n', exe=FORI)
            receipt = r.dot/'runs'
            if action in ('clean', 'legacy'):
                check(not receipt.exists(), (case, p))
                check(p.returncode == (0 if case == 'clean' else 128), (case, p))
            else:
                check(receipt.read_bytes() == b'hit', (case, p))
                if case == 'binary':
                    check(not p.returncode and not p.stderr and p.stdout.count(b'(1/1)') == 1, p)
                    check(r.git('show :one') == b'one', args)
                    check(r.git('show :two') == (b'new\0bytes' if command == 'reset' else b'two'), args)
                else:
                    check(p.returncode == (1 if action in ('failed', 'short') else 128), (case, p))
            if action in ('legacy', 'failed', 'short'):
                check(not p.stdout and p.stderr, (case, p))
            if case != 'binary':
                check(index.read_bytes() == (peer if action == 'index' else before), (case, p))
            for path, stat, data in original:
                if case == 'binary' and command != 'reset' and path == one:
                    check(path.read_bytes() == b'one\n', case)
                    continue
                check(os.path.samestat(path.stat(), stat), (case, path))
                if case.startswith('mode-'):
                    check(path.stat().st_mode == stat.st_mode, (case, path))
                replaced = case in ('file', 'mode-file') and path == two or case == 'binary-file' and path == one
                check(path.read_bytes() == (b'peer' if replaced else data), case)
            check(not list(r.dot.glob('.fori-stage-*')), case)
            writers.check_locks(r)
            r.git('fsck --strict')


def patch_name_preflight(base, trace):
    for command in ('checkout', 'restore', 'reset'):
        r = Repo(base/command, FORI, trace, False)
        name = 'é\nname'
        path = r.root/name
        path.write_bytes(b'original\n')
        r.git(['add', '--', name])
        r.git('commit -qm original')
        path.write_bytes(b'local edits\n')
        if command == 'reset':
            r.git(['add', '--', name])
        before = (r.dot/'index').read_bytes()
        original = path.stat()
        for exe in (GIT, FORI):
            p = r.run(['-c', 'core.quotePath=invalid', command, '-p', '--', name], b'y\n', exe=exe)
            check(p.returncode == 128 and not p.stdout and p.stderr, (command, p))
            check((r.dot/'index').read_bytes() == before, command)
            check(os.path.samestat(original, path.stat()) and path.read_bytes() == b'local edits\n', command)
            writers.check_locks(r)
        r.git('fsck --strict')


def binary_patch_inputs(base, trace):
    for command in ('checkout', 'restore', 'reset'):
        for case in ('text', 'driver', 'delete', 'invalid', 'only'):
            r = Repo(base/command/case, FORI, trace, command == 'reset',
                     algorithm='sha256' if command == 'reset' else 'sha1')
            one, two = r.root/'one', r.root/'two'
            rules = r.dot/'info/attributes'
            if case == 'text':
                rules.write_bytes(b'two diff\n')
            if case in ('driver', 'invalid'):
                rules.write_bytes(b'two diff=image\n')
            original = b'base\0bytes\n'
            edited = b'edited\0bytes\n'
            two.write_bytes(original)
            r.git('add two')
            r.git('commit -qm original')
            one.write_bytes(b'first edit\n')
            if case == 'delete':
                two.unlink()
            else:
                two.write_bytes(edited)
            if command == 'reset':
                r.git('add -A')
            before = (r.dot/'index').read_bytes()
            first = one.stat()
            second = two.stat() if two.exists() else None
            paths = 'one two' if case in ('delete', 'invalid') else 'two'
            if case in ('driver', 'invalid'):
                r.git('config diff.image.binary ' + ('false' if case == 'driver' else 'invalid'))
            p = r.run(f'{command} -p -- {paths}', b'y\ny\n', exe=FORI)
            if case == 'invalid':
                r.git('config --unset diff.image.binary')
            if case == 'delete':
                check(not p.returncode and p.stdout.count(b'(1/1)') == 2, (command, p))
                check(p.stderr == (b"error: cannot apply binary patch to 'two' without full index line\n"
                                   b"error: two: patch does not apply\nerror: 'git apply' failed\n"), p)
                check(not two.exists() and r.git('show :one') == b'one', command)
                if command == 'reset':
                    check(os.path.samestat(first, one.stat()) and one.read_bytes() == b'first edit\n', command)
                    check(not r.git('ls-files two'), command)
                else:
                    check(one.read_bytes() == b'one\n' and r.git('show :two') == original.rstrip(b'\n'), command)
                check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
                r.git('fsck --strict')
                continue
            check(os.path.samestat(first, one.stat()) and one.read_bytes() == b'first edit\n', case)
            if case in ('text', 'driver'):
                check(not p.returncode and p.stdout.count(b'this hunk') == 1, (command, case, p))
                check(two.read_bytes() == (edited if command == 'reset' else original), case)
                check(r.git('show :two') == original.rstrip(b'\n'), case)
            else:
                if case == 'only':
                    check((p.returncode, p.stdout, p.stderr) == (0, b'Only binary files changed.\n', b''), p)
                else:
                    check(p.returncode == 128 and not p.stdout, (command, case, p))
                check((r.dot/'index').read_bytes() == before, case)
                if second:
                    check(os.path.samestat(second, two.stat()) and two.read_bytes() == edited, case)
                else:
                    check(not two.exists(), case)
            check(not (r.dot/'index.lock').exists() and not list(r.dot.glob('.fori-stage-*')), case)
            r.git('fsck --strict')


def restore_selection_preflight(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    names = ('one', 'two', '-p', '--no-staged', '-qW')
    for name in names:
        (r.root/name).write_bytes(b'staged edit\n')
    r.git(['add', '--', *names])
    originals = {}
    for name in names:
        path = r.root/name
        path.write_bytes(b'unsaved edits\n')
        originals[path] = path.stat()
    index = r.dot/'index'
    before = index.read_bytes(), r.oid(), r.git('reflog --format=%H HEAD')
    for patch in ([], ['-p']):
        for args, status in [(['-qSW', '--no-staged', '--no-worktree'], 128), (['--no-worktree'], 128),
                             (['-qS', '--no-staged'], 128), (['--so', '-p'], 128), (['--s'], 129),
                             (['--no-so=HEAD'], 129), (['--worktree=yes'], 129), (['--source='], 128)]:
            cmd = ['restore', *patch, *args, '--', 'one', 'two']
            p = r.run(cmd, b'y\ny\n', exe=FORI)
            check(p.returncode == status and p.stderr and not p.stdout, (cmd, p))
            check(before == (index.read_bytes(), r.oid(), r.git('reflog --format=%H HEAD')), cmd)
            for path, original in originals.items():
                check(os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved edits\n', path)
            check(not list(r.dot.glob('.fori-stage-*')), cmd)
            writers.check_locks(r)
    r.git('fsck --strict')


def patch_mode_retry(base, trace, table):
    # Matching the staged bytes on fallback is not enough to publish a refresh.
    for case in ('accept', 'decline', 'broken-display', 'late-index'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        one, two = r.root/'one', r.root/'two'
        two.chmod(0o755)
        os.utime(two, (1577880000,) * 2)
        r.git('add two')
        staged = r.git('ls-files -s two')
        check(staged.startswith(b'100755 '), case)
        index = r.dot/'index'
        before = index.read_bytes()
        args = ['restore', '-SWps', 'HEAD^0', '--', 'two']
        if case in ('accept', 'decline'):
            two.write_bytes(b'unstaged edit\n')
            stat = two.stat()
            p = r.run(args, b'y\ny\n' + (b'y\n' if case == 'accept' else b'n\n'), exe=FORI)
            check(not p.returncode and b'Apply them to the worktree anyway?' in p.stdout, p)
            check(r.git('ls-files -s two') == staged and r.git('show :two') == b'two', case)
            if case == 'accept':
                check(two.read_bytes() == b'two\n' and not two.stat().st_mode & 0o111, case)
                check(r.git('diff-files --name-only') == b'two', case)
            else:
                check(os.path.samestat(stat, two.stat()) and two.read_bytes() == b'unstaged edit\n', case)
                check(two.stat().st_mode == stat.st_mode and index.read_bytes() == before, case)
        else:
            one.write_bytes(b'unsaved sibling\n')
            # A divergent staged mode forces the new combined preimage check.
            (r.dot/'peer').write_bytes(before)
            r.git('update-index --chmod=-x two')
            if case == 'broken-display':
                before = index.read_bytes()
            action = 'mv .git/peer .git/index; cat' if case == 'late-index' else 'grep -v "old mode "'
            cmd = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=echo hit >>.git/calls; ' + action,
                   'checkout', '-p', 'HEAD', '--', 'one', 'two']
            original = one.stat(), two.stat()
            p = r.run(cmd, b'y\n' * 4, exe=FORI)
            check((r.dot/'calls').read_bytes() == b'hit\n', p)
            if case == 'broken-display':
                check(p.returncode == 1 and not p.stdout and b'mismatched output from interactive.diffFilter' in p.stderr, p)
            else:
                check(p.returncode == 128 and not (r.dot/'peer').exists(), p)
            check(index.read_bytes() == before and one.read_bytes() == b'unsaved sibling\n', case)
            check(two.read_bytes() == b'two\n' and two.stat().st_mode == original[1].st_mode, case)
            check(all(os.path.samestat(s, p.stat()) for s, p in zip(original, (one, two))), case)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('patch mode retry', table, case, 'PASS')


def patch_mode_stats(base, trace, table):
    for eol in ('lf', 'crlf'):
        for raw in (False, True):
            r = Repo(base/eol/str(raw), FORI, trace, table, algorithm='sha256' if table else 'sha1')
            r.git('config core.filemode true')
            path = r.root/'one'
            original = b'base\r\n' if raw else b'base\n'
            path.write_bytes(original)
            os.utime(path, (1577880000,) * 2)
            r.git('add one')
            r.git('commit -qm original')
            (r.dot/'info/attributes').write_text(f'one text eol={eol}\n')
            path.write_bytes(b'edited\r\n' if eol == 'crlf' else b'edited\n')
            path.chmod(0o755)
            os.utime(path, (1577880010,) * 2)
            r.git('add one')
            p = r.run('checkout -p HEAD -- one', b'y\ny\n', exe=FORI)
            expected = b'base\r\n' if eol == 'crlf' else original
            check(not p.returncode and path.read_bytes() == expected and not path.stat().st_mode & 0o111, p)
            check(r.git('ls-files -s one').startswith(b'100644 ') and r.git('show :one') == original.rstrip(b'\n'), p)
            # The checkout recipe may be empty even though cleaning strips CRLF.
            size = 0 if raw else len(expected)
            check(f'size: {size}\t'.encode() in r.git('ls-files --debug one'), (eol, raw))
            check(r.git('diff-files --name-only') == (b'one' if raw else b''), (eol, raw))
            writers.check_locks(r)
            r.git('fsck --strict')
            print('patch mode stats', table, eol, raw, 'PASS')


def patch_mode_smudge_stats(base, trace, table):
    for binary in (False, True):
        for copy in (False, True):
            r = Repo(base/str(binary)/str(copy), FORI, trace, table, algorithm='sha256' if table else 'sha1')
            r.git('config core.filemode true')
            one, two = r.root/'one', r.root/'two'
            (r.dot/'info/attributes').write_bytes(b'one filter=view' + (b' -diff\n' if binary else b'\n'))
            body = 'cat' if copy else 'sed "s/^/view:/"'
            r.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tee .git/input | ' + body])
            os.utime(one, (1577880000,) * 2)
            two.write_bytes(b'changed\n')
            os.utime(two, (1577880000,) * 2)
            r.git('add one two')
            before = r.git('ls-files --debug one')
            check(b'size: 4\t' in before, before)
            with one.open('rb'):
                one.write_bytes(b'unsaved\n')
                one.chmod(0o755)
                os.utime(one, (1577880010,) * 2)
                p = r.run('-c core.abbrev=no checkout -p HEAD -- one two', b'y\n' * 5, exe=FORI)
                check(not p.returncode and b'Apply them to the worktree anyway?' in p.stdout, p)
                check(one.read_bytes() == (b'one\n' if copy else b'view:one\n') and not one.stat().st_mode & 0o111, p)
                check((r.dot/'calls').read_bytes() == b'one\n' and (r.dot/'input').read_bytes() == b'one\n', p)
                check(r.git('show :one') == b'one' and r.git('ls-files -s one').startswith(b'100644 '), p)
                check(two.read_bytes() == b'two\n' and r.git('show :two') == b'two', p)
                after = r.git('ls-files --debug one')
                check((before != after) == copy and b'size: 4\t' in after, (before, after))
                check(r.git('diff-files --name-only') == (b'' if copy else b'one'), p)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('patch smudge mode stats', table, binary, copy, 'PASS')


def patch_mode_smudge_peers(base, trace, table):
    for case in ('before', 'after', 'rules', 'file', 'chmod', 'sibling', 'index', 'override', 'unrelated'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'pending\n')
        one.chmod(0o755)
        two.write_bytes(b'unsaved sibling\n')
        attrs, config, index = r.dot/'info/attributes', r.dot/'config', r.dot/'index'
        attrs.write_bytes(b'one filter=view\n')
        peer = index.read_bytes()
        r.git('add one two')
        before = index.read_bytes()
        check(before != peer, case)
        (r.dot/'peer').write_bytes(peer)
        display = 'printf D >>.git/events; cat'
        smudge = 'printf S >>.git/events; tee .git/input | sed "s/^/view:/"'
        swap = 'mv .git/changed .git/config'
        actions = {'after': swap, 'rules': 'echo "one filter=other" >.git/info/attributes',
                   'file': 'printf peer >replacement; mv replacement one', 'chmod': 'chmod -x one',
                   'sibling': 'printf peer >two', 'index': 'mv .git/peer .git/index'}
        if case in actions:
            smudge += '; ' + actions[case]
        else:
            display += '; ' + swap
        r.git(['config', 'filter.view.smudge', smudge])
        r.git(['config', 'filter.other.smudge', 'touch .git/other; cat'])
        extra = (b'\n[unrelated]\n key = true\n' if case == 'unrelated' else
                 b'\n[filter "view"]\n smudge = touch .git/other\n')
        changed = config.read_bytes() + extra
        (r.dot/'changed').write_bytes(changed)
        args = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + display]
        if case == 'override':
            args += ['-c', 'filter.view.smudge=' + smudge]
        with one.open('rb') as first, two.open('rb') as second:
            p = r.run([*args, 'checkout', '-p', 'HEAD', '--', 'one', 'two'], b'y\nn\ny\n', exe=FORI)
            check((r.dot/'events').read_bytes() == (b'D' if case == 'before' else b'DS'), (case, p))
            check(not (r.dot/'other').exists(), case)
            if case == 'before':
                check(not (r.dot/'input').exists(), case)
            else:
                check((r.dot/'input').read_bytes() == b'pending\n', case)
            if case in ('before', 'after', 'override', 'unrelated'):
                check(config.read_bytes() == changed, case)
            if case == 'rules':
                check(attrs.read_bytes() == b'one filter=other\n', case)
            if case in ('override', 'unrelated'):
                check(not p.returncode and one.read_bytes() == b'view:pending\n' and two.read_bytes() == b'two\n', p)
                check(r.git('show :one') == b'pending' and not one.stat().st_mode & 0o111, case)
                check(r.git('diff-files --name-only') == b'one', case)
            else:
                check(p.returncode == 128 and index.read_bytes() == (peer if case == 'index' else before), (case, p))
                if case in ('before', 'after'):
                    check(b'filter settings changed' in p.stderr, p)
                check(os.path.samestat(os.fstat(first.fileno()), one.stat()) == (case != 'file'), case)
                check(os.path.samestat(os.fstat(second.fileno()), two.stat()), case)
                check(one.read_bytes() == (b'peer' if case == 'file' else b'pending\n'), case)
                check(bool(one.stat().st_mode & 0o100) == (case not in ('file', 'chmod')), case)
                check(two.read_bytes() == (b'peer' if case == 'sibling' else b'unsaved sibling\n'), case)
        writers.check_locks(r)
        check(not list(r.dot.glob('.fori-stage-*')), case)
        r.git('fsck --strict')
        print('patch smudge mode peer', table, case, 'PASS')


def patch_mode_rules(base, trace, table):
    for case in ('display', 'smudge', 'config', 'same'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        one, two = r.root/'one', r.root/'two'
        one.chmod(0o755)
        one.write_bytes(b'unsaved\r\n')
        two.write_bytes(b'unsaved sibling\n')
        attrs = r.dot/'info/attributes'
        attrs.write_bytes(b'two filter=view\n' if case != 'config' else b'')
        r.git('add one two')
        swap = r"printf 'one text eol=lf\ntwo filter=view\n' >.git/info/attributes"
        display = 'printf display >>.git/hits; cat'
        smudge = 'printf smudge >>.git/hits; cat'
        if case == 'smudge':
            smudge += '; ' + swap
        elif case == 'config':
            display += r"; printf '\n[core]\n autocrlf = input\n' >>.git/config"
        elif case == 'same':
            display += "; echo '# note' >>.git/info/attributes"
        else:
            display += '; ' + swap
        r.git(['config', 'filter.view.smudge', smudge])
        before = (r.dot/'index').read_bytes()
        originals = [(p, p.stat(), p.read_bytes()) for p in (one, two)]
        p = r.run(['-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + display,
                   'checkout', '-p', 'HEAD', '--', 'one', 'two'], b'y\nn\ny\n', exe=FORI)
        check((r.dot/'hits').read_bytes() == (b'display' if case == 'config' else b'displaysmudge'), case)
        if case == 'same':
            check(not p.returncode and one.read_bytes() == b'unsaved\r\n' and not one.stat().st_mode & 0o111, p)
            check(two.read_bytes() == b'two\n' and attrs.read_bytes().endswith(b'# note\n'), case)
        else:
            if case == 'config':
                check(r.git('config core.autocrlf') == b'input' and b'filter settings changed' in p.stderr, p)
            else:
                check(attrs.read_bytes().startswith(b'one text eol=lf\n') and b'attributes changed' in p.stderr, p)
            check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, p)
            for path, stat, data in originals:
                check(os.path.samestat(stat, path.stat()) and stat.st_mode == path.stat().st_mode, case)
                check(path.read_bytes() == data, case)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('patch mode rules', table, case, 'PASS')


def patch_filter_refresh(base, trace, table):
    for matches in (False, True):
        r = Repo(base/str(matches), FORI, trace, table, algorithm='sha256' if table else 'sha1')
        path = r.root/'one'
        path.write_bytes(b'pending\n')
        os.utime(path, (1577880000,) * 2)
        r.git('add one')
        (r.dot/'info/attributes').write_bytes(b'one filter=view\n')
        r.git(['config', 'filter.view.clean', ''])
        body = 'sed s/one/pending/' if matches else 'cat'
        r.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tee .git/input | ' + body])
        # Both the preimage and the selected output can clean to the same staged blob.
        os.utime(path, (1577880010,) * 2)
        with path.open('rb') as original:
            p = r.run('restore -ps HEAD -- one', b'y\n', exe=FORI)
            check(not p.returncode and not os.path.samestat(os.fstat(original.fileno()), path.stat()), p)
            check((r.dot/'calls').read_bytes() == b'one\n' and (r.dot/'input').read_bytes() == b'one\n', p)
            check(path.read_bytes() == (b'pending\n' if matches else b'one\n') and r.git('show :one') == b'pending', p)
            expected = int(path.stat().st_mtime) if matches else 1577880010
            check(expected != 1577880000 and f'mtime: {expected}:'.encode() in r.git('ls-files --debug one'), p)
            check(r.git('diff-files --name-only') == (b'' if matches else b'one'), p)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('patch filter refresh', table, matches, 'PASS')


def patch_indexed_rules(base, trace, table):
    for case in ('matching', 'driver', 'eol'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        folder = r.root/'gone'
        folder.mkdir()
        file, attrs = folder/'a', folder/'.gitattributes'
        file.write_bytes(b'base\n')
        os.utime(file, (1577880000,) * 2)
        rule = {'matching': b'text eol=crlf', 'driver': b'filter=hidden', 'eol': b'text eol=lf'}[case]
        attrs.write_bytes(b'a ' + rule + b'\n')
        r.git('add gone')
        r.git('commit -qm nested')
        attrs.unlink()
        file.unlink()
        folder.rmdir()
        (r.root/'.gitattributes').write_bytes(b'gone/a text eol=crlf\n')
        r.git(['config', 'filter.hidden.clean', 'printf C >>.git/events; cat'])
        r.git(['config', 'filter.hidden.smudge', 'printf S >>.git/events; cat'])
        staged = r.git('ls-files -s gone')
        p = r.run('checkout -p -- gone/a', b'y\n', exe=FORI)
        check(not p.returncode and file.read_bytes() == b'base\r\n' and not attrs.exists(), (case, p))
        check(not (r.dot/'events').exists() and r.git('ls-files -s gone') == staged, case)
        stamp = file.stat().st_mtime_ns if case == 'matching' else 1577880000 * 10**9
        check(b'mtime: %d:%d' % divmod(stamp, 10**9) in r.git('ls-files --debug gone/a'), case)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('patch indexed rules', table, case, 'PASS')


def patch_plain_rules(base, trace, table):
    for case in ('activate', 'late', 'lf', 'late-lf', 'auto', 'global', 'mode', 'missing', 'remove',
                 'equivalent', 'other', 'inactive', 'override', 'index'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        one, two = r.root/'one', r.root/'two'
        attrs, config = r.dot/'info/attributes', r.dot/'config'
        late = case.startswith('late')
        initial = b'one -diff\n' if case in ('missing', 'remove') else b''
        if late:
            initial += b'two filter=other\n'
        attrs.write_bytes(initial)
        if case == 'remove':
            r.git('rm -q one')
            r.git('commit -qm absent')
        if case == 'missing':
            one.unlink()
        else:
            one.write_bytes(b'unsaved\r\n')
        if case == 'mode':
            one.chmod(0o755)
        two.write_bytes(b'unsaved sibling\n')
        if case in ('remove', 'index'):
            r.git('add one two')
        rule = b'one filter=view\n'
        extra = b'\n[filter "view"]\n smudge = touch .git/unexpected\n'
        if case in ('lf', 'late-lf'):
            rule, extra = b'one text eol=lf\n', b''
        elif case in ('auto', 'override'):
            rule, extra = b'', b'\n[core]\n autocrlf = input\n'
        elif case == 'global':
            rule, extra = b'', b'\n[core]\n attributesfile = custom\n'
            (r.root/'custom').write_bytes(b'one text eol=lf\n')
        elif case == 'other':
            rule = b'unselected filter=view\n'
        elif case == 'equivalent':
            rule, extra = b'# unchanged\n', b'\n# note\n'
        elif case == 'inactive':
            extra = b''
        (r.dot/'rules').write_bytes(initial + rule)
        swap = '; mv .git/changed .git/config; mv .git/rules .git/info/attributes'
        display = 'printf D >>.git/events; cat' + ('' if late else swap)
        smudge = 'printf S >>.git/events; cat' + (swap if late else '')
        r.git(['config', 'filter.other.smudge', smudge])
        changed = config.read_bytes() + extra
        (r.dot/'changed').write_bytes(changed)
        index = (r.dot/'index').read_bytes()
        originals = [(p, p.stat(), p.read_bytes()) for p in (one, two) if p.exists()]
        cmd = {'remove': ['restore', '-SWps', 'HEAD^0'], 'index': ['reset', '-p']}.get(case, ['checkout', '-p'])
        override = ['-c', 'core.autocrlf=false'] if case == 'override' else []
        p = r.run([*override, '-c', 'core.abbrev=no', '-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + display,
                   *cmd, '--', 'one', 'two'], b'y\n' * 5, exe=FORI)
        check((r.dot/'events').read_bytes() == (b'DS' if late else b'D'), (case, p))
        check(config.read_bytes() == changed and attrs.read_bytes() == initial + rule, case)
        check(not (r.dot/'unexpected').exists(), case)
        if case in ('equivalent', 'other', 'inactive', 'override'):
            check(not p.returncode and one.read_bytes() == b'one\n' and two.read_bytes() == b'two\n', p)
        else:
            if case == 'index':
                check(not p.returncode and r.git('show :one') == b'one' and r.git('show :two') == b'two', p)
            else:
                message = b'attributes changed' if case in ('lf', 'late-lf') else b'filter settings changed'
                check(p.returncode == 128 and message in p.stderr, (case, p))
                check((r.dot/'index').read_bytes() == index and one.exists() == (case != 'missing'), case)
            for path, stat, data in originals:
                check(os.path.samestat(stat, path.stat()) and path.stat().st_mode == stat.st_mode, case)
                check(path.read_bytes() == data, case)
        writers.check_locks(r)
        check(not list(r.dot.glob('.fori-stage-*')), case)
        r.git('fsck --strict')
        print('patch plain rules', table, case, 'PASS')


def patch_inactive_filter(base, trace, table):
    for case in ('display', 'late', 'both', 'mode', 'missing', 'remove', 'empty', 'unrelated', 'unchanged'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        one, two = r.root/'one', r.root/'two'
        attrs, config = r.dot/'info/attributes', r.dot/'config'
        rules = b'one filter=view' + (b' -diff' if case in ('missing', 'remove') else b'') + b'\ntwo filter=other\n'
        attrs.write_bytes(rules)
        if case == 'remove':
            one.unlink()
            r.git('add -u one')
            r.git('commit -qm absent')
        if case == 'missing':
            one.unlink()
        else:
            one.write_bytes(b'local edit\n')
        if case == 'mode':
            one.chmod(0o755)
        two.write_bytes(b'unsaved sibling\n')
        if case == 'remove':
            r.git('add one two')
        if case == 'empty':
            r.git(['config', 'filter.view.smudge', ''])
        display = 'printf D >>.git/events; cat'
        smudge = 'printf S >>.git/events; cat'
        swap = 'mv .git/changed .git/config'
        if case == 'both':
            swap += r"; printf 'one filter=second\ntwo filter=other\n' >.git/info/attributes"
        if case == 'late':
            smudge += '; ' + swap
        else:
            display += '; ' + swap
        r.git(['config', 'filter.other.smudge', smudge])
        name = 'second' if case in ('both', 'unrelated') else 'view'
        extra = f'\n[filter "{name}"]\n smudge = touch .git/unexpected\n'.encode()
        changed = config.read_bytes() + (extra if case != 'unchanged' else b'\n# note\n')
        (r.dot/'changed').write_bytes(changed)
        index = (r.dot/'index').read_bytes()
        originals = [(p, p.stat(), p.read_bytes()) for p in (one, two) if p.exists()]
        cmd = ['restore', '-SWps', 'HEAD^0'] if case == 'remove' else ['checkout', '-p']
        p = r.run(['-c', 'core.abbrev=no', '-c', 'color.ui=always', '-c', 'interactive.diffFilter=' + display,
                   *cmd, '--', 'one', 'two'], b'y\n' * 5, exe=FORI)
        success = case in ('unrelated', 'unchanged')
        check((r.dot/'events').read_bytes() == (b'DS' if success or case == 'late' else b'D'), (case, p))
        check(config.read_bytes() == changed and not (r.dot/'unexpected').exists(), case)
        check(attrs.read_bytes() == (rules.replace(b'view', b'second') if case == 'both' else rules), case)
        if success:
            check(not p.returncode and one.read_bytes() == b'one\n' and two.read_bytes() == b'two\n', p)
            check(not r.git('diff-files --name-only'), case)
        else:
            check(p.returncode == 128 and b'filter settings changed' in p.stderr, (case, p))
            check((r.dot/'index').read_bytes() == index and one.exists() == (case != 'missing'), case)
            for path, stat, data in originals:
                check(os.path.samestat(stat, path.stat()) and path.stat().st_mode == stat.st_mode, case)
                check(path.read_bytes() == data, case)
        writers.check_locks(r)
        check(not list(r.dot.glob('.fori-stage-*')), case)
        r.git('fsck --strict')
        print('patch inactive filter', table, case, 'PASS')


def patch_mode_preflight(base, trace, table):
    for case in ('binary', 'binary-converted', 'converted', 'filtered', 'unstaged', 'divergent',
                 'external', 'unset', 'clean', 'required', 'empty-required', 'empty', 'process'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'unsaved sibling\n')
        two.chmod(0o755)
        if case in ('converted', 'binary-converted'):
            (r.dot/'info/attributes').write_bytes(b'two text eol=crlf\n')
            if case == 'binary-converted':
                two.write_bytes(b'changed\0bytes')
        elif case in ('external', 'unset', 'clean', 'required', 'empty-required', 'empty', 'process'):
            (r.dot/'info/attributes').write_bytes(b'two filter=view\n')
            if case != 'unset':
                r.git(['config', 'filter.view.smudge', '' if case.startswith('empty') else 'echo %f >>.git/smudge; cat'])
            if case == 'clean':
                r.git(['config', 'filter.view.clean', 'touch .git/clean; cat'])
            if case in ('required', 'empty-required'):
                r.git('config filter.view.required true')
            if case == 'process':
                r.git(['config', 'filter.view.process', 'touch .git/process; exit 1'])
        elif case == 'binary':
            two.write_bytes(b'changed\0bytes')
        elif case == 'filtered':
            two.write_bytes(b'changed text\n')
        elif case == 'divergent':
            two.write_bytes(b'pending\n')
            r.git('add two')
            two.write_bytes(b'two\n')
        args = ['-c', 'color.ui=always', '-c', 'interactive.diffFilter=tee .git/seen', 'checkout', '-p']
        if case in ('converted', 'external', 'unset', 'empty'):
            p = r.run([*args, '--', 'one', 'two'], b'y\n' * 4, exe=FORI)
            check(not p.returncode and b'Discard mode change' in p.stdout, p)
            check((r.dot/'seen').read_bytes().count(b'old mode ') == 1, case)
            if case == 'external':
                check((r.dot/'smudge').read_bytes() == b'two\n' and not p.stderr, p)
            if case in ('unset', 'empty'):
                check(not p.stderr and not r.git('diff-files --name-only'), p)
                check(not any((r.dot/name).exists() for name in ('clean', 'smudge', 'process')), case)
            expected = b'two\r\n' if case == 'converted' else b'two\n'
            check(one.read_bytes() == b'one\n' and two.read_bytes() == expected and not two.stat().st_mode & 0o111, case)
            check(r.git('show :two') == b'two' and r.git('ls-files -s two').startswith(b'100644 '), case)
            writers.check_locks(r)
            r.git('fsck --strict')
            label = {'converted': 'converted', 'external': 'smudge'}.get(case, case)
            print('patch', label, 'mode', table, 'PASS')
            continue
        if case in ('binary', 'binary-converted'):
            stat = two.stat()
            p = r.run([*args, '--', 'one', 'two'], b'y\n' * 4, exe=FORI)
            check(not p.returncode and b'Discard mode change' in p.stdout, p)
            check(p.stderr == (b"error: cannot apply binary patch to 'two' without full index line\n"
                               b"error: two: patch does not apply\nerror: 'git apply' failed\n"), p)
            check((r.dot/'seen').read_bytes().count(b'old mode ') == 1, case)
            check(os.path.samestat(stat, two.stat()) and stat.st_mode == two.stat().st_mode, case)
            check(two.read_bytes() == b'changed\0bytes' and one.read_bytes() == b'one\n', case)
            check(r.git('show :two') == b'two' and r.git('ls-files -s two').startswith(b'100644 '), case)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('patch binary mode' if case == 'binary' else 'patch converted binary mode', table, 'PASS')
            continue
        if case == 'filtered':
            p = r.run([*args, '--', 'one', 'two'], b'y\n' * 4, exe=FORI)
            check(not p.returncode and not p.stderr and b'Discard mode change' in p.stdout, p)
            seen = (r.dot/'seen').read_bytes().split(b'diff --git ')
            check(len(seen) == 3 and seen[2].index(b'old mode ') < seen[2].index(b'index '), case)
            check(one.read_bytes() == b'one\n' and two.read_bytes() == b'two\n' and not two.stat().st_mode & 0o111, case)
            check(r.git('show :two') == b'two' and r.git('ls-files -s two').startswith(b'100644 '), case)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('patch filtered mode', table, 'PASS')
            continue
        if case in ('unstaged', 'divergent'):
            p = r.run([*args, 'HEAD', '--', 'one', 'two'], b'y\n' * 4, exe=FORI)
            check(not p.returncode and b'Apply them to the worktree anyway?' in p.stdout, p)
            check(p.stderr.count(b'warning: two has type 100644, expected 100755') == (2 if case == 'unstaged' else 0), p)
            check((r.dot/'seen').read_bytes().count(b'old mode ') == 1, case)
            check(one.read_bytes() == b'one\n' and two.read_bytes() == b'two\n' and not two.stat().st_mode & 0o111, case)
            check(r.git('show :one') == b'one' and r.git('ls-files -s two').startswith(b'100644 '), case)
            check(r.git('show :two') == (b'two' if case == 'unstaged' else b'pending'), case)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('patch mode split', table, case, 'PASS')
            continue
        before = (r.dot/'index').read_bytes()
        originals = [(p, p.stat(), p.read_bytes()) for p in (one, two)]
        answers = r.root/'answers'
        answers.write_bytes(b'y\n' * 4)
        with answers.open('rb') as stream:
            p = subprocess.run(argv(FORI, [*args, '--', 'one', 'two']), cwd=r.root, env=r.env,
                               stdin=stream, capture_output=True)
            message = b'interactive process filter' if case == 'process' else b'mode change'
            check(p.returncode == 128 and message in p.stderr and not p.stdout and stream.tell() == 0, p)
        check(not any((r.dot/name).exists() for name in ('clean', 'smudge', 'process')), case)
        check(not (r.dot/'seen').exists() and (r.dot/'index').read_bytes() == before, case)
        for path, stat, data in originals:
            check(os.path.samestat(stat, path.stat()) and stat.st_mode == path.stat().st_mode, case)
            check(path.read_bytes() == data, case)
        writers.check_locks(r)
        r.git('fsck --strict')
    print('patch mode preflight', table, 'PASS unread answers')


def resolution_mode_preflight(base, trace, table):
    for case in ('link-stage', 'link-file', 'clean', 'required', 'process'):
        r = Repo(base/case, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        r.git('config core.filemode true')
        ours, theirs = r.oid(':one'), r.oid(':two')
        mode = '120000' if case == 'link-stage' else '100755'
        r.git('update-index --force-remove two')
        r.git('update-index --index-info', f'100644 {ours} 2\ttwo\n{mode} {theirs} 3\ttwo\n'.encode())
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'unsaved sibling\n')
        if case == 'link-file':
            two.unlink()
            two.symlink_to('one')
        else:
            two.write_bytes(b'pending resolution\n')
            two.chmod(0o755)
        if case in ('clean', 'required', 'process'):
            (r.dot/'info/attributes').write_bytes(b'two filter=view\n')
            r.git(['config', 'filter.view.smudge', 'printf S >>.git/events; cat'])
            if case == 'required':
                r.git('config filter.view.required true')
            else:
                r.git(['config', 'filter.view.' + case, 'printf C >>.git/events; exit 1'])
        before = (r.dot/'index').read_bytes()
        files = [(path, path.lstat(), path.read_bytes()) for path in (one, two)]
        answers = r.root/'answers'
        answers.write_bytes(b'y\n' * 5)
        for command in ('checkout -p HEAD', 'restore -ps HEAD', 'restore -SWps HEAD^0'):
            with answers.open('rb') as stream:
                p = subprocess.run(argv(FORI, command + ' -- one two'), cwd=r.root, env=r.env, stdin=stream, capture_output=True)
                check(p.returncode == 128 and not p.stdout and p.stderr and stream.tell() == 0, (case, p))
            check(not (r.dot/'events').exists() and (r.dot/'index').read_bytes() == before, case)
            for path, original, data in files:
                check(os.path.samestat(original, path.lstat()) and original.st_mode == path.lstat().st_mode, case)
                check(path.read_bytes() == data, case)
            writers.check_locks(r)
        r.git('fsck --strict')
        print('resolution mode preflight', table, case, 'PASS unread answers')


def structural_resolution_inputs(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    ours, theirs = seed.oid(':one'), seed.oid(':two')
    seed.git('update-index --force-remove one')
    for name in ('one', 'three'):
        seed.git('update-index --index-info', f'100644 {ours} 2\t{name}\n100755 {theirs} 3\t{name}\n'.encode())
    (seed.root/'one').unlink()
    (seed.root/'three').write_bytes(b'pending removal\n')
    (seed.root/'two').write_bytes(b'unsaved sibling\n')
    before = (seed.dot/'index').read_bytes()
    cmd = 'restore -SWps HEAD^0 -- one three two' if table else 'checkout -p HEAD -- one three two'
    args, answers = argv(FORI, cmd), b'y\n' * 5
    reference = Repo(base/'reference', GIT, trace, table, seed=seed)
    expected = reference.run(cmd, answers, exe=GIT)
    check(not expected.returncode and expected.stdout.count(b'one: needs merge') == 1, expected)
    check(reference.git('ls-files --resolve-undo') == seed.git('ls-files -u one'), cmd)
    check(reference.git('ls-files -u') == seed.git('ls-files -u three'), cmd)

    def restored(r, p):
        check(not p.returncode and (p.stdout, p.stderr) == (expected.stdout, expected.stderr), p)
        check((r.root/'one').read_bytes() == b'one\n' and not (r.root/'three').exists(), cmd)
        check((r.root/'two').read_bytes() == b'two\n', cmd)
        check(r.git('ls-files -s --resolve-undo') == reference.git('ls-files -s --resolve-undo'), cmd)
        check(not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
        r.git('fsck --strict')

    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')
    restored(control, p)
    for n, (op, leaf) in enumerate((('rename', '1'), ('write', 'one'), ('close', 'two'),
                                    ('write', '.git/index.lock'), ('close', '.git/index.lock'),
                                    ('rename', '.git/index'))):
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/str(n), FORI, trace, table, seed=seed)
        originals = [(path, path.stat(), path.read_bytes()) for path in (r.root/'two', r.root/'three')]
        full = op == 'write'
        failure = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, failure, 'restore', full=full)
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p))
        check(not (r.root/'one').exists() and not list(r.dot.glob('.fori-stage-*')), site)
        for path, prior, data in originals:
            check(os.path.samestat(prior, path.stat()) and path.read_bytes() == data, site)
        writers.check_locks(r)
        restored(r, r.run(cmd, answers, exe=FORI))
        print('structural resolution retry', table, op, leaf, 'PASS')

    for case in ('recreate', 'held'):
        r = Repo(base/case, FORI, trace, table, seed=seed)
        one, two, three = (r.root/n for n in ('one', 'two', 'three'))
        removed, sibling = three.stat(), two.stat()
        with three.open('r+b', buffering=0) as editor:
            def edit():
                check(one.read_bytes() == b'one\n' and not three.exists() and not two.exists(), cmd)
                if case == 'held':
                    editor.write(b'edited after removal\n')
                else:
                    three.write_bytes(b'recreated by peer\n')

            status = r.overlap(cmd, 'create two', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
                               held=['index.lock'], receipt=edit, success=(False, True))
        check(status == (128, 0) and not r.errors, (cmd, status, r.errors, r.gated_stderr))
        check(not one.exists() and (r.dot/'index').read_bytes() == before, cmd)
        check(os.path.samestat(sibling, two.stat()) and two.read_bytes() == b'unsaved sibling\n', cmd)
        saved, = r.dot.glob('.fori-stage-*/*')
        check(os.path.samestat(removed, saved.stat()) and os.fsencode(saved) in r.gated_stderr, cmd)
        if case == 'held':
            check(b'verify saved checkout input' in r.gated_stderr and not three.exists(), r.gated_stderr)
            check(saved.read_bytes() == b'edited after removal\n', cmd)
        else:
            check(b"path 'three' changed before checkout publication" in r.gated_stderr, r.gated_stderr)
            check(three.read_bytes() == b'recreated by peer\n' and saved.read_bytes() == b'pending removal\n', cmd)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('resolution removal peer', table, case, 'PASS')


def resolution_preflight(base, trace, table):
    # An unsupported later conflict must not consume the earlier sibling's answer.
    for name in ('two', 'untracked'):
        r = Repo(base/name, FORI, trace, table, algorithm='sha256' if table else 'sha1')
        ours, theirs = r.oid(':one'), r.oid(':two')
        r.git('update-index --force-remove ' + name)
        stages = f'100644 {ours} 2\t{name}\n100644 {theirs} 3\t{name}\n'
        r.git('update-index --index-info', stages.encode())
        conflict, sibling = r.root/name, r.root/'one'
        if name == 'two':
            conflict.unlink()
        else:
            conflict.write_bytes(b'pending resolution\n')
        sibling.write_bytes(b'unsaved sibling\n')
        original = sibling.stat()
        commands = ('checkout -p HEAD', 'restore -ps HEAD', 'restore -SWp')
        for n, command in enumerate(commands):
            cmd = command + ' -- one ' + name
            results = []
            for side, exe in enumerate((GIT, FORI)):
                trial = Repo(base/f'{name}-{n}-{side}', exe, trace, table, seed=r)
                p = trial.run(cmd, b'y\n' * 4, exe=exe)
                check(not p.returncode and (trial.root/'one').read_bytes() == b'one\n', p)
                path = trial.root/name
                check(path.read_bytes() == b'two\n' if name == 'two' else not path.exists(), cmd)
                results.append((p.stdout, p.stderr, trial.git('ls-files -s --resolve-undo')))
                writers.check_locks(trial)
                trial.git('fsck --strict')
            check(results[0] == results[1], (cmd, results))
        # A nonregular base still requires refusal before prompting about the sibling.
        r.git('update-index --force-remove ' + name)
        r.git('update-index --index-info', (f'120000 {ours} 1\t{name}\n' + stages).encode())
        index = r.dot/'index'
        before = index.read_bytes()
        answers = r.root/'answers'
        answers.write_bytes(b'y\n' * 4)
        for command in commands:
            cmd = command + ' -- one ' + name
            with answers.open('rb') as stream:
                p = subprocess.run(argv(FORI, cmd), cwd=r.root, env=r.env, stdin=stream, capture_output=True)
                check(p.returncode == 128 and not p.stdout and stream.tell() == 0, (cmd, p))
                check(b'interactive unmerged mode change' in p.stderr, p.stderr)
            check(index.read_bytes() == before and os.path.samestat(original, sibling.stat()), cmd)
            check(sibling.read_bytes() == b'unsaved sibling\n', cmd)
            check(not conflict.exists() if name == 'two' else conflict.read_bytes() == b'pending resolution\n', cmd)
            writers.check_locks(r)
        r.git('fsck --strict')
    print('patch resolution preflight', table, 'PASS unread answers')


def patch_list_preflight(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    names = ('one', 'two', '-p', '--')
    for name in names:
        (r.root/name).write_bytes(b'staged\n')
    r.git(['add', '--', *names])
    stats = {}
    for name in names:
        path = r.root/name
        path.write_bytes(b'unsaved edits\n')
        stats[path] = path.stat()
    index = r.dot/'index'
    before = index.read_bytes(), r.oid(), r.git('reflog --format=%H HEAD')
    answers = r.root/'answers'
    answers.write_bytes(b'y\n' * len(names))
    source = '--pathspec-from-file=-'
    missing = '--pathspec-from-file=:(optional)absent'
    conflicts = {
        'checkout': ['-fp', '-qdp', '-2p HEAD', '-p --merge --force', '--force -3p'],
        'restore': ['-p --ignore-unmerged', '-W2psHEAD', '-S2p', '-SW3p', '-p --ours -sHEAD'],
        'reset': [],
    }
    for cmd in ('checkout', 'restore', 'reset'):
        if cmd != 'reset':
            conflicts[cmd].extend(['-mp', '-p --conflict diff3', '-2mp', '--conflict=diff3 --no-merge -mp'])
        rejected = [flags.split() + ['--', 'one'] for flags in conflicts[cmd]]
        for args in (*rejected, [source, missing, '-p'], ['-p', source, '--no-pathspec-fr', '--', 'one'],
                     ['--pathspec-fr', '--', '-p'], ['--pathspec-from-file', '-p', '--patch'],
                     ['-p', missing], ['-p', source, '--pathspec-fr='],
                     ['-p', '--pathspec-file-nul', missing, '--', 'two']):
            with answers.open('rb') as stream:
                p = subprocess.run(argv(FORI, [cmd, *args]), cwd=r.root, env=r.env, stdin=stream,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=20)
                check(stream.tell() == 0, (cmd, args, 'consumed patch answers'))
            check(p.returncode == 128 and p.stderr and not p.stdout, (cmd, args, p))
            check(before == (index.read_bytes(), r.oid(), r.git('reflog --format=%H HEAD')), args)
            for path, original in stats.items():
                check(os.path.samestat(original, path.stat()) and path.read_bytes() == b'unsaved edits\n', path)
            check(not list(r.dot.glob('.fori-stage-*')), args)
            writers.check_locks(r)
    r.git('fsck --strict')


def reset_patch_inputs(base, trace, table, manual=False):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    names = ('one', 'two', '-U1', '--hard', '--no-auto-advance')
    for name in names:
        (seed.root/name).write_bytes(b'staged\n')
    seed.git('add -- ' + ' '.join(names))
    for name in names:
        (seed.root/name).write_bytes(b'local edits\n')
    before = (seed.dot/'index').read_bytes()
    p = seed.run('reset -p one --no-auto-advance --hard', b'y\ny\n', exe=FORI)
    check(p.returncode == 128 and b'cannot be used together' in p.stderr and not p.stdout, p.stderr)
    check((seed.dot/'index').read_bytes() == before, 'conflicting manual option changed index')
    writers.check_locks(seed)
    p = seed.run('reset -p one --no-auto-advance', b'y\nn\nq\n', exe=FORI)
    check(p.returncode == 0 and p.stdout.count(b'Unstage this hunk') == 3, (p.stdout, p.stderr))
    check((seed.dot/'index').read_bytes() == before, 'retracted answer changed index')
    writers.check_locks(seed)
    cmd = 'reset -p one --no-auto-advance two' if manual else 'reset -p one -U1 two'
    answers = b'n\n>\ny\n<\ny\nq\n' if manual else b'y\ny\ny\n'
    args = argv(FORI, cmd)
    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')
    check(p.returncode == 0, p.stderr)
    check(control.git('show :one') == b'one' and control.git('show :two') == b'two', 'wrong patch selection')
    check(control.git('show :-U1') == control.git('show :--hard') == control.git('show :--no-auto-advance')
          == b'staged', 'option selected a file')
    for op, leaf in [('write', '.git/index.lock'), ('close', '.git/index.lock'), ('rename', '.git/index')]:
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/op, FORI, trace, table, seed=seed)
        index = r.dot/'index'
        before = index.read_bytes()
        original = [(r.root/name).stat() for name in names]
        head = r.oid()
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, error), 'restore', full=op == 'write')
        check(p.returncode == 128 and index.read_bytes() == before, (site, p.stderr))

        def unchanged():
            writers.check_locks(r)
            check(r.oid() == head, (site, 'HEAD'))
            for name, old in zip(names, original):
                path = r.root/name
                check(os.path.samestat(old, path.stat()) and path.read_bytes() == b'local edits\n', (site, name))

        unchanged()
        r.run(cmd, answers, exe=FORI).check_returncode()
        check(r.git('ls-files -s') == control.git('ls-files -s'), (site, 'retry'))
        unchanged()
        r.git('fsck --strict')


def overlay_preflight(base, trace):
    for kind in ('directory', 'file', 'untracked'):
        r = Repo(base/kind, FORI, trace, False)
        shape = r.root/'shape'
        if kind == 'file':
            shape.mkdir()
            (shape/'child').write_bytes(b'committed\n')
        else:
            shape.write_bytes(b'committed\n')
        r.git('add shape')
        r.git('commit -qm shape')
        r.git('rm -qr shape')
        if kind == 'file':
            path = shape
        else:
            shape.mkdir()
            path = shape/'child'
        path.write_bytes(b'staged\n')
        if kind != 'untracked':
            r.git('add shape')
        one = r.root/'one'
        for target in (one, path):
            target.write_bytes(b'unsaved\n')
        originals = one.stat(), path.stat()
        index = r.dot/'index'
        before = index.read_bytes()
        p = r.run('restore --source=HEAD --overlay .', exe=FORI)
        check(p.returncode == 128 and b'not supported' in p.stderr, (kind, p.stderr))
        check(index.read_bytes() == before and not list(r.dot.glob('.fori-stage-*')), kind)
        for target, original in zip((one, path), originals):
            check(os.path.samestat(original, target.stat()) and target.read_bytes() == b'unsaved\n', kind)
        writers.check_locks(r)
        r.git('fsck --strict')


def optional_list_preflight(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('branch topic HEAD^')
    one, two = r.root/'one', r.root/'two'
    one.write_bytes(b'staged edit\n')
    r.git('add one')
    one.write_bytes(b'local edits\n')
    two.unlink()
    os.link(one, two)
    original = one.stat()
    (r.root/'empty').write_bytes(b'')
    (r.root/'bad').write_bytes(b'one\n"bad\\q"\n')
    (r.root/'loop').symlink_to('loop')
    (r.root/'list').write_bytes(b'one\n')
    (r.root/':(optional)absent').write_bytes(b'two\n')

    def snapshot():
        return [(r.dot/name).read_bytes() if (r.dot/name).exists() else None
                for name in ('index', 'HEAD', 'ORIG_HEAD', 'logs/HEAD')], r.git('reflog --format=%H HEAD'), r.oid()

    before = snapshot()
    for cmd in (['reset', '--hard', 'HEAD^'], ['reset', '--soft', 'HEAD^'], ['reset'],
                ['checkout', 'topic'], ['checkout', 'HEAD'], ['restore', '-SW']):
        for source in (':(optional)absent', ':(optional)empty', ':(optional)loop', ':(optional)bad', ''):
            args = [*cmd, '--pathspec-from-file=' + source]
            p = r.run(args, exe=FORI)
            check(p.returncode == 128 and p.stderr and not p.stdout, (args, p))
            check(snapshot() == before, args)
            for path in (one, two):
                check(os.path.samestat(original, path.stat()) and path.stat().st_nlink == 2, (args, path))
                check(path.read_bytes() == b'local edits\n', (args, path))
            writers.check_locks(r)
            check(not list(r.dot.glob('.fori-stage-*')), args)
    for flag in ('--no-pathspec-fi', '--no-pathspec-from-file', '--pathspec-fr=empty'):
        p = r.run(['reset', '--hard', 'HEAD^', flag], exe=FORI)
        check(p.returncode == 128 and b'unbounded reset' in p.stderr, (flag, p))
        check(snapshot() == before and one.read_bytes() == b'local edits\n' and one.samefile(two), flag)
        writers.check_locks(r)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    for cmd in ('restore', 'checkout', 'reset'):
        p = r.run([cmd, '--pathspec-fr=list'], exe=FORI)
        check(p.returncode == 128 and b'disallowed abbreviated' in p.stderr, p)
        check(snapshot() == before and one.read_bytes() == b'local edits\n' and one.samefile(two), cmd)
        writers.check_locks(r)
    r.git('fsck --strict')


def source_list_preflight(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('tag blob HEAD:one')
    one = r.root/'one'
    one.write_bytes(b'unsaved\n')
    original = one.stat()
    before = (r.dot/'index').read_bytes(), r.git('show-ref'), r.oid()
    source = base/'input'
    source.write_bytes(b'"bad\\q"\n')
    commands = ('checkout absent', 'checkout absent --', 'checkout HEAD...absent', 'checkout blob',
                'restore -s absent', 'restore -SWs absent', 'restore -s HEAD...absent', 'restore -s blob')
    for cmd in commands:
        args = cmd.split()
        args.insert(1, '--pathspec-from-file=-')
        with source.open('rb', buffering=0) as stream:
            p = subprocess.run(argv(FORI, args), cwd=r.root, env=r.env, stdin=stream, capture_output=True)
            check(p.returncode == 128 and not p.stdout and p.stderr and stream.tell() == 0, (cmd, p, stream.tell()))
        check(before == ((r.dot/'index').read_bytes(), r.git('show-ref'), r.oid()), cmd)
        check(os.path.samestat(original, one.stat()) and one.read_bytes() == b'unsaved\n', cmd)
        writers.check_locks(r)
    r.git('fsck --strict')
    print('source list preflight', table, len(commands), 'PASS unread input')


def conflict_list_preflight(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('branch prior HEAD~')
    path = r.root/'one'
    path.write_bytes(b'private changes\n')
    original = path.stat()
    source = base/'input'
    before = (r.dot/'index').read_bytes(), r.git('show-ref'), r.git('reflog --format=%H HEAD')
    unread = ('checkout prior one', 'checkout -dp prior', 'checkout -d prior -- one',
              'checkout -pm missing -- one', 'checkout -p prior', 'checkout -m missing --',
              'restore -S2 one', 'restore -mp -s missing', 'restore -p -s prior', 'restore -m -s missing')
    consumed = ('checkout -f2', 'checkout -m3', 'checkout -fm', 'checkout --th prior', 'checkout -m prior',
                'restore -S2', 'restore -SWm', 'restore --ignore-u -m', 'restore -m3', 'restore -2s prior')
    for data in (b'one\n', b'one\n"bad\\q"\n'):
        source.write_bytes(data)
        for cmd in unread + consumed:
            args = cmd.split()
            args.insert(1, '--pathspec-from-file=-')
            expected = 0 if cmd in unread else len(data)
            for exe in (GIT, FORI):
                with source.open('rb', buffering=0) as stream:
                    p = subprocess.run(argv(exe, args), cwd=r.root, env=r.env, stdin=stream, capture_output=True)
                    check(p.returncode == 128 and not p.stdout and p.stderr, (cmd, p))
                    check(stream.tell() == expected, (cmd, exe, stream.tell(), expected))
                check(before == ((r.dot/'index').read_bytes(), r.git('show-ref'), r.git('reflog --format=%H HEAD')), cmd)
                check(os.path.samestat(original, path.stat()) and path.read_bytes() == b'private changes\n', cmd)
                writers.check_locks(r)
    r.git('fsck --strict')
    print('conflict list preflight', table, 'PASS unread and consumed inputs')


def path_list_preflight(base, trace):
    r = Repo(base, FORI, trace, False)
    r.git('branch topic HEAD^')
    one, two = r.root/'one', r.root/'two'
    one.write_bytes(b'local edits\n')
    two.unlink()
    os.link(one, two)
    original = one.stat()
    index = r.dot/'index'
    before = index.read_bytes(), r.git('symbolic-ref HEAD'), r.git('reflog --format=%H HEAD')
    for cmd, data in [('checkout topic', b''), ('checkout', b''), ('restore', b'one\n"bad\\q"\n'),
                      ('checkout HEAD', b'one\n"two\\000extra"\n'), ('restore -SW', b'one\n\ntwo\n'),
                      ('restore', b'one\n../outside\n'), ('checkout', b'one\n:(attr:bad)two\n')]:
        p = r.run(cmd + ' --pathspec-from-file=-', data, exe=FORI)
        # A pattern that selects nothing is an ordinary failure, not a broken list.
        check(p.returncode == (1 if b'attr' in data else 128) and p.stderr, (cmd, data, p.returncode, p.stderr))
        check(before == (index.read_bytes(), r.git('symbolic-ref HEAD'), r.git('reflog --format=%H HEAD')), cmd)
        for path in (one, two):
            check(os.path.samestat(original, path.stat()) and path.stat().st_nlink == 2, (cmd, path))
            check(path.read_bytes() == b'local edits\n', (cmd, path))
        check(not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
    r.git('fsck --strict')


def index_output_preflight(base, trace):
    r = Repo(base, FORI, trace, False)
    one = r.root/'one'
    one.write_bytes(b'local edits\n')
    index = r.dot/'index'
    before = index.read_bytes()
    original = one.stat()
    names = set(r.root.iterdir())
    # Never silently redirect an active temporary or prefixed checkout onto
    # the original paths, even when the output option follows an operand.
    for opts in ('--no-prefix --prefix=out/', '--prefix out/', '--pre=out/', '--no-temp --temp',
                 '--te', '--stage=2 --stage=all', '--stage=all --temp'):
        p = r.run('checkout-index -fu one ' + opts, exe=FORI)
        check(p.returncode == 0 and not p.stderr, (opts, p.stderr))
        expected = r.run('cat-file blob :one').stdout
        if 'prefix' in opts or '--pre=' in opts:
            exported = r.root/'out/one'
            check(exported.read_bytes() == expected and not p.stdout, opts)
            exported.unlink()
            exported.parent.rmdir()
        elif 'stage=all' in opts:
            check(not p.stdout, opts)
        else:
            filename, name = p.stdout.rstrip(b'\n').split(b'\t')
            temporary = r.root/os.fsdecode(filename)
            check(name == b'one' and temporary.read_bytes() == expected, opts)
            temporary.unlink()
        check(set(r.root.iterdir()) == names and index.read_bytes() == before, opts)
        check(os.path.samestat(original, one.stat()) and one.read_bytes() == b'local edits\n', opts)
        check(not list(r.dot.glob('.fori-stage-*')), opts)
        writers.check_locks(r)
    outside, peer = base/'outside', base/'peer'
    outside.mkdir()
    peer.mkdir()
    (peer/'one').write_bytes(b'untouched\n')
    (r.root/'out').symlink_to(outside)
    (r.dot/'info/attributes').write_text('one filter=pin\n')
    r.git(['config', 'filter.pin.smudge', 'rm out && ln -s ../peer out && cat'])
    p = r.run('checkout-index -f --prefix=out/ one', exe=FORI)
    p.check_returncode()
    check((r.root/'out').resolve() == peer and (outside/'one').read_bytes() == expected, p.stderr)
    check((peer/'one').read_bytes() == b'untouched\n', p.stderr)
    check(index.read_bytes() == before and one.read_bytes() == b'local edits\n', p.stderr)
    (r.dot/'info/attributes').unlink()
    blob = r.git('rev-parse :one')
    r.git(['update-index', '--add', '--cacheinfo', '100644,'+blob.decode()+',nested/one'])
    (peer/'nested').symlink_to(outside)
    before = index.read_bytes()
    p = r.run('checkout-index -f --prefix=out/ nested/one', exe=FORI)
    check(p.returncode and (peer/'nested').is_symlink() and (outside/'one').read_bytes() == expected, p.stderr)
    check(index.read_bytes() == before and one.read_bytes() == b'local edits\n', p.stderr)
    writers.check_locks(r)
    r.git('update-index --force-remove one')
    r.git('update-index --index-info', b'100644 ' + blob + b' 2\tone\n100644 ' + blob + b' 3\tone\n')
    before = index.read_bytes()
    p = r.run('checkout-index -uz --stage=all one', exe=FORI)
    p.check_returncode()
    slots, name = p.stdout.split(b'\t')
    missing, ours, theirs = slots.split(b' ')
    check(missing == b'.' and name == b'one\0' and ours != theirs, p.stdout)
    check(all((r.root/os.fsdecode(leaf)).read_bytes() == expected for leaf in (ours, theirs)), p.stdout)
    check(index.read_bytes() == before and one.read_bytes() == b'local edits\n', p.stderr)


def index_stdin_preflight(base, trace):
    r = Repo(base, FORI, trace, False)
    one = r.root/'one'
    one.write_bytes(b'local edits\n')
    original = one.stat()
    before = (r.dot/'index').read_bytes()
    for bad, reason in [(b'"bad\\q"', b'badly quoted'), (b'../outside', b'outside repository'),
                        (b'two\0extra', b'NUL'), (b'"two\\000extra"', b'NUL')]:
        p = r.run('checkout-index -fu --stdin', b'one\n' + bad + b'\n', exe=FORI)
        check(p.returncode == 128 and reason in p.stderr, (bad, p.stderr))
        check(os.path.samestat(original, one.stat()) and one.read_bytes() == b'local edits\n', bad)
        check((r.dot/'index').read_bytes() == before and not list(r.dot.glob('.fori-stage-*')), bad)
        writers.check_locks(r)

    # Both paths must be checked together even when they arrive as separate records.
    r.git('config core.ignoreCase true')
    target = r.git('hash-object -w --stdin', b'destination').strip()
    r.git('update-index --index-info', b'120000 ' + target + b'\tLink\n100644 ' + target + b'\tlink/file\n')
    before = (r.dot/'index').read_bytes()
    p = r.run('checkout-index -fz --stdin', b'one\0Link\0link/file\0', exe=FORI)
    check(p.returncode == 128 and b'symbolic link and directory alias' in p.stderr, p.stderr)
    check(not os.path.lexists(r.root/'Link') and not (r.root/'link').exists(), 'created alias')
    check(os.path.samestat(original, one.stat()) and one.read_bytes() == b'local edits\n', 'changed one')
    check((r.dot/'index').read_bytes() == before and not list(r.dot.glob('.fori-stage-*')), 'changed index')
    writers.check_locks(r)
    r.git('fsck --strict')


def index_expansion_receipts(base, trace):
    for table in (False, True):
        folder = base/str(table)
        seed = Repo(folder/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
        outside = seed.root/'outside'
        outside.mkdir()
        (outside/'file').write_bytes(b'excluded\n')
        seed.git('add .')
        seed.git('commit -qm sparse')
        seed.git('update-index --index-version=4')
        seed.git('sparse-checkout set --cone --sparse-index inside')
        ids = [seed.oid(':' + name).encode() for name in ('one', 'two')]

        def stages(paths):
            return [(name, stage, oid) for name in paths for stage, oid in enumerate(ids, 2)]

        def install(entries):
            rows = b''.join(b'100644 ' + oid + b' %d\t' % stage + name + b'\0' for name, stage, oid in entries)
            seed.git('update-index -z --index-info', rows)
            return rows

        undo = install(stages([b'resolved']))
        (seed.root/'resolved').write_bytes(b'resolution\n')
        seed.git('add resolved')
        check(seed.git('ls-files --resolve-undo -z') == undo, 'missing resolve-undo fixture')
        # Diagnostics name the raw path, not its quoted ls-files representation.
        entries = stages([b'conflict\t%d' % i for i in range(6)])
        conflicts = install(entries)
        check(b'outside/' in seed.git('ls-files --sparse').splitlines(), 'fixture expanded early')
        lines = b''.join(name + b': unmerged (' + oid + b')\n' for name, _, oid in entries[:10]) + b'...\n'
        for label, exe in (('reference', GIT), ('candidate', FORI)):
            r = Repo(folder/label, exe, trace, table, seed=seed)
            r.git('config advice.sparseIndexExpanded false')
            p = r.run('checkout-index -u --ignore-skip-worktree-bits outside/file', exe=exe)
            check((p.returncode, p.stdout, p.stderr) == (0, b'', lines * 2), (label, p.returncode, p.stderr))
            check((r.root/'outside/file').read_bytes() == b'excluded\n', label)
            listing = '-c sparse.expectFilesOutsideOfPatterns=true ls-files --sparse '
            check(r.git(listing + '-u -z') == conflicts, label)
            check(r.git(listing + '--resolve-undo -z') == undo, label)
            check(b'S outside/file' in r.git(listing + '-t').splitlines(), label)
            r.git('fsck --strict')


def index_rule_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])
    seed.git(['config', 'filter.other.smudge', 'echo unexpected >>.git/called; cat'])
    for name in ('one', 'two'):
        (seed.root/name).write_bytes(b'pending ' + name.encode() + b'\n')
    before = (seed.dot/'index').read_bytes()
    for update in (False, True):
        cmd = 'checkout-index -fu one two' if update else 'checkout-index -f one two'
        special = ('early-config', 'early-rules') if update else ('locked', 'busy')
        for case in ('edit', 'held', 'link', 'config', 'driver', 'lf', 'smudge', 'missing', 'same', 'other', *special):
            early = case.startswith('early-')
            busy = case in ('locked', 'busy')
            r = Repo(base/str(update)/case, FORI, trace, table, seed=seed)
            one, two, peer = (r.root/name for name in ('one', 'two', 'peer'))
            rules, lock = r.dot/'info/attributes', r.dot/'index.lock'
            filtered = early or case in ('edit', 'held', 'smudge', 'missing', 'same')
            initial = b'* filter=view\n' if filtered else b'one -ident\n'
            changed = {'driver': b'one filter=other\n', 'early-rules': b'one filter=other\n', 'lf': b'one text eol=lf\n',
                       'missing': b'one text eol=crlf\n', 'same': b'one filter=view\ntwo filter=view\n',
                       'other': b'unrelated filter=other\n'}.get(case, initial)
            rules.write_bytes(initial)
            old, sibling = one.stat(), two.stat()
            if case == 'missing':
                one.unlink()
                two.unlink()
            if busy:
                lock.write_bytes(b'other writer\n')
                owner = lock.stat()
            with one.open('r+b', buffering=0) if case == 'held' else nullcontext() as held:
                def edit():
                    check(lock.exists() == (update or busy), (cmd, case))
                    if early:
                        check(os.path.samestat(old, one.stat()) and os.path.samestat(sibling, two.stat()), cmd)
                    else:
                        check(one.read_bytes() == (b'ONE\n' if filtered else b'one\n') and not two.exists(), cmd)
                    if case in ('edit', 'busy'):
                        one.write_bytes(b'edited output\n')
                    elif case == 'link':
                        os.link(one, peer)
                    elif case == 'held':
                        held.write(b'edited through descriptor\n')
                    elif case == 'config':
                        r.git('config core.autocrlf true')
                    elif case in ('smudge', 'early-config'):
                        r.git(['config', 'filter.view.smudge', 'echo unexpected >>.git/called; cat'])
                    elif case != 'locked':
                        rules.write_bytes(changed)

                ok = case in ('same', 'other', 'locked')
                gate = 'after-create index.lock' if early else 'create two'
                status = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, receipt=edit,
                                   held=['index.lock'] if update else [], success=(ok, True))
            check(status == (0 if ok else 128, 0) and not r.errors, (cmd, case, status, r.errors, r.gated_stderr))
            check(not (r.dot/'called').exists() and rules.read_bytes() == changed, case)
            calls = r.dot/'calls'
            check(calls.read_bytes() == b'one\ntwo\n' if filtered and not early else not calls.exists(), case)
            if busy:
                check(os.path.samestat(owner, lock.stat()) and lock.read_bytes() == b'other writer\n', cmd)
                lock.unlink()
            if not update or not ok:
                check((r.dot/'index').read_bytes() == before, case)
            saved = list(r.dot.glob('.fori-stage-*/*'))
            if ok:
                check(not saved and two.read_bytes() == (b'TWO\n' if filtered else b'two\n'), cmd)
                check(one.read_bytes() == (b'ONE\n' if filtered else b'one\n'), cmd)
            elif busy:
                check(b"path 'one' changed before checkout publication" in r.gated_stderr, r.gated_stderr)
                check(one.read_bytes() == b'edited output\n' and two.read_bytes() == b'two\n', cmd)
                check(len(saved) == 2 and all(os.fsencode(p) in r.gated_stderr for p in saved), r.gated_stderr)
                check({p.stat().st_ino: p.read_bytes() for p in saved} ==
                      {old.st_ino: b'pending one\n', sibling.st_ino: b'pending two\n'}, cmd)
            else:
                if case in ('edit', 'link', 'held'):
                    original, = saved
                    check(os.path.samestat(old, original.stat()) and os.fsencode(original) in r.gated_stderr, cmd)
                    if case == 'held':
                        check(b'verify saved checkout input' in r.gated_stderr, r.gated_stderr)
                        check(original.read_bytes() == b'edited through descriptor\n', cmd)
                    else:
                        check(b"path 'one' changed before checkout publication" in r.gated_stderr, r.gated_stderr)
                        check(original.read_bytes() == b'pending one\n', cmd)
                        check(peer.samefile(one) if case == 'link' else one.read_bytes() == b'edited output\n', cmd)
                else:
                    check(not saved and b'changed during path checkout' in r.gated_stderr, r.gated_stderr)
                    if case == 'missing':
                        check(not one.exists() and not two.exists(), cmd)
                    else:
                        check(os.path.samestat(old, one.stat()) and one.read_bytes() == b'pending one\n', cmd)
                if case != 'missing':
                    check(os.path.samestat(sibling, two.stat()) and two.read_bytes() == b'pending two\n', cmd)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('index rule peer', table, update, case, 'PASS')


def filtered_index_inputs(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    (seed.dot/'info/attributes').write_bytes(b'* filter=view\n')
    seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])
    cmd = 'checkout-index -fu one two'
    args = argv(FORI, cmd)
    before = (seed.dot/'index').read_bytes()
    for missing in (False, True):
        def prepare(key):
            r = Repo(base/str(missing)/key, FORI, trace, table, seed=seed)
            for n in ('one', 'two'):
                if missing:
                    (r.root/n).unlink()
                else:
                    (r.root/n).write_bytes(b'pending ' + n.encode() + b'\n')
            return r

        def verify(r, p):
            check(not p.returncode and (r.dot/'calls').read_bytes() == b'one\ntwo\n', p)
            check((r.root/'one').read_bytes() == b'ONE\n' and (r.root/'two').read_bytes() == b'TWO\n', cmd)
            check(not list(r.dot.glob('.fori-stage-*')), cmd)
            writers.check_locks(r)
            r.git('fsck --strict')

        control = prepare('control')
        p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'checkout-index')
        verify(control, p)
        for op, leaf in (('write', '.git/index.lock'), ('close', '.git/index.lock'), ('rename', '.git/index')):
            site = next(s for s in sites if s[0] == op and s[2] == leaf)
            r = prepare(op)
            paths = [r.root/n for n in ('one', 'two')]
            old = {p: (p.stat(), p.read_bytes()) for p in paths if p.exists()}
            full = op == 'write'
            failure = (*site, errno.ENOSPC if full else errno.EIO)
            p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', failure, 'checkout-index', full=full)
            check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p))
            check((r.dot/'calls').read_bytes() == b'one\ntwo\n' and not list(r.dot.glob('.fori-stage-*')), p)
            for path in paths:
                if missing:
                    check(not path.exists(), (site, path))
                else:
                    stat, data = old[path]
                    check(os.path.samestat(stat, path.stat()) and path.read_bytes() == data, (site, path))
            writers.check_locks(r)
            (r.dot/'calls').unlink()
            verify(r, r.run(cmd, exe=FORI))
            print('filtered index retry', table, missing, op, 'PASS')


def index_inputs(base, trace, kind):
    refresh_stage = kind in ('stage-refresh', 'stage-expand')
    partial = kind in ('partial', 'partial-stdin')
    table = refresh_stage or kind in ('aliases', 'partial', 'stdin', 'collapsed')
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    cmd = {'aliases': 'checkout-index -afu', 'plain': 'checkout-index -f -- one two',
           'full': 'checkout-index -afu', 'collapsed': 'checkout-index -afu',
           'stage': 'checkout-index -f --stage=2 -- one two', 'stdin': 'checkout-index -fuz --stdin',
           'stage-refresh': 'checkout-index -fu --stage 2 -- one two',
           'stage-expand': 'checkout-index -afu --stage=2 --ignore-skip-worktree-bits',
           'partial-stdin': 'checkout-index -fuz --stdin',
           'partial': 'checkout-index -fu -- one two missing', 'restore': 'restore -- one two'}[kind]
    if kind in ('full', 'collapsed', 'stage-expand'):
        (seed.root/'outside').mkdir()
        (seed.root/'outside/b').write_bytes(b'base\n')
        seed.git('add .')
        seed.git('commit -qm sparse')
        flag = '--sparse-index' if table else '--no-sparse-index'
        seed.git(f'sparse-checkout set --cone {flag} inside')
        check((b'outside/' in seed.git('ls-files --sparse').splitlines()) == table, kind)
    if kind == 'stage':
        oid = seed.oid(':one')
        seed.git('update-index --force-remove one two')
        seed.git('update-index --index-info', f'100644 {oid} 2\tone\n100644 {oid} 2\ttwo\n'.encode())
    if refresh_stage:
        rows = [f'100644 {seed.oid(":" + name)} {stage}\t{name}\n'.encode()
                for name in ('one', 'two') for stage in (1, 2, 3)]
        seed.git('update-index --force-remove one two')
        seed.git('update-index --index-info', b''.join(rows))
    args = argv(FORI, cmd)
    if kind == 'stage-expand':
        check(b'outside/' in seed.git('ls-files --sparse').splitlines(), kind)
    links = refresh_stage or kind in ('aliases', 'restore', 'stdin', 'full', 'collapsed')
    data = b'two\0one\0' if kind == 'stdin' else b''
    if kind == 'partial-stdin':
        (seed.root/'skip').write_bytes(b'skipped\n')
        seed.git('add skip')
        seed.git('update-index --skip-worktree skip')
        (seed.root/'skip').unlink()
        data = b'two\0z-missing\0skip\0one\0bad\xff\0two\0'
        diagnostics = (b'git checkout-index: z-missing is not in the cache\n'
                       b"git checkout-index: skip has skip-worktree enabled; use '--ignore-skip-worktree-bits' to checkout\n"
                       b'git checkout-index: bad\xff is not in the cache\n')

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        a, b = r.root/'one', r.root/'two'
        b.unlink()
        if links:
            a.unlink()
            a.symlink_to('outside')
            (r.root/'outside').write_bytes(b'untouched\n')
        else:
            a.write_bytes(b'unsaved\n')
        os.link(a, b, follow_symlinks=False)
        check(a.lstat().st_nlink == 2 and os.path.samestat(a.lstat(), b.lstat()), kind)
        if partial:
            r.env['OV_IO_UNLINK'] = '1'
        return r, (a, b)

    control, outputs = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, data, None, 'checkout-index')
    check(p.returncode == int(partial) and not list(control.dot.glob('.fori-stage-*')), (kind, p.stderr))
    if kind == 'partial-stdin':
        check(p.stderr == diagnostics and not (control.root/'skip').exists(), p.stderr)
        check((control.dot/'index').read_bytes() == (seed.dot/'index').read_bytes(), kind)
    check([x.read_bytes() for x in outputs] == [b'one\n', b'one\n' if kind == 'stage' else b'two\n'], cmd)
    if kind == 'stage-expand':
        check(b'S outside/b' in control.git('ls-files --sparse -t').splitlines(), cmd)
    if refresh_stage:
        check(control.git('ls-files -u') == b''.join(rows).rstrip(), cmd)
        sizes = [int(line.split()[1]) for line in control.git('ls-files --debug').splitlines()
                 if line.startswith(b'  size:')]
        expected = [0, 4, 0, 0, 4, 0]
        if kind == 'stage-expand':
            expected.insert(3, 0)  # outside/b remains skipped
        check(sizes == expected, sizes)
    first, second = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    check((first[2], second[2]) == ('0', '1'), sites)
    targets = [(second, errno.EIO), (next(s for s in sites if s[0] == 'write' and s[2] == 'one'), errno.ENOSPC),
               (next(s for s in sites if s[0] == 'close' and s[2] == 'two'), errno.EIO)]
    if links:
        targets.extend([(second, errno.ENOSPC),
                        (next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index'), errno.EIO)])
    if refresh_stage:
        targets.extend((next(s for s in sites if s[0] == op and s[2] == '.git/index.lock'), error)
                       for op, error in (('write', errno.ENOSPC), ('close', errno.EIO)))
    if partial:
        targets.extend((next(s for s in sites if s[0] == op and s[2] == '.git/index.lock'), errno.EIO)
                       for op in ('close', 'unlink'))
    for i, (site, error) in enumerate(targets):
        r, files = prepare(str(i))
        index = (r.dot/'index').read_bytes()
        original = files[0].lstat()
        compensate = site == second and error == errno.ENOSPC
        env = dict(r.env, OV_IO_FULL='1') if compensate else r.env
        p, events = io_errors.run(trace, r.base, r.root, args, env, data, (*site, error), 'checkout-index',
                                  full=site[0] == 'write')
        if compensate:
            check(events[-3:] == [first, second, ('rename', second[1] + 1, 'one')], events)
        expected = 128 if kind == 'restore' or site[2].startswith('.git/') else 1
        check(p.returncode == expected and (r.dot/'index').read_bytes() == index, (kind, site, p.stderr))
        for path in files:
            check(os.path.samestat(original, path.lstat()) and path.lstat().st_nlink == 2, (kind, site, path))
            check(os.readlink(path) == 'outside' if links else path.read_bytes() == b'unsaved\n', path)
        if links:
            check((r.root/'outside').read_bytes() == b'untouched\n' and (r.root/'outside').stat().st_nlink == 1, site)
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), site)
        retry = r.run(cmd, data, exe=FORI)
        check(retry.returncode == int(partial), (cmd, retry.stderr))
        if kind == 'partial-stdin':
            check(retry.stderr == diagnostics and not (r.root/'skip').exists(), retry.stderr)
            check((r.dot/'index').read_bytes() == index, site)
        check([x.read_bytes() for x in files] == [x.read_bytes() for x in outputs], cmd)
        check(r.git('ls-files -s') == control.git('ls-files -s'), cmd)
        r.git('fsck --strict')


    if kind != 'aliases':
        return
    # Replacing the compensating symlink must not cause cleanup to touch either target.
    r, (one, two) = prepare('replace')
    before = (r.dot/'index').read_bytes()
    old = one.lstat()
    peer = r.root/'peer'
    peer.write_bytes(b'also untouched\n')
    log, hit = r.base/'events', r.base/'injected'
    log.touch()
    r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                   OV_IO_NTH=str(second[1]), OV_IO_FULL='1', OV_IO_ERR=str(errno.ENOSPC))

    def replace():
        check(os.path.samestat(one.lstat(), old) and one.lstat().st_nlink == 3, 'missing compensation link')
        one.unlink()
        one.symlink_to('peer')

    status = r.overlap(cmd, 'after-link one', 'rev-parse HEAD', pause_candidate=True,
                       held=['index.lock'], receipt=replace, success=(False, True))
    check(status == (1, 0) and hit.is_dir() and not r.errors, (status, r.errors))
    check(list(io_errors.sites(log, r.root))[-3:] == [first, second, ('rename', second[1] + 1, 'one')], cmd)
    saved, = r.dot.glob('.fori-stage-*/*')
    for path in (saved, two):
        check(os.path.samestat(old, path.lstat()) and path.lstat().st_nlink == 2 and os.readlink(path) == 'outside', path)
    check(os.readlink(one) == 'peer' and peer.read_bytes() == b'also untouched\n', 'lost peer')
    check((r.root/'outside').read_bytes() == b'untouched\n' and (r.dot/'index').read_bytes() == before, 'lost input')
    writers.check_locks(r)
    r.git('fsck --strict')


def displaced_inputs(base, trace, update):
    seed = Repo(base/'seed', FORI, trace, update, algorithm='sha256' if update else 'sha1')
    directory = seed.root/'nested'
    (directory/'deep').mkdir(parents=True)
    (directory/'deep/file').write_bytes(b'child\n')
    seed.git('add nested')
    (directory/'deep/file').unlink()
    (directory/'deep').rmdir()
    directory.rmdir()
    cmd = 'checkout-index -fau' if update else 'checkout-index -fa'
    args = argv(FORI, cmd)

    def prepare(key):
        r = Repo(base/key, FORI, trace, update, seed=seed)
        one, two, blocker = (r.root/n for n in ('one', 'two', 'nested'))
        one.unlink()
        (one/'sub').mkdir(parents=True)
        (one/'empty').mkdir()
        local = one/'sub/local'
        local.write_bytes(b'untracked\n')
        os.link(local, blocker)
        (one/'link').symlink_to('../outside')
        (r.root/'outside').write_bytes(b'untouched\n')
        two.write_bytes(b'unsaved\n')
        return r, (local, one/'link', blocker, two)

    control, _ = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'checkout-index')
    check(not p.returncode and not list(control.dot.glob('.fori-stage-*')), (cmd, p.stderr))
    outputs = ('nested/deep/file', 'one', 'two')
    expected = [b'child\n', b'one\n', b'two\n']
    check([(control.root/n).read_bytes() for n in outputs] == expected, cmd)
    moves = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    check(len(moves) == 4, sites)
    targets = [moves[-1], next(s for s in sites if s[0] == 'write' and s[2].endswith('file')),
               next(s for s in sites if s[0] == 'close' and s[2] == 'two')]
    if update:
        targets.append(next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index'))
    for i, site in enumerate(targets):
        r, paths = prepare(str(i))
        old = [path.lstat() for path in paths]
        index = (r.dot/'index').read_bytes()
        full = site[0] == 'write'
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.ENOSPC if full else errno.EIO),
                             'checkout-index', full=full)
        check(p.returncode == (128 if site[2] == '.git/index' else 1), (site, p.stderr))
        check((r.dot/'index').read_bytes() == index and not (r.dot/'index.lock').exists(), site)
        for path, stat in zip(paths, old):
            check(os.path.samestat(path.lstat(), stat) and path.lstat().st_nlink == stat.st_nlink, (site, path))
        local, link, blocker, two = paths
        check(local.read_bytes() == blocker.read_bytes() == b'untracked\n' and two.read_bytes() == b'unsaved\n', site)
        check(os.readlink(link) == '../outside' and (r.root/'outside').read_bytes() == b'untouched\n', site)
        check((r.root/'one/empty').is_dir() and not list(r.dot.glob('.fori-stage-*')), site)
        r.run(cmd, exe=FORI).check_returncode()
        check([(r.root/n).read_bytes() for n in outputs] == expected, (site, 'retry'))
        check(r.git('ls-files -s') == control.git('ls-files -s'), site)
        r.git('fsck --strict')

    if not update:
        return
    for action in ('replace', 'delete', 'move', 'insert'):
        r, (local, link, blocker, two) = prepare(action)
        one = r.root/'one'
        old = local.lstat()
        before = (r.dot/'index').read_bytes()
        if action == 'insert':
            log, hit = r.base/'events', r.base/'injected'
            log.touch()
            r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                           OV_IO_NTH='1', OV_IO_LEAF=str(r.dot/'index'), OV_IO_ERR=str(errno.EIO))

        def change():
            check(one.read_bytes() == b'one\n' and (blocker/'deep/file').read_bytes() == b'child\n', action)
            if action == 'insert':
                (blocker/'peer').write_bytes(b'keep\n')
            elif action == 'move':
                blocker.rename(r.root/'moved')
                blocker.mkdir()
            else:
                one.unlink()
                if action == 'replace':
                    one.mkdir()

        status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True,
                           held=['index.lock'], receipt=change, success=(False, True))
        check(status == (128, 0) and not r.errors, (action, status, r.errors))
        saved = list(r.dot.glob('.fori-stage-*/*'))
        if action in ('move', 'insert'):
            if action == 'move':
                check(not list(blocker.iterdir()) and (r.root/'moved/deep/file').read_bytes() == b'child\n', action)
            else:
                check(hit.is_dir() and (blocker/'peer').read_bytes() == b'keep\n', action)
            check(os.path.samestat(old, local.lstat()) and os.readlink(link) == '../outside', action)
            check(len(saved) == 1 and os.path.samestat(old, saved[0].lstat()), action)
        else:
            check(not list(one.iterdir()) if action == 'replace' else not one.exists(), action)
            check(os.path.samestat(old, blocker.lstat()) and len(saved) == 2, action)
            check(sum(os.path.samestat(old, f.lstat()) for f in saved) == 1, action)
            check([os.readlink(f) for f in saved if f.is_symlink()] == ['../outside'], action)
        check(two.read_bytes() == b'unsaved\n' and (r.dot/'index').read_bytes() == before, action)
        writers.check_locks(r)
        r.git('fsck --strict')


def sparse_move(base, trace):
    cmd = 'mv --sparse --force outside/b inside'
    args = argv(FORI, cmd)
    seed = Repo(base/'seed', FORI, trace, True, algorithm='sha256')
    for path in ('inside/a', 'inside/b', 'outside/b'):
        file = seed.root/path
        file.parent.mkdir(exist_ok=True)
        file.write_bytes(path.encode() + b'\n')
        os.utime(file, (1577880000,) * 2)
    seed.git('add .')
    seed.git('commit -qm base')
    seed.git('sparse-checkout set --cone --no-sparse-index inside')
    head = seed.oid()

    def prepare(name, kind):
        r = Repo(base/name, FORI, trace, True, seed=seed)
        dest = r.root/'inside/b'
        if kind == 'missing':
            dest.unlink()
        else:
            if kind == 'link':
                dest.unlink()
                dest.symlink_to('../one')
            else:
                dest.write_bytes(b'private\n')
            os.link(dest, r.root/'keep', follow_symlinks=False)
        return r, dest

    def verify(r):
        check(r.oid() == head and (r.root/'one').read_bytes() == b'one\n', r.base)
        check(not list(r.dot.glob('.fori-stage-*')), r.base)
        writers.check_locks(r)
        r.git('fsck --strict')

    for kind in ('file', 'link', 'missing'):
        control, dest = prepare(kind, kind)
        watch = dict(OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        p, sites = io_errors.run(trace, control.base, control.root, args, dict(control.env, **watch), b'', None, 'mv')
        check(p.returncode == 0 and dest.read_bytes() == b'outside/b\n', (kind, p.stderr))
        expected = control.git('ls-files -st')
        verify(control)
        targets = [next(s for s in sites if s[0] == op and s[2] == path)
                   for op, path in [('write', 'inside/b'), ('close', 'inside/b'), ('rename', '.git/index')]]
        if kind != 'missing':
            targets.append(next(s for s in sites if s[0] == 'rename' and s[2] == '0'))
            site = next(s for s in sites if s[0] == 'unlink' and s[2] == '.git/.fori-stage-#/0')
            r, dest = prepare(f'{kind}-installed', kind)
            original = dest.lstat()
            p, _ = io_errors.run(trace, r.base, r.root, args, dict(r.env, **watch, OV_IO_FULL='1'), b'',
                                    (*site, errno.EIO), 'mv')
            saved, = r.dot.glob('.fori-stage-*/*')
            check(p.returncode == 128 and b'index was installed' in p.stderr and os.fsencode(saved) in p.stderr, site)
            check(os.path.samestat(original, saved.lstat()) and saved.lstat().st_nlink == 2, site)
            check(os.readlink(saved) == '../one' if kind == 'link' else saved.read_bytes() == b'private\n', site)
            check(r.oid() == head and dest.read_bytes() == b'outside/b\n' and r.git('ls-files -st') == expected, site)
            writers.check_locks(r)
            r.git('fsck --strict')
        for i, site in enumerate(targets):
            r, dest = prepare(f'{kind}-{i}', kind)
            original = dest.lstat() if kind != 'missing' else None
            before = (r.dot/'index').read_bytes()
            full = site[0] == 'write'
            p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'',
                                 (*site, errno.ENOSPC if full else errno.EIO), 'mv', full=full)
            check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (kind, site, p.stderr))
            check(not (r.root/'outside').exists(), site)
            if original:
                for f in (dest, r.root/'keep'):
                    check(os.path.samestat(original, f.lstat()) and f.lstat().st_nlink == 2, site)
                    check(os.readlink(f) == '../one' if kind == 'link' else f.read_bytes() == b'private\n', site)
            else:
                check(not os.path.lexists(dest), site)
            verify(r)
            r.run(cmd, exe=FORI).check_returncode()
            check(dest.read_bytes() == b'outside/b\n' and r.git('ls-files -st') == expected, site)
            verify(r)

    for early in (True, False):
        for case in ('source', 'dest', 'parent', 'rules', 'disable', 'index', 'same'):
            r, dest = prepare(f'{early}-{case}', 'file')
            source = r.root/'outside/b'
            rules = r.dot/'info/sparse-checkout'
            index = r.dot/'index'
            if case == 'parent' and early:
                # A preexisting hardlink makes the leaf stat identical across the swap.
                (r.root/'alternate').mkdir()
                os.link(dest, r.root/'alternate/b')
            before, original = index.read_bytes(), dest.stat()
            receipt = []

            def edit():
                check(dest.exists() == early and index.read_bytes() == before, (case, early))
                if case == 'source':
                    source.parent.mkdir()
                    source.write_bytes(b'peer\n')
                elif case == 'dest':
                    dest.write_bytes(b'peer\n')
                elif case == 'parent':
                    dest.parent.rename(r.root/'moved')
                    if early:
                        (r.root/'alternate').rename(dest.parent)
                        check(dest.stat() == original and dest.stat().st_ctime_ns == original.st_ctime_ns, case)
                    else:
                        dest.parent.mkdir()
                    (r.root/'moved/a').rename(dest.parent/'a')
                elif case == 'disable':
                    r.git('config --worktree core.sparseCheckout false')
                elif case == 'index':
                    peer = r.dot/'replacement'
                    peer.write_bytes(before)
                    peer.replace(index)
                else:
                    rules.write_bytes(rules.read_bytes() if case == 'same' else b'/*\n!/*/\n/outside/\n')
                receipt.append(index.stat())

            gate = 'after-create index.lock' if early else 'create b'
            success = case == 'same'
            rc = r.overlap(cmd, gate, 'rev-parse HEAD', pause_candidate=True, held=['index.lock'],
                           receipt=edit, success=(success, True))
            check(rc == (0 if success else 128, 0) and len(receipt) == 1 and not r.errors,
                  (case, early, rc, r.errors, r.gated_stderr))
            if not success:
                check(index.read_bytes() == before and os.path.samestat(receipt[0], index.stat()), case)
            if case == 'rules':
                check(rules.read_bytes() == b'/*\n!/*/\n/outside/\n', case)
            if case == 'disable':
                check(r.git('config --bool core.sparseCheckout') == b'false', case)
            if case == 'source':
                check(source.read_bytes() == b'peer\n', case)
            if case == 'parent':
                if early:
                    check(os.path.samestat(original, dest.stat()) and dest.read_bytes() == b'private\n', case)
                else:
                    check(not os.path.lexists(dest), case)
                check((r.root/'moved/b').read_bytes() == (b'private\n' if early else b'outside/b\n'), case)
            elif case == 'dest':
                check(dest.read_bytes() == b'peer\n', case)
            elif success or (not early and case == 'index'):
                check(dest.read_bytes() == b'outside/b\n', case)
            else:
                check(os.path.samestat(original, dest.stat()) and dest.read_bytes() == b'private\n', case)
            if not early and case in ('dest', 'parent', 'index'):
                saved, = r.dot.glob('.fori-stage-*/*')
                check(os.path.samestat(original, saved.stat()) and saved.read_bytes() == b'private\n', case)
                check(os.fsencode(saved) in r.gated_stderr and r.oid() == head, case)
                writers.check_locks(r)
                r.git('fsck --strict')
            else:
                verify(r)


def sparse_outputs(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    for name in ('in/old', 'out/tracked', 'next/first', 'next/second'):
        path = seed.root/name
        path.parent.mkdir(exist_ok=True)
        path.write_text(name + '\n')
    seed.git('add .')
    seed.git('commit -qm sparse')
    seed.git('sparse-checkout set --no-sparse-index in')
    (seed.dot/'info/exclude').write_bytes(b'out/\n')
    (seed.dot/'info/attributes').write_bytes(b'next/first filter=view\n')
    seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])

    def prepare(kind, key):
        r = Repo(base/kind/key, FORI, trace, table, seed=seed)
        if kind == 'reapply':
            (r.dot/'info/sparse-checkout').write_bytes(b'/*\n!/*/\n/next/\n')
        paths = [r.root/'in/old']
        if kind != 'add':
            local = r.root/'out/local'
            local.parent.mkdir()
            local.write_bytes(b'unsaved\n')
            paths.append(local)
        # The copied fixture has new inodes, and a stat-dirty file stays in the worktree.
        r.git('update-index -q --refresh')
        return r, {p: (p.stat(), p.read_bytes()) for p in paths}

    def settings(r):
        return [(r.dot/name).read_bytes() for name in ('info/sparse-checkout', 'config', 'config.worktree')]

    def verify(r):
        check((r.dot/'calls').read_bytes() == b'next/first\n', r.root)
        check(r.oid() == seed.oid(), r.root)
        writers.check_locks(r)
        r.git('fsck --strict')

    commands = {'set': 'set next', 'collapse': 'set --sparse-index next', 'reapply': 'reapply', 'add': 'add next'}
    for kind, args in commands.items():
        cmd = 'sparse-checkout ' + args
        cases = ['edit', 'link', 'hook', 'control']
        if kind != 'add':
            cases.extend(('recreate', 'ignored', 'held', 'hook-ignored'))
        for case in cases:
            r, original = prepare(kind, case)
            first, second = r.root/'next/first', r.root/'next/second'
            old, local, alias = r.root/'in/old', r.root/'out/local', r.root/'peer'
            index = r.dot/'index'
            before, rules = index.read_bytes(), settings(r)
            late = case.startswith('hook')
            if late:
                hook = r.dot/'hooks/post-index-change'
                action = 'mkdir out; echo peer >out/local' if case == 'hook-ignored' else 'echo peer >next/first'
                hook.write_text('#!/bin/sh\nset -e\n' + action + '\necho ran >>.git/receipt\n')
                hook.chmod(0o755)
            ok = case == 'control'
            with (old if kind == 'add' else local).open('r+b', buffering=0) as editor:
                def edit():
                    check(first.read_bytes() == b'NEXT/FIRST\n' and not second.exists(), cmd)
                    check(old.exists() == (kind == 'add') and not local.exists(), cmd)
                    if case == 'held':
                        editor.write(b'descriptor edit\n')
                    elif case == 'link':
                        os.link(first, alias)
                    elif case in ('ignored', 'recreate'):
                        path = local if case == 'ignored' else old
                        path.parent.mkdir(exist_ok=True)
                        path.write_bytes(b'peer\n')
                    elif case == 'edit':
                        first.write_bytes(b'peer\n')
                    elif ok:
                        alias.write_bytes(b'unrelated\n')

                status = r.overlap(cmd, 'create second', 'rev-parse HEAD', pause_candidate=True,
                                   held=['index.lock'], receipt=edit, success=(ok, True))
            err = r.gated_stderr
            check(status == (0 if ok else 128, 0) and not r.errors, (cmd, case, status, err, r.errors))
            check((index.read_bytes() != before) == (late or ok), (cmd, case))
            # Enabling sparse index is visible to filters before the pattern file commits.
            if kind == 'collapse':
                check(b'sparse = false' in rules[2], rules[2])
                rules[2] = rules[2].replace(b'sparse = false', b'sparse = true')
            current = settings(r)
            check(current[1:] == rules[1:] and (current[0] != rules[0]) == (ok and kind != 'reapply'), (cmd, case))
            saved = list(r.dot.glob('.fori-stage-*/*'))
            check(all(os.fsencode(p) in err for p in saved), err)
            if late:
                check((r.dot/'receipt').read_bytes() == b'ran\n' and b'sparse index update was installed' in err, err)
            if ok:
                check(alias.read_bytes() == b'unrelated\n' and not saved, cmd)
            elif case == 'held':
                check(b'verify saved checkout input' in err, err)
            elif case in ('ignored', 'hook-ignored'):
                check(b'appeared during checkout' in err and local.read_bytes() == b'peer\n', err)
            else:
                check(b'changed before checkout publication' in err, err)
            if case in ('edit', 'hook'):
                check(first.read_bytes() == b'peer\n', cmd)
            elif case == 'link':
                check(alias.samefile(first) and first.read_bytes() == b'NEXT/FIRST\n', cmd)
            elif ok or late:
                check(first.read_bytes() == b'NEXT/FIRST\n', cmd)
            else:
                check(not first.exists(), cmd)
            check(second.read_bytes() == b'next/second\n' if ok or late else not second.exists(), cmd)
            if case == 'recreate':
                check(old.read_bytes() == b'peer\n', cmd)
            for path, (st, data) in original.items():
                if ok and kind != 'add':
                    check(not path.exists(), path)
                    continue
                if kind != 'add' and (late or (path == local and case in ('held', 'ignored'))
                                      or (path == old and case == 'recreate')):
                    path, = [p for p in saved if os.path.samestat(st, p.stat())]
                    saved.remove(path)
                    if case == 'held':
                        data = b'descriptor edit\n'
                check(os.path.samestat(st, path.stat()) and path.read_bytes() == data, path)
            check(not saved, saved)
            verify(r)
            print('sparse output peer', table, kind, case, 'PASS')

        if kind not in ('set', 'add'):
            continue
        control, _ = prepare(kind, 'reference')
        command = argv(FORI, cmd)
        p, sites = io_errors.run(trace, control.base, control.root, command, control.env, b'', None, 'sparse')
        check(p.returncode == 0, p.stderr)
        verify(control)
        for op, leaf in (('write', '.git/index.lock'), ('close', '.git/index.lock'), ('rename', '.git/index')):
            site = next(s for s in sites if s[0] == op and s[2] == leaf)
            r, original = prepare(kind, op)
            # An unrelated directory is not a displaced input and must not be pruned.
            parent = r.root/'next'
            parent.mkdir()
            prior = parent.stat()
            before, rules = (r.dot/'index').read_bytes(), settings(r)
            full = op == 'write'
            failure = (*site, errno.ENOSPC if full else errno.EIO)
            p, _ = io_errors.run(trace, r.base, r.root, command, r.env, b'', failure, 'sparse', full=full)
            check(p.returncode == 128 and (r.dot/'index').read_bytes() == before and settings(r) == rules, (site, p))
            for path, (st, data) in original.items():
                check(os.path.samestat(st, path.stat()) and path.read_bytes() == data, site)
            check(os.path.samestat(prior, parent.stat()) and not list(parent.iterdir()), site)
            check(not list(r.dot.glob('.fori-stage-*')), site)
            verify(r)
            (r.dot/'calls').unlink()
            # Moving the file aside and back advanced its ctime.
            r.git('update-index -q --refresh')
            r.run(cmd, exe=FORI).check_returncode()
            check(settings(r) == settings(control) and r.git('ls-files -t') == control.git('ls-files -t'), site)
            check((r.root/'next/first').read_bytes() == b'NEXT/FIRST\n', site)
            verify(r)
            print('sparse output retry', table, kind, op, 'PASS')


def sparse_inputs(base, trace, kind):
    table = kind == 'reapply'
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    cmd = 'sparse-checkout ' + {'clean': 'clean -f', 'reapply': 'reapply --no-sparse-index',
                                'set': 'set incoming'}[kind]
    args = argv(FORI, cmd)
    for name in ('out', 'in', 'incoming'):
        d = seed.root/name
        d.mkdir()
        (d/'tracked').write_bytes(name.encode() + b'\n')
    seed.git('add out in incoming')
    seed.git('commit -qm sparse')
    seed.git('sparse-checkout set ' + ('--sparse-index' if table else '--no-sparse-index') + ' in')
    if kind != 'clean':
        (seed.dot/'info/exclude').write_bytes(b'out/\n')
    if kind == 'reapply':
        (seed.dot/'info/sparse-checkout').write_bytes(b'/*\n!/*/\n/incoming/\n')

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        d = r.root/'out'
        (d/'empty').mkdir(parents=True)
        (d/'nest').mkdir()
        local = d/'nest/file'
        local.write_bytes(b'private\n')
        os.link(local, d/'alias')
        (d/'link').symlink_to('../one')
        os.mkfifo(d/'pipe')
        # The copied fixture has new inodes, and a stat-dirty file stays in the worktree.
        r.git('update-index -q --refresh')
        return r, (local, d/'alias', d/'link', d/'pipe', r.root/'in/tracked')

    def verify(r):
        check(not (r.root/'out').exists() and not list(r.dot.glob('.fori-stage-*')), cmd)
        check((r.root/'incoming/tracked').exists() == (kind != 'clean'), cmd)
        check((r.root/'in/tracked').exists() == (kind == 'clean'), cmd)
        writers.check_locks(r)
        r.git('fsck --strict')

    if kind == 'reapply':
        for replace_index in (False, True):
            r, paths = prepare(f'peer-{replace_index}')
            index = r.dot/'index'
            before = index.read_bytes()
            log, hit = r.base/'events', r.base/'injected'
            log.touch()
            r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                           OV_IO_NTH='1', OV_IO_LEAF=str(index), OV_IO_ERR=str(errno.EIO))

            peer_stat = None

            def edit():
                nonlocal peer_stat
                check(not (r.root/'out').exists() and not paths[-1].exists(), cmd)
                if replace_index:
                    peer = r.dot/'peer'
                    peer.write_bytes(before)
                    peer_stat = peer.stat()
                    peer.replace(index)
                else:
                    (r.root/'out').mkdir()
                    (r.root/'out/peer').write_bytes(b'keep\n')

            status = r.overlap(cmd, 'create tracked', 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=edit, success=(False, True))
            check_index_stop(r, status, hit, peer_stat)
            check(index.read_bytes() == before, cmd)
            saved = list(r.dot.glob('.fori-stage-*/*'))
            check(len(saved) == (5 if replace_index else 4), saved)
            if replace_index:
                check(not (r.root/'out').exists() and not paths[-1].exists(), cmd)
                check((r.root/'incoming/tracked').read_bytes() == b'incoming\n', cmd)
            else:
                check((r.root/'out/peer').read_bytes() == b'keep\n' and not paths[0].exists(), cmd)
                check(paths[-1].read_bytes() == b'in\n' and not (r.root/'incoming/tracked').exists(), cmd)
            writers.check_locks(r)
            r.git('fsck --strict')

    if kind == 'set':
        for target in ('sparse-checkout', 'exclude', 'same'):
            r, paths = prepare(target)
            patterns = r.dot/'info/sparse-checkout'
            rules = patterns.read_bytes()
            original = [path.lstat().st_ino for path in paths]
            before = (r.dot/'index').read_bytes()
            hook = r.dot/'hooks/post-index-change'
            hook.parent.mkdir(exist_ok=True)
            action = 'echo out/ >.git/info/exclude' if target == 'same' else f'echo peer >.git/info/{target}'
            hook.write_text('#!/bin/sh\nset -e\ntest -f .git/info/sparse-checkout.lock\n'
                            'echo installed >>.git/calls\n' + action + '\n')
            hook.chmod(0o755)
            p = r.run(cmd, exe=FORI)
            check((r.dot/'calls').read_bytes() == b'installed\n', target)
            check((r.dot/'index').read_bytes() != before and not (r.root/'in').exists(), target)
            check((r.root/'incoming/tracked').read_bytes() == b'incoming\n', target)
            if target == 'same':
                check(p.returncode == 0 and patterns.read_bytes() != rules, p.stderr)
                verify(r)
                continue
            check(p.returncode == 128 and b'sparse index update was installed' in p.stderr, p.stderr)
            check((r.dot/'info'/target).read_bytes() == b'peer\n', target)
            if target == 'exclude':
                check(patterns.read_bytes() == rules, target)
            saved = list(r.dot.glob('.fori-stage-*/*'))
            check(sorted(f.lstat().st_ino for f in saved) == sorted(original), target)
            check(all(os.fsencode(f) in p.stderr for f in saved), target)
            writers.check_locks(r)
            r.git('fsck --strict')

        # Without ignored inputs the installed index backs every eviction.
        tracked = Repo(base/'tracked', FORI, trace, table, seed=seed)
        tracked.git('update-index -q --refresh')
        p, sites = io_errors.run(trace, tracked.base, tracked.root, args, tracked.env, b'', None, 'sparse')
        check(p.returncode == 0, (cmd, p.stderr))
        verify(tracked)
        site = next(s for s in sites if s[0] == 'rename' and s[2] == '.git/info/sparse-checkout')
        r = Repo(base/'late', FORI, trace, table, seed=seed)
        r.git('update-index -q --refresh')
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'sparse')
        check(p.returncode == 128 and b'sparse index update was installed' in p.stderr, site)
        verify(r)
        check(r.git('ls-files -t') == tracked.git('ls-files -t'), site)
        r.run(cmd, exe=FORI).check_returncode()
        verify(r)
        check((r.dot/'info/sparse-checkout').read_bytes() == (tracked.dot/'info/sparse-checkout').read_bytes(), site)

    control, _ = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'sparse')
    check(p.returncode == 0, (cmd, p.stderr))
    verify(control)
    moves = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    check(len(moves) == (4 if kind == 'clean' else 5), (cmd, sites))
    targets = [moves[-1], next(s for s in sites if s[0] == 'close' and s[2] == '.git/index.lock')]
    if kind != 'clean':
        targets.extend(next(s for s in sites if (s[0], s[2]) == pair)
                       for pair in [('write', 'incoming/tracked'), ('rename', '.git/index')])
    if kind == 'set':
        targets.append(next(s for s in sites if s[0] == 'rename' and s[2] == '.git/info/sparse-checkout'))
    for i, site in enumerate(targets):
        r, paths = prepare(str(i))
        before = (r.dot/'index').read_bytes()
        rules = (r.dot/'info/sparse-checkout').read_bytes()
        old = [f.lstat() for f in paths]
        full = site[0] == 'write'
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'',
                             (*site, errno.ENOSPC if full else errno.EIO), 'sparse', full=full)
        check(p.returncode == 128 and not p.stdout, (cmd, site, p.returncode, p.stderr))
        check((r.dot/'info/sparse-checkout').read_bytes() == rules, site)
        writers.check_locks(r)
        r.git('fsck --strict')
        if site[2] == '.git/info/sparse-checkout':
            check(b'sparse index update was installed' in p.stderr, site)
            check((r.dot/'index').read_bytes() != before and not (r.root/'in').exists(), site)
            check((r.root/'incoming/tracked').read_bytes() == b'incoming\n', site)
            saved = list(r.dot.glob('.fori-stage-*/*'))
            check(len(saved) == len(paths) and all(os.fsencode(f) in p.stderr for f in saved), site)
            check(sorted(f.lstat().st_ino for f in saved) == sorted(st.st_ino for st in old), site)
            continue
        check((r.dot/'index').read_bytes() == before and not list(r.dot.glob('.fori-stage-*')), site)
        check((r.root/'out/empty').is_dir() and not (r.root/'incoming/tracked').exists(), site)
        for f, st in zip(paths, old):
            check(os.path.samestat(st, f.lstat()) and st.st_nlink == f.lstat().st_nlink, (site, f))
        check(paths[0].read_bytes() == b'private\n' and os.readlink(paths[2]) == '../one', site)
        check(paths[-1].read_bytes() == b'in\n', site)
        # Moving the file aside and back advanced its ctime.
        r.git('update-index -q --refresh')
        r.run(cmd, exe=FORI).check_returncode()
        verify(r)
        check(r.git('ls-files -t') == control.git('ls-files -t'), site)


def conflict_prefix_guards(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('branch topic HEAD~')
    path = r.root/'one'
    path.write_bytes(b'unsaved changes\n')
    original = path.stat()

    def state():
        return ((r.dot/'index').read_bytes(), r.git('symbolic-ref HEAD'), r.git('show-ref'),
                r.git('reflog --format=%H HEAD'))

    before = state()
    commands = ['switch -f --c=diff3 topic', 'switch -f --no-c topic']
    for cmd, flags in [('checkout', ('--t', '--o', '--ig', '--ignore-u', '--no-th')),
                       ('restore', ('--o', '--ig', '--no-ou'))]:
        for flag in flags:
            commands.extend([f'{cmd} {flag} -- one', f'{cmd} -p {flag} -- one'])
    for cmd in commands:
        p = r.run(cmd, b'y\n', exe=FORI)
        check(p.returncode == 129 and not p.stdout and p.stderr, (cmd, p))
        check(state() == before and os.path.samestat(original, path.stat()), cmd)
        check(path.read_bytes() == b'unsaved changes\n' and not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
    r.git('fsck --strict')
    print('conflict prefix guards', table, len(commands), 'PASS')


def conflict_inputs(base, trace, kind):
    undo = kind in ('undo', 'undo-style', 'abbr-style')
    table = undo or kind in ('driver', 'symlink')
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    cmd = 'checkout -m -- one two' if table else 'restore --conflict=diff3 -- one two'
    if kind == 'undo-style':
        cmd = 'restore --conflict=diff3 --no-merge -qWm -- one two'
    elif kind == 'abbr-style':
        cmd = 'restore --co diff3 --no-m -qW --me -- one two'
    elif kind == 'abbr-side':
        cmd = 'checkout one --ou --th two'
    elif kind == 'side':
        cmd = 'checkout -q23 -- one two'
    if kind == 'symlink':
        cmd = 'restore -- one two'
        # Stage a dangling link without putting it in the seed copied by Repo.
        oid = seed.git('hash-object -w --stdin', b'tracked-target').decode()
        seed.git(f'update-index --cacheinfo 120000,{oid},one')
    else:
        a, b = seed.oid(':one'), seed.oid(':two')
        seed.git('update-index --force-remove one')
        seed.git('update-index --index-info', f'100644 {a} 2\tone\n100644 {b} 3\tone\n'.encode())
    if undo:
        (seed.root/'one').write_bytes(b'staged resolution\n')
        seed.git('add one')
        check(seed.git('ls-files --resolve-undo'), kind)
    if kind == 'driver':
        (seed.dot/'info/attributes').write_text('one merge=custom\n')
        seed.git(['config', 'merge.custom.driver', 'echo one >>.git/calls; echo custom >%A'])
    if kind == 'smudge':
        (seed.dot/'info/attributes').write_text('* filter=view\n')
        seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'unsaved resolution\n')
        two.unlink()
        if undo:
            os.link(one, two)
        elif kind == 'link-input':
            two.symlink_to('one')
        else:
            two.write_bytes(b'unsaved sibling\n')
        return r, (one, two)

    def body(path):
        return os.readlink(path) if path.is_symlink() else path.read_bytes()

    args = argv(FORI, cmd)
    control, paths = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'restore')
    check(not p.returncode and not list(control.dot.glob('.fori-stage-*')), (kind, p.stderr))
    expected = list(map(body, paths))
    if kind == 'symlink':
        check(expected == ['tracked-target', b'two\n'], expected)
    elif kind == 'driver':
        check(expected == [b'custom\n', b'two\n'], expected)
    elif kind in ('side', 'abbr-side'):
        check(expected == [b'two\n', b'two\n'] and control.git('ls-files -u') == seed.git('ls-files -u'), expected)
    else:
        check(b'<<<<<<<' in expected[0] and expected[1].lower() == b'two\n', expected)
        if kind in ('undo-style', 'abbr-style'):
            check(b'||||||| base' in expected[0] and control.git('ls-files -u'), expected)
    for i, (op, target) in enumerate((('rename', '1'), ('write', 'two'), ('close', 'two'), ('rename', '.git/index'))):
        site = next(s for s in sites if s[0] == op and s[2] == target)
        r, files = prepare(str(i))
        index = (r.dot/'index').read_bytes()
        old = [(x.lstat(), body(x)) for x in files]
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, error), 'restore', full=op == 'write')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == index, (kind, site, p.stderr))
        for path, (stat, data) in zip(files, old):
            check(os.path.samestat(stat, path.lstat()) and stat.st_nlink == path.lstat().st_nlink, (kind, site))
            check(body(path) == data, (kind, site, path))
        if kind in ('driver', 'smudge'):
            calls = ['one'] if kind == 'driver' else ['one', 'two']
            check((r.dot/'calls').read_text().splitlines() == calls, (kind, site, 'driver replay'))
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), site)
        r.run(cmd, exe=FORI).check_returncode()
        check(list(map(body, files)) == expected, (kind, site, 'retry'))
        check(r.git('ls-files -s --resolve-undo') == control.git('ls-files -s --resolve-undo'), site)
        r.git('fsck --strict')

    if kind == 'driver':
        r, files = prepare('peer')
        before = (r.dot/'index').read_bytes()
        r.git(['config', 'merge.custom.driver', 'test -f .git/index.lock && cp .git/index .git/peer && '
               'mv .git/peer .git/index && echo hit >>.git/calls && echo custom >%A'])
        p = r.run(cmd, exe=FORI)
        check(p.returncode == 128 and b'index changed during merge driver' in p.stderr, p.stderr)
        check((r.dot/'calls').read_bytes() == b'hit\n' and (r.dot/'index').read_bytes() == before, kind)
        check(list(map(body, files)) == [b'unsaved resolution\n', b'unsaved sibling\n'], kind)
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), kind)
        r.git('fsck --strict')


def patch_trial(trace, r, args, answers, site, filtered, receipt, *, full=False):
    calls = r.dot/receipt
    try:
        p, events = io_errors.run(trace, r.base, r.root, args, r.env, answers, site, 'restore', full=full)
    except RuntimeError as exc:
        exc.add_note(f'filtered={filtered}, site={site}, smudge={calls.read_bytes() if calls.exists() else None}, '
                     f'index lock present={(r.dot/"index.lock").exists()}')
        raise
    if filtered:
        check(calls.read_text().splitlines() == ['one', 'two'], (site, 'incomplete or replayed smudge'))
    return p, events


def partial_hunks(base, trace, filtered):
    seed = Repo(base/'seed', FORI, trace, False)
    names = ('one', 'two')
    original = b''.join(b'%02d\n' % i for i in range(20))
    for name in names:
        (seed.root/name).write_bytes(original)
    seed.git('commit -qam base')
    if filtered:
        (seed.dot/'info/attributes').write_text('* text eol=crlf filter=view\n')
        seed.git('config filter.view.required true')
        seed.git('config filter.view.clean cat')
        seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/receipt; cat'])
        original = original.replace(b'\n', b'\r\n')
    dirty = original.replace(b'03', b'first').replace(b'18', b'unsaved')
    for name in names:
        (seed.root/name).write_bytes(dirty)
    cmd = 'restore -p -- one two'
    args = argv(FORI, cmd)
    answers = b'y\nn\ny\nn\n'
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = patch_trial(trace, control, args, answers, None, filtered, 'receipt')
    check(not p.returncode, p.stderr)
    expected = dirty.replace(b'first', b'03')
    check(all((control.root/n).read_bytes() == expected for n in names), 'wrong selected hunks')
    for op, leaf in [('rename', '1'), ('write', 'one'), ('close', 'two')]:
        site = next(s for s in sites if s[0] == op and s[2] == leaf)
        r = Repo(base/op, FORI, trace, False, seed=seed)
        files = [r.root/n for n in names]
        before = (r.dot/'index').read_bytes()
        inodes = [file.stat().st_ino for file in files]
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = patch_trial(trace, r, args, answers, (*site, error), filtered, 'receipt', full=op == 'write')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), site)
        check([file.stat().st_ino for file in files] == inodes and all(file.read_bytes() == dirty for file in files), site)
        r.run(cmd, answers, exe=FORI).check_returncode()
        check(all(file.read_bytes() == expected for file in files), (site, 'lost rejected hunks'))
        r.git('fsck --strict')

    # A peer fills the first gap before exclusive creation. Keep the disputed
    # original privately; the second input must return to its original name.
    r = Repo(base/'peer', FORI, trace, False, seed=seed)
    before = (r.dot/'index').read_bytes()
    one, two = r.root/'one', r.root/'two'
    first, second = one.stat().st_ino, two.stat().st_ino

    def fill_gap():
        check(not one.exists() and not two.exists(), 'missed patch retirement')
        one.write_bytes(b'peer\n')

    r.overlap(cmd, 'create one', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
              held=['index.lock'], receipt=fill_gap, success=(False, True))
    check(not r.errors and one.read_bytes() == b'peer\n', r.errors)
    saved, = r.dot.glob('.fori-stage-*/*')
    check(saved.stat().st_ino == first and saved.read_bytes() == dirty, 'lost disputed patch input')
    check(two.stat().st_ino == second and two.read_bytes() == dirty, 'lost sibling patch input')
    check((r.dot/'index').read_bytes() == before and not (r.dot/'index.lock').exists(), 'patch index changed')
    r.git('fsck --strict')


def linked_hunks(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    original = b''.join(b'%02d\n' % i for i in range(20))
    for name in ('one', 'two'):
        (seed.root/name).write_bytes(original)
    seed.git('commit -qam base')
    dirty = original.replace(b'03', b'first').replace(b'18', b'unsaved')
    cmd = 'restore -p -- one two'
    args = argv(FORI, cmd)
    answers = b'y\nn\nn\ny\n'

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        a, b = r.root/'one', r.root/'two'
        a.write_bytes(dirty)
        b.unlink()
        os.link(a, b)
        return r, a, b

    control, a, b = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, answers, None, 'restore')
    check(not p.returncode, p.stderr)
    check(a.read_bytes() == dirty.replace(b'first', b'03') and b.read_bytes() == dirty.replace(b'unsaved', b'18'), sites)
    check(a.stat().st_nlink == b.stat().st_nlink == 1 and not list(control.dot.glob('.fori-stage-*')), sites)
    first, second = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    write = next(s for s in sites if s[0] == 'write' and s[2] == 'one')
    close = next(s for s in sites if s[0] == 'close' and s[2] == 'two')
    for site, error in ((second, errno.ENOSPC), (write, errno.ENOSPC), (close, errno.EIO)):
        r, one, two = prepare(site[0])
        before = (r.dot/'index').read_bytes()
        old = one.stat()
        env = dict(r.env, OV_IO_FULL='1') if error == errno.ENOSPC else r.env
        p, events = io_errors.run(trace, r.base, r.root, args, env, answers, (*site, error), 'restore')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        if site == second:
            check(events[-3:] == [first, second, ('rename', second[1] + 1, 'one')], events)
        check(all(os.path.samestat(old, path.stat()) and path.stat().st_nlink == 2
                  and path.read_bytes() == dirty for path in (one, two)), (site, p.stderr))
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), site)
        r.run(cmd, answers, exe=FORI).check_returncode()
        check(one.read_bytes() == a.read_bytes() and two.read_bytes() == b.read_bytes(), (site, 'retry mismatch'))
        r.git('fsck --strict')

    # Replacing the compensation link must not dispose of the original slot,
    # even though the sibling still names the same inode.
    r, one, two = prepare('replaced')
    before = (r.dot/'index').read_bytes()
    log, hit = r.base/'events', r.base/'injected'
    log.touch()
    r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                   OV_IO_NTH=str(second[1]), OV_IO_FULL='1', OV_IO_ERR=str(errno.ENOSPC))

    def replace():
        check(one.samefile(two) and one.stat().st_nlink == 3, 'missing compensation link')
        one.unlink()
        one.write_bytes(b'peer\n')

    r.overlap(cmd, 'after-link one', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
              held=['index.lock'], receipt=replace, success=(False, True))
    moves = list(io_errors.sites(log, r.root))
    check(not r.errors and hit.is_dir() and moves[-3:] == [first, second, ('rename', second[1] + 1, 'one')], moves)
    saved, = r.dot.glob('.fori-stage-*/*')
    check(saved.samefile(two) and two.stat().st_nlink == 2 and two.read_bytes() == dirty, 'lost retired link')
    check(one.read_bytes() == b'peer\n' and (r.dot/'index').read_bytes() == before, 'lost replacement')
    writers.check_locks(r)
    r.git('fsck --strict')

    # An editor can still reach the retired inode through an unselected link.
    r, one, two = prepare('peer')
    outside = r.root/'outside'
    os.link(one, outside)
    before = (r.dot/'index').read_bytes()

    def edit():
        check(not one.exists() and not two.exists() and outside.stat().st_nlink == 3, 'missed linked inputs')
        outside.write_bytes(b'peer edit\n')

    r.overlap(cmd, 'create one', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
              held=['index.lock'], receipt=edit, success=(False, True))
    saved = list(r.dot.glob('.fori-stage-*/*'))
    check(not r.errors and len(saved) == 2 and all(path.samefile(outside) for path in saved), (saved, r.errors))
    check(outside.read_bytes() == b'peer edit\n' and (r.dot/'index').read_bytes() == before, 'lost peer edit')
    check(not (r.dot/'index.lock').exists(), 'leaked patch lock')
    r.git('fsck --strict')


def patch_publication(base, trace, filtered):
    seed = Repo(base/'seed', FORI, trace, False)
    names = ('one', 'two')
    original = b''.join(b'%02d\n' % i for i in range(20))
    current = original.replace(b'03', b'first').replace(b'18', b'second')
    for body in (original, current):
        for name in names:
            (seed.root/name).write_bytes(body)
        seed.git('commit -qam state')
    if filtered:
        (seed.dot/'info/attributes').write_text('* filter=view\n')
        seed.git('config filter.view.required true')
        seed.git(['config', 'filter.view.clean', 'sed "s/^S://"'])
        seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; sed "s/^/S:/"'])

    def display(data):
        return b''.join(b'S:' + line for line in data.splitlines(True)) if filtered else data

    for name in names:
        (seed.root/name).write_bytes(display(current))
    cmd = 'restore -p -SW --source=HEAD^ -- one two'
    args = argv(FORI, cmd)
    answers = (b'y\nn\n' if filtered else b'y\ny\n') * 2
    selected = current.replace(b'first', b'03') if filtered else original
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = patch_trial(trace, control, args, answers, None, filtered, 'calls')
    check(not p.returncode, p.stderr)
    for name in names:
        staged = control.run('show :' + name)
        check(not staged.returncode and staged.stdout == selected and (control.root/name).read_bytes() == display(selected), name)
    for op in ('write', 'close', 'rename'):
        target = '.git/index' if op == 'rename' else '.git/index.lock'
        site = next(s for s in sites if s[0] == op and s[2] == target)
        r = Repo(base/op, FORI, trace, False, seed=seed)
        before = (r.dot/'index').read_bytes()
        files = [r.root/n for n in names]
        old = [path.stat() for path in files]
        error = errno.ENOSPC if op == 'write' else errno.EIO
        p, _ = patch_trial(trace, r, args, answers, (*site, error), filtered, 'calls', full=op == 'write')
        check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        check(all(os.path.samestat(stat, path.stat()) and path.read_bytes() == display(current)
                  for stat, path in zip(old, files)), (site, 'lost preimage'))
        check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), site)
        r.run(cmd, answers, exe=FORI).check_returncode()
        check(r.git('ls-files -s') == control.git('ls-files -s'), 'wrong retry index')
        check(all(path.read_bytes() == display(selected) for path in files), 'wrong retry worktree')
        r.git('fsck --strict')

    if filtered:
        return
    # A full selection can discard edits absent from every repository object.
    r = Repo(base/'unsaved', FORI, trace, False, seed=seed)
    dirty = current.replace(b'first', b'uncommitted')
    files = [r.root/n for n in names]
    for path in files:
        path.write_bytes(dirty)
    old = [path.stat() for path in files]
    before = (r.dot/'index').read_bytes()
    work = 'restore -p --source=HEAD^ -- one two'
    ok = Repo(base/'work-control', FORI, trace, False, seed=r)
    p, events = io_errors.run(trace, ok.base, ok.root, argv(FORI, work), ok.env, answers, None, 'restore')
    check(not p.returncode and all((ok.root/n).read_bytes() == original for n in names), p.stderr)
    site = next(s for s in events if s[0] == 'close' and s[2] == 'two')
    p, _ = io_errors.run(trace, r.base, r.root, argv(FORI, work), r.env, answers, (*site, errno.EIO), 'restore')
    check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, p.stderr)
    check(all(os.path.samestat(stat, path.stat()) and path.read_bytes() == dirty for stat, path in zip(old, files)), site)
    check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), site)
    r.git('fsck --strict')

    for case in ('editor', 'index'):
        r = Repo(base/case, FORI, trace, False, seed=seed)
        one, two = r.root/'one', r.root/'two'
        index = r.dot/'index'
        before = index.read_bytes()
        hit, log = r.base/'injected', r.base/'events'
        log.touch()
        r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                       OV_IO_NTH='1', OV_IO_LEAF=str(index), OV_IO_ERR=str(errno.EIO))

        peer_stat = None

        def replace():
            nonlocal peer_stat
            check(one.read_bytes() == selected and not two.exists(), 'missed patch output')
            if case == 'editor':
                one.write_bytes(b'peer edit\n')
            else:
                peer = r.dot/'peer'
                peer.write_bytes(before)
                peer_stat = peer.stat()
                peer.replace(index)

        status = r.overlap(cmd, 'create two', 'rev-parse HEAD', stdin=answers, pause_candidate=True,
                           held=['index.lock'], receipt=replace, success=(False, True))
        if case == 'editor':
            check_early_stop(r, status, hit)
        else:
            check_index_stop(r, status, hit, peer_stat)
        check(index.read_bytes() == before and not (r.dot/'index.lock').exists(), case)
        saved = list(r.dot.glob('.fori-stage-*/*'))
        check(len(saved) == (1 if case == 'editor' else 2) and all(f.read_bytes() == current for f in saved), case)
        check(one.read_bytes() == (b'peer edit\n' if case == 'editor' else selected), case)
        check(two.read_bytes() == (current if case == 'editor' else selected), case)
        r.git('fsck --strict')


def patch_siblings(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    (seed.root/'dir').mkdir()
    (seed.root/'dir/new').write_bytes(b'new\n')
    seed.git('add dir')
    seed.git('commit -qm target')
    (seed.root/'dir/new').rename(seed.root/'dir/old')
    (seed.root/'dir/old').write_bytes(b'old\n')
    seed.git('add dir')
    seed.git('commit -qm base')
    cmd = 'restore -p -SW --source=HEAD^ -- dir'
    args, answers = argv(FORI, cmd), b'y\ny\n'
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    watch = dict(OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
    p, sites = io_errors.run(trace, control.base, control.root, args, dict(control.env, **watch), answers, None, 'restore')
    check(not p.returncode and (control.root/'dir/new').read_bytes() == b'new\n', p.stderr)
    check(not (control.root/'dir/old').exists(), 'deletion not selected')
    site = next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index')
    r = Repo(base/'failed', FORI, trace, False, seed=seed)
    old = r.root/'dir/old'
    parent, child = old.parent.stat(), old.stat()
    before = (r.dot/'index').read_bytes()
    p, _ = io_errors.run(trace, r.base, r.root, args, r.env, answers, (*site, errno.EIO), 'restore')
    check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, p.stderr)
    check(os.path.samestat(parent, old.parent.stat()) and os.path.samestat(child, old.stat()), p.stderr)
    check(old.read_bytes() == b'old\n' and not (r.root/'dir/new').exists(), 'wrong sibling recovery')
    check(not list(r.dot.glob('.fori-stage-*')) and not (r.dot/'index.lock').exists(), p.stderr)
    r.run(cmd, answers, exe=FORI).check_returncode()
    check(not old.exists() and (r.root/'dir/new').read_bytes() == b'new\n', 'sibling retry')
    r.git('fsck --strict')

    # Once the index was installed, a persistent cleanup failure must not undo the patch.
    site = next(s for s in sites if s[0] == 'unlink' and s[2] == '.git/.fori-stage-#/1')
    r = Repo(base/'installed', FORI, trace, False, seed=seed)
    p, _ = io_errors.run(trace, r.base, r.root, args, dict(r.env, **watch, OV_IO_FULL='1'), answers,
                         (*site, errno.EIO), 'restore')
    saved, = r.dot.glob('.fori-stage-*/*')
    check(p.returncode == 128 and b'patch index was installed' in p.stderr and os.fsencode(saved) in p.stderr, p.stderr)
    check(saved.read_bytes() == b'old\n' and r.git('ls-files -s') == control.git('ls-files -s'), site)
    check(not (r.root/'dir/old').exists() and (r.root/'dir/new').read_bytes() == b'new\n', site)
    writers.check_locks(r)
    r.git('fsck --strict')


def checkout_filters(base, trace):
    for prefix in (False, True):
        seed = Repo(base/str(prefix), FORI, trace, False)
        if prefix:
            cmd = 'read-tree --prefix=vendor/ -u HEAD'
            first, last = 'vendor/one', 'vendor/two'
        else:
            cmd = 'restore --merge one two'
            first, last = 'one', 'two'
            ids = [seed.git('hash-object -w --stdin', body) for body in (b'base\n', b'ours\n', b'theirs\n')]
            for name in (first, last):
                seed.git('update-index --force-remove ' + name)
                seed.git('update-index --index-info', b''.join(
                    b'100644 ' + oid + b' %d\t' % stage + name.encode() + b'\n'
                    for stage, oid in enumerate(ids, 1)))
                (seed.root/name).write_bytes(b'local resolution\n')
        (seed.dot/'info/attributes').write_text('* filter=expand\n')
        seed.git('config filter.expand.required true')
        seed.git('config filter.expand.clean cat')
        for label, action in [('failure', 'exit 1'), ('peer', f'echo peer >{first}'),
                              ('index', 'cp .git/index .git/new && mv .git/new .git/index'),
                              ('process', 'exit 1')]:
            r = Repo(seed.base/label, FORI, trace, False, seed=seed)
            if prefix:
                (r.root/'vendor').mkdir()
            script = f'echo %f >>.git/receipt; if test %f = {last}; then {action}; fi; cat'
            r.git(['config', 'filter.expand.smudge', script])
            if label == 'process':
                r.git(['config', 'filter.expand.process', 'echo started >>.git/receipt; exit 1'])
            before = (r.dot/'index').read_bytes()
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and (r.dot/'index').read_bytes() == before, (cmd, label, p.stderr))
            if label == 'process':
                check(not (r.dot/'receipt').exists() and b'process-filtered' in p.stderr, (cmd, label, p.stderr))
            else:
                check((r.dot/'receipt').read_text().splitlines() == [first, last], (cmd, label))
            for name in (first, last):
                file = r.root/name
                if label == 'peer' and name == first:
                    check(file.read_bytes() == b'peer\n', (cmd, label))
                elif prefix:
                    check(not file.exists(), (cmd, label, name))
                else:
                    check(file.read_bytes() == b'local resolution\n', (cmd, label, name))
            check(not (r.dot/'index.lock').exists(), (cmd, label))
            r.git('fsck --strict')

        if prefix:
            filtered_prefix_retry(seed, trace, cmd, first, last)


def filtered_prefix_retry(seed, trace, cmd, first, last):
    seed.git(['config', 'filter.expand.smudge', 'echo %f >>.git/receipt; sed "s/^/expanded:/"'])
    args = argv(FORI, cmd)
    control = Repo(seed.base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'read-tree')
    check(not p.returncode, p.stderr)
    site = next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index')
    before = (seed.dot/'index').read_bytes()
    p, _ = io_errors.run(trace, seed.base, seed.root, args, seed.env, b'', (*site, errno.EIO), 'read-tree')
    check(p.returncode and (seed.dot/'index').read_bytes() == before, (cmd, p.stderr))
    check(not any((seed.root/name).exists() for name in (first, last)), 'left filtered prefix')
    check((seed.dot/'receipt').read_text().splitlines() == [first, last], 'replayed filter during cleanup')
    seed.run(cmd, exe=FORI).check_returncode()
    check((seed.root/first).read_bytes() == b'expanded:one\n', 'filtered retry')
    seed.git('fsck --strict')


def directory_blocker(base):
    r = Repo(base, FORI, {}, False)
    link = r.root/'zlink'
    link.symlink_to('one')
    r.git('add zlink')
    r.git('commit -qm link')
    link.unlink()
    link.mkdir()
    (link/'keep').write_text('local')
    (r.root/'two').write_text('edited')
    original = (r.dot/'index').read_bytes()
    p = r.run('restore -- two zlink', exe=FORI)
    check(p.returncode and (r.dot/'index').read_bytes() == original, p.stderr)
    check((link/'keep').read_text() == 'local' and (r.root/'two').read_text() == 'edited', 'partial restore')


def read_tree_conversion(base):
    r = Repo(base, FORI, {}, False)
    r.git('switch -qc topic')
    (r.root/'one').write_bytes(b'changed\n')
    (r.root/'three').write_bytes(b'\xe2\x82\xac\n')
    r.git('add .')
    r.git('commit -qm incoming')
    r.git('switch -q main')
    before = (r.dot/'index').read_bytes()
    (r.dot/'info/attributes').write_text('three working-tree-encoding=ISO-8859-1\n')
    p = r.run('read-tree -mu HEAD HEAD topic', exe=FORI)
    check(p.returncode and b'outside Latin-1' in p.stderr, p.stderr)
    check((r.dot/'index').read_bytes() == before and (r.root/'one').read_bytes() == b'one\n', 'partial checkout')
    check(not (r.root/'three').exists(), 'invalid output')
    r.git('fsck --strict')


def filtered_stash_reset(base, trace, table):
    from scenarios.switch import DELAY_DRIVER

    for route in ('plain', 'staged', 'clean', 'keep', 'include', 'sparse', 'process'):
        seed = Repo(base/route/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
        if route == 'sparse':
            (seed.root/'out').mkdir()
            (seed.root/'out/item').write_bytes(b'outside\n')
            seed.git('add out')
            seed.git('commit -qm outside')
            seed.git('sparse-checkout set --sparse-index in')
            check(b'out/' in seed.git('ls-files --sparse').splitlines(), route)
        if route == 'staged':
            (seed.root/'one').write_bytes(b'staged\n')
            seed.git('add one')
        if route == 'include':
            (seed.root/'extra').write_bytes(b'untracked\n')
        if route == 'clean':
            seed.git('config filter.view.clean cat')
        (seed.dot/'info/attributes').write_bytes(b'two filter=view\n')
        if route == 'process':
            (seed.dot/'delay.py').write_bytes(DELAY_DRIVER)
            seed.git(['config', 'filter.view.process', 'python3 .git/delay.py'])
            seed.git('config filter.view.required true')
        for name in ('one', 'two'):
            (seed.root/name).write_bytes(b'pending ' + name.encode() + b'\n')
        cmd = 'stash push -q' + {'keep': ' --keep-index', 'include': ' -u'}.get(route, '')
        actions = {'delete': 'git update-ref -d refs/stash', 'replace': 'git update-ref refs/stash HEAD',
                   'redirect': 'git symbolic-ref refs/stash refs/heads/other',
                   'control': 'git update-ref refs/heads/unrelated HEAD'}
        for case, action in actions.items():
            r = Repo(base/route/case, FORI, trace, table, seed=seed)
            old = r.oid()
            if case == 'redirect':
                r.git('branch other')
            stage = r.git('ls-files -s')
            files = [r.root/'one', r.root/'two']
            original = [(p.stat(), p.read_bytes()) for p in files]
            calls = r.dot/'calls'
            ok = case == 'control'
            if route == 'process':
                def record():
                    calls.write_text(r.oid('refs/stash') + '\n')
                    check((r.root/'one').read_bytes() == b'one\n', case)

                status = r.overlap(cmd, 'create two', action.removeprefix('git '), pause_candidate=True,
                                   before_peer=record, held=['index.lock'], success=(ok, True))
                check(not r.errors and status[1] == 0, (status, r.errors))
                code, err = status[0], r.gated_stderr
                protocol = (r.root/'protocol').read_bytes()
                check(protocol.count(b'pathname=two\n') == 2 and protocol.count(b'command=list_available_blobs\n') == 2,
                      protocol)
            else:
                driver = f'git rev-parse refs/stash >>.git/calls && {action} && cat'
                r.git(['config', 'filter.view.smudge', driver])
                p = r.run(cmd, exe=FORI)
                code, err = p.returncode, p.stderr
            check(code == (0 if ok else 128) and calls.exists(), (route, case, code, err))
            saved, = calls.read_text().splitlines()
            check(saved != old and r.oid(saved + '^') == old == r.oid(), (route, case))
            check(r.git('show ' + saved + '^2:one') == (b'staged' if route == 'staged' else b'one'), case)
            if route == 'include':
                check(r.git('show ' + saved + '^3:extra') == b'untracked', case)
            for path, (st, data) in zip(files, original):
                check(r.git('show ' + saved + ':' + path.name) == data.rstrip(b'\n'), path)
                if ok:
                    check(path.read_bytes() == path.name.encode() + b'\n', path)
                else:
                    check(os.path.samestat(st, path.stat()) and path.read_bytes() == data, path)
            if ok:
                check(r.oid('refs/stash') == saved and r.oid('unrelated') == old, case)
                check(r.git('reflog show --format=%H refs/stash') == saved.encode(), case)
            else:
                check(saved.encode() in err and r.git('ls-files -s') == stage, (route, case, err))
                if case == 'delete':
                    check(r.run('rev-parse --verify refs/stash').returncode != 0, case)
                elif case == 'redirect':
                    check(r.git('symbolic-ref refs/stash') == b'refs/heads/other' and r.oid('other') == old, case)
                else:
                    check(r.oid('refs/stash') == old, case)
            check(not list(r.dot.glob('.fori-stage-*')), case)
            writers.check_locks(r)
            r.git('fsck --strict')
            print('filtered stash reset', table, route, case, 'PASS')


def filtered_stash_faults(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    (seed.dot/'info/attributes').write_bytes(b'two filter=view\n')
    seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])
    for name in ('one', 'two'):
        (seed.root/name).write_bytes(b'pending ' + name.encode() + b'\n')
    args = [FORI, 'stash', 'push', '-q']
    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'push-quiet')
    check(not p.returncode and (control.root/'two').read_bytes() == b'TWO\n', p.stderr)
    tip = control.oid('refs/stash')
    for op, leaf in (('write', '.git/index.lock'), ('close', '.git/index.lock'), ('rename', '.git/index')):
        site = next(s for s in reversed(sites) if s[0] == op and s[2] == leaf)
        r = Repo(base/op, FORI, trace, table, seed=seed)
        stage = r.git('ls-files -s')
        original = {r.root/name: (r.root/name).stat() for name in ('one', 'two')}
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'push-quiet')
        check(p.returncode == 128 and tip.encode() in p.stderr, (site, p.stderr))
        check(r.oid('refs/stash') == tip and r.oid() == seed.oid() and r.git('ls-files -s') == stage, site)
        check(r.git('reflog show --format=%H refs/stash') == tip.encode(), site)
        for path, st in original.items():
            check(os.path.samestat(st, path.stat()) and path.read_bytes() == (seed.root/path.name).read_bytes(), site)
            check(r.git('show ' + tip + ':' + path.name) == path.read_bytes().rstrip(b'\n'), site)
        check((r.dot/'calls').read_bytes() == b'two\n' and not list(r.dot.glob('.fori-stage-*')), site)
        writers.check_locks(r)
        r.git('fsck --strict')
        print('filtered stash fault', table, site, 'PASS')


def stash_reset(base, trace):
    seed = Repo(base/'seed', FORI, trace, True)
    (seed.root/'two').write_bytes(b'saved\n')
    (seed.root/'extra').write_bytes(b'untracked edit\n')
    args = [FORI, 'stash', 'push', '-q', '-u', '-m', 'saved']
    control = Repo(base/'control', FORI, trace, True, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'push-quiet')
    check(not p.returncode, p.stderr)
    tip = control.oid('stash')
    site = next(s for s in reversed(sites) if s[0] == 'write' and s[2] == '.git/index.lock')
    r = Repo(base/'fault', FORI, trace, True, seed=seed)
    p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'push-quiet')
    check(p.returncode == 128 and tip.encode() in p.stderr and r.oid('stash') == tip, p.stderr)
    check(r.oid('stash^') == r.b == r.oid() and r.git('show stash:two') == b'saved', tip)
    check(r.git('show stash^3:extra') == b'untracked edit' and not (r.root/'extra').exists(), tip)
    # The reset takes its output back: the edit is in the worktree and in the stash.
    check((r.root/'two').read_bytes() == b'saved\n' and r.oid(':two') == r.oid('HEAD:two'), 'lost reset input')
    r.run(args[1:], exe=FORI).check_returncode()
    check((r.root/'two').read_bytes() == b'two\n' and r.git('show stash:two') == b'saved', 'retry did not reset')
    check(r.oid('stash@{1}') == tip, 'lost first stash')
    r.git('fsck --strict')


def staged_removal(base):
    r = Repo(base, FORI, {}, False)
    r.git('switch -qc topic')
    (r.root/'one').write_bytes(b'incoming\n')
    (r.root/'three').write_bytes(b'tracked\n')
    r.git('add three')
    r.git('commit -qam incoming')
    tip = r.oid()
    r.git('rm three')
    (r.root/'one').write_bytes(b'dirty\n')
    loose = r.root/'three'
    loose.write_bytes(b'local\0replacement\n')
    p = r.run('checkout -m main', exe=FORI)
    check(p.returncode == 128 and b'CHECKOUT_AUTOSTASH_HEAD' in p.stderr, p.stderr)
    saved = r.oid('CHECKOUT_AUTOSTASH_HEAD')
    check(r.oid(saved + '^') == tip and r.git('show ' + saved + ':one') == b'dirty', saved)
    check(r.git('show ' + saved + ':three') == b'local\0replacement', saved)
    check(not r.git('ls-tree ' + saved + '^2 -- three'), 'saved index lost deletion')
    retry = r.run('checkout -m main', exe=FORI)
    check(retry.returncode and r.oid('CHECKOUT_AUTOSTASH_HEAD') == saved, retry.stderr)
    check(r.oid() == tip and not r.git('ls-files three'), 'lost staged deletion')
    check(loose.read_bytes() == b'local\0replacement\n' and (r.root/'one').read_bytes() == b'dirty\n', 'lost edit')
    r.git('fsck --strict')


def conflicted_retry(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    seed.git('switch -qc topic')
    (seed.root/'two').write_bytes(b'topic\n')
    seed.git('commit -qam change')
    seed.git('switch -q main')
    (seed.root/'two').write_bytes(b'local edit\n')
    args = [FORI, 'checkout', '--merge', 'topic']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'checkout-merge')
    check(not p.returncode, p.stderr)
    site = next(s for s in sites if s[0] == 'write' and s[2] == '.git/HEAD.lock')
    r = Repo(base/'fault', FORI, trace, False, seed=seed)
    p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.ENOSPC), 'checkout-merge', full=True)
    check(p.returncode and r.oid() == r.b and r.git('ls-files -u'), (site, p.stderr))
    before = (r.dot/'index').read_bytes()
    retry = r.run('checkout --merge topic', exe=FORI)
    check(retry.returncode == 1 and b'git stash list' in retry.stderr, retry.stderr)
    check((r.dot/'index').read_bytes() == before and r.git('show stash:two') == b'local edit', 'lost saved edit')
    r.git('fsck --strict')


def merge_preimage(base, trace):
    def prepare(name):
        r = Repo(base/name, FORI, trace, False)
        cmd, data = writers.prepare(r, 'merge-driver')
        for path in ('one', 'two'):
            os.utime(r.root/path, (1700000000,) * 2)
        r.git('update-index --refresh')
        return r, cmd, data

    control, cmd, data = prepare('control')
    args = argv(FORI, cmd)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, data, None, 'merge-driver')
    check(not p.returncode and (control.root/'two').read_bytes() == b'resolved\n', p.stderr)
    expected = control.git('cat-file --batch-all-objects --batch-check')
    auto = [s for s in sites if s[0] == 'write' and s[2] == '.git/AUTO_MERGE.lock']
    index = next(s for s in reversed(sites) if s[0] == 'write' and s[2] == '.git/index.lock')
    check(auto and auto[-1][1] < index[1], sites)
    output = [s for s in sites if s[0] in ('write', 'close') and s[2] == 'two']
    check({s[0] for s in output} == {'write', 'close'}, sites)
    failures = [*output, *auto, index]
    for site, full in [(s, False) for s in failures] + [(s, True) for s in failures if s[0] == 'write']:
        r, _, _ = prepare(f'{site[0]}-{site[1]}-{full}')
        head = r.oid()
        fault = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, data, fault, 'merge-driver', full=full)
        check(p.returncode and r.oid() == head and r.oid(':two') == r.oid('HEAD:two'), (site, p.stderr))
        check((r.root/'two').read_bytes() == b'main\n', (site, p.stderr))
        check(not list(r.dot.glob('.fori-stage-*')), (site, p.stderr))
        writers.check_locks(r)
        r.run(cmd, exe=FORI).check_returncode()
        check((r.root/'two').read_bytes() == r.git('show :two') + b'\n' == b'resolved\n', site)
        check(r.git('cat-file --batch-all-objects --batch-check') == expected, site)
        r.git('fsck --strict')

    # A failed publication can itself be followed by a failed restore. Keep
    # the first error, report the second and never claim the output survived.
    # A pre-existing lock aborts at preflight, before there is anything to restore.
    recovery = None
    for error in (None, errno.ENOSPC, errno.EIO):
        r, _, _ = prepare('recovery-' + str(error))
        blocker = r.dot/'AUTO_MERGE.lock'
        log, hit = r.base/'events', r.base/'injected'
        log.touch()
        r.trace = dict(trace, OV_IO_LOG=str(log))
        if error:
            r.trace.update(OV_IO_OP='rename', OV_IO_NTH=str(recovery[1]), OV_IO_ERR=str(error), OV_IO_HIT=str(hit))
        def block():
            check((r.root/'two').read_bytes() == b'resolved\n', 'not yet installed')
            blocker.write_bytes(b'held')
        status = r.overlap(cmd, 'create AUTO_MERGE.lock', 'rev-parse HEAD', pause_candidate=True,
                           held=['index.lock'], receipt=block, success=(False, True))
        stderr = r.gated_stderr
        check(not r.errors and status == (128, 0) and blocker.read_bytes() == b'held' and b'AUTO_MERGE.lock' in stderr, stderr)
        move, = [s for s in io_errors.sites(log, r.root) if s[0] == 'rename' and s[2] == 'two']
        if error:
            check(hit.is_dir() and move == recovery, (move, recovery))
        else:
            recovery = move
        check(b"checkout left 'two'" not in stderr and r.oid(':two') == r.oid('HEAD:two'), stderr)
        if error != errno.EIO:
            check((r.root/'two').read_bytes() == b'main\n' and not list(r.dot.glob('.fori-stage-*')), stderr)
        else:
            saved, = r.dot.glob('.fori-stage-*/*')
            check(not (r.root/'two').exists() and saved.read_bytes() == b'main\n', stderr)
            check(os.fsencode(saved) in stderr and b'cannot restore saved merge input' in stderr and
                  f'os error {error}'.encode() in stderr, stderr)
        blocker.unlink()
        writers.check_locks(r)
        r.git('fsck --strict')

    r, _, _ = prepare('peer')
    blocker = r.dot/'AUTO_MERGE.lock'
    def edit():
        check((r.root/'two').read_bytes() == b'resolved\n', 'not yet installed')
        (r.root/'two').write_bytes(b'peer edit\n')
        blocker.write_bytes(b'held')
    r.overlap(cmd, 'create AUTO_MERGE.lock', 'rev-parse HEAD', pause_candidate=True,
              held=['index.lock'], receipt=edit, success=(False, True))
    check(blocker.read_bytes() == b'held' and (r.root/'two').read_bytes() == b'peer edit\n', r.errors)
    check(not r.errors and r.oid(':two') == r.oid('HEAD:two'), r.errors)
    blocker.unlink()
    r.git('fsck --strict')

    # An editor can keep the old inode open across checkout's replacement.
    r, _, _ = prepare('old-handle')
    with (r.root/'two').open('ab', buffering=0) as editor:
        def edit_original():
            check((r.root/'two').read_bytes() == b'resolved\n', 'not yet installed')
            editor.write(b'late edit\n')
            (r.dot/'AUTO_MERGE.lock').write_bytes(b'held')
        r.overlap(cmd, 'create AUTO_MERGE.lock', 'rev-parse HEAD', pause_candidate=True,
                  held=['index.lock'], receipt=edit_original, success=(False, True))
    saved, = r.dot.glob('.fori-stage-*/*')
    check(saved.read_bytes() == b'main\nlate edit\n' and not r.errors, r.errors)
    check((r.root/'two').read_bytes() == b'resolved\n', 'removed output without a verified preimage')
    check((r.dot/'AUTO_MERGE.lock').read_bytes() == b'held', 'lost peer lock')
    (r.dot/'AUTO_MERGE.lock').unlink()
    r.git('fsck --strict')


def stash_pop_preimage(base, trace):
    restore = None
    for state in ('control', 'blocked', 'missing', 'changed'):
        r = Repo(base/state, FORI, trace, False)
        (r.root/'one').write_bytes(b'stashed conflict\n')
        (r.root/'two').write_bytes(b'stashed output\n')
        r.git('stash push -q')
        saved_stash = r.oid('stash')
        (r.root/'one').write_bytes(b'current conflict\n')
        r.git('commit -qam current')
        two = r.root/'two'
        original = two.read_bytes()
        oid = r.oid(':two')
        blob = r.dot/'objects'/oid[:2]/oid[2:]
        compressed = blob.read_bytes()
        log, hit = r.base/'events', r.base/'injected'
        log.touch()
        r.trace = dict(trace, OV_IO_LOG=str(log))
        if state in ('blocked', 'missing'):
            r.trace.update(OV_IO_OP='rename', OV_IO_NTH=str(restore[1]), OV_IO_ERR=str(errno.EEXIST), OV_IO_HIT=str(hit))
        blocker = r.dot/'AUTO_MERGE.lock'
        with two.open('ab', buffering=0) as old:
            def interfere():
                check(two.read_bytes() == b'stashed output\n', 'stash output was not installed')
                if state == 'changed':
                    old.write(b'late input\n')
                if state == 'missing':
                    blob.unlink()
                blocker.write_bytes(b'peer lock')
            status = r.overlap('stash pop -q', 'create AUTO_MERGE.lock', 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=interfere, success=(False, True))
        stderr = r.gated_stderr
        check(status == (128, 0) and not r.errors and blocker.read_bytes() == b'peer lock', (status, stderr, r.errors))
        check(r.oid('stash') == saved_stash, 'failed pop dropped the stash')
        stages = list(r.dot.glob('.fori-stage-*'))
        if state == 'control':
            restore, = [s for s in io_errors.sites(log, r.root) if s[0] == 'rename' and s[2] == 'two']
            check(two.read_bytes() == original and not stages, stderr)
        elif state == 'blocked':
            check(hit.is_dir() and not stages and r.git('show :two') + b'\n' == original, stderr)
        elif state == 'missing':
            kept, = [p for stage in stages for p in stage.iterdir() if p.read_bytes() == original]
            check(hit.is_dir() and os.fsencode(kept) in stderr, stderr)
            blob.write_bytes(compressed)
        else:
            kept, = [p for stage in stages for p in stage.iterdir() if p.read_bytes() == original + b'late input\n']
            check(os.fsencode(kept) in stderr and two.read_bytes() == b'stashed output\n', stderr)
        blocker.unlink()
        r.git('fsck --strict')


def merge_retirement(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    seed.git('switch -qc side')
    for name in ('one', 'two'):
        (seed.root/name).write_bytes(b'incoming\n')
    seed.git('commit -qam incoming')
    seed.git('switch -q main')
    seed.commit('third')
    args = [FORI, 'merge', '--no-commit', '--no-ff', 'side']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'merge-driver')
    check(not p.returncode, p.stderr)
    # Exclusive descriptor-relative moves report their numeric destination leaf.
    first, second = [s for s in sites if s[0] == 'rename' and s[2] in ('0', '1')]
    check(first[2] == '0' and second[2] == '1', sites)
    r = Repo(base/'fault', FORI, trace, False, seed=seed)
    p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*second, errno.EIO), 'merge-driver')
    check(p.returncode and not list(r.dot.glob('.fori-stage-*')), p.stderr)
    for name in ('one', 'two'):
        check((r.root/name).read_bytes() == r.git('show HEAD:' + name) + b'\n', name)
    r.run(args[1:], exe=FORI).check_returncode()
    check(r.git('cat-file --batch-all-objects --batch-check') ==
          control.git('cat-file --batch-all-objects --batch-check'), 'extra objects after retirement retry')
    r.git('fsck --strict')


def merge_compensation(base, trace, table, delete_first):
    algorithm = 'sha256' if table else 'sha1'
    seed = Repo(base/'seed', FORI, trace, table, algorithm=algorithm)
    removed, changed = ('one', 'two') if delete_first else ('two', 'one')
    seed.git('switch -qc side')
    seed.git('rm -q ' + removed)
    (seed.root/changed).write_bytes(b'incoming\n')
    seed.git('commit -qam incoming')
    seed.git('switch -q main')
    seed.commit('third')
    cmd = 'merge --no-commit --no-ff side'
    args = argv(FORI, cmd)

    def prepare(name):
        r = Repo(base/name, FORI, trace, table, seed=seed)
        for path in ('one', 'two', 'third'):
            os.utime(r.root/path, (1700000000,) * 2)
        r.git('update-index --refresh')
        return r

    control = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'merge-driver')
    check(not p.returncode, p.stderr)
    first, second = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    check((first[2], second[2]) == (('1', '0') if delete_first else ('0', '1')), sites)
    moves = [first, second, ('rename', second[1] + 1, 'one')]

    # Keep failing renames after the second retirement, including compensation.
    r = prepare('full')
    original = (r.root/'one').stat()
    env = dict(r.env, OV_IO_FULL='1')
    p, events = io_errors.run(trace, r.base, r.root, args, env, b'', (*second, errno.ENOSPC), 'merge-driver')
    check(p.returncode == 128 and events[-3:] == moves, (events, p.stderr))
    restored = (r.root/'one').stat()
    check(os.path.samestat(original, restored) and restored.st_nlink == 1, restored)
    check(not list(r.dot.glob('.fori-stage-*')) and r.oid() == seed.oid(), p.stderr)
    check(r.git('ls-files -s') == seed.git('ls-files -s'), 'index changed')
    for name in ('one', 'two'):
        check((r.root/name).read_bytes() == (seed.root/name).read_bytes(), name)
    writers.check_locks(r)
    r.run(cmd, exe=FORI).check_returncode()
    check(writers.retry_state(r, algorithm) == writers.retry_state(control, algorithm), 'retry mismatch')
    r.git('fsck --strict')

    if table or not delete_first:
        return
    # A failed I/O operation need not have left the source and target untouched.
    r = prepare('ambiguous')
    p, events = io_errors.run(trace, r.base, r.root, args, dict(r.env, OV_IO_FULL='1'), b'',
                              (*second, errno.EIO), 'merge-driver')
    check(p.returncode == 128 and events[-3:] == moves, (events, p.stderr))
    saved, = r.dot.glob('.fori-stage-*/*')
    check(saved.name == first[2] and saved.read_bytes() == b'one\n' and os.fsencode(saved) in p.stderr, p.stderr)
    check(not (r.root/'one').exists(), 'retried ambiguous rename')
    r.git('fsck --strict')

    for phase in ('link', 'after-link'):
        r = prepare(phase)
        log, hit = r.base/'events', r.base/'injected'
        log.touch()
        r.trace = dict(trace, OV_IO_LOG=str(log), OV_IO_HIT=str(hit), OV_IO_OP='rename',
                       OV_IO_NTH=str(second[1]), OV_IO_FULL='1', OV_IO_ERR=str(errno.ENOSPC))
        def replace():
            target = r.root/'one'
            if phase == 'after-link':
                check(target.stat().st_nlink == 2, 'missing compensation link')
                target.unlink()
            else:
                check(not target.exists(), 'unexpected destination')
            target.write_bytes(b'peer\n')
        r.overlap(cmd, phase + ' one', 'rev-parse HEAD', pause_candidate=True,
                  held=['index.lock'], receipt=replace, success=(False, True))
        check(not r.errors and hit.is_dir() and list(io_errors.sites(log, r.root))[-3:] == moves, r.errors)
        # The original is a blob of the index. Its spare copy goes only after that
        # blob was read back; a link that appeared meanwhile leaves it disputed.
        saved = list(r.dot.glob('.fori-stage-*/*'))
        if phase == 'link':
            check(not saved and not list(r.dot.glob('.fori-stage-*')), saved)
        else:
            check([p.name for p in saved] == [first[2]] and saved[0].read_bytes() == b'one\n'
                  and os.fsencode(saved[0]) in r.gated_stderr, (saved, r.gated_stderr))
        check(r.git('cat-file blob :one') == b'one', 'lost original')
        check((r.root/'one').read_bytes() == b'peer\n', 'lost replacement')
        writers.check_locks(r)
        r.git('fsck --strict')


def merge_deletions(base, trace, mixed):
    seed = Repo(base/'seed', FORI, trace, False)
    paths = ['one', 'gone/deep/a', 'gone/deep/b', 'gone/c']
    (seed.root/'gone/deep').mkdir(parents=True)
    for name in paths[1:]:
        (seed.root/name).write_bytes(name.encode() + b'\n')
    seed.git('add gone')
    seed.git('commit -qm base')
    seed.git('switch -qc side')
    seed.git('rm -qr one gone')
    if mixed:
        (seed.root/'two').write_bytes(b'incoming\n')
    seed.git('commit -qam incoming')
    seed.git('switch -q main')
    seed.commit('third')
    cmd = 'merge --no-commit --no-ff side'
    args = argv(FORI, cmd)

    def prepare(name):
        r = Repo(base/name, FORI, trace, False, seed=seed)
        for path in [*paths, 'two', 'third']:
            os.utime(r.root/path, (1700000000,) * 2)
        r.git('update-index --refresh')
        return r

    control = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'merge-driver')
    check(not p.returncode and not (control.root/'gone').exists(), p.stderr)
    publication = next(s for s in reversed(sites) if s[0] == 'write' and s[2] == '.git/index.lock')
    retirement = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    check(len(retirement) == len(paths) + mixed, sites)
    output = [s for s in sites if s[0] == 'write' and s[2] == 'two']
    check(len(output) == int(mixed), sites)
    for site in [retirement[-1], *output, publication]:
        r = prepare(site[0] + str(site[1]))
        before = r.git('ls-files -s')
        full = site[0] == 'write'
        fault = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', fault, 'merge-driver', full=full)
        check(p.returncode and r.git('ls-files -s') == before and r.oid() == seed.oid(), (site, p.stderr))
        for name in [*paths, 'two']:
            check((r.root/name).read_bytes() == (seed.root/name).read_bytes(), (site, name))
        check(not list(r.dot.glob('.fori-stage-*')), (site, p.stderr))
        writers.check_locks(r)
        r.run(cmd, exe=FORI).check_returncode()
        check(writers.retry_state(r, 'sha1') == writers.retry_state(control, 'sha1'), site)
        r.git('fsck --strict')

    if mixed:
        return
    # Neither a peer file nor an empty replacement directory is ours to fill.
    r = prepare('peer')
    def replace():
        check(not (r.root/'gone').exists() and not (r.root/'one').exists(), 'before removal')
        (r.root/'gone').mkdir()
        (r.root/'one').write_bytes(b'peer\n')
        (r.dot/'AUTO_MERGE.lock').write_bytes(b'held')
    r.overlap(cmd, 'create AUTO_MERGE.lock', 'rev-parse HEAD', pause_candidate=True,
              held=['index.lock'], receipt=replace, success=(False, True))
    check(not r.errors and (r.root/'one').read_bytes() == b'peer\n', r.errors)
    check(not list((r.root/'gone').iterdir()), 'populated a peer directory')
    # 'one' was read back from the index's blob; below the replaced directory nothing could be proved.
    check(sorted(p.read_bytes() for p in r.dot.glob('.fori-stage-*/*')) ==
          sorted((seed.root/name).read_bytes() for name in paths[1:]), 'lost disputed deletions')
    check(r.git('cat-file blob :one') == b'one', 'lost original')
    check((r.dot/'AUTO_MERGE.lock').read_bytes() == b'held', 'lost peer lock')
    (r.dot/'AUTO_MERGE.lock').unlink()
    r.git('fsck --strict')

    # A replacement index can already record the deletion. The absence of
    # written files must not bypass the index ownership check.
    r = prepare('published')
    r.git('read-tree side')
    peer = (r.dot/'index').read_bytes()
    r.git('read-tree HEAD')
    r.git('update-index --refresh')
    def publish():
        (r.dot/'peer-index').write_bytes(peer)
        (r.dot/'peer-index').replace(r.dot/'index')
        (r.dot/'AUTO_MERGE.lock').write_bytes(b'held')
    r.overlap(cmd, 'create AUTO_MERGE.lock', 'rev-parse HEAD', pause_candidate=True,
              held=['index.lock'], receipt=publish, success=(False, True))
    check(not r.errors and (r.dot/'index').read_bytes() == peer, r.errors)
    check(not (r.root/'one').exists() and not (r.root/'gone').exists(), 'undid a published deletion')
    check(sorted(p.read_bytes() for p in r.dot.glob('.fori-stage-*/*')) ==
          sorted((seed.root/name).read_bytes() for name in paths), 'lost unverified preimages')
    check((r.dot/'AUTO_MERGE.lock').read_bytes() == b'held', 'lost peer lock')
    (r.dot/'AUTO_MERGE.lock').unlink()
    r.git('fsck --strict')


def merge_addition(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    oid = seed.oid(':two')
    seed.git('update-index --index-info', f'100644 {oid} 3\tthree\n'.encode())
    args = ['merge-index', '-o', 'git-merge-one-file', '-a']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, [FORI, *args], control.env, b'', None, 'merge-index')
    check(not p.returncode, p.stderr)
    site = next(s for s in sites if s[0] == 'write' and s[2] == 'three')
    for peer in (False, True):
        r = Repo(base/str(peer), FORI, trace, False, seed=seed)
        dest = r.root/'three'
        before = (r.dot/'index').read_bytes()
        p, _ = io_errors.run(trace, r.base, r.root, [FORI, *args], r.env, b'', (*site, errno.ENOSPC),
                             'merge-index', full=True)
        check(p.returncode and not dest.exists() and (r.dot/'index').read_bytes() == before, p.stderr)
        if peer:
            dest.touch()
        retry = r.run(args, exe=FORI)
        if peer:
            check(retry.returncode and dest.read_bytes() == b'' and r.oid(':3:three') == oid, retry.stderr)
        else:
            check(not retry.returncode and dest.read_bytes() == b'two\n' and r.oid(':three') == oid, retry.stderr)
        r.git('fsck --strict')


def destination_close(base, trace, linked):
    def prepare(name):
        r = Repo(base/name, FORI, trace, True)
        r.git('switch -qc topic')
        r.commit('three')
        r.git('switch -q main')
        if linked:
            r.git('worktree add -q -b start ../other main')
        return r, r.base/'other' if linked else r.root

    args = [FORI, 'switch' if linked else 'checkout', 'topic']
    control, root = prepare('control')
    p, sites = io_errors.run(trace, control.base, root, args, control.env, b'', None, 'checkout-topic')
    check(not p.returncode, p.stderr)
    common = [s for s in sites if s[0] == 'close' and
              s[2].removesuffix(' (deleted)').endswith('.git/reftable/tables.list.lock')]
    # The linked checkout also holds the common stack across private HEAD publication.
    check(len(common) >= 2, sites)
    for site in (common[0], common[-1]):
        r, root = prepare(str(site[1]))
        index = r.dot/'worktrees/other/index' if linked else r.dot/'index'
        before = index.read_bytes()
        p, _ = io_errors.run(trace, r.base, root, args, r.env, b'', (*site, errno.EIO), 'checkout-topic')
        check(p.returncode == 128 and b'cannot close' in p.stderr, (site, p.stderr))
        late = site != common[0]
        warning = b'warning: HEAD was updated to refs/heads/topic; do not retry'
        check((warning in p.stderr) == late, (site, p.stderr))
        if not late:
            check(b'HEAD was updated' not in p.stderr, p.stderr)
        branch = b'topic' if late else (b'start' if linked else b'main')
        check(r.git('branch --show-current', cwd=root) == branch, site)
        check((index.read_bytes() != before) == late, site)
        check((root/'three').exists() == late, site)
        if not late:
            r.run(args[1:], cwd=root, exe=FORI).check_returncode()
        check((root/'three').read_bytes() == b'three\n', site)
        check(not r.git('status --porcelain', cwd=root), site)
        r.git('fsck --strict')


def detached_cleanup(base, trace):
    args = [FORI, 'switch', '--detach', 'HEAD~']
    control = Repo(base/'control', FORI, trace, True)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'switch')
    check(not p.returncode, p.stderr)
    site = next(s for s in reversed(sites) if s[0] == 'close' and s[2] == '.git/reftable/tables.list.lock')
    r = Repo(base/'fault', FORI, trace, True)
    p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'switch')
    warning = f'warning: HEAD was updated to {r.a}; do not retry'.encode()
    check(p.returncode == 128 and warning in p.stderr and b'cannot close' in p.stderr, p.stderr)
    check(r.oid() == r.a and r.oid('main') == r.b and not r.git('branch --show-current'), site)
    r.git('fsck --strict')


def restore_monitor_peer(base):
    r = Repo(base, FORI, {}, False)
    index = r.dot/'index'
    (r.root/'two').write_bytes(b'peer\n')
    r.git('add two')
    peer = index.read_bytes()
    (r.dot/'peer-index').write_bytes(peer)
    r.git('reset -q HEAD -- two')
    (r.root/'one').write_bytes(b'staged\n')
    r.git('add one')
    hook = r.dot/'monitor'
    hook.write_bytes(b"#!/bin/sh\nmv .git/peer-index .git/index || exit 1\nprintf 'after\\000/\\000'\n")
    hook.chmod(0o755)
    p = r.run('-c core.fsmonitor=.git/monitor restore --staged one', exe=FORI)
    check(p.returncode == 128 and b'index changed during restore preflight' in p.stderr, p.stderr)
    check(not (r.dot/'index.lock').exists() and index.read_bytes() == peer, 'lost peer index')
    check(r.git('show :two') == b'peer' and (r.root/'one').read_bytes() == b'staged\n', 'lost edits')
    r.git('fsck --strict')


def racy_publication(base):
    for command in ('switch -q topic', 'restore -SW --source=topic three', 'checkout-index -u three'):
        for failure in ('encoding', 'clean', 'peer'):
            r = Repo(base/command.split()[0]/failure, FORI, {}, False)
            r.git('switch -qc topic')
            if failure == 'encoding' and command.startswith('switch'):
                r.git('rm -q one')
            r.commit('three')
            r.git('switch -q main')
            if command.startswith('checkout-index'):
                r.git('restore --staged --source=topic three')
            # Force the retained file through the final racy-index check on both platforms.
            index = r.dot/'index'
            os.utime(index, (1600000000,) * 2)
            before = index.read_bytes()
            attrs = r.dot/'info/attributes'
            dest = r.root/'three'
            if failure == 'encoding':
                attrs.write_text('two working-tree-encoding=INVALID-TEST\n')
            else:
                attrs.write_text('two filter=fail\n')
                r.git('config filter.fail.required true')
                edit = 'printf peer >three; ' if failure == 'peer' else ''
                r.git(['config', 'filter.fail.clean', 'test -f three && echo hit >receipt; ' + edit + 'exit 1'])
            p = r.run(command, exe=FORI)
            check(p.returncode and index.read_bytes() == before and r.oid() == r.b, (command, p.stderr))
            if failure == 'encoding':
                check(b'INVALID-TEST' in p.stderr and (r.root/'one').read_bytes() == b'one\n', p.stderr)
            else:
                check((r.root/'receipt').read_bytes() == b'hit\n', 'filter did not run after checkout')
            if failure == 'peer':
                check(dest.read_bytes() == b'peer' and b"checkout left 'three'" in p.stderr, p.stderr)
            else:
                check(not dest.exists(), (command, failure, p.stderr))
                attrs.unlink()
                r.run(command, exe=FORI).check_returncode()
                check(dest.read_bytes() == b'three\n', command)
            r.git('fsck --strict')


def reset_inputs(base, trace, kind):
    table = kind in ('delete', 'links', 'sparse')
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    cmd = 'reset --hard HEAD^' if kind == 'delete' else 'reset --hard HEAD'
    if kind == 'filtered-missing':
        (seed.dot/'info/attributes').write_bytes(b'one filter=view\ntwo filter=view\n')
        seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])
    if kind in ('blocker', 'sparse'):
        for name in ('nested/deep', 'outside'):
            d = seed.root/name
            d.mkdir(parents=True)
            (d/'file').write_bytes(b'tracked\n')
        seed.git('add nested outside')
        seed.git('commit -qm nested')
        if kind == 'sparse':
            seed.git('sparse-checkout set --sparse-index nested')
            check(b'outside/' in seed.git('ls-files --sparse').splitlines(), kind)
    if kind == 'conflict':
        a, b = seed.oid(':one'), seed.oid(':two')
        seed.git('update-index --force-remove one')
        seed.git('update-index --index-info', f'100644 {a} 2\tone\n100644 {b} 3\tone\n'.encode())

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        one, two = r.root/'one', r.root/'two'
        two.write_bytes(b'private two\n')
        paths = [two]
        if kind in ('missing', 'filtered-missing'):
            one.unlink()
        elif kind == 'links':
            one.unlink()
            os.link(two, one)
            paths.append(one)
        elif kind == 'blocker':
            (r.root/'nested/deep/file').unlink()
            (r.root/'nested/deep').rmdir()
            (r.root/'nested').rmdir()
            (r.root/'nested').symlink_to('outside')
            paths.append(r.root/'nested')
        elif kind == 'sparse':
            one.unlink()
            (one/'empty').mkdir(parents=True)
            (one/'sub').mkdir()
            os.link(two, one/'sub/local')
            (one/'link').symlink_to('../two')
            paths.extend((one/'sub/local', one/'link'))
        elif kind == 'fifo':
            one.unlink()
            one.mkdir()
            os.mkfifo(one/'pipe')
            paths.append(one/'pipe')
        elif kind == 'conflict':
            one.write_bytes(b'uncommitted resolution\n')
            paths.append(one)
        return r, paths

    def verify(r):
        filtered = kind == 'filtered-missing'
        check((r.root/'one').read_bytes() == (b'ONE\n' if filtered else b'one\n'), kind)
        two = r.root/'two'
        check(not two.exists() if kind == 'delete' else two.read_bytes() == (b'TWO\n' if filtered else b'two\n'), kind)
        if kind == 'blocker':
            check((r.root/'nested/deep/file').read_bytes() == b'tracked\n', kind)
            check((r.root/'outside/file').read_bytes() == b'tracked\n' and not (r.root/'outside/deep').exists(), kind)
        if kind == 'sparse':
            check(b'outside/' in r.git('ls-files --sparse').splitlines(), kind)
        check(not list(r.dot.glob('.fori-stage-*')), kind)
        writers.check_locks(r)
        r.git('fsck --strict')

    transition_faults(trace, cmd, kind, prepare, verify)


def transition_faults(trace, cmd, kind, prepare, verify, output=None):
    def contents(path):
        if stat.S_ISFIFO(path.lstat().st_mode):
            return None
        return os.readlink(path) if path.is_symlink() else path.read_bytes()

    reset = cmd.startswith('reset ')
    writer = 'reset-hard' if reset else 'switch'
    args = argv(FORI, cmd)
    control, inputs = prepare('control')
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, writer)
    check(p.returncode == 0, (kind, p.stderr))
    verify(control)
    moves = [s for s in sites if s[0] == 'rename' and s[2].isdigit()]
    check(len(moves) == len(inputs), (kind, sites))
    targets = [moves[-1], next(s for s in sites if s[0] == 'rename' and s[2] == '.git/index')]
    if not reset:
        targets.append(next(s for s in sites if s[0] == 'close' and s[2] == '.git/index.lock'))
    if kind != 'delete-all' and (not reset or kind != 'delete'):
        first = output or ('two' if reset else 'one')
        targets.append(next(s for s in sites if s[0] == 'write' and s[2] == first))
    for i, site in enumerate(targets):
        r, paths = prepare(str(i))
        before = (r.dot/'index').read_bytes()
        head = r.oid()
        logs = r.git('reflog --format=%H:%gs HEAD')
        if kind in ('create', 'replace', 'remote', 'remote-explicit'):
            branches = r.git('for-each-ref --format=%(refname):%(objectname) refs/heads')
            config = (r.dot/'config').read_bytes()
        original = [(f.lstat(), contents(f)) for f in paths]
        full = site[0] == 'write'
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'',
                             (*site, errno.ENOSPC if full else errno.EIO), writer, full=full)
        check(p.returncode == 128 and r.oid() == head and (r.dot/'index').read_bytes() == before, (kind, site, p.stderr))
        check(r.git('symbolic-ref --short HEAD') == b'main' and r.git('reflog --format=%H:%gs HEAD') == logs, site)
        if kind in ('create', 'replace', 'remote', 'remote-explicit'):
            check(r.git('for-each-ref --format=%(refname):%(objectname) refs/heads') == branches, site)
            check((r.dot/'config').read_bytes() == config, site)
        for path, (st, data) in zip(paths, original):
            check(os.path.samestat(st, path.lstat()) and st.st_nlink == path.lstat().st_nlink, (kind, site))
            check(contents(path) == data, (kind, site))
        if kind in ('tree', 'ignored') or (kind == 'sparse' and reset):
            root = r.root/('incoming' if kind == 'ignored' else 'one')
            check((root/'empty').is_dir(), site)
        if cmd.startswith('read-tree -mu '):
            check(not (r.root/'z').exists(), site)
        if kind in ('missing', 'filtered-missing') and site[2] == '.git/index':
            # Keep a completed restore if no original input existed to put back.
            if kind == 'filtered-missing':
                check((r.root/'one').read_bytes() == b'ONE\n' and (r.dot/'calls').read_bytes() == b'one\ntwo\n', site)
            else:
                check((r.root/'one').read_bytes() == b'one\n', site)
        check(not list(r.dot.glob('.fori-stage-*')), (kind, site))
        writers.check_locks(r)
        r.git('fsck --strict')
        if cmd.startswith('read-tree -mu '):
            # Restoring the same inode can advance ctime. Both clients reject
            # stale stat data; refresh only after proving the original raw index.
            r.git('update-index --refresh')
        r.run(cmd, exe=FORI).check_returncode()
        check(r.oid() == control.oid() and r.git('ls-files -st') == control.git('ls-files -st'), (kind, site))
        verify(r)


def folded_transition(base, trace, reverse):
    seed = Repo(base/'seed', FORI, trace, reverse, algorithm='sha256' if reverse else 'sha1')
    direction = 'sha256-reftable file-to-directory' if reverse else 'sha1-files directory-to-file'
    if not (seed.root/'One').exists():
        print('folded transition', direction, 'SKIP distinct names', flush=True)
        return
    check((seed.root/'One').samefile(seed.root/'one'), direction)
    if not reverse:
        seed.git('branch -m target')
    seed.git('switch -qc target' if reverse else 'switch -qc main')
    seed.git('rm one')
    child = seed.root/'One/sub/one'
    child.parent.mkdir(parents=True)
    child.write_bytes(b'child\n')
    seed.git('add .')
    seed.git('commit -qm directory')
    if reverse:
        seed.git('switch -q main')
    original, output = ('one', 'One/sub/one') if reverse else ('One/sub/one', 'one')

    def prepare(key):
        r = Repo(base/key, FORI, trace, reverse, seed=seed)
        return r, [r.root/original]

    def verify(r):
        check(r.git('symbolic-ref --short HEAD') == b'target', output)
        check((r.root/output).read_bytes() == (b'child\n' if reverse else b'one\n'), output)
        check(not list(r.dot.glob('.fori-stage-*')), output)
        writers.check_locks(r)
        r.git('fsck --strict')

    transition_faults(trace, 'switch target' if reverse else 'checkout target', 'folded', prepare, verify, output)
    print('folded transition', direction, 'PASS recovery and retry', flush=True)


def ambiguous_start(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('branch topic HEAD~')
    r.git('tag topic HEAD')
    r.git('branch existing HEAD~')
    path = r.root/'two'
    path.write_bytes(b'unsaved changes\n')
    old = path.stat()

    def state():
        return (r.oid(), r.git('symbolic-ref HEAD'), r.git('show-ref'), r.git('reflog --format=%H:%gs HEAD'),
                (r.dot/'index').read_bytes(), (r.dot/'config').read_bytes())

    for warn in ('true', 'false'):
        r.git(f'config core.warnAmbiguousRefs {warn}')
        before = state()
        for cmd in ('checkout -fbnew topic', 'switch -fcnew topic',
                    'checkout -fBexisting topic', 'switch -fCexisting topic'):
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and b"ambiguous object name: 'topic'" in p.stderr, (cmd, p.stderr))
            check(state() == before and os.path.samestat(old, path.stat()), cmd)
            check(path.read_bytes() == b'unsaved changes\n' and not list(r.dot.glob('.fori-stage-*')), cmd)
            writers.check_locks(r)
    r.git('fsck --strict')


def discard_deleted(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    seed.git('switch -qc target')
    seed.git('rm two')
    (seed.root/'one').write_bytes(b'incoming\n')
    seed.git('commit -qam target')
    seed.git('switch -q main')
    seed.git('rm two')

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        one, two = r.root/'one', r.root/'two'
        one.write_bytes(b'unsaved\n')
        two.write_bytes(b'untracked\n')
        os.link(two, r.root/'alias')
        return r, [one]

    def verify(r):
        check(r.oid() == seed.oid('target') and r.git('symbolic-ref HEAD') == b'refs/heads/target', 'wrong target')
        check((r.root/'one').read_bytes() == b'incoming\n' and r.git('show :one') == b'incoming', 'tracked edit')
        two = r.root/'two'
        check(two.samefile(r.root/'alias') and two.read_bytes() == b'untracked\n', 'lost untracked file')
        check(not r.git('ls-files -- two alias'), 'untracked file staged')
        writers.check_locks(r)
        r.git('fsck --strict')

    transition_faults(trace, 'switch --discard-changes --no-overwrite-ignore target', 'discard-deleted', prepare, verify)
    print('discard staged deletion', table, 'PASS recovery and retry')


def creation_guards(base, trace, table):
    r = Repo(base, FORI, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('branch existing HEAD~')
    path = r.root/'two'
    path.write_bytes(b'unsaved changes\n')
    original = path.stat()

    def state():
        return ((r.dot/'index').read_bytes(), (r.dot/'config').read_bytes(), r.git('symbolic-ref HEAD'),
                r.git('show-ref'), r.git('reflog --format=%H:%gs HEAD'), r.git('reflog --format=%H:%gs existing'))

    before = state()
    for flag in ('--f', '--forc', '--no-f', '--d', '--no-d', '--c', '--no-c', '--o', '--no-o'):
        cmd = f'switch -f -Cexisting {flag} HEAD'
        p = r.run(cmd, exe=FORI)
        check(p.returncode == 129 and b'ambiguous option' in p.stderr, (cmd, p))
        check(state() == before and os.path.samestat(original, path.stat()), cmd)
        check(path.read_bytes() == b'unsaved changes\n', cmd)
        writers.check_locks(r)
    r.git('fsck --strict')
    print('ambiguous creation guards', table, 'PASS')


def discard_output_peers(base, trace, table):
    commands = {'reset': 'reset --hard target', 'switch': 'switch -f target',
                'checkout': 'checkout -f target', 'discard': 'switch --discard-changes target',
                'read': 'read-tree --reset -u target'}
    for sparse in (False, True):
        seed = Repo(base/str(sparse)/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
        if sparse:
            (seed.root/'out').mkdir()
            (seed.root/'out/file').write_bytes(b'outside\n')
            seed.git('add out')
            seed.git('commit -qm outside')
            seed.git('sparse-checkout set --sparse-index in')
        seed.git('switch -qc target')
        for name in ('one', 'two'):
            (seed.root/name).write_bytes(b'new ' + name.encode() + b'\n')
        seed.git('commit -qam target')
        target = seed.oid()
        seed.git('switch -q main')
        (seed.root/'extra').write_bytes(b'staged\n')
        seed.git('add extra')
        if sparse:
            seed.git('commit -qm extra')
            check(b'out/' in seed.git('ls-files --sparse').splitlines(), 'expected collapsed input')
        seed.git('fsck --strict')
        names = ('one', 'two', 'extra')
        for name in names:
            (seed.root/name).write_bytes(b'pending ' + name.encode() + b'\n')
        (seed.dot/'info/attributes').write_bytes(b'one filter=view\ntwo filter=view\n')
        seed.git(['config', 'filter.view.smudge', 'echo %f >>.git/calls; tr a-z A-Z'])
        seed.git('update-ref ORIG_HEAD HEAD')
        for hook in ('post-index-change', 'post-checkout'):
            path = seed.dot/'hooks'/hook
            path.write_text(f'#!/bin/sh\necho {hook} >>.git/hit-hook\n')
            path.chmod(0o755)
        before = (seed.dot/'index').read_bytes()

        def history(r):
            return (r.oid(), r.oid('ORIG_HEAD'), r.git('symbolic-ref HEAD'),
                    r.git('reflog --format=%H:%gs HEAD'), r.git('for-each-ref --format=%(refname):%(objectname)'))

        prior = history(seed)

        def prepare(key):
            r = Repo(base/str(sparse)/key, FORI, trace, table, seed=seed)
            return r, {name: (r.root/name).stat() for name in names}

        def unchanged(r, old, disputed=None, attempted=False):
            check((r.dot/'index').read_bytes() == before and history(r) == prior, r.root)
            # Index publication notifies after a commit attempt, even on rename failure.
            hook = r.dot/'hit-hook'
            check(hook.read_bytes() == b'post-index-change\n' if attempted else not hook.exists(), r.root)
            check((r.dot/'calls').read_bytes() == b'one\ntwo\n', r.root)
            for name in names:
                if name != disputed:
                    path = r.root/name
                    check(os.path.samestat(old[name], path.stat()), path)
                    check(path.read_bytes() == (seed.root/name).read_bytes(), path)
            writers.check_locks(r)
            r.git('fsck --strict')

        def installed(r, kind):
            check(r.oid() == (prior[0] if kind == 'read' else target), kind)
            check(r.git('symbolic-ref --short HEAD') == (b'main' if kind in ('read', 'reset') else b'target'), kind)
            check((r.root/'one').read_bytes() == b'NEW ONE\n' and (r.root/'two').read_bytes() == b'NEW TWO\n', kind)
            check(not (r.root/'extra').exists() and not list(r.dot.glob('.fori-stage-*')), kind)
            check((r.dot/'calls').read_bytes() == b'one\ntwo\n', kind)
            if sparse:
                check(b'out/' in r.git('ls-files --sparse').splitlines(), kind)
            writers.check_locks(r)
            r.git('fsck --strict')

        for kind, cmd in commands.items():
            if sparse and kind not in ('reset', 'switch'):
                continue
            for case in ('edit', 'held', 'recreate', 'link', 'control'):
                r, old = prepare(f'{kind}-{case}')
                one, two, extra = (r.root/name for name in names)
                peer = r.root/'peer'
                with one.open('r+b', buffering=0) as editor:
                    def edit():
                        check(one.read_bytes() == b'NEW ONE\n' and not two.exists() and not extra.exists(), cmd)
                        if case == 'held':
                            editor.write(b'edited through descriptor\n')
                        elif case == 'recreate':
                            extra.write_bytes(b'peer creation\n')
                        elif case == 'edit':
                            one.write_bytes(b'peer edit\n')
                        elif case == 'link':
                            os.link(one, peer)
                        else:
                            peer.write_bytes(b'unrelated\n')

                    ok = case == 'control'
                    status = r.overlap(cmd, 'create two', 'rev-parse HEAD', pause_candidate=True, held=['index.lock'],
                                       receipt=edit, success=(ok, True))
                check(status == (0 if ok else 128, 0) and not r.errors, (cmd, case, status, r.errors, r.gated_stderr))
                if ok:
                    installed(r, kind)
                    check(peer.read_bytes() == b'unrelated\n', cmd)
                else:
                    message = b'verify saved checkout input' if case == 'held' else b'changed before checkout publication'
                    check(message in r.gated_stderr and b'Switched to' not in r.gated_stderr, r.gated_stderr)
                    disputed = 'extra' if case == 'recreate' else 'one'
                    unchanged(r, old, disputed)
                    saved, = r.dot.glob('.fori-stage-*/*')
                    check(os.fsencode(saved) in r.gated_stderr and os.path.samestat(old[disputed], saved.stat()), cmd)
                    expected = b'edited through descriptor\n' if case == 'held' else (seed.root/disputed).read_bytes()
                    check(saved.read_bytes() == expected, cmd)
                    if case == 'recreate':
                        check(extra.read_bytes() == b'peer creation\n', cmd)
                    elif case == 'edit':
                        check(one.read_bytes() == b'peer edit\n', cmd)
                    elif case == 'link':
                        check(peer.samefile(one) and one.read_bytes() == b'NEW ONE\n', cmd)
                print('discard output peer', table, sparse, kind, case, 'PASS')

            if kind not in ('reset', 'switch', 'read'):
                continue
            writer = 'reset-hard' if kind == 'reset' else 'switch'
            control, _ = prepare(kind + '-reference')
            args = argv(FORI, cmd)
            p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, writer)
            check(not p.returncode, p)
            installed(control, kind)
            for op, leaf in (('write', '.git/index.lock'), ('rename', '.git/index')):
                site = next(s for s in sites if s[0] == op and s[2] == leaf)
                r, old = prepare(f'{kind}-{op}')
                full = op == 'write'
                failure = (*site, errno.ENOSPC if full else errno.EIO)
                p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', failure, writer, full=full)
                check(p.returncode == 128 and not list(r.dot.glob('.fori-stage-*')), (site, p))
                unchanged(r, old, attempted=op == 'rename')
                (r.dot/'calls').unlink()
                r.run(cmd, exe=FORI).check_returncode()
                installed(r, kind)
                print('discard output retry', table, sparse, kind, op, 'PASS')


def forced_transition(base, trace, cmd, kind):
    table = kind in ('tree', 'ignored', 'delete', 'replace', 'remote-explicit', 'detach-switch', 'prior-switch')
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    if kind == 'replace':
        seed.git('branch next')
    seed.git('switch -qc target')
    (seed.root/'one').write_bytes(b'new one\n')
    if kind == 'delete':
        seed.git('rm two')
    else:
        (seed.root/'two').write_bytes(b'new two\n')
    if kind in ('parent', 'sparse'):
        for name in ('sub/deep', 'excluded'):
            directory = seed.root/name
            directory.mkdir(parents=True)
            (directory/'file').write_bytes(b'target\n')
    if kind in ('ignored', 'plain'):
        (seed.root/'incoming').write_bytes(b'target\n')
    seed.git('add .')
    seed.git('commit -qm target')
    seed.git('switch -q main')
    if kind in ('prior-switch', 'prior-checkout'):
        seed.git('branch wrong')
        tip = seed.oid()
        seed.git(['reflog', 'write', 'HEAD', tip, tip, 'checkout: moving from wrong'])
    detached = kind in ('detach-switch', 'detach-checkout')
    if detached:
        seed.git('tag target main')
    remote = kind in ('remote', 'remote-explicit')
    if remote:
        seed.git('remote add origin nowhere')
        seed.git('update-ref refs/remotes/origin/next target')
        seed.git('config --add remote.origin.fetch +refs/heads/*:refs/remotes/origin/*')
        if kind == 'remote-explicit':
            (seed.root/'next').write_bytes(b'local collision\n')
    if kind == 'sparse':
        seed.git('sparse-checkout set --sparse-index sub')
    if kind == 'conflict':
        a, b = seed.oid(':one'), seed.oid(':two')
        seed.git('update-index --force-remove one')
        seed.git('update-index --index-info', f'100644 {a} 2\tone\n100644 {b} 3\tone\n'.encode())
    if kind in ('ignored', 'plain'):
        (seed.dot/'info/exclude').write_bytes(b'incoming\n')

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        one, two = r.root/'one', r.root/'two'
        if kind == 'plain':
            incoming = r.root/'incoming'
            incoming.write_bytes(b'unsaved ignored file\n')
            return r, [incoming, one, two]
        two.write_bytes(b'not in any blob\n')
        paths = [two]
        if kind == 'delete':
            r.git('add two')
            two.write_bytes(b'private again\n')
        if kind == 'parent':
            (r.root/'sub').symlink_to('elsewhere')
            paths.append(r.root/'sub')
        if kind in ('ignored', 'tree'):
            root = one if kind == 'tree' else r.root/'incoming'
            if root == one:
                one.unlink()
            (root/'empty').mkdir(parents=True)
            (root/'sub').mkdir()
            os.link(two, root/'sub/alias')
            (root/'link').symlink_to('../two')
            paths.extend((root/'sub/alias', root/'link'))
        if kind != 'tree':
            one.write_bytes(b'local resolution\n')
            paths.append(one)
        return r, paths

    def verify(r):
        start = 'main' if cmd.startswith('read-tree') else 'target'
        branch = 'next' if remote or kind in ('create', 'replace') else start
        if detached:
            check(r.run('symbolic-ref -q HEAD').returncode == 1 and r.oid() == seed.oid('refs/heads/target'), cmd)
            check(r.oid('refs/tags/target') == seed.oid('main'), cmd)
        else:
            check(r.git('symbolic-ref --short HEAD').decode() == branch and r.oid() == seed.oid(start), cmd)
        if branch == 'next':
            check(r.oid('main') == seed.oid('main') and r.oid('target') == seed.oid('target'), cmd)
        if remote:
            check(r.git('config branch.next.remote') == b'origin', cmd)
            check(r.git('config branch.next.merge') == b'refs/heads/next', cmd)
            if kind == 'remote-explicit':
                check((r.root/'next').read_bytes() == b'local collision\n', cmd)
        check((r.root/'one').read_bytes() == b'new one\n', cmd)
        two = r.root/'two'
        check(not two.exists() if kind == 'delete' else two.read_bytes() == b'new two\n', cmd)
        if kind == 'sparse':
            check(b'excluded/' in r.git('ls-files --sparse').splitlines(), cmd)
        if kind in ('sparse', 'parent'):
            check((r.root/'sub/deep/file').read_bytes() == b'target\n', cmd)
        if kind in ('ignored', 'plain'):
            check((r.root/'incoming').read_bytes() == b'target\n', cmd)
        check(not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
        r.git('fsck --strict')

    transition_faults(trace, cmd, kind, prepare, verify)


def read_tree_inputs(base, trace, kind):
    table = kind in ('two', 'delete-all', 'sparse-three')
    seed = Repo(base/'seed', FORI, trace, table, algorithm='sha256' if table else 'sha1')
    seed.git('switch -qc target')
    if kind == 'delete-all':
        seed.git('rm one two')
    else:
        for name in ('one', 'two', 'z'):
            (seed.root/name).write_bytes(b'incoming\n')
    if kind == 'conflict':
        (seed.root/'conflict').write_bytes(b'theirs\n')
    if kind.startswith('sparse'):
        (seed.root/'out').mkdir()
        (seed.root/'out/file').write_bytes(b'excluded\n')
    seed.git('add .')
    seed.git('commit -qm target')
    seed.git('switch -q main')
    if kind == 'conflict':
        seed.commit('conflict')
    if kind.startswith('sparse'):
        seed.git('sparse-checkout set --no-sparse-index in')
    trees = {'one': 'target', 'two': 'HEAD target', 'sparse-two': 'HEAD target',
             'conflict': 'HEAD^ HEAD target', 'delete-all': '--aggressive HEAD HEAD target'}
    cmd = 'read-tree -mu ' + trees.get(kind, 'HEAD HEAD target')

    def prepare(key):
        r = Repo(base/key, FORI, trace, table, seed=seed)
        paths = [r.root/'one', r.root/'two']
        if kind == 'linked':
            os.link(paths[0], r.root/'outside')
        # The fixture copy changes inode and ctime. Exercise verified clean inputs.
        for path in paths:
            os.utime(path, (1577880000,) * 2)
        r.git('update-index --refresh')
        return r, paths

    def verify(r):
        check(r.oid() == seed.oid() and r.git('symbolic-ref --short HEAD') == b'main', kind)
        for name in ('one', 'two', 'z'):
            f = r.root/name
            check(not f.exists() if kind == 'delete-all' else f.read_bytes() == b'incoming\n', (cmd, name))
        if kind == 'conflict':
            check((r.root/'conflict').read_bytes() == b'conflict\n' and r.git('ls-files -u conflict'), cmd)
        if kind == 'linked':
            outside = r.root/'outside'
            check(outside.read_bytes() == b'one\n' and outside.stat().st_nlink == 1, cmd)
        if kind.startswith('sparse'):
            check(not (r.root/'out').exists() and r.git('ls-files -t out') == b'S out/file', cmd)
        check(not list(r.dot.glob('.fori-stage-*')), cmd)
        writers.check_locks(r)
        r.git('fsck --strict')

    transition_faults(trace, cmd, kind, prepare, verify)


def reset_cleanup(base, trace):
    seed = Repo(base/'seed', FORI, trace, True)
    seed.git('switch -qc topic')
    new = seed.commit('three')
    seed.git('switch -q main')
    old = seed.oid()
    (seed.root/'two').write_bytes(b'local edit\n')
    warning = f'warning: HEAD was updated to {new} (previously {old}); do not retry'.encode()
    for mode in ('--keep', '--merge'):
        args = [FORI, 'reset', mode, 'topic']
        control = Repo(base/mode/'control', FORI, trace, True, seed=seed)
        p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'reset')
        check(not p.returncode and control.oid() == new, p.stderr)
        closes = [s for s in sites if s[0] == 'close' and s[2] == '.git/reftable/tables.list.lock']
        # The final two locks clear AUTO_MERGE after HEAD publication.
        check(len(closes) >= 3, sites)
        for site in (closes[0], *closes[-2:]):
            r = Repo(base/mode/str(site[1]), FORI, trace, True, seed=seed)
            p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'reset')
            published = site != closes[0]
            check(p.returncode == 128 and b'cannot close' in p.stderr, (site, p.stderr))
            check((warning in p.stderr) == published, (site, p.stderr))
            check(r.oid() == (new if published else old), site)
            check(not published or r.oid('ORIG_HEAD') == old, site)
            check((r.root/'two').read_bytes() == b'local edit\n', site)
            r.git('fsck --strict')


def interrupted_output(base, trace):
    seed = Repo(base/'seed', FORI, trace, False)
    seed.git('checkout -qb topic')
    names = ('first', 'middle', 'third')
    for name in names:
        (seed.root/name).write_text(name)
    seed.git('add .')
    seed.git('commit -qm additions')
    seed.git('checkout -q main')
    args = [FORI, 'switch', 'topic']
    control = Repo(base/'control', FORI, trace, False, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'switch')
    check(not p.returncode, p.stderr)
    for op in ('write', 'close', 'full'):
        full = op == 'full'
        site = next(s for s in sites if s[0] == ('write' if full else op) and s[2] == 'middle')
        r = Repo(base/op, FORI, trace, False, seed=seed)
        before = (r.dot/'index').read_bytes()
        fault = (*site, errno.ENOSPC if full else errno.EIO)
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', fault, 'switch', full=full)
        check(p.returncode and (r.dot/'index').read_bytes() == before and r.oid() == r.b, (site, p.stderr))
        check(not any((r.root/name).exists() for name in names), (site, 'left an addition'))
        r.run('switch topic', exe=FORI).check_returncode()
        check(all((r.root/name).read_text() == name for name in names), site)
        r.git('fsck --strict')


def exercise(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.git('checkout -qb topic')
    seed.commit('added')
    seed.git('checkout -q main')
    args = [FORI, 'switch', 'topic']
    control = Repo(base/'control', FORI, trace, table, seed=seed)
    p, sites = io_errors.run(trace, control.base, control.root, args, control.env, b'', None, 'switch')
    check(not p.returncode, p.stderr)
    for op in ('write', 'close', 'rename'):
        target = '.git/index' if op == 'rename' else '.git/index.lock'
        site = next(s for s in sites if s[0] == op and s[2] == target)
        r = Repo(base/op, FORI, trace, table, seed=seed)
        before = (r.dot/'index').read_bytes()
        p, _ = io_errors.run(trace, r.base, r.root, args, r.env, b'', (*site, errno.EIO), 'switch')
        check(p.returncode and (r.dot/'index').read_bytes() == before, (site, p.stderr))
        check(not (r.root/'added').exists() and r.oid() == r.b, (site, 'left a blocker'))
        r.run('switch topic', exe=FORI).check_returncode()
        check((r.root/'added').read_bytes() == b'added\n' and not r.git('status --porcelain'), site)
        r.git('fsck --strict')


def octopus_obstructions(base, trace):
    for tracked in (False, True):
        r = Repo(base/str(tracked), FORI, trace, False)
        shared = r.root/'kept/leaf'
        shared.parent.mkdir()
        shared.write_bytes(b'shared\n')
        blocked = r.root/'blocked'
        if tracked:
            blocked.write_bytes(b'base\n')
        r.git('add .')
        r.git('commit -qm base')
        r.git('branch base')
        for branch, path in [('topic', 'topic'), ('other', 'blocked')]:
            r.git(f'switch -qc {branch} base')
            (r.root/path).write_bytes(b'incoming\n')
            r.git(f'add {path}')
            r.git(f'commit -qm {branch}')
        r.git('switch -q main')
        tip = r.commit('ours')
        index = r.git('ls-files --stage')
        blocked.write_bytes(b'private edit\n')
        p = r.run('merge --no-edit topic other', exe=FORI)
        check(p.returncode != 0 and r.oid() == tip and r.git('ls-files --stage') == index, p)
        check((b'not uptodate' if tracked else b'untracked') in p.stderr and b'blocked' in p.stderr, p)
        check(blocked.read_bytes() == b'private edit\n' and not (r.root/'topic').exists(), p)
    print('Octopus refused edited and untracked obstructions')


def read_tree_reset_obstructions(base, trace):
    r = Repo(base, FORI, trace, False)
    r.git('switch -qc target')
    one, two = r.root/'one', r.root/'two'
    one.write_bytes(b'incoming one\n')
    two.write_bytes(b'incoming two\n')
    r.git('commit -qam target')
    r.git('switch -q main')
    r.git('rm --cached two')
    one.write_bytes(b'edited tracked file\n')
    two.write_bytes(b'private untracked file\n')
    command = 'read-tree --reset -u target'
    if FORI != GIT:
        index = (r.dot/'index').read_bytes()
        with two.open('r+b', buffering=0) as editor:
            original = os.fstat(editor.fileno())

            def edit():
                check(not two.exists(), 'untracked input was not saved')
                editor.seek(0, os.SEEK_END)
                editor.write(b'late edit\n')

            status = r.overlap(command, 'create two', 'rev-parse HEAD', pause_candidate=True,
                               held=['index.lock'], receipt=edit, success=(False, True))
        check(status == (128, 0) and not r.errors and (r.dot/'index').read_bytes() == index,
              (status, r.errors, r.gated_stderr))
        check(one.read_bytes() == b'edited tracked file\n', 'lost tracked edit')
        saved, = r.dot.glob('.fori-stage-*/*')
        check(os.path.samestat(original, saved.stat()) and os.fsencode(saved) in r.gated_stderr,
              'lost or unreported recovery file')
        check(saved.read_bytes() == b'private untracked file\nlate edit\n', 'lost untracked edit')
        saved.replace(two)
    r.run(command, exe=FORI).check_returncode()
    check(one.read_bytes() == b'incoming one\n' and two.read_bytes() == b'incoming two\n', command)
    print('Read-tree reset kept disputed inputs and replaced them on retry')


def temporary_output_peers(base, trace):
    for option in ('--temp', '--stage=all'):
        r = Repo(base/option[2:], FORI, trace, False)
        if option == '--stage=all':
            oid = r.git('rev-parse :one')
            r.git('update-index --force-remove one')
            rows = b''.join(b'100644 ' + oid + b' ' + bytes([n]) + b'\tone\n' for n in b'123')
            r.git('update-index --index-info', rows)
        before = (r.dot/'index').read_bytes()
        pattern = 'merge_file_*' if FORI == GIT else '.merge_file_*'
        receipt = []

        def edit():
            draft, = r.root.glob(pattern)
            draft.write_bytes(b'peer edit\n')
            receipt.append((draft, draft.stat()))

        # The exclusive temporary name is not a lease on its contents.
        if FORI == GIT:
            r.run(f'checkout-index {option} one', exe=GIT).check_returncode()
            continue
        status = r.overlap(f'checkout-index {option} one', 'after-create ' + pattern,
                           'rev-parse HEAD', pause_candidate=True, receipt=edit,
                           success=(False, True), expected_stdout=b'')
        check(status == (128, 0) and not r.errors and b'new draft changed' in r.gated_stderr,
              (option, status, r.errors, r.gated_stderr))
        draft, original = receipt[0]
        check(os.path.samestat(original, draft.stat()) and draft.read_bytes() == b'peer edit\n', option)
        check((r.dot/'index').read_bytes() == before and (r.root/'one').read_bytes() == b'one\n', option)
        print('Checkout-index temporary output kept peer edit', option, 'PASS')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = build_trace(root, io_errors=True)
        require_dynamic(FORI, trace, root)
        directory_blocker(root/'blocker')
        for table in (False, True):
            optional_list_preflight(root/f'optional-list-{table}', trace, table)
        path_list_preflight(root/'path-list-preflight', trace)
        for table in (False, True):
            source_list_preflight(root/f'source-list-{table}', trace, table)
            conflict_list_preflight(root/f'conflict-list-{table}', trace, table)
            discard_deleted(root/f'discard-deleted-{table}', trace, table)
        for table in (False, True):
            restore_selection_preflight(root/f'restore-selection-{table}', trace, table)
            patch_mode_retry(root/f'mode-retry-{table}', trace, table)
            patch_mode_preflight(root/f'mode-{table}', trace, table)
            patch_indexed_rules(root/f'indexed-rules-{table}', trace, table)
            patch_plain_rules(root/f'plain-rules-{table}', trace, table)
            patch_inactive_filter(root/f'inactive-{table}', trace, table)
            patch_filter_refresh(root/f'filter-refresh-{table}', trace, table)
            patch_mode_rules(root/f'mode-rules-{table}', trace, table)
            patch_mode_smudge_peers(root/f'mode-smudge-{table}', trace, table)
            patch_mode_smudge_stats(root/f'mode-smudge-stats-{table}', trace, table)
            patch_mode_stats(root/f'mode-stats-{table}', trace, table)
            for delayed in (False, True):
                streamed_filter_inputs(root/f'streamed-{table}-{delayed}', trace, table, delayed)
            path_conversion_peers(root/f'conversion-peers-{table}', trace, table)
            displaced_rule_peers(root/f'displaced-rules-{table}', trace, table)
            held_checkout_inputs(root/f'held-inputs-{table}', trace, table)
            selection_peers(root/f'selection-peers-{table}', trace, table)
            filtered_index_inputs(root/f'filtered-index-{table}', trace, table)
            index_rule_peers(root/f'index-rules-{table}', trace, table)
            partial_checkout_inputs(root/f'partial-checkout-{table}', trace, table)
            discard_output_peers(root/f'discard-outputs-{table}', trace, table)
            path_output_peers(root/f'output-peers-{table}', trace, table)
            structural_resolution_inputs(root/f'structural-resolution-{table}', trace, table)
            resolution_preflight(root/f'resolution-{table}', trace, table)
            resolution_mode_preflight(root/f'resolution-mode-{table}', trace, table)
            patch_list_preflight(root/f'patch-list-{table}', trace, table)
            reset_patch_inputs(root/f'reset-patch-{table}', trace, table)
            reset_patch_inputs(root/f'reset-manual-{table}', trace, table, manual=True)
        intent_patch_guards(root/'intent-guards', trace)
        patch_fallback_inputs(root/'patch-fallback', trace)
        for reverse in (False, True):
            folded_transition(root/f'folded-{reverse}', trace, reverse)
        print('Interactive worktree-only fallback preserved staged entries and recovered local additions')
        for destination in ('work', 'both'):
            empty_patch_inputs(root/f'intent-patch-{destination}', trace, intent=destination)
        print('Interactive intent-to-add edits retained preflight guards and recovered mixed changes')
        empty_patch_inputs(root/'empty-patch', trace)
        print('Mixed empty patch changes recovered across worktree and index failures')
        for table in (False, True):
            patch_editor_inputs(root/f'patch-editor-{table}', trace, table)
            patch_policy_inputs(root/f'patch-policy-{table}', trace, table)
        patch_display_inputs(root/'patch-display', trace)
        patch_removal_rules(root/'patch-removal-rules', trace)
        patch_conversion_stats(root/'patch-conversion-stats', trace)
        patch_smudge_creation(root/'patch-smudge-creation', trace)
        patch_name_preflight(root/'patch-names-preflight', trace)
        binary_patch_inputs(root/'binary-patch', trace)
        print('Interactive checkout, restore and reset preserved binary inputs and applied forced text')
        overlay_preflight(root/'overlay-preflight', trace)
        for kind in ('work', 'linked', 'index', 'delete', 'patch', 'restore-list', 'checkout-list',
                     'restore-optional', 'checkout-optional',
                     'selection-both', 'force-path', 'force-tree', 'checkout-source-list', 'restore-source-list',
                     'cleared-source-list', 'missing-source-list',
                     'patch-selection', 'patch-side', 'patch-style', 'patch-resolution-work', 'patch-resolution-both',
                     'patch-resolution-mode', 'patch-resolution-binary',
                     'overlay-work', 'overlay-both', 'patch-unlock',
                     'patch-options', 'patch-list', 'patch-manual', 'patch-mode', 'patch-mode-both',
                     'patch-mode-pending', 'patch-mode-text', 'patch-mode-filter',
                     'patch-mode-binary', 'patch-mode-retry', 'patch-mode-wide', 'patch-mode-crlf',
                     'patch-mode-smudge', 'patch-mode-copy', 'patch-mode-inactive', 'patch-mode-empty',
                     'patch-binary', 'patch-binary-delete',
                     'patch-binary-both', 'patch-binary-fallback', 'patch-binary-wide',
                     'patch-names'):
            path_inputs(root/f'paths-{kind}', trace, kind)
        print('Path checkout restored local edits across retirement, write and publication failures')
        path_inputs(root/'paths-hard', trace, 'hard')
        for kind in ('delete', 'missing', 'links', 'blocker', 'sparse', 'conflict', 'fifo'):
            reset_inputs(root/f'hard-{kind}', trace, kind)
        reset_inputs(root/'hard-filtered-missing', trace, 'filtered-missing')
        print('Hard reset recovered local inputs before index publication and preserved disputed edits')
        for cmd, kind in (('switch -f target', 'parent'), ('checkout -f target', 'tree'),
                          ('switch --discard-changes target', 'ignored'), ('switch -f target', 'sparse'),
                          ('checkout -f target', 'conflict'), ('read-tree --reset -u target', 'delete'),
                          ('checkout -qfbnext target', 'create'), ('switch -fqCnext target', 'replace'),
                          ('checkout -f next', 'remote'), ('checkout -qf next --', 'remote-explicit'),
                          ('checkout -qdf target', 'detach-checkout'), ('switch -fd target', 'detach-switch'),
                          ('checkout -qf -', 'prior-checkout'), ('switch -f -', 'prior-switch'),
                          ('switch target', 'plain')):
            forced_transition(root/f'forced-{kind}', trace, cmd, kind)
        forced_transition(root/'cancel-orphan', trace, 'checkout -fbnext --or born --no-or target', 'create')
        forced_transition(root/'cancel-create', trace, 'switch -fcother --force-c next --no-cr target', 'replace')
        for table in (False, True):
            creation_guards(root/f'creation-{table}', trace, table)
            ambiguous_start(root/f'ambiguous-{table}', trace, table)
        print('Forced branch and read-tree updates restored displaced inputs before index publication')
        for kind in ('one', 'two', 'linked', 'delete-all', 'conflict', 'sparse-two', 'sparse-three'):
            read_tree_inputs(root/f'unpack-{kind}', trace, kind)
        print('Read-tree recovered clean worktree inputs through failed index publication')
        index_output_preflight(root/'output-preflight', trace)
        temporary_output_peers(root/'temp-output-peers', trace)
        read_tree_reset_obstructions(root/'read-reset-obstructions', trace)
        octopus_obstructions(root/'octopus-obstructions', trace)
        index_stdin_preflight(root/'stdin-preflight', trace)
        index_expansion_receipts(root/'index-expansion', trace)
        print('Unmerged sparse expansion kept conflict rows, resolve-undo and bounded raw diagnostics')
        for kind in ('aliases', 'plain', 'stage', 'stage-refresh', 'stage-expand', 'partial', 'restore', 'stdin',
                     'full', 'collapsed', 'partial-stdin'):
            index_inputs(root/f'index-{kind}', trace, kind)
        print('Forced checkout-index preserved local files and symlink aliases through write and publication failures')
        for update in (False, True):
            displaced_inputs(root/f'displaced-{update}', trace, update)
        print('Forced checkout-index recovered displaced trees and left peer directories untouched')
        for kind in ('clean', 'reapply', 'set'):
            sparse_inputs(root/f'sparse-{kind}', trace, kind)
        for table in (False, True):
            sparse_outputs(root/f'sparse-outputs-{table}', trace, table)
        print('Sparse cleanup retained tracked and private files through unlock, index and pattern failures')
        print('Sparse publication preserved hook edits after index installation')
        sparse_move(root/'sparse-move', trace)
        print('Sparse moves protected incoming destinations and preserved peer changes')
        for table in (False, True):
            conflict_prefix_guards(root/f'conflict-prefix-{table}', trace, table)
        for kind in ('undo', 'driver', 'smudge', 'link-input', 'symlink', 'undo-style', 'side', 'abbr-style', 'abbr-side'):
            conflict_inputs(root/f'conflict-{kind}', trace, kind)
        print('Conflict checkout protected resolutions, links and driver output through index publication')
        for filtered in (False, True):
            partial_hunks(root/f'hunks-{filtered}', trace, filtered)
        print('Partial checkout kept rejected hunks through retirement, write and close failures')
        for table in (False, True):
            linked_hunks(root/f'linked-{table}', trace, table)
        print('Interactive checkout restored linked inputs and retained late alias edits')
        for filtered in (False, True):
            patch_publication(root/f'patch-publication-{filtered}', trace, filtered)
        patch_siblings(root/'patch-siblings', trace)
        print('Interactive checkout kept originals until index publication and preserved peer edits')
        checkout_filters(root/'filters', trace)
        print('Conflict and prefix filters preserved edits and cleaned proven outputs without replay')
        read_tree_conversion(root/'read-tree')
        print('three-tree conversion failed before replacing any files')
        for linked in (False, True):
            destination_close(root/f'destination-{linked}', trace, linked)
        detached_cleanup(root/'detached', trace)
        print('reftable checkout detected early and late verification close failures')
        restore_monitor_peer(root/'monitor')
        print('staged restore preserved the index replaced during a monitor query')
        racy_publication(root/'racy')
        print('racy index preparation and failed clean filter recovery passed')
        merge_preimage(root/'merge-preimage', trace)
        stash_pop_preimage(root/'stash-pop-preimage', trace)
        print('Failed merge stage and index publication restored clean files and kept peer edits')
        merge_retirement(root/'retirement', trace)
        print('Merge output write, close, retirement and persistent disk failures kept tracked preimages')
        for table in (False, True):
            for delete_first in (False, True):
                merge_compensation(root/f'compensation-{table}-{delete_first}', trace, table, delete_first)
        print('Persistent merge rename failures restored original inodes and kept competing replacements')
        for mixed in (False, True):
            merge_deletions(root/f'deletions-{mixed}', trace, mixed)
        print('Failed merge deletions restored pruned siblings without filling peer directories')
        merge_addition(root/'addition', trace)
        print('merge addition retried without replacing an empty peer file')
        reset_cleanup(root/'reset', trace)
        print('reset cleanup distinguished failed and committed HEAD updates')
        for table in (False, True):
            filtered_stash_reset(root/f'filtered-stash-{table}', trace, table)
            filtered_stash_faults(root/f'filtered-stash-faults-{table}', trace, table)
        stash_reset(root/'stash', trace)
        print('failed stash reset retained tracked output and the exact original stash on retry')
        staged_removal(root/'staged')
        print('blocked merge checkout retained the staged deletion and both local edits')
        conflicted_retry(root/'conflict', trace)
        print('conflicted checkout retry named the saved edit')
        interrupted_output(root/'output', trace)
        print('middle output write, close and full-disk retries passed')
        for table in (False, True):
            exercise(root/str(table), trace, table)
            print('reftable' if table else 'files', 'write, close, rename retries passed')
