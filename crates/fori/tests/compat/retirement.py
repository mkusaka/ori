"""Inspect the first failure of legacy remote and merge input retirement."""
import errno
from functools import partial
import os
from pathlib import Path
import tempfile

import io_errors as io
import overlap
import writers


LEGACY = {
    'remotes': (b'URL: ../alpha\nPull: refs/heads/main:refs/heads/local\nPush: HEAD:refs/heads/main\n'
                b'Push: refs/heads/other:refs/heads/other\n'),
    'branches': b'../alpha#main\n',
}


def legacy(opts, folder, clean=None, change=None, site=None):
    cmd = 'remote rename peer peer'
    with tempfile.TemporaryDirectory() as td, tempfile.TemporaryDirectory() as gates:
        r = overlap.Repo(Path(td).resolve(), opts.fori, opts.trace_env, False, seed=opts.io_seed)
        path = r.dot/folder/'peer'
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(LEGACY[folder])
        image = io.physical_tree(r.root)
        source = path.relative_to(r.root)
        original = image[source]
        cfg = Path('.git/config')
        late = change in ('held', 'saved', 'collision', 'redirect')
        success = clean is None or change in ('held', 'unrelated')
        retired = success or (site and site[0] == 'unlink' and site[2] == '.git/config.lock')
        if change:
            peer = {'remove': 'config --remove-section remote.peer', 'replace': 'config remote.peer.url ../bravo',
                    'unrelated': 'config remote.peer.extra.url ../other',
                    'held': '-c core.configLockTimeout=0 config remote.peer.url ../blocked'}.get(change, '--version')

            def edit():
                if change in ('edit', 'saved'):
                    leaf = saved_path(path) if late else path
                    meta = leaf.stat()
                    leaf.write_bytes(LEGACY[folder].replace(b'alpha', b'bravo'))
                    os.utime(leaf, ns=(meta.st_atime_ns, meta.st_mtime_ns))
                    image[source] = io.physical_tree(path.parent)[leaf.relative_to(path.parent)]
                elif change == 'redirect':
                    config = r.root/cfg
                    config.write_bytes(config.read_bytes().replace(b'../alpha', b'../bravo'))
                    if r.git('config remote.peer.url') != b'../bravo':
                        raise RuntimeError('missed late config edit')
                elif change == 'collision':
                    image[saved_path(path).relative_to(r.root)] = original
                    path.write_bytes(b'peer replacement\n')
                    image[source] = io.physical_tree(r.root)[source]
                image[cfg] = io.physical_tree(r.root)[cfg]

            codes = r.overlap(cmd, 'after-legacy peer' if late else 'after-rename /.git/config', peer,
                              pause_candidate=True, held=['config.lock'] if late else (), receipt=edit,
                              success=(success, change != 'held'), gate_dir=Path(gates))
            status, stderr = codes[0], r.gated_stderr
            if r.errors or codes[1] != (255 if change == 'held' else 0):
                raise RuntimeError(('wrong legacy peer outcome', codes, r.errors))
            if change == 'collision' and os.fsencode(saved_path(path)) not in stderr:
                raise RuntimeError('unnamed saved legacy remote')
        else:
            env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
            p, events = io.run(opts.trace_env, Path(gates), r.root, overlap.argv(r.exe, cmd), env, b'', site, 'legacy')
            status, stderr = p.returncode, p.stderr
        if status != (0 if success else 128):
            raise RuntimeError(('wrong legacy status', status, stderr[-200:]))
        if status and b'remote config was published' not in stderr:
            raise RuntimeError(('missing late failure warning', stderr[-200:]))
        if retired:
            del image[source]
        current = io.physical_tree(r.root)
        # overlap invokes receipt only on a successful peer; the blocked writer must leave the clean config.
        if change and change != 'held' and current[cfg] != image[cfg]:
            raise RuntimeError('legacy cleanup overwrote peer config')
        if change not in ('remove', 'replace', 'unrelated', 'redirect') and clean is not None and current[cfg][2:] != clean:
            raise RuntimeError('legacy publication differs from clean config')
        image[cfg] = current[cfg]
        if current != image:
            raise RuntimeError(('unexpected legacy retirement image',
                                [k for k in current.keys() | image.keys() if current.get(k) != image.get(k)]))
        writers.check_locks(r)
        r.git('fsck --full --strict')
        if clean is None:
            expected = [b'remote.peer.url ../alpha', b'remote.peer.push HEAD:refs/heads/main']
            if folder == 'remotes':
                expected.append(b'remote.peer.push refs/heads/other:refs/heads/other')
            expected.append(b'remote.peer.fetch refs/heads/main:refs/heads/' + (b'local' if folder == 'remotes' else b'peer'))
            if r.git(['config', '--get-regexp', r'^remote\.peer\.']).splitlines() != expected:
                raise RuntimeError('incomplete legacy remote conversion')
            return current[cfg][2:], events
        if status and not retired and change != 'remove':
            # The section exists. A fresh rename must refuse, not retire the disputed input.
            retry = r.run(cmd, exe=r.exe)
            if retry.returncode != 3 or io.physical_tree(r.root) != current:
                raise RuntimeError(('destructive legacy retry', retry.returncode))


