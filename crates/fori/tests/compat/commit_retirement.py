"""Check commit's operation state before and after publication, without replaying a committed HEAD."""
from functools import partial
import os
from pathlib import Path
import shlex
import tempfile

import io_errors as io
import overlap
import writers


COMMAND = 'commit -qm recorded'
CASES = ('AUTO_MERGE', 'CHERRY_PICK_HEAD', 'REVERT_HEAD', 'markers')


def clean(opts, ref):
    # A reservation must not change the old-ID column or add a hook transaction.
    results = []
    for exe in (opts.upstream, opts.fori):
        with tempfile.TemporaryDirectory() as td:
            r = overlap.Repo(Path(td).resolve(), exe, {}, False, seed=opts.io_seed)
            (r.root/'two').write_bytes(b'edited\n')
            r.git('add two')
            (r.dot/'MERGE_MSG').write_bytes(b'original\n')
            r.git(['update-ref', ref, r.oid('HEAD~^{tree}' if ref == 'AUTO_MERGE' else 'HEAD~')])
            journal = r.dot/'sequencer'
            if ref != 'AUTO_MERGE':
                journal.mkdir()
                action = 'pick' if ref == 'CHERRY_PICK_HEAD' else 'revert'
                (journal/'todo').write_text(f'{action} {r.a} one\n')
                (journal/'head').write_text(r.b+'\n')
            hook = r.dot/'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_text('#!/bin/sh\necho "$1" >>../events\ncat >>../events\n')
            hook.chmod(0o755)
            p = r.run(COMMAND, exe=exe)
            events = (r.base/'events').read_bytes()
            if (p.returncode or ref.encode() not in events or r.run('rev-parse -q --verify '+ref).returncode != 1
                    or journal.exists() or (r.dot/'MERGE_MSG').exists() or r.oid(':two') != r.oid('HEAD:two')):
                raise RuntimeError(('failed clean operation retirement', ref, p.stderr[-200:]))
            writers.check_locks(r)
            r.git('fsck --full --strict')
            results.append((r.oid(), events))
    if results[0] != results[1]:
        raise RuntimeError(('changed commit or reference hook input', ref))


