"""Retire the same resolution the user committed, not a hook's replacement."""
from functools import partial
import os
from pathlib import Path
import shlex
import tempfile

import io_errors as io
import overlap
import writers


COMMANDS = {'bare': 'commit', 'merge': 'merge --continue', 'pick': 'cherry-pick --continue',
            'revert': 'revert --continue', 'range': 'cherry-pick --continue'}
MARKERS = ('MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG', 'MERGE_LABELS', 'SQUASH_MSG',
           'sequencer/head', 'sequencer/todo', 'sequencer/opts', 'sequencer/abort-safety')
REFS = ('CHERRY_PICK_HEAD', 'REVERT_HEAD', 'AUTO_MERGE')


def conflict(opts, root, case):
    r = overlap.Repo(root, opts.fori, {}, False, seed=opts.io_seed)
    r.git('switch -qc topic')
    (r.root/'two').write_bytes(b'topic\n')
    r.git('commit -qam topic')
    r.git('switch -q main')
    (r.root/'two').write_bytes(b'main\n')
    r.git('commit -qam main')
    action = 'merge' if case == 'bare' else COMMANDS[case].split()[0]
    p = r.run([action, 'main..topic' if case == 'range' else 'topic'])
    if p.returncode != 1 or not r.git('ls-files -u') or not (r.dot/'MERGE_MSG').is_file():
        raise RuntimeError(('missing resolution fixture', action, p.stderr[-200:]))
    (r.root/'two').write_bytes(b'resolved\n')
    r.git('add two')
    return r


def markers(r):
    values = {}
    for name in MARKERS:
        path = r.dot/name
        if os.path.lexists(path):
            if path.is_symlink() or not path.is_file():
                raise RuntimeError(('unexpected resolution marker', name))
            meta = path.stat()
            values[name] = (meta.st_dev, meta.st_ino, meta.st_mode, path.read_bytes())
    return values


def heads(r):
    values = {}
    for name in REFS:
        result = r.run('rev-parse -q --verify '+name)
        if result.returncode == 0:
            values[name] = result.stdout.strip()
        elif result.returncode != 1:
            raise RuntimeError(('cannot inspect operation ref', name, result.stderr))
    return values


def hooks(r, case, stage):
    # Include the files visible to each phase, not just the transaction input.
    hook = r.dot/'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    target = 'AUTO_MERGE' if stage.startswith('auto-') else 'HEAD|refs/heads/main'
    phase = 'committed' if stage == 'operation' else stage.removeprefix('auto-')
    peer = 'sequencer/todo' if case == 'range' and stage.startswith('auto-') else 'MERGE_MSG'
    if stage == 'operation':
        peer = {'bare': 'MERGE_HEAD', 'merge': 'AUTO_MERGE', 'revert': 'REVERT_HEAD'}.get(case, 'CHERRY_PICK_HEAD')
        value = r.oid('HEAD^{tree}' if peer == 'AUTO_MERGE' else 'HEAD')
        if peer == 'MERGE_HEAD':
            edit = f'echo {value} >.git/MERGE_HEAD'
        else:
            edit = shlex.join([str(r.upstream), '-c', 'core.hooksPath=/dev/null', 'update-ref', peer, value])
    else:
        edit = f'echo peer >.git/{peer}'
    edit += ' && echo fired >../ran\n'
    hook.write_text('#!/bin/sh\nset -e\necho "$1" >>../events\n'
                    f'for x in {" ".join(MARKERS)}; do if test -f .git/$x; then echo "$x" >>../events; fi; done\n'
                    'found=no\nwhile IFS= read -r line; do printf "%s\\n" "$line" >>../events\n'
                    f'case "${{line##* }}" in {target}) found=yes;; esac; done\n'
                    f'test "$1" = {phase} && test "$found" = yes || exit 0\n'+edit)
    hook.chmod(0o755)
    for name in ('pre-commit', 'prepare-commit-msg', 'commit-msg', 'post-commit'):
        hook = r.dot/'hooks'/name
        hook.write_text(f'#!/bin/sh\necho {name} >>../events\n' + (edit if stage == name else ''))
        hook.chmod(0o755)
    if stage == 'editor':
        editor = r.base/'edit'
        editor.write_text('#!/bin/sh\n'+edit)
        editor.chmod(0o755)
        r.env['GIT_EDITOR'] = shlex.quote(str(editor))
    return peer