def saved_path(path):
    saved, = path.parent.glob('.migrated-*')
    return saved


def legacy_trials(opts, folder):
    clean, events = legacy(opts, folder)
    if opts.fori == opts.upstream:
        return
    private = f'.git/{folder}/.migrated-#'
    moves = [e for e in events if e[0] == 'rename']
    guards = [e for e in events if e[0] == 'close' and e[2] == '.git/config.lock']
    releases = [e for e in events if e[0] == 'unlink' and e[2] in (private, '.git/config.lock')]
    if (len(guards) != 2 or [s[2] for s in moves] != ['.git/config', '.migrated-#']
            or [s[2] for s in releases] != [private, '.git/config.lock']
            or not events.index(moves[0]) < events.index(guards[1]) < events.index(moves[1]) < events.index(releases[0])):
        raise RuntimeError(('missing legacy retirement boundary', events))
    for change in ('edit', 'remove', 'replace', 'unrelated', 'held', 'saved', 'collision', 'redirect'):
        yield change, partial(legacy, opts, folder, clean, change)
    for event in (guards[1], moves[1], *releases):
        for error in io.ERRORS:
            site = (*event, error)
            yield site, partial(legacy, opts, folder, clean, site=site)


def gitfile(opts, writer, site=None, peer=False):
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        r = overlap.Repo(base, opts.fori, opts.trace_env.copy(), False, seed=opts.io_seed)
        cmd, data = writers.prepare(r, writer)
        sub = r.root/'sub'
        (sub/'nested').mkdir()
        (sub/'nested/run').write_bytes(b'run\n')
        (sub/'nested/run').chmod(0o755)
        (sub/'nested/data').write_bytes(b'\0binary\n')
        r.git('-C sub add nested')
        r.git('-C sub commit -qm nested')
        r.private_tip = r.git('-C sub rev-parse HEAD')
        r.git('add sub')
        r.git('commit -qm nested')
        manifest = (r.root/'.gitmodules').read_bytes()
        parent = (r.dot/'index').read_bytes()
        child = r.git('-C sub ls-files -s -z')
        files = ('one', 'two', 'nested/run', 'nested/data')
        def contents():
            return {p: ((sub/p).lstat().st_mode, (sub/p).read_bytes()) for p in files}
        before = contents()
        if peer:
            log, hit = base/'io.log', base/'injected'
            log.touch()
            r.trace.update(OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1', OV_IO_LOG=str(log), OV_IO_HIT=str(hit),
                           OV_IO_OP='unlink', OV_IO_NTH=str(site[1]), OV_IO_ERR=str(site[3]))
            def edit():
                path = sub/'one'
                with path.open('xb') as stream:
                    stream.write(b'peer edit\n')
                before['one'] = path.lstat().st_mode, path.read_bytes()
                r.peer = path.lstat()
            status = r.overlap(cmd, 'failed-unlinkat git', 'rev-parse HEAD', pause_candidate=True,
                               receipt=edit, success=(False, True), held=['index.lock', 'modules/sub/index.lock'])
            if (status != (128, 0) or r.errors or not hit.is_dir() or list(io.sites(log, r.root))[site[1]-1] != site[:3]
                    or b'kept concurrent files' not in r.gated_stderr):
                raise RuntimeError(('failed gitfile peer schedule', status, r.errors, r.gated_stderr[:240]))
        else:
            result, events = io.run(opts.trace_env, base, r.root, overlap.argv(r.exe, cmd), r.env, data, site, writer)
            if site is None:
                if result.returncode:
                    raise RuntimeError(('gitfile baseline failed', result.stderr[:180]))
                writers.check_child(r)
                writers.check_publication(r, writer)
                return events
            if result.returncode != 128 or b'remove gitfile' not in result.stderr or b'could not restore' in result.stderr:
                raise RuntimeError(('wrong gitfile error', site, result.stderr[:240]))
        if (contents() != before or not (sub/'.git').is_file() or r.git('-C sub rev-parse HEAD') != r.private_tip
                or r.git('-C sub ls-files -s -z') != child or (r.dot/'index').read_bytes() != parent
                or (r.root/'.gitmodules').read_bytes() != manifest):
            raise RuntimeError('gitfile failure changed the worktree, index, manifest or child')
        writers.check_locks(r)
        writers.check_child(r)
        r.git('fsck --full --strict')
        retry = r.run(cmd, exe=r.exe)
        if peer:
            if retry.returncode != 1 or contents() != before or not os.path.samestat(r.peer, (sub/'one').lstat()):
                raise RuntimeError('retry lost concurrent submodule edit')
        else:
            if retry.returncode:
                raise RuntimeError(('restored submodule removal failed', retry.stderr[:180]))
            writers.check_publication(r, writer)
        writers.check_locks(r)
        writers.check_child(r)
        r.git('fsck --full --strict')