def commit(opts, phase=None, change=None, site=None, expected=None, lasting=False):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), opts.fori, {}, False, seed=opts.io_seed)
        r.git('branch keep-tip')
        old = r.oid()
        (r.root/'two').write_bytes(b'edited\n')
        r.git('add two')
        staged = r.git('ls-files -s -z')
        receipts = writers.acknowledged(r)
        files = {'MERGE_MSG': b'original\n', 'MERGE_MODE': b'no-ff\n'}
        heads = {}
        parents = old
        if change == 'merge':
            second = r.git('commit-tree -m side HEAD^{tree}').decode()
            parents += ' '+second
            files['MERGE_HEAD'] = (second+'\n').encode()
        if change in ('pick', 'journal', 'last'):
            heads['CHERRY_PICK_HEAD'] = r.oid('HEAD~')
        elif change == 'revert':
            heads['REVERT_HEAD'] = r.oid('HEAD~')
        elif change in ('auto', 'cleanup'):
            heads['AUTO_MERGE'] = r.oid('HEAD~^{tree}')
        if change in ('journal', 'last'):
            (r.dot/'sequencer').mkdir()
            files['sequencer/todo'] = f"pick {heads['CHERRY_PICK_HEAD']} one\n".encode()
            files['sequencer/head'] = (old+'\n').encode()
        for name, value in heads.items():
            r.git(['update-ref', name, value])
        for name, data in files.items():
            (r.dot/name).write_bytes(data)
        os.utime(r.dot/'MERGE_MSG', (1700000000,)*2)
        original = (r.dot/'MERGE_MSG').stat()
        repeated = False
        if phase:
            pre = phase == 'pre-commit'
            hook = r.dot/'hooks'/('pre-commit' if pre else 'reference-transaction')
            hook.parent.mkdir(exist_ok=True)
            script = '#!/bin/sh\nset -e\n'
            if not pre:
                target = {'cleanup': 'AUTO_MERGE', 'last': 'CHERRY_PICK_HEAD'}.get(change, 'HEAD|refs/heads/main')
                script += (f'test "$1" = {phase} || exit 0\nfound=no\n'
                           f'while read a b c; do case "$c" in {target}) found=yes;; esac; done\n'
                           'test "$found" = yes || exit 0\n')
            script += 'test ! -f ../ran || exit 0\n'
            if change in ('new', 'cleanup'):
                script += 'echo peer >.git/SQUASH_MSG\n'
                files['SQUASH_MSG'] = b'peer\n'
            elif change == 'merge':
                script += f'echo {r.a} >.git/MERGE_HEAD\n'
                files['MERGE_HEAD'] = (r.a+'\n').encode()
            elif change == 'replace':
                script += 'cp .git/MERGE_MSG ../replacement && mv ../replacement .git/MERGE_MSG\n'
            elif change == 'edit':
                script += 'cp -p .git/MERGE_MSG ../saved\necho replaced >.git/MERGE_MSG\ntouch -r ../saved .git/MERGE_MSG\n'
                files['MERGE_MSG'] = b'replaced\n'
            elif change == 'lock':
                script += 'echo peer >.git/MERGE_MSG.lock\n'
                files['MERGE_MSG.lock'] = b'peer\n'
            elif change in ('journal', 'last'):
                script += 'echo peer >.git/sequencer/todo\n'
                files['sequencer/todo'] = b'peer\n'
                if change == 'last' and phase == 'committed':
                    del heads['CHERRY_PICK_HEAD']
            else:
                ref = {'pick': 'CHERRY_PICK_HEAD', 'revert': 'REVERT_HEAD', 'start': 'CHERRY_PICK_HEAD',
                       'auto': 'AUTO_MERGE', 'tree': 'AUTO_MERGE'}[change]
                heads[ref] = r.oid('HEAD^{tree}') if ref == 'AUTO_MERGE' else old
                script += shlex.join([str(opts.upstream), '-c', 'core.hooksPath=/dev/null', 'update-ref', ref, heads[ref]])+'\n'
            hook.write_text(script + 'echo fired >../ran\n')
            hook.chmod(0o755)
            post = r.dot/'hooks/post-commit'
            post.write_text('#!/bin/sh\necho notified >../post\n')
            post.chmod(0o755)
            p = r.run(COMMAND, exe=r.exe)
            if (r.base/'ran').read_bytes() != b'fired\n' or (r.base/'post').exists():
                raise RuntimeError('missed peer or unexpected post-commit notification')
            if change == 'replace' and os.path.samestat(original, (r.dot/'MERGE_MSG').lstat()):
                raise RuntimeError('lost same-byte peer replacement')
            if change == 'edit' and (r.dot/'MERGE_MSG').stat().st_mtime_ns != original.st_mtime_ns:
                raise RuntimeError('did not restore original merge message timestamp')
        else:
            env, fault = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1'), site
            if lasting:
                env['OV_IO_LEAF'] = str(r.root/site[2])
                fault = (site[0], 1, *site[2:])
            p, events = io.run(opts.trace_env, r.base, r.root, overlap.argv(r.exe, COMMAND),
                               env, b'', fault, 'commit-staged', full=lasting)
            # One failed removal of a marker is repeated: the commit ends as usual.
            repeated = bool(site) and site[0] == 'unlink' and not site[2].endswith('.lock') and not lasting
            if site is None or repeated or site[2].endswith('.lock') and site[0] == 'unlink':
                files.clear()
            elif site[2] == '.git/MERGE_MODE':
                del files['MERGE_MSG']
        moved = not phase or phase == 'committed' or change in ('cleanup', 'last')
        failed = bool(phase) or bool(site) and not repeated
        new = r.oid()
        warnings = [line for line in p.stderr.splitlines() if line.startswith(b'warning: HEAD')]
        warning = f'warning: HEAD was updated to {new} (previously {old}); do not retry'.encode()
        if (p.returncode != (128 if failed else 0) or (new != old) != moved
                or warnings != ([warning] if moved and failed else [])):
            raise RuntimeError(('wrong commit result', p.returncode, moved, p.stderr[-320:]))
        if moved and (r.git('show -s --format=%P HEAD') != parents.encode() or r.oid('HEAD:two') != r.oid(':two')
                      or expected and change not in ('journal', 'last', 'pick', 'revert', 'merge') and new != expected):
            raise RuntimeError('wrong committed image')
        if (r.git('ls-files -s -z') != staged or (r.root/'two').read_bytes() != b'edited\n'
                or r.git('symbolic-ref HEAD') != b'refs/heads/main' or r.oid('main') != new):
            raise RuntimeError('commit lost staged content or attachment')
        for ref in ('main', 'HEAD'):
            if r.git(f'reflog -2 --format=%H {ref}').splitlines() != [new.encode(), (old if moved else r.a).encode()]:
                raise RuntimeError(('wrong commit log', ref))
        for ref in ('CHERRY_PICK_HEAD', 'REVERT_HEAD', 'AUTO_MERGE'):
            got = r.run('rev-parse -q --verify '+ref)
            if (got.returncode, got.stdout) != ((0, (heads[ref]+'\n').encode()) if ref in heads else (1, b'')):
                raise RuntimeError(('operation ref changed', ref, got.stdout))
        for name in ('MERGE_HEAD', 'MERGE_MSG', 'MERGE_MODE', 'MERGE_LABELS', 'SQUASH_MSG', 'MERGE_MSG.lock',
                     'sequencer/todo', 'sequencer/head'):
            path = r.dot/name
            if path.is_symlink() or (path.read_bytes() if path.exists() else None) != files.get(name):
                raise RuntimeError(('operation file changed', name))
        if change == 'lock':
            (r.dot/'MERGE_MSG.lock').unlink()
        writers.check_locks(r)
        writers.check_acknowledged(r, receipts, 'commit-staged')
        if opts.kind.endswith('reftable'):
            writers.check_listed_tables(r)
        r.git('fsck --full --strict')
        if not failed:
            return new, events