def logs(r):
    return tuple(r.git('reflog --format=%H%x00%gs '+name) for name in ('HEAD', 'refs/heads/main'))


def resolve(opts, seed, case, exe, clean=None, stage='normal', site=None):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), exe, {}, False, seed=seed)
        old = r.oid()
        files, refs = markers(r), heads(r)
        before = r.git('ls-files -s -z')
        peer = hooks(r, case, stage)
        cmd = COMMANDS[case]
        if site or clean is None:
            env = dict(r.env, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1')
            p, events = io.run(opts.trace_env, r.base, r.root, overlap.argv(exe, cmd), env, b'', site, 'resolution')
        else:
            p = r.run(cmd, exe=exe)
        trace = (r.base/'events').read_bytes()
        new = r.oid()
        if (r.git('ls-files -s -z') != before or (r.root/'two').read_bytes() != b'resolved\n'
                or r.git('symbolic-ref HEAD') != b'refs/heads/main' or r.oid('main') != new):
            raise RuntimeError('lost resolution, index or attachment')
        writers.check_locks(r)
        if opts.kind.endswith('reftable'):
            writers.check_listed_tables(r)
        r.git('fsck --full --strict')
        if clean is None:
            if (p.returncode or new == old or r.oid('HEAD:two') != r.oid(':two') or markers(r) or heads(r)
                    or (r.dot/'sequencer').exists() or trace.count(b'post-commit\n') != 1):
                raise RuntimeError(('incomplete clean resolution', case, p.returncode, p.stderr[-220:]))
            return (new, trace, logs(r)), events
        moved = stage in ('committed', 'operation') or stage.startswith('auto-') or site is not None
        tip, _, log = clean
        warning = f'warning: HEAD was updated to {tip} (previously {old}); do not retry'.encode()
        warnings = [line for line in p.stderr.splitlines() if line.startswith(b'warning: HEAD')]
        if (p.returncode != 128 or new != (tip if moved else old) or warnings != ([warning] if moved else [])
                or b'post-commit\n' in trace or logs(r) != (log if moved else logs(seed))):
            raise RuntimeError(('wrong resolution boundary', case, stage, new, p.returncode, p.stderr[-280:]))
        if site:
            # Marker reservation close fails before the first unlink, after AUTO_MERGE.
            refs.clear()
        else:
            if (r.base/'ran').read_bytes() != b'fired\n':
                raise RuntimeError(('missed resolution peer', stage))
            if peer in REFS:
                replacement = seed.oid('HEAD^{tree}' if peer == 'AUTO_MERGE' else 'HEAD').encode()
                if refs[peer] == replacement:
                    raise RuntimeError('unchanged operation fixture')
                refs[peer] = replacement
            else:
                value = old.encode()+b'\n' if peer == 'MERGE_HEAD' else b'peer\n'
                files[peer] = (*files[peer][:3], value)
            if stage.startswith('auto-'):
                refs.pop('CHERRY_PICK_HEAD', None)
                refs.pop('REVERT_HEAD', None)
            if stage == 'auto-committed':
                refs.pop('AUTO_MERGE', None)
        if files != markers(r) or refs != heads(r):
            raise RuntimeError(('resolution cleanup crossed a peer or failed guard', stage, site))


def trials(opts, case):
    with tempfile.TemporaryDirectory() as td:
        seed = conflict(opts, Path(td).resolve(), case)
        clean, _ = resolve(opts, seed, case, opts.upstream)
        actual, events = resolve(opts, seed, case, opts.fori)
        if actual != clean:
            changed = [key for key, a, b in zip(('tip', 'hooks', 'logs'), actual, clean) if a != b]
            raise RuntimeError(('resolution differs from Git', changed))
        print('verified resolution tip, hook order, marker visibility and log', case, flush=True)
        if opts.fori == opts.upstream:
            return
        stages = ['prepared', 'committed', 'operation', 'auto-prepared', 'auto-committed']
        if case in ('bare', 'merge'):
            stages += ['pre-commit', 'prepare-commit-msg', 'editor', 'commit-msg']
        for stage in stages:
            yield stage, partial(resolve, opts, seed, case, opts.fori, clean, stage)
        if case != 'range':
            close, = [s for s in events if s[0] == 'close' and s[2] == '.git/MERGE_MSG.lock']
            for error in io.ERRORS:
                site = (*close, error)
                yield site, partial(resolve, opts, seed, case, opts.fori, clean, site=site)
