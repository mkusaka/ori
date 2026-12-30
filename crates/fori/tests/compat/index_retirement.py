"""Check private commit indexes on both sides of HEAD publication."""
from functools import partial
from pathlib import Path
import tempfile

import io_errors as io
import overlap
import writers


CASES = {'preview-all': 'commit --dry-run -a', 'preview-include': 'commit --dry-run --include two',
         'preview-only': 'commit --dry-run --only two', 'partial': 'commit -qm selected --only two'}
INDEX = '.git/index.lock'
PRIVATE = '.git/next-index-#.lock'


def image(r):
    return (r.oid(), r.git('ls-files -s -z'), r.git('symbolic-ref HEAD'),
            *(r.git('reflog --format=%H%x20%gs ' + name) for name in ('HEAD', 'main')),
            (r.root/'one').read_bytes(), (r.root/'two').read_bytes(), (r.base/'post').exists())


def commit(opts, case, exe, expected=None, site=None, peer=None):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), exe, {}, False, seed=opts.io_seed)
        (r.root/'one').write_bytes(b'other staged work\n')
        r.git('add one')
        (r.root/'two').write_bytes(b'selected\n')
        hooks = r.dot/'hooks'
        hooks.mkdir(exist_ok=True)
        post = hooks/'post-commit'
        post.write_text('#!/bin/sh\necho ran >>../post\n')
        post.chmod(0o755)
        if peer:
            phase, action = peer
            hook = hooks/('commit-msg' if phase == 'editor' else 'reference-transaction')
            if phase == 'editor':
                script = 'cp "$GIT_INDEX_FILE" ../new && mv ../new "$GIT_INDEX_FILE"\n'
            else:
                script = (f'grep -q " refs/heads/main$" || exit 0\ntest "$1" = {phase} || exit 0\n'
                          'set -- .git/next-index-*.lock\ntest $# = 1 && test -f "$1" || exit 2\n')
                if action == 'replace':
                    script += 'cp "$1" ../peer && mv ../peer "$1"\n'
                else:
                    script += 'cp -p "$1" ../old\nprintf peer | dd of="$1" conv=notrunc 2>/dev/null\ntouch -r ../old "$1"\n'
                script += 'cp "$1" ../expected\n'
            hook.write_text('#!/bin/sh\nset -e\n' + script + 'echo fired >>../fired\n')
            hook.chmod(0o755)
        initial = image(r)
        raw = (r.dot/'index').read_bytes()
        env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        p, events = io.run(opts.trace_env, r.base, r.root, overlap.argv(exe, CASES[case]), env, b'', site, 'commit-staged')
        actual = image(r)
        changed = case == 'partial' and (site is None or site[0] == 'unlink')
        late = changed and (site or peer and peer[0] != 'editor')
        warnings = [line for line in p.stderr.splitlines() if line.startswith(b'warning: HEAD was updated')]
        wanted = f'warning: HEAD was updated to {actual[0]} (previously {initial[0]}); do not retry'.encode()
        if (p.returncode != (128 if site or late else 0) or warnings != ([wanted] if late else [])
                or (site and b'fatal: cannot ' not in p.stderr)):
            raise RuntimeError(('wrong index retirement result', case, site, peer, p.returncode, p.stderr[:280]))
        if changed:
            if (r.oid('HEAD^') != initial[0] or r.git('show HEAD:one') != b'one'
                    or r.git('show :one') != b'other staged work' or r.git('show HEAD:two') != b'selected'
                    or (r.base/'post').read_bytes() != b'ran\n'):
                raise RuntimeError('partial commit lost unrelated staged work or post-commit notification')
        elif actual != initial or (r.dot/'index').read_bytes() != raw:
            raise RuntimeError('preview or failed preparation changed the real index or HEAD')
        if expected and actual != (expected if changed else initial):
            raise RuntimeError('partial commit differs from uninterrupted Git')
        if peer and (r.base/'fired').read_bytes() != b'fired\n':
            raise RuntimeError('missed private index edit')
        if peer and peer[0] != 'editor':
            retained, = r.dot.glob('next-index-*.lock')
            if retained.read_bytes() != (r.base/'expected').read_bytes():
                raise RuntimeError('private peer edit not retained')
            retained.unlink()  # Only the fixture owner releases its own file.
        writers.check_locks(r)
        r.git('fsck --full --strict')
        return actual, events