def redirect(opts, checkout, phase):
    from resolution_retirement import conflict, heads, markers
    with tempfile.TemporaryDirectory() as td:
        base = Path(td).resolve()
        merge = checkout == 'merge'
        r = conflict(opts, base, 'bare') if merge else overlap.Repo(base, opts.fori, {}, False, seed=opts.io_seed)
        old = r.oid()
        if checkout == 'unborn':
            r.git('symbolic-ref HEAD refs/heads/unborn')
        else:
            r.git('branch peer')
            if checkout == 'detached':
                r.git('switch -q --detach')
        before = r.git('for-each-ref'), r.git('ls-files -s -z'), markers(r), heads(r)
        hook = r.dot/'hooks'/('prepare-commit-msg' if phase == 'message' else 'reference-transaction')
        hook.parent.mkdir(exist_ok=True)
        if phase == 'prepared':
            # Deliberate raw redirect while the files backend holds HEAD.lock.
            move = 'cat >/dev/null\ntest "$1" = prepared || exit 0\necho "ref: refs/heads/peer" >.git/HEAD'
        else:
            move = shlex.join([str(opts.upstream), '-c', 'core.hooksPath=/dev/null', 'symbolic-ref', 'HEAD', 'refs/heads/peer'])
            if phase == 'preparing':
                move = 'cat >/dev/null\ntest "$1" = preparing || exit 0\n'+move
        hook.write_text('#!/bin/sh\nset -e\n'+move+'\necho moved >>../redirect\n')
        hook.chmod(0o755)
        p = r.run('commit' if merge else 'commit --allow-empty -qm test', exe=r.exe)
        if (p.returncode != 128 or b'HEAD changed during commit' not in p.stderr or b'do not retry' in p.stderr
                or (base/'redirect').read_bytes() != b'moved\n' or r.git('symbolic-ref HEAD') != b'refs/heads/peer'
                or before != (r.git('for-each-ref'), r.git('ls-files -s -z'), markers(r), heads(r))
                or (checkout != 'unborn' and r.oid() != old)):
            raise RuntimeError(('commit crossed checkout redirect', checkout, phase, p.returncode, p.stderr[:180]))
        writers.check_locks(r)
        r.git('fsck --full --strict')


def trials(opts, case):
    if case != 'markers':
        yield 'clean hook input', partial(clean, opts, case)
        return
    expected, events = commit(opts)
    if opts.fori == opts.upstream:
        return
    for checkout in ('attached', 'detached', 'unborn', 'merge'):
        for phase in ('message', 'preparing', 'prepared'):
            if phase != 'prepared' or not opts.kind.endswith('reftable'):
                yield ('redirect', checkout, phase), partial(redirect, opts, checkout, phase)
    for phase in ('pre-commit', 'prepared', 'committed'):
        changes = ['new', 'edit', 'replace', 'journal', 'lock', 'merge']
        # A prepared stack already excludes other reftable writers.
        if phase != 'prepared' or not opts.kind.endswith('reftable'):
            changes += ['pick', 'revert', 'auto', 'start', 'tree']
        if phase == 'prepared':
            changes += ['cleanup', 'last']
        if phase == 'committed':
            changes.append('last')
        for change in changes:
            yield (phase, change), partial(commit, opts, phase, change, expected=expected)
    sites = [e for e in events if e[0] in ('close', 'unlink') and e[2].startswith('.git/MERGE_')]
    for op, suffix in (('close', '.lock'), ('unlink', ''), ('unlink', '.lock')):
        for marker in ('MERGE_MSG', 'MERGE_MODE'):
            event, = [e for e in sites if e[0] == op and e[2] == '.git/'+marker+suffix]
            for error in io.ERRORS:
                site = (*event, error)
                yield site, partial(commit, opts, site=site, expected=expected)
                if op == 'unlink' and not suffix:
                    yield (*site, 'lasting'), partial(commit, opts, site=site, expected=expected, lasting=True)