def gitfile_trials(opts, writer):
    if opts.fori == opts.upstream:
        return
    events = gitfile(opts, writer)
    event, = [e for e in events if e[0] == 'unlink' and e[2] == 'sub/.git']
    for error in io.ERRORS:
        site = (*event, error)
        yield site, partial(gitfile, opts, writer, site)
        yield ('peer', site), partial(gitfile, opts, writer, site, True)


def relink_trials(opts, delete_first):
    # Compare against successful compensation. Never replay over a missing or doubly linked input.
    algorithm, refs = opts.kind.split('-')
    table = refs == 'reftable'
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        seed = overlap.Repo(base/'seed', opts.fori, {}, table, seed=opts.io_seed)
        removed, changed = ('one', 'two') if delete_first else ('two', 'one')
        seed.git('switch -qc side')
        seed.git('rm -q ' + removed)
        (seed.root/changed).write_bytes(b'incoming\n')
        seed.git('commit -qam incoming')
        seed.git('switch -q main')
        tip = seed.commit('third')
        args = overlap.argv(opts.fori, 'merge --no-commit --no-ff side')

        def prepare(label):
            r = overlap.Repo(base/label, opts.fori, {}, table, seed=seed)
            for name in ('one', 'two', 'third'):
                os.utime(r.root/name, (1700000000,)*2)
            r.git('update-index --refresh')
            return r

        clean = prepare('clean')
        p, events = io.run(opts.trace_env, clean.base, clean.root, args, clean.env, b'', None, 'merge-driver')
        first, second = [e for e in events if e[0] == 'rename' and e[2].isdigit()]
        if p.returncode or (first[2], second[2]) != (('1', '0') if delete_first else ('0', '1')):
            raise RuntimeError(('wrong retirement order', events, p.stderr[:200]))
        prefix = [e for e in events if e[0] == 'rename'][:second[1]] + [('rename', second[1]+1, 'one')]
        control = prepare('compensated')
        original = (control.root/'one').stat()
        again = base/'again'
        p, events = io.run(opts.trace_env, control.base, control.root, args, dict(control.env, OV_IO_AGAIN=str(again)),
                           b'', (*second, errno.ENOSPC), 'merge-relink', full=True)
        if (p.returncode != 128 or not again.is_dir() or events != prefix
                or not os.path.samestat(original, (control.root/'one').lstat())
                or (control.root/'one').stat().st_nlink != 1 or list(control.dot.glob('.fori-stage-*'))
                or control.oid() != tip or control.oid('ORIG_HEAD') != tip
                or control.git('ls-files -s') != seed.git('ls-files -s')
                or any((control.root/n).read_bytes() != (seed.root/n).read_bytes() for n in ('one', 'two', 'third'))
                or any((control.dot/n).exists() for n in writers.MERGE_STATE)):
            raise RuntimeError(('invalid merge compensation control', events, p.stderr[:240]))
        writers.check_locks(control)
        expected = writers.retry_state(control, algorithm)
        # state.index measures stat correspondence against the live worktree. Derive
        # the missing-file classification from the very same index, without editing it.
        (control.root/'one').rename(base/'saved')
        absent = writers.retry_state(control, algorithm)
        (base/'saved').rename(control.root/'one')
        control.run(args[1:], exe=opts.fori).check_returncode()
        if writers.retry_state(control, algorithm) != writers.retry_state(clean, algorithm):
            raise RuntimeError('compensated merge retry differs from clean merge')

        def fault(op, error):
            r = prepare(op + str(error))
            work = r.root/'one'
            original = work.stat()
            linked = op == 'unlink'
            leaf = r.dot/'.fori-stage-*-*'/first[2] if linked else 'one'
            p, events = io.fallback_fault(opts.trace_env, r.root, args, r.env, second, 'one', op, leaf, error)
            last = '.git/.fori-stage-#/' + first[2] if linked else 'one'
            saved, = r.dot.glob('.fori-stage-*/*')
            if (events != prefix + [(op, 1, last)] or p.returncode != 128 or saved.name != first[2]
                    or not os.path.samestat(original, saved.lstat()) or saved.stat().st_nlink != (2 if linked else 1)
                    or (not work.samefile(saved) if linked else os.path.lexists(work))
                    or b"inspect saved merge input for 'one' at '" + os.fsencode(saved) + b"'" not in p.stderr
                    or os.fsencode(os.strerror(error)) not in p.stderr or b'No space left on device' not in p.stderr):
                raise RuntimeError(('unproven merge input recovery', events, p.stderr[:360]))
            writers.check_locks(r)
            if table:
                writers.check_listed_tables(r)
            r.git('fsck --full --strict')
            key = str(saved.relative_to(r.base))
            want = (expected if linked else absent).copy()
            want[key] = expected['repo/one']
            want[str(saved.parent.relative_to(r.base))] = 0o40700
            if linked:
                want['hardlinks'] = [('repo/one',)]
            actual = writers.retry_state(r, algorithm)
            if actual != want:
                raise RuntimeError(('unexpected fallback image', [k for k in actual.keys() | want.keys()
                                                                  if actual.get(k) != want.get(k)]))

        for op in ('link', 'unlink'):
            for error in io.ERRORS:
                yield (first, second, op, error), partial(fault, op, error)