def stash(opts, exe, phase=None, site=None, saved=None):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), exe, {}, False, seed=opts.io_seed)
        # Warm the copied index before dirtying two. A refresh write is not an empty reservation.
        r.git('update-index --refresh')
        cmd, data = writers.prepare(r, 'push-quiet')
        raw = (r.dot/'index').read_bytes()
        old = image(r)
        env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
        p, events = io.run(opts.trace_env, r.base, r.root, overlap.argv(exe, cmd), env, data, site, 'push-quiet')
        writers.check_locks(r)
        extra = r.root/'extra'
        if site:
            if (p.returncode != 128 or b'fatal: cannot ' not in p.stderr or image(r) != old
                    or (r.dot/'index').read_bytes() != raw or (r.root/'two').read_bytes() != b'saved\n'):
                raise RuntimeError(('stash reservation not checked', phase, site, p.returncode, p.stderr[:200]))
            if phase == 'before':
                if (r.run('rev-parse --verify -q refs/stash').returncode != 1 or b'stash@{' in p.stderr
                        or extra.read_bytes() != b'untracked edit\n' or (r.dot/'logs/refs/stash').exists()):
                    raise RuntimeError('stash appeared before reservation release')
                r.git('fsck --full --strict')
                return
            if b'git stash apply ' + saved not in p.stderr or b'stash@{0}' not in p.stderr:
                raise RuntimeError('missing saved work advice')
        elif p.returncode or (r.root/'two').read_bytes() != b'two\n':
            raise RuntimeError(('incomplete stash baseline', p.returncode, p.stderr[:200]))
        tip = r.git('rev-parse refs/stash')
        if (extra.exists() or (saved and tip != saved) or r.git('reflog --format=%H stash') != tip
                or r.oid('stash^1') != old[0] or r.oid('stash^2^{tree}') != r.oid('HEAD^{tree}')
                or r.run('show stash:two').stdout != b'saved\n' or r.run('show stash^3:extra').stdout != b'untracked edit\n'):
            raise RuntimeError('wrong saved work generation')
        r.git('fsck --full --strict')
        return tip, events


def stash_trials(opts, case):
    saved, _ = stash(opts, opts.upstream)
    _, events = stash(opts, opts.fori, saved=saved)
    if opts.fori == opts.upstream:
        return
    ref = '.git/reftable/tables.list' if opts.kind.endswith('-reftable') else '.git/refs/stash'
    publish = next(i for i, e in enumerate(events) if e[::2] == ('rename', ref))
    reset = next(i for i, e in enumerate(events) if e[::2] == ('write', 'two'))
    for phase, window in [('before', events[:publish]), ('after', events[publish+1:reset])]:
        guards = [e for e in window if e[2] == INDEX]
        if [e[0] for e in guards] != ['close', 'unlink']:
            raise RuntimeError(('expected one unwritten stash guard', phase, guards))
        for event in guards:
            for error in io.ERRORS:
                site = (*event, error)
                yield (phase, site), partial(stash, opts, opts.fori, phase, site, saved)


def trials(opts, case):
    clean, _ = commit(opts, case, opts.upstream)
    _, events = commit(opts, case, opts.fori, clean)
    if opts.fori == opts.upstream:
        return
    paths = [PRIVATE] if case == 'partial' else [INDEX, PRIVATE] if case == 'preview-only' else [INDEX]
    for path in paths:
        for op in ('close', 'unlink'):
            event, = [e for e in events if e[::2] == (op, path)]
            for error in io.ERRORS:
                site = (*event, error)
                yield site, partial(commit, opts, case, opts.fori, clean, site)
    if case == 'partial':
        for peer in (('editor', 'replace'), ('prepared', 'edit'), ('committed', 'replace'), ('committed', 'edit')):
            yield peer, partial(commit, opts, case, opts.fori, clean, peer=peer)
