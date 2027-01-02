"""FORI_GIT=... FORI=... python3 sequence_interrupt.py sha1-files [--case rebase]

One JSON row per injection. GF/FG identify the producer; controls always list
Git then fori. Preserve raw deltas; fail unclassified differences, loss,
false completion, timeouts, untested phases and shifted writes.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

import io_errors
import overlap
from run import Repo, difference
from scenarios.sequence import (AUTO_BODY, AUTO_FULL, direct_rebase_draft, divergence, interrupted, promised_replay, promised_series,
                                range_stop, rebase_draft, rebase_updates, replay_gitlink)
from sequence_results import COUNTS_EDIT, KEEPS_TOTAL, check_total, counted_total, first_done, require
from state import index as parse_index, references, snapshot, verified_subtree

TOOLS = (overlap.GIT, overlap.FORI)
CASES = (
    'detach',
    'cherry-pick',
    'revert',
    'rebase',
    'apply',
    'am',
)


def series(r, name):
    if name == 'detach':
        divergence(r, True)
        return ['rebase', 'topic'], b''
    for path, subject in [('file', 'base'), ('one', 'first'), ('file', 'second'), ('three', 'third')]:
        r.write(path, subject.encode()+b'\n')
        r.setup('add', path)
        r.setup('commit', '-qm', subject)
    r.setup('branch', 'topic')
    if name != 'revert':
        r.setup('reset', '-q', '--hard', 'topic~3')
    r.write('file', b'opposing edit\n')
    r.setup('commit', '-qam', 'opposing')
    if name == 'am':
        return ['am', '-3'], r.setup('format-patch', '--stdout', 'topic~3..topic')
    if name in ('rebase', 'apply'):
        r.setup('switch', '-q', 'topic')
        return ['rebase', *(['--apply'] if name == 'apply' else []), 'main'], b''
    return [name, 'topic~3..topic'], b''


def phases(r, name, producer):
    args, data = series(r, name)
    yield 'start', args, data
    if name == 'detach':
        return
    code, _, err = r.call(producer, args, data)
    assert code == (128 if name == 'am' else 1) and r.setup('ls-files', '-u', 'file'), (args, code, err)
    subject = r.setup('log', '-1', '--format=%s').strip()
    assert subject == (b'Revert "third"' if name == 'revert' else b'first'), subject
    yield 'abort', [args[0], '--abort'], b''
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    if name in ('cherry-pick', 'am', 'rebase'):
        # A killed writer's lock is foreign, even when the staged file is clean.
        lock = r.root/'.git/index.lock'
        classifier_controls(r.state())
        with lock.open('xb') as out:
            out.write(b'foreign')
        before = r.state()
        code, _, err = r.call(TOOLS[1], (args[0], '--abort'))
        assert code and b'index.lock' in err and f'git {args[0]} --abort'.encode() in err, err
        assert r.state() == before, name
        lock.unlink()
    if name == 'rebase' and producer == TOOLS[1] and TOOLS[0] != TOOLS[1]:
        check_late_cleanup(r)
    yield 'continue', [args[0], '--continue'], b''


def check_late_cleanup(r):
    # A peer may acquire a journal lock after the last branch update.
    with tempfile.TemporaryDirectory() as tmp:
        root = shutil.copytree(r.root, Path(tmp)/'repo')
        hook = root/'.git/hooks/post-rewrite'
        hook.parent.mkdir(exist_ok=True)
        hook.write_bytes(b'#!/bin/sh\nset -C\nprintf peer >.git/rebase-merge/done.lock\n')
        hook.chmod(0o755)

        def run(tool, *args):
            return subprocess.run([tool, *args], cwd=root, env=r.env, capture_output=True, timeout=15)
        failed = run(TOOLS[1], 'rebase', '--continue')
        assert failed.returncode == 128 and b'Successfully rebased' not in failed.stderr, failed
        assert b'git rebase --quit' in failed.stderr and b'done.lock' in failed.stderr, failed
        lock = root/'.git/rebase-merge/done.lock'
        assert lock.read_bytes() == b'peer'
        assert run(r.git, 'symbolic-ref', 'HEAD').stdout == b'refs/heads/topic\n'
        head = run(r.git, 'rev-parse', 'HEAD').stdout
        assert head and run(r.git, 'show', 'HEAD:file').stdout == b'resolved\n'
        lock.unlink()
        run(TOOLS[1], 'rebase', '--quit').check_returncode()
        assert not lock.parent.exists() and run(r.git, 'rev-parse', 'HEAD').stdout == head


def check_noop_counter(base, trace, r, args, events):
    # The first close publishes progress. A later close can be retirement.
    site = next(e for e in events if e[0] == 'close' and e[2] == '.git/rebase-merge/msgnum.lock')
    root = shutil.copytree(r.root, base/'repo')
    p, _ = io_errors.run(trace, base, root, args, r.env, b'', (*site, errno.EIO), 'rebase-ff')
    assert p.returncode == 128, p
    original = r.setup('rev-parse', 'main')
    onto = r.setup('rev-parse', 'topic')
    journal = root/'.git/rebase-merge'
    assert (journal/'done').read_bytes() == b'noop\n' and not (journal/'msgnum').exists()
    assert (journal/'git-rebase-todo').read_bytes() == b'' and (journal/'end').read_bytes() == b'1\n'
    assert (journal/'git-rebase-todo.backup').read_bytes().startswith(b'noop\n\n# Rebase ')

    def git(*cmd):
        return subprocess.check_output([r.git, *cmd], cwd=root, env=r.env, timeout=15)

    def refused(action='--continue'):
        before = snapshot(r.git, base, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'rebase', action], cwd=root, env=r.env, capture_output=True, timeout=15)
        assert p.returncode in (1, 128), p
        assert snapshot(r.git, base, r.env, r.algo, raw=True) == before

    assert git('rev-parse', 'HEAD', 'main') == onto+original
    refused('--skip')
    for name, data in [('end', b'2\n'), ('msgnum', b'0\n'), ('done', b'noop\nnoop\n'),
                       ('done', b'exec touch ran\n'), ('git-rebase-todo.backup', b'noop\n'),
                       ('git-rebase-todo', b'noop\n'), ('stopped-sha', original), ('message', b'peer'),
                       ('dropped', b''), ('rewritten-list', original), ('keep_redundant_commits', b''),
                       ('peer', b'peer'), ('author-script', b'peer'), ('message-squash', b'peer')]:
        path = journal/name
        saved = path.read_bytes() if path.exists() else None
        path.write_bytes(data)
        refused()
        if saved is None:
            path.unlink()
        else:
            path.write_bytes(saved)
    merge = root/'.git/MERGE_MSG'
    merge.write_bytes(b'peer')
    refused()
    merge.unlink()
    git('update-ref', 'REBASE_HEAD', original.strip())
    refused()
    git('update-ref', '-d', 'REBASE_HEAD')
    git('update-ref', 'ORIG_HEAD', onto.strip())
    refused()
    git('update-ref', 'ORIG_HEAD', original.strip())
    git('read-tree', 'main')
    refused()
    git('read-tree', 'HEAD')
    subprocess.run([TOOLS[1], 'rebase', '--continue'], cwd=root, env=r.env, capture_output=True,
                   check=True, timeout=15)
    assert not journal.exists() and git('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert git('rev-parse', 'HEAD', 'main', 'ORIG_HEAD') == onto+onto+original
    assert git('status', '--porcelain') == b''
    git('fsck', '--strict')


def check_noop_footer(base, trace, r, args, events):
    # A custom comment footer is still part of the exact interrupted-program proof.
    root = shutil.copytree(r.root, base/'repo')
    options = ['-c', 'core.commentString=//', '-c', 'rebase.missingCommitsCheck=error']
    command = [args[0], *options, *args[1:]]
    site = next(e for e in events if e[0] == 'close' and e[2] == '.git/rebase-merge/msgnum.lock')
    p, _ = io_errors.run(trace, base, root, command, r.env, b'', (*site, errno.EIO), 'rebase-ff')
    assert p.returncode == 128, p
    journal = root/'.git/rebase-merge'
    backup = journal/'git-rebase-todo.backup'
    saved = backup.read_bytes()
    assert saved.startswith(b'noop\n\n// Rebase ') and b"// Do not remove any line. Use 'drop'" in saved
    assert (journal/'done').read_bytes() == b'noop\n' and not (journal/'msgnum').exists()
    resume = [args[0], *options, 'rebase', '--continue']
    for damaged in (saved.replace(b'//', b'#'), saved.replace(b'// Do not', b'// Do')):
        backup.write_bytes(damaged)
        before = snapshot(r.git, base, r.env, r.algo, raw=True)
        p = subprocess.run(resume, cwd=root, env=r.env, capture_output=True, timeout=15)
        assert p.returncode == 1 and b'no commits parsed' in p.stderr, p
        assert snapshot(r.git, base, r.env, r.algo, raw=True) == before
    backup.write_bytes(saved)
    subprocess.run(resume, cwd=root, env=r.env, capture_output=True, check=True, timeout=15)
    assert not journal.exists()
    tip = subprocess.check_output([r.git, 'rev-parse', 'HEAD', 'main'], cwd=root, env=r.env, timeout=15)
    assert tip == r.setup('rev-parse', 'topic')*2
    subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, capture_output=True, check=True, timeout=15)


def check_retry(base, trace, kind):
    # Fault the first done publication, not the later retirement lock.
    r = Repo(base, TOOLS[0], kind)
    divergence(r, True)
    r.setup('reset', '-q', '--hard', 'HEAD~')
    original = r.setup('rev-parse', 'HEAD')
    args = [TOOLS[1], 'rebase', 'topic']
    # Both runs must encounter the same stale index, regardless of copy time.
    os.utime(r.root/'file', (1700000000, 1700000000))
    trial = shutil.copytree(r.root, base/'trial')
    p, events = io_errors.run(trace, base, trial, args, r.env, b'', None, 'rebase-ff')
    p.check_returncode()
    check_noop_counter(base/'counter', trace, r, args, events)
    check_noop_footer(base/'footer', trace, r, args, events)
    site = next(e for e in events if e[0] == 'close' and e[2].endswith('/done.lock'))
    p, _ = io_errors.run(trace, base, r.root, args, r.env, b'', (*site, errno.EIO), 'rebase-ff')
    assert p.returncode == 128 and r.setup('rev-parse', 'main') == original
    backup = r.root/'.git/rebase-merge/git-rebase-todo.backup'
    saved = backup.read_bytes()
    assert saved.startswith(b'noop\n')
    backup.write_bytes(b'pick HEAD\n')
    assert r.call(TOOLS[1], ['rebase', '--continue'])[0] and r.setup('rev-parse', 'main') == original
    backup.write_bytes(saved)
    assert not r.call(TOOLS[1], ['rebase', '--continue'])[0] and not backup.parent.exists()
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert r.setup('rev-parse', 'main') == r.setup('rev-parse', 'topic')

    r.setup('reset', '-q', '--hard', 'HEAD~')
    r.write('file', b'local edit\n')
    args = ['merge', '--autostash', 'topic']
    assert not r.call(TOOLS[1], args)[0] and r.setup('ls-files', '-u')
    before = r.state()
    code, _, err = r.call(TOOLS[1], args)
    assert code and b'git stash list' in err and r.state() == before, err
    assert r.setup('show', 'stash:file') == b'local edit\n'

    # A failed pop can restore only the tracked half. Recovery must survive a newer stash.
    r.setup('reset', '-q', '--hard', 'HEAD')
    r.write('file', b'saved\n')
    r.write('extra', b'untracked edit\n')
    r.setup('stash', 'push', '-qu')
    oid = r.setup('rev-parse', 'stash').strip()
    r.write('extra', b'peer\n')
    code, _, err = r.call(TOOLS[1], ['stash', 'pop', '-q'])
    assert code and b'stash@{0} (entry kept)' in err and b'git stash apply ' + oid in err, err
    assert (r.root/'extra').read_bytes() == b'peer\n' and (r.root/'file').read_bytes() == b'saved\n'
    r.setup('stash', 'push', '-qu')
    assert r.setup('rev-parse', 'stash@{1}').strip() == oid
    assert not r.call(TOOLS[1], ['stash', 'apply', oid.decode()])[0]
    assert (r.root/'file').read_bytes() == b'saved\n' and (r.root/'extra').read_bytes() == b'untracked edit\n'

    for command in ('cherry-pick', 'revert'):
        for event in ('prepare-commit-msg', 'preparing', 'committed', 'post-commit', 'cleanup'):
            check_replay_checkout(base/command/event, kind, command, event)
        if kind.endswith('-files'):
            check_replay_checkout(base/command/'prepared', kind, command, 'prepared')
        for action in ('--skip', '--continue'):
            check_torn_receipt(base/command/action, kind, command, action)
    for name in ('rebase', 'apply', 'cherry-pick', 'revert'):
        check_replay_locks(base/'locks'/name, kind, name)
    for backend in ('rebase', 'apply'):
        for event in ('post-rewrite', 'reference-transaction'):
            check_changed_checkout(base/backend/event, kind, backend, event)
        check_changed_checkout(base/backend/'abort', kind, backend, 'reference-transaction', '--abort')
        if kind.endswith('-files'):
            check_return_lock(base/backend/'return', kind, backend)
        for action in ('--abort', '--skip'):
            check_reattach(base/backend/action, kind, backend, action)
        check_reattach(base/backend/'detached', kind, backend, '--abort', detached=True)
        for event in ('veto', 'pass', 'tip'):
            check_saved_hook(base/backend/event, kind, backend, event)
        for event in ('replace', 'remove', 'lock', 'rewrite', 'insert'):
            check_saved_receipt(base/backend/event, kind, backend, event)
        check_saved_retirement(base/backend/'retire', kind, backend)
        check_saved_identity(base/backend/'identity', kind, backend)
        for action in ('--abort', '--continue', '--skip'):
            check_rebase_redirect(base/backend/'redirect'/action, kind, action, backend)
    for event in ('pre-orig', 'orig', 'detach', 'detached', 'pick', 'picked', 'finish', 'symbolic', 'return',
                  'update', 'label'):
        check_rebase_redirect(base/'redirect'/event, kind, event)
    for event in UPDATE_EVENTS:
        check_update_reservation(base/'update'/event, kind, event)
    for event in ('same', 'same-create', 'same-symbolic', 'same-race', 'create', 'replace', 'symbolic', 'alias', 'abort'):
        check_rebase_origin(base/'origin'/event, kind, event)
    check_checkout_hook(base/'checkout', kind)
    check_reword_draft(base/'reword-draft', kind)
    check_reword_draft(base/'reword-publication', kind, trace)
    for event in ('preparing', 'committed', 'lock', 'staged'):
        check_forward_checkout(base/'pick-forward'/event, kind, event)
    for event in ('prepare-commit-msg', 'prepared', 'committed', 'post-commit', 'delete', 'edited', 'drop', 'auto',
                  'edited-head', 'drop-head'):
        check_replay_marker(base/'pick-marker'/event, kind, event)
    for command in ('cherry-pick', 'revert'):
        check_resolution_draft(base/'resolution'/command, kind, command)
    if TOOLS[0] != TOOLS[1]:
        check_exhausted_draft(base/'exhausted', kind)
        check_template_draft(base/'template', trace, kind)
        check_resume_draft(base/'resume-draft', trace, kind)
        check_direct_rebase_draft(base/'direct-draft', trace, kind)
        check_private_joins(base/'private-joins', kind)
        check_branch_resets(base/'branch-resets', kind)
        check_spine_resets(base/'spine-resets', kind)
        check_reset_targets(base/'reset-targets', kind)
        check_graph_reload(base/'graph-reload', kind)
        check_graph_worktree(base/'graph-worktree', kind)
        check_graph_ownership(base/'graph-ownership', kind)
        check_rebase_publication(base/'published-refs', kind)
        check_label_history(base/'label-history', kind)
        check_update_history(base/'update-history', kind)
        check_root_checkpoint(base/'root-checkpoint', kind)
        check_generated_labels(base/'generated-labels', kind)
        check_instruction_format(base/'instructions', kind)
        check_graph_exec(base/'graph-exec', kind)
        check_graph_updates(base/'graph-updates', kind)
        check_graph_dates(base/'graph-dates', kind)
        check_signer_headers(base/'signer-headers', kind)
        check_verifier_peer(base/'verifier-peer', kind)
        check_verifier_paths(base/'verifier-paths', kind)
        check_lock_excerpt(base/'lock-excerpt', kind)
        check_step_draft(base/'step-draft', kind)
    check_replay_input(base/'replay-input', kind)
    for target in ('HEAD', 'topic'):
        check_local_upstream(base/('upstream-'+target), kind, target)
    for event in ('editor', 'current', 'forward'):
        check_saved_hook(base/event, kind, 'rebase', event)
    check_apply_receipts(base/'apply', kind)
    check_apply_opening(base/'apply-opening', trace, kind)
    check_interrupted_apply(base/'apply-interrupted', trace, kind)
    check_apply_peers(base/'apply-peers', kind)
    check_apply_rewrite_receipt(base/'apply-rewrite', kind)
    check_rebase_opening(base/'opening', trace, kind)
    check_rescheduled_pick(base/'rescheduled', trace, kind)
    check_lost_pick(base/'lost-pick', trace, kind)
    check_program_gap(base/'program-gap', trace, kind)
    check_interactive_progress(base/'interactive-progress', trace, kind)
    check_replay_progress(base/'replay-progress', trace, kind)
    check_apply_publication(base/'published', trace, kind)
    check_branch_publication(base/'branch-published', trace, kind)
    check_branch_publication(base/'mail-published', trace, kind, 'apply')
    check_late_apply_head(base/'late-apply', kind)
    check_replay_messages(base/'messages', kind)
    check_late_message_lock(base/'late-message', kind)
    check_message_lock(base/'skip', kind, '--skip')
    check_message_lock(base/'continue', kind, '--continue')
    check_promised_refusal(base/'promised', kind)
    check_pending_merge_locks(base/'merge', kind, False)
    check_pending_merge_locks(base/'conflict', kind, True)
    if kind.endswith('-files'):
        check_pop_drop_lock(base/'drop', kind)
        check_attached_skip(base/'detach', trace, kind)
    else:
        check_rebase_compaction(base/'compaction', trace, kind)


def check_rebase_compaction(base, trace, kind):
    seed = overlap.Repo(base/'seed', TOOLS[0], {}, True, algorithm=kind.split('-')[0])
    seed.git('switch -qc source')
    (seed.root/'note').write_bytes(b'input\n')
    seed.git('add note')
    seed.git('commit -qm incoming')
    seed.git('switch -q main')
    (seed.root/'note').write_bytes(b'other\n')
    seed.git('add note')
    seed.git('commit -qm changed')
    assert seed.run('rebase source').returncode == 1
    (seed.root/'note').write_bytes(b'resolved\n')
    seed.git('add note')
    old, original = seed.oid(), seed.oid('main')

    def run(name, site=None):
        r = overlap.Repo(base/name, TOOLS[1], {}, True, seed=seed)
        args = [TOOLS[1], 'rebase', '--continue']
        p, events = io_errors.run(trace, r.base, r.root, args, r.env, b'', site, 'rebase')
        return r, p, events

    clean, p, events = run('clean')
    p.check_returncode()
    # First publish detached HEAD, then compact a range ending in that generation.
    links = [i for i, (op, _, path) in enumerate(events) if op == 'link' and path.endswith('.ref')]
    first, last = (events[i][2].split('/')[-1].split('-')[:2] for i in links[:2])
    assert first[0] == first[1] == last[1] and last[0] < last[1], (first, last)
    site = next(e for e in reversed(events[links[0]:links[1]]) if e[0] == 'write' and e[2] == '.git/reftable/tmp')
    warning = f'HEAD was updated to {clean.oid()} (previously {old}); do not retry'.encode()
    for fault in (errno.EIO, errno.ENOSPC):
        r, p, _ = run(str(fault), (*site, fault))
        assert p.returncode == 128 and p.stderr.count(warning) == 1 and b'compaction failed' in p.stderr, p.stderr
        assert r.oid() == clean.oid() and r.oid('main') == original and r.oid('HEAD@{1}') == old
        assert (r.dot/'rebase-merge').is_dir() and r.git('show :note') == b'resolved'
        r.git('fsck --full --strict')


def check_attached_skip(base, trace, kind):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, 'detach')
    original = r.setup('rev-parse', 'main')
    _, _, events = run(base/'probe', trace, r, TOOLS[1], args, data)
    site = next(e for e in events if e[1] == '.git/HEAD.lock')
    root, code, _ = run(base/'failed', trace, r, TOOLS[1], args, data, (*site, 'error'))
    assert code == 128 and (root/'.git/HEAD').read_bytes() == b'ref: refs/heads/main\n'
    for i, tool in enumerate(TOOLS):
        dest = base/str(i)
        code, _, err = recover(dest, root, r, 'rebase', 'skip', tool)
        assert not code and not (dest/'repo/.git/rebase-merge').exists(), err
        assert (dest/'repo/.git/HEAD').read_bytes() == b'ref: refs/heads/main\n'
        assert (dest/'repo/file').read_bytes() == b'main\n'
        result = subprocess.run([r.git, 'rev-parse', 'HEAD'], cwd=dest/'repo', env=r.env, capture_output=True, check=True)
        assert result.stdout == original


def check_replay_locks(base, kind, name):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, name)
    assert r.call(TOOLS[0], args, data)[0] == 1
    r.write('file', b'resolution\n')
    r.setup('add', 'file')
    locks = ['MERGE_LABELS', 'MERGE_HEAD', 'MERGE_MODE', 'MERGE_MSG']
    if args[0] == 'rebase':
        locks.append('REBASE_HEAD')
    if kind.endswith('-files'):
        branch = 'topic' if args[0] == 'rebase' else 'main'
        locks += ['AUTO_MERGE', 'refs/heads/' + branch]
    else:
        locks.append('reftable/tables.list')
    for path in locks:
        lock = r.root/'.git'/(path + '.lock')
        with lock.open('xb') as peer:
            peer.write(b'foreign')
        inode = lock.stat().st_ino
        before = r.state(raw=True)
        for action in ('--skip', '--abort', '--continue'):
            code, _, err = r.call(TOOLS[1], [args[0], action])
            assert code and lock.name.encode() in err and action.encode() in err, (name, action, path, err)
            assert lock.stat().st_ino == inode and lock.read_bytes() == b'foreign'
            assert r.state(raw=True) == before, (name, action, path)
        lock.unlink()
    code, _, err = r.call(TOOLS[1], [args[0], '--continue'])
    assert not code and not r.setup('status', '--porcelain'), err
    assert (r.root/'file').read_bytes() == b'resolution\n'
    assert (r.root/'three').exists() == (name != 'revert')
    r.setup('fsck', '--strict')


UPDATE_EVENTS = ('editor', 'identical', 'removed', 'edit-todo', 'exec', 'post', 'preparing', 'committed',
                 'worktree', 'reservation', 'late-reservation', 'bisect', 'redirect', 'self', 'missing',
                 'incomplete', 'unexpected')


def check_update_reservation(base, kind, event):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    r.setup('branch', 'mid')
    r.setup('branch', 'tail')
    old = r.setup('rev-parse', 'mid')
    args = ['rebase', '--update-refs', 'topic']
    path = r.root/'.git/rebase-merge/update-refs'
    change = 'echo foreign >.git/rebase-merge/update-refs'
    if event in ('missing', 'incomplete', 'unexpected'):
        commands = ['break', 'update-ref refs/heads/mid']
        if event == 'incomplete':
            commands.reverse()
        r.env['GIT_SEQUENCE_EDITOR'] = 'printf "%s\\n" ' + ' '.join('"'+s+'"' for s in commands) + ' >"$1"; :'
        assert r.call(TOOLS[0], ['rebase', '-i', '--update-refs', 'topic'])[0] == 0
        if event == 'missing':
            path.unlink()
            r.setup('update-ref', 'refs/heads/mid', 'main^')
        else:
            after = b'0'*len(old.strip())+b'\n' if event == 'incomplete' else r.setup('rev-parse', 'topic')
            path.write_bytes(b'refs/heads/mid\n'+old+after)
        before = r.state(raw=True)
        code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
        assert code and event.encode()+b' update-ref' in err and r.state(raw=True) == before, err
        if event == 'missing':
            peer = r.setup('rev-parse', 'mid')
            r.env['GIT_SEQUENCE_EDITOR'] = ':'
            code, _, err = r.call(TOOLS[1], ['rebase', '--edit-todo'])
            assert code and b'missing update-ref reservation' in err and not path.exists(), err
            assert r.call(TOOLS[1], ['rebase', '--continue'])[0] and r.setup('rev-parse', 'mid') == peer
        r.setup('fsck', '--full', '--strict')
        return
    if event in ('editor', 'identical', 'removed', 'edit-todo'):
        if event == 'edit-todo':
            r.env['GIT_SEQUENCE_EDITOR'] = 'printf "break\\nupdate-ref refs/heads/mid\\n" >"$1"; :'
            assert r.call(TOOLS[0], ['rebase', '-i', '--update-refs', 'topic'])[0] == 0
            args = ['rebase', '--edit-todo']
            change += ' && echo noop >"$1"'
        else:
            args.insert(1, '-i')
        if event == 'identical':
            change = 'cp .git/rebase-merge/update-refs .git/copy && mv .git/copy .git/rebase-merge/update-refs'
        if event == 'removed':
            change = 'rm .git/rebase-merge/update-refs'
        r.env['GIT_SEQUENCE_EDITOR'] = change + '; :'
    elif event == 'exec':
        args[1:1] = ['--exec', change]
    elif event != 'self':
        hook = 'post-rewrite'
        if event in ('worktree', 'reservation', 'late-reservation'):
            r.setup('worktree', 'add', '--detach', '-q', '../peer', 'mid')
            if event == 'worktree':
                change = 'git -C ../peer symbolic-ref HEAD refs/heads/mid'
            else:
                change = ('mkdir .git/worktrees/peer/rebase-merge && '
                          'echo refs/heads/mid >.git/worktrees/peer/rebase-merge/update-refs')
        if event == 'bisect':
            change = 'touch .git/BISECT_LOG && echo mid >.git/BISECT_START'
        if event == 'redirect':
            change = 'git symbolic-ref HEAD refs/heads/topic'
        if event in ('preparing', 'committed', 'late-reservation', 'redirect'):
            hook = 'reference-transaction'
            phase = 'committed' if event == 'committed' else 'preparing'
            change = f'test "$1" = {phase} && grep -q " refs/heads/mid$" || exit 0\n' + change
        r.write('.git/hooks/'+hook, ('#!/bin/sh\n'+change+'\n').encode()).chmod(0o755)
    code, _, err = r.call(TOOLS[1], args)
    head = r.setup('rev-parse', 'main')
    assert (code == 0) == (event == 'self'), (event, code, err)
    assert path.exists() == (event not in ('self', 'removed')), (event, err)
    if event in ('editor', 'edit-todo', 'exec', 'post', 'preparing', 'committed'):
        assert path.read_bytes() == b'foreign\n', (event, err)
    if event in ('identical', 'removed', 'editor', 'edit-todo'):
        assert b'update-refs changed' in err and head == old, (event, err)
    if event == 'redirect':
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/topic\n'
    if event == 'committed':
        assert b'refs/heads/mid was updated to '+head.strip() in err and b'do not retry' in err
    if event == 'worktree':
        assert r.setup('-C', '../peer', 'symbolic-ref', 'HEAD') == b'refs/heads/mid\n'
    if event in ('reservation', 'late-reservation'):
        assert (r.root/'.git/worktrees/peer/rebase-merge/update-refs').read_bytes() == b'refs/heads/mid\n'
    published = ('self', 'committed')
    independent = ('self', 'worktree', 'reservation', 'late-reservation', 'bisect')
    if event in published + independent:
        assert head != old, (event, err)
    assert r.setup('rev-parse', 'mid') == (head if event in published else old)
    assert r.setup('rev-parse', 'tail') == (head if event in independent else old), (event, err)
    assert not path.with_suffix('.lock').exists()
    r.setup('fsck', '--full', '--strict')


def check_rebase_origin(base, kind, event):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, event == 'abort')
    args = ['rebase', 'topic']
    if event.startswith('same'):
        old = r.setup('rev-parse', 'main')
        if event == 'same-create':
            r.setup('update-ref', '-d', 'ORIG_HEAD')
        else:
            r.setup('update-ref', 'ORIG_HEAD', 'main~')
        command = (b'git symbolic-ref ORIG_HEAD refs/heads/main' if event == 'same-symbolic'
                   else b'git -c core.hooksPath=/dev/null update-ref ORIG_HEAD main')
        r.write('.git/hooks/pre-rebase', b'#!/bin/sh\n'+command+b'\n').chmod(0o755)
        if event == 'same-race':
            r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = preparing && grep -q ' ORIG_HEAD$' && mkdir .git/fired 2>/dev/null || exit 0
git update-ref ORIG_HEAD topic
''').chmod(0o755)
        code, _, err = r.call(TOOLS[1], args)
        if event == 'same-race':
            assert code and b'ORIG_HEAD' in err and (r.root/'.git/fired').is_dir(), err
            assert r.setup('rev-parse', 'ORIG_HEAD') == r.setup('rev-parse', 'topic')
            assert r.setup('rev-parse', 'main') == old
        elif event == 'same-symbolic':
            assert code and b'symbolic ORIG_HEAD' in err and not (r.root/'.git/rebase-merge').exists(), err
            assert r.setup('symbolic-ref', 'ORIG_HEAD') == b'refs/heads/main\n'
            assert r.setup('rev-parse', 'main') == old
        else:
            assert not code and r.setup('rev-parse', 'ORIG_HEAD') == old, err
            assert r.setup('rev-parse', 'main^') == r.setup('rev-parse', 'topic')
            assert not r.setup('status', '--porcelain') and not (r.root/'.git/rebase-merge').exists()
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        r.setup('fsck', '--strict')
        return
    if event == 'abort':
        assert r.call(TOOLS[0], args)[0] == 1
        r.setup('branch', 'peer', 'main')
        r.setup('symbolic-ref', 'refs/heads/main', 'refs/heads/peer')
        args = ['rebase', '--abort']
    elif event == 'alias':
        r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/main')
        args.append('alias')
    elif event == 'symbolic':
        r.setup('symbolic-ref', 'ORIG_HEAD', 'refs/heads/topic')
    else:
        if event == 'replace':
            r.setup('update-ref', 'ORIG_HEAD', 'main~')
        else:
            r.setup('update-ref', '-d', 'ORIG_HEAD')
        r.write('.git/hooks/pre-rebase', b'#!/bin/sh\ngit update-ref ORIG_HEAD topic\n').chmod(0o755)
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], args)
    assert code, (event, err)
    if event in ('create', 'replace'):
        assert r.setup('rev-parse', 'ORIG_HEAD') == r.setup('rev-parse', 'topic')
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert b'ORIG_HEAD changed' in err and not (r.root/'.git/rebase-merge').exists(), err
        assert r.setup('status', '--porcelain') == b'' and (r.root/'file').read_bytes() == b'main\n'
    else:
        assert r.state(raw=True) == before, (event, err)
    r.setup('fsck', '--full', '--strict')


def check_rebase_redirect(base, kind, event, backend=None):
    r = Repo(base, TOOLS[0], kind)
    if backend:
        args, data = series(r, backend)
        assert r.call(TOOLS[0], args, data)[0] == 1
        if event == '--continue':
            r.write('file', b'resolution\n')
            r.setup('add', 'file')
        args = ['rebase', event]
        branch = 'topic'
    else:
        divergence(r, event == 'label')
        args = ['rebase', 'topic']
        branch = 'main'
        if event == 'label':
            assert r.call(TOOLS[0], ['rebase', '--rebase-merges', 'topic'])[0] == 1
            args = ['rebase', '--quit']
        if event == 'update':
            r.setup('branch', 'mid')
            r.setup('branch', 'tail')
            args.insert(1, '--update-refs')
    old = r.setup('rev-parse', branch)
    log = r.setup('reflog', 'show', '--format=%H', branch)
    onto = r.setup('rev-parse', 'topic').strip()
    phase = b'committed' if event in ('orig', 'detached', 'picked') else b'preparing'
    pattern = {
        'pre-orig': b' ORIG_HEAD', 'orig': b' ORIG_HEAD', 'detach': b' '+onto+b' HEAD', 'detached': b' '+onto+b' HEAD',
        'pick': b'^'+onto+b' .* HEAD', 'picked': b'^'+onto+b' .* HEAD',
        'finish': b' refs/heads/main', 'symbolic': b' refs/heads/main', 'return': b' ref:refs/heads/main HEAD',
        'update': b' refs/heads/mid', 'label': b' refs/rewritten/onto', '--abort': b' refs/heads/topic',
        '--continue': b' HEAD', '--skip': b' HEAD',
    }[event]
    replace = {'symbolic': 'refs/heads/main', 'update': 'refs/heads/mid', 'label': 'refs/rewritten/onto'}.get(event)
    if event == 'pre-orig':
        r.setup('update-ref', '-d', 'ORIG_HEAD')
    if replace:
        # A direct ref and a symbolic ref to the same commit are not interchangeable.
        r.setup('tag', 'original', replace)
        action = b'git symbolic-ref '+replace.encode()+b' refs/tags/original'
    elif event == 'return':
        action = b'git update-ref refs/heads/main topic'
    else:
        action = b'git update-ref refs/heads/peer HEAD && git symbolic-ref HEAD refs/heads/peer'
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = %s && grep -q '%s$' && mkdir .git/fired 2>/dev/null || exit 0
%s && git rev-parse HEAD >.git/fired/head
''' % (phase, pattern, action)).chmod(0o755)
    code, _, err = r.call(TOOLS[1], args)
    fired = r.root/'.git/fired/head'
    assert code and fired.is_file(), (event, backend, code, err)
    if replace:
        assert r.setup('symbolic-ref', replace) == b'refs/tags/original\n', err
        if event == 'update':
            assert r.setup('rev-parse', 'tail') == r.setup('rev-parse', 'main') != old
    elif event == 'return':
        assert r.setup('rev-parse', 'main').strip() == onto
        assert r.call(TOOLS[0], ['symbolic-ref', '-q', 'HEAD'])[0] == 1
    else:
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n', err
        assert r.setup('rev-parse', 'peer') == fired.read_bytes()
        assert r.setup('reflog', 'show', '--format=%H', 'peer') == fired.read_bytes()
        assert r.setup('rev-parse', branch) == old and r.setup('reflog', 'show', '--format=%H', branch) == log
        if event == 'pre-orig':
            assert r.call(TOOLS[0], ['rev-parse', '--verify', 'ORIG_HEAD'])[0]
        if event in ('detached', 'picked'):
            assert fired.read_bytes().strip() in err and b'Do not replay' in err, err
    journal = r.root/'.git'/('rebase-apply' if backend == 'apply' else 'rebase-merge')
    assert journal.is_dir() and not list((r.root/'.git').rglob('*.lock')), (event, err)
    r.setup('fsck', '--full', '--strict')


def check_return_lock(base, kind, backend):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, backend)
    original = r.setup('rev-parse', 'topic')
    r.write('one', b'private edit\n')
    args.insert(1, '--autostash')
    assert r.call(TOOLS[0], args, data)[0] == 1
    r.write('.git/hooks/post-rewrite', b'#!/bin/sh\nset -C\nprintf peer >.git/HEAD.lock\n').chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--skip'])
    assert code and b'HEAD.lock' in err and b'Applied autostash' not in err, err
    assert (r.root/'.git/HEAD.lock').read_bytes() == b'peer'
    assert (r.root/'one').read_bytes() == b'first\n'
    # Merge runs the hook after publishing the branch, apply runs it before.
    assert (r.setup('rev-parse', 'topic') == original) == (backend == 'apply')
    journal = r.root/'.git'/('rebase-apply' if backend == 'apply' else 'rebase-merge')
    saved = (journal/'autostash').read_text().strip()
    assert r.setup('show', saved + ':one') == b'private edit\n'
    r.setup('fsck', '--strict')


def check_changed_checkout(base, kind, backend, event, action='--skip'):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, backend)
    original = r.setup('rev-parse', 'topic')
    r.write('one', b'private edit\n')
    args.insert(1, '--autostash')
    assert r.call(TOOLS[0], args, data)[0] == 1
    journal = r.root/'.git'/('rebase-apply' if backend == 'apply' else 'rebase-merge')
    saved = (journal/'autostash').read_bytes()
    # Change the symbolic target without changing the object ID, including
    # between publishing the topic branch and reattaching HEAD.
    hook = b'#!/bin/sh\n'
    if event == 'reference-transaction':
        hook += b'test "$1" = committed && grep -q " refs/heads/topic$" || exit 0\n'
    hook += b'git update-ref refs/heads/peer HEAD && git symbolic-ref HEAD refs/heads/peer\n'
    r.write('.git/hooks/' + event, hook).chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', action])
    assert code and b'HEAD changed' in err and b'Applied autostash' not in err, err
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
    peer = r.setup('rev-parse', 'peer')
    published = action == '--skip' and (event == 'reference-transaction' or backend == 'rebase')
    assert r.setup('rev-parse', 'topic') == (peer if published else original)
    assert (journal/'autostash').read_bytes() == saved and (r.root/'one').read_bytes() == b'first\n'
    if published:
        before = r.state(raw=True)
        code, _, err = r.call(TOOLS[1], ['rebase', '--abort'])
        assert code and b'already points at HEAD' in err and r.state(raw=True) == before, err
    code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
    assert not code and not journal.exists() and r.setup('rev-parse', 'peer') == peer, err
    assert r.setup('rev-parse', 'stash').strip() == saved.strip()
    assert r.setup('show', 'stash:one') == b'private edit\n'
    r.setup('fsck', '--strict')


def check_replay_input(base, kind):
    r = Repo(base, TOOLS[0], kind)
    series(r, 'rebase')
    r.setup('switch', '-q', 'main')
    r.setup('reset', '--hard', 'topic~3')
    first = r.setup('rev-parse', 'topic~2')
    # An empty tag group is valid. Put a non-commit after a usable tip in the group.
    r.setup('tag', 'set/a', 'topic~1')
    r.setup('tag', 'set/tree', 'topic^{tree}')
    before = r.state(raw=True)
    for tail in (b'bad\0name\n', b'--tags\n', b'--\nfile\n', b'unknown\n', b'--glob=refs/tags/set/*\n'):
        code, _, err = r.call(TOOLS[1], ['cherry-pick', '--ff', '--stdin'], first + tail)
        assert code and r.state(raw=True) == before, (tail, err)
    r.setup('fsck', '--strict')


def check_local_upstream(base, kind, target):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    r.setup('branch', 'local', target)
    r.setup('tag', 'local', 'topic')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'local')
    r.write('file', b'private edit\n')
    os.utime(r.root/'file', (1700000000, 1700000000))
    r.setup('add', 'file')

    def peer():
        name = 'refs/heads/local'
        return r.setup('rev-parse', name), r.setup('reflog', 'show', '--format=%H %gs', name)

    original = peer()
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], ['rebase', '--autostash'])
    assert code == 128 and b'Ambiguous refname' in err and r.state(raw=True) == before, (target, err)
    args = ['-c', 'core.warnAmbiguousRefs=false', 'rebase']
    # Pin the index against Git's optional stat refresh on staged refusal.
    lock = r.write('.git/index.lock', b'peer')
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], args)
    assert code == 1 and r.state(raw=True) == before, (target, err)
    assert original[1] and peer() == original
    lock.unlink()
    code, _, err = r.call(TOOLS[1], args+['--autostash'])
    assert code == 0 and r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic'), (target, err)
    assert (r.root/'file').read_bytes() == b'private edit\n' and peer() == original
    r.setup('fsck', '--strict')


def check_replay_checkout(base, kind, command, event):
    r = Repo(base, TOOLS[0], kind)
    series(r, 'rebase')
    pick = command == 'cherry-pick'
    r.setup('switch', '-q', 'main')
    r.setup('reset', '--hard', 'topic~3' if pick else 'topic')
    old = r.setup('rev-parse', 'HEAD')
    late = event in ('committed', 'post-commit')
    hook = event
    script = b'#!/bin/sh\nset -e\n'
    if event == 'prepared':
        # The files backend already holds HEAD.lock; simulate a non-cooperating writer.
        r.setup('branch', 'peer')
        hook = 'reference-transaction'
        script += b'''test "$1" = prepared && grep -q ' refs/heads/main$' || exit 0
git reflog show --format='%H %gs' peer >peer-log
echo 'ref: refs/heads/peer' >.git/HEAD
git rev-parse HEAD >redirected
exit 0
'''
    elif event in ('preparing', 'committed', 'cleanup'):
        hook = 'reference-transaction'
        phase, ref = {'preparing': ('preparing', 'HEAD'), 'committed': ('committed', 'refs/heads/main'),
                      'cleanup': ('committed', 'REBASE_HEAD')}[event]
        script += f'''test "$1" = {phase} && grep -q ' {ref}$' || exit 0\n'''.encode()
    # The hook creates its peer at exactly the observed tip, even after publication.
    script += b'''test ! -f redirected || exit 0
git -c core.hooksPath=/dev/null branch peer HEAD
git reflog show --format='%H %gs' peer >peer-log
git -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/peer
git rev-parse HEAD >redirected
'''
    r.write('.git/hooks/'+hook, script).chmod(0o755)
    code, _, err = r.call(TOOLS[1], [command, 'topic~3..topic'])
    assert code == 128 and b'HEAD changed' in err, err
    peer = (r.root/'redirected').read_bytes()
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
    assert r.setup('rev-parse', 'main') == peer == r.setup('rev-parse', 'peer')
    assert r.setup('reflog', 'show', '--format=%H %gs', 'peer') == (r.root/'peer-log').read_bytes()
    if late:
        assert peer != old and r.setup('rev-parse', 'main^') == old
        assert old.strip() in err and peer.strip() in err and b'do not retry' in err, err
    else:
        assert peer == old and b'do not retry' not in err, err
    seq = r.root/'.git/sequencer'
    assert (seq/'head').read_bytes() == (seq/'abort-safety').read_bytes() == old
    if event != 'cleanup':
        todo = (seq/'todo').read_bytes().splitlines()
        assert len(todo) == 3 and todo[0].endswith(b' first' if pick else b' third'), todo
    assert (r.root/'file').read_bytes() == (b'base\n' if pick else b'second\n')
    if event == 'cleanup':
        assert (r.root/'one').exists() == (not pick) and (r.root/'three').exists() == (not pick)
    r.setup('fsck', '--strict')


def check_exhausted_draft(base, kind):
    from scenarios.sequence import AUTO_FULL
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    r.setup('config', 'core.commentChar', 'auto')
    tip = r.setup('rev-parse', 'HEAD')
    draft = r.root/'.git/COMMIT_EDITMSG'
    r.write('.git/hooks/pre-commit', b'#!/bin/sh\necho peer >.git/COMMIT_EDITMSG\n').chmod(0o755)
    for existing in (True, False):
        if not existing:
            draft.unlink()
        code, out, _ = r.call(TOOLS[1], ['commit', '--allow-empty', '-e', '-m', AUTO_FULL.decode()])
        assert code == 128 and not out and draft.read_bytes() == b'peer\n'
        assert r.setup('rev-parse', 'HEAD') == tip and not draft.with_name('COMMIT_EDITMSG.lock').exists()


def check_template_draft(base, trace, kind):
    for command in ('commit', 'cherry-pick', 'revert'):
        for event in ('pre', 'create', 'replace', 'remove'):
            trial = base/command/event
            r = Repo(trial, TOOLS[0], kind)
            divergence(r, True)
            git = r.root/'.git'
            draft = git/'COMMIT_EDITMSG'
            head = r.setup('rev-parse', 'HEAD')
            args = ['commit']
            if command != 'commit':
                assert r.call(TOOLS[0], [command, 'topic'])[0] == 1
                (git/'MERGE_MSG').unlink()
                args = [command, '--continue']
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            r.setup('config', 'commit.template', '.git/template')
            r.write('.git/template', b'title\n')
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\ntouch hook-ran\n').chmod(0o755)
            r.env['GIT_EDITOR'] = 'touch editor-ran; :'
            lock = draft.with_suffix('.lock')
            if event == 'pre':
                r.write('.git/hooks/pre-commit', b'#!/bin/sh\necho new >.git/template\necho peer >.git/COMMIT_EDITMSG\n').chmod(0o755)
                code, _, err = r.call(TOOLS[1], args)
                assert code == 128 and b'message changed' in err, (command, err)
                assert (git/'template').read_bytes() == b'new\n'
            else:
                if event == 'create':
                    draft.unlink()
                edit = draft.unlink if event == 'remove' else lambda: draft.write_bytes(b'peer\n')
                stopped_peer(trial, trace, r, [TOOLS[1], *args], 'after-create', lock, edit)
            assert not lock.exists() and not (r.root/'hook-ran').exists() and not (r.root/'editor-ran').exists()
            assert not draft.exists() if event == 'remove' else draft.read_bytes() == b'peer\n'
            assert r.setup('rev-parse', 'HEAD') == head and r.setup('show', ':file') == b'resolved\n'
            if command != 'commit':
                marker = 'CHERRY_PICK_HEAD' if command == 'cherry-pick' else 'REVERT_HEAD'
                assert r.setup('rev-parse', marker) == r.setup('rev-parse', 'topic')
            r.setup('fsck', '--strict')


def check_resume_draft(base, trace, kind):
    for command in ('merge', 'cherry-pick', 'revert', 'rebase', 'squash'):
        events = ['create', 'replace', 'remove']
        if command == 'merge':
            events += ['pre', 'same', 'source']
        for event in events:
            trial = base/command/event
            r = Repo(trial, TOOLS[0], kind)
            git = r.root/'.git'
            if command in ('rebase', 'squash'):
                args = rebase_draft(r, 'continue' if command == 'rebase' else command, AUTO_BODY)
            else:
                divergence(r, True)
                interrupted(r, command, 'topic')
                r.write('file', b'resolved\n')
                r.setup('add', 'file')
                args = [command, '--continue']
            head = r.setup('rev-parse', 'HEAD')
            branch = r.setup('rev-parse', 'main')
            draft = git/'COMMIT_EDITMSG'
            original = draft.read_bytes()
            lock = draft.with_suffix('.lock')
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\ntouch .git/prepared\n').chmod(0o755)
            r.env['GIT_EDITOR'] = 'touch .git/edited; :'
            if event in ('pre', 'same', 'source'):
                change = {'pre': 'echo peer >.git/COMMIT_EDITMSG',
                          'same': 'cp .git/COMMIT_EDITMSG .git/new && mv .git/new .git/COMMIT_EDITMSG',
                          'source': 'echo peer >.git/MERGE_MSG'}[event]
                hook = r.write('.git/hooks/pre-commit', ('#!/bin/sh\n'+change+'\n').encode())
                hook.chmod(0o755)
                code, _, err = r.call(TOOLS[1], args)
                assert code == 128 and b'message changed during replay' in err, (event, err)
                hook.unlink()
            else:
                if event == 'create':
                    draft.unlink()
                edit = draft.unlink if event == 'remove' else lambda: draft.write_bytes(b'peer\n')
                stopped_peer(trial, trace, r, [TOOLS[1], *args], 'after-create', lock, edit)
            assert not lock.exists() and not (git/'edited').exists() and not (git/'prepared').exists()
            assert r.setup('rev-parse', 'main') == branch
            if event == 'remove':
                assert not draft.exists()
            else:
                assert draft.read_bytes() == (original if event in ('same', 'source') else b'peer\n')
            if command == 'squash':
                # The preceding fast-forward already happened; only the amendment must be stopped.
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'main~')
                assert r.setup('show', ':more') == b'more\n'
                assert r.call(TOOLS[1], ['rebase', '--abort'])[0] == 0
                assert r.setup('rev-parse', 'HEAD') == head
                assert not draft.exists() if event == 'remove' else draft.read_bytes() == b'peer\n'
            else:
                assert r.setup('rev-parse', 'HEAD') == head
                assert r.setup('show', ':file') == (r.root/'file').read_bytes() == b'resolved\n'
                if command == 'rebase':
                    assert (git/'rebase-merge').is_dir()
                else:
                    marker = {'merge': 'MERGE_HEAD', 'cherry-pick': 'CHERRY_PICK_HEAD', 'revert': 'REVERT_HEAD'}[command]
                    assert r.setup('rev-parse', marker) == r.setup('rev-parse', 'topic')
                if event == 'source':
                    assert (git/'MERGE_MSG').read_bytes() == b'peer\n'
                # Save the peer's draft before explicitly resuming the outstanding resolution.
                if draft.exists():
                    draft.rename(git/'saved')
                r.env['GIT_EDITOR'] = ':'
                code, _, err = r.call(TOOLS[1], args)
                assert code == 0 and (git/'prepared').exists(), (command, event, err)
                assert r.setup('show', 'HEAD:file') == b'resolved\n'
                if event == 'source':
                    assert r.setup('log', '-1', '--format=%B') == b'peer\n\n'
            r.setup('fsck', '--strict')


def check_step_draft(base, kind):
    for command in ('cherry-pick', 'revert'):
        pick = command == 'cherry-pick'
        for mode in ['edit', 'prepare', 'empty', 'unused', 'lock'] + (['exhausted'] if pick else []):
            for hook in ('post-index-change', 'reference-transaction'):
                r = Repo(base/command/mode/hook, TOOLS[0], kind)
                divergence(r, False)
                if mode == 'exhausted':
                    r.setup('switch', '-q', 'topic')
                    r.setup('commit', '--amend', '--cleanup=verbatim', '-qm', AUTO_FULL.decode())
                    r.setup('switch', '-q', 'main')
                    r.setup('config', 'core.commentChar', 'auto')
                if mode == 'empty' or not pick:
                    r.setup('reset', '--hard', 'topic~' if mode == 'empty' and not pick else 'topic')
                git = r.root/'.git'
                head = r.setup('rev-parse', 'HEAD')
                draft = git/'COMMIT_EDITMSG'
                lock = draft.with_suffix('.lock')
                args = [command, 'topic']
                if mode in ('edit', 'lock', 'exhausted'):
                    args.insert(1, '-e')
                if mode == 'prepare':
                    r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\ntouch .git/prepared\n').chmod(0o755)
                r.env['GIT_EDITOR'] = 'touch .git/edited; :'
                r.write('.git/hooks/'+hook, b'''#!/bin/sh
if test ! -e .git/seen; then
    echo peer >.git/COMMIT_EDITMSG
    touch .git/seen
fi
''').chmod(0o755)
                if mode == 'lock':
                    lock.write_bytes(b'foreign\n')
                    before = r.state(raw=True)
                code, _, err = r.call(TOOLS[1], args)
                assert not (git/'edited').exists() and not (git/'prepared').exists()
                if mode == 'lock':
                    assert code == 128 and b'COMMIT_EDITMSG.lock' in err, err
                    assert r.state(raw=True) == before and not (git/'seen').exists()
                    assert lock.read_bytes() == b'foreign\n'
                else:
                    assert (git/'seen').exists() and not lock.exists() and draft.read_bytes() == b'peer\n'
                    if mode == 'unused':
                        assert code == 0 and r.setup('rev-parse', 'HEAD^') == head, err
                    else:
                        assert code == 128 and b'commit message changed before saving draft' in err, err
                        assert r.setup('rev-parse', 'HEAD') == head and (git/'MERGE_MSG').exists()
                        if pick:
                            assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == r.setup('rev-parse', 'topic')
                        assert (r.root/'topic').exists() == pick
                        assert bool(r.setup('ls-files', '--', 'topic')) == pick
                r.setup('fsck', '--strict')


def check_resolution_draft(base, kind, command):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, True)
    assert r.call(TOOLS[0], [command, 'topic'])[0] == 1
    git = r.root/'.git'
    head = r.setup('rev-parse', 'HEAD')
    marker = 'CHERRY_PICK_HEAD' if command == 'cherry-pick' else 'REVERT_HEAD'
    source = r.setup('rev-parse', marker)
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    (git/'MERGE_MSG').unlink()
    previous = (git/'COMMIT_EDITMSG').read_bytes()
    for name in ('MERGE_MSG', 'SQUASH_MSG', 'COMMIT_EDITMSG'):
        path = git/name
        if name == 'COMMIT_EDITMSG':
            path.unlink()
        path.symlink_to('peer')
        r.write('.git/peer', b'private\n')
        before = r.state(raw=True)
        code, _, err = r.call(TOOLS[1], [command, '--continue'])
        assert code == 128 and r.state(raw=True) == before, (name, err)
        path.unlink()
        r.write('.git/COMMIT_EDITMSG', previous)
        r.write('.git/hooks/pre-commit', b'#!/bin/sh\necho peer >.git/'+name.encode()+b'\n').chmod(0o755)
        code, _, err = r.call(TOOLS[1], [command, '--continue'])
        assert code == 128 and b'message changed during replay' in err, (name, err)
        assert path.read_bytes() == b'peer\n'
        assert r.setup('rev-parse', 'HEAD') == head and r.setup('rev-parse', marker) == source
        assert r.setup('show', ':file') == b'resolved\n' and not (git/'COMMIT_EDITMSG.lock').exists()
        if name != 'COMMIT_EDITMSG':
            assert (git/'COMMIT_EDITMSG').read_bytes() == previous
            path.unlink()
        (git/'hooks/pre-commit').unlink()
    r.setup('fsck', '--strict')


def check_replay_marker(base, kind, event):
    r = Repo(base, TOOLS[0], kind)
    series(r, 'rebase')
    r.setup('switch', '-q', 'main')
    mode = event.removesuffix('-head')
    r.setup('reset', '--hard', 'topic~2' if mode == 'drop' else 'topic~3')
    old = r.setup('rev-parse', 'HEAD')
    source = r.setup('rev-parse', 'topic~2')
    git = r.root/'.git'
    hook = event
    script = b'#!/bin/sh\nset -e\n'
    if event in ('prepared', 'committed'):
        hook = 'reference-transaction'
        script += b'''test "$1" = %s && grep -Eq ' (HEAD|refs/heads/main)$' || exit 0
''' % event.encode()
    elif event == 'auto':
        hook = 'reference-transaction'
        script += b'''test "$1" = preparing && grep -Eq ' 0+ AUTO_MERGE$' || exit 0
'''
    elif mode in ('delete', 'edited', 'drop'):
        hook = 'reference-transaction'
        script += b'''test "$1" = committed && grep -Eq ' 0+ CHERRY_PICK_HEAD$' || exit 0
'''
    if event in ('prepare-commit-msg', 'post-commit'):
        script += b'git -c core.hooksPath=/dev/null update-ref CHERRY_PICK_HEAD topic\n'
    elif event == 'auto':
        script += b'git -c core.hooksPath=/dev/null update-ref AUTO_MERGE topic^{tree}\n'
    elif event.endswith('-head'):
        script += b'git rev-parse topic >.git/MERGE_HEAD\n'
    elif event == 'prepared':
        # Same bytes on a new inode are still a peer's receipt.
        script += b'cp .git/MERGE_MSG replacement && mv replacement .git/MERGE_MSG\n'
    else:
        script += b'echo peer >.git/MERGE_MSG\n'
    r.write('.git/hooks/'+hook, script+b'echo fired >hit\n').chmod(0o755)
    r.env['GIT_EDITOR'] = ':'
    opts = {'edited': ['--edit'], 'auto': ['--edit'], 'drop': ['--empty=drop']}.get(mode, [])
    code, _, err = r.call(TOOLS[1], ['cherry-pick', *opts, 'topic~2'])
    assert code == 128 and (r.root/'hit').read_bytes() == b'fired\n', (event, err)
    tip = r.setup('rev-parse', 'HEAD')
    if mode in ('prepare-commit-msg', 'prepared', 'drop'):
        assert tip == old and b'do not retry' not in err, err
    else:
        assert tip != old and r.setup('rev-parse', 'HEAD^') == old
        assert old.strip() in err and tip.strip() in err and b'do not retry' in err, err
    if mode in ('delete', 'edited', 'drop', 'auto'):
        assert r.call(TOOLS[0], ['rev-parse', '--verify', '-q', 'CHERRY_PICK_HEAD'])[0] == 1
    else:
        expected = r.setup('rev-parse', 'topic') if event in ('prepare-commit-msg', 'post-commit') else source
        assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == expected
    if event.endswith('-head'):
        assert (git/'MERGE_HEAD').read_bytes() == r.setup('rev-parse', 'topic')
    expected = b'peer\n' if event in ('committed', 'delete', 'edited', 'drop') else b'first\n'
    if event == 'auto':
        assert not (git/'MERGE_MSG').exists() and r.setup('rev-parse', 'AUTO_MERGE') == r.setup('rev-parse', 'topic^{tree}')
    else:
        assert (git/'MERGE_MSG').read_bytes() == expected
    assert not (git/'MERGE_MSG.lock').exists()
    assert r.setup('show', ':one') == b'first\n'
    r.setup('fsck', '--strict')


def check_forward_checkout(base, kind, event):
    r = Repo(base, TOOLS[0], kind)
    series(r, 'rebase')
    r.setup('switch', '-q', 'main')
    r.setup('reset', '--hard', 'topic~3')
    before = r.setup('rev-parse', 'HEAD')
    first = r.setup('rev-parse', 'topic~2')
    r.setup('branch', 'peer', 'topic~2' if event == 'committed' else 'HEAD')
    if event == 'lock':
        lock = r.write('.git/HEAD.lock' if kind.endswith('-files') else '.git/reftable/tables.list.lock', b'peer')
        inode = lock.stat().st_ino
    elif event == 'staged':
        r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = committed && grep -q ' %s refs/heads/main$' || exit 0
echo peer >one && git add one
''' % first.strip()).chmod(0o755)
    else:
        # A same-tip substitution must neither advance the peer nor let the next pick start.
        target = b'HEAD' if event == 'preparing' else b'refs/heads/main'
        r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = %s && grep -q ' %s %s$' || exit 0
git symbolic-ref HEAD refs/heads/peer
''' % (event.encode(), first.strip(), target)).chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['cherry-pick', '--ff', 'HEAD..topic'])
    assert code and not (r.root/'three').exists() and (r.root/'file').read_bytes() == b'base\n', err
    if event == 'staged':
        assert b'index changed' in err and r.setup('show', ':one') == b'peer\n', err
        assert r.setup('rev-parse', 'HEAD') == first and (r.root/'.git/sequencer/abort-safety').read_bytes() == first
        assert (r.root/'.git/sequencer/todo').read_bytes().splitlines()[0].endswith(b' second')
        r.setup('fsck', '--strict')
        return
    if event == 'lock':
        assert lock.stat().st_ino == inode and lock.read_bytes() == b'peer' and not (r.root/'one').exists()
        lock.unlink()
    else:
        assert b'HEAD changed' in err and r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n', err
        seq = r.root/'.git/sequencer'
        assert (seq/'abort-safety').read_bytes() == before and (seq/'todo').read_bytes().splitlines()[0].endswith(b' first')
    expected = first if event == 'committed' else before
    assert r.setup('rev-parse', 'peer') == expected and r.setup('rev-parse', 'main') == expected
    r.setup('fsck', '--strict')


def check_reattach(base, kind, backend, action, detached=False):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, backend)
    if detached:
        r.setup('switch', '-q', '--detach')
    r.write('one', b'private edit\n')
    args.insert(1, '--autostash')
    assert r.call(TOOLS[0], args, data)[0] == 1
    receipt = r.root/'.git'/('rebase-apply' if backend == 'apply' else 'rebase-merge')/'autostash'
    saved = receipt.read_bytes()
    # Preparing runs after the caller checked detached HEAD but before the ref lock.
    target = r.setup('rev-parse', 'topic').strip() if detached else b'ref:refs/heads/topic'
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
if grep -q ' %s HEAD$'; then
    echo "$1" >>.git/phases
    if test "$1" = preparing; then
        git update-ref refs/heads/peer HEAD && git symbolic-ref HEAD refs/heads/peer
    fi
fi
''' % target).chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', action])
    phases = (r.root/'.git/phases').read_bytes().splitlines()
    assert code and b'preparing' in phases and b'committed' not in phases, (phases, err)
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
    assert receipt.read_bytes() == saved and (r.root/'one').read_bytes() == b'first\n'
    assert r.setup('show', saved.strip().decode()+':one') == b'private edit\n'
    r.setup('fsck', '--strict')


def check_saved_hook(base, kind, backend, event):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    if event == 'forward':
        r.setup('reset', '--hard', 'main^')
    r.setup('branch', 'peer')
    r.write('file', b'private edit\n')
    args = ['rebase', '--autostash']
    if backend == 'apply' or event == 'forward':
        args.append('--apply')
    receipt = r.root/'.git'/('rebase-apply' if backend == 'apply' else 'rebase-merge')/'autostash'
    hook = 'pre-rebase'
    script = b'git symbolic-ref HEAD refs/heads/peer\n'
    if event == 'veto':
        script += b'exit 1\n'
    elif event == 'tip':
        script = b'git update-ref HEAD topic\nexit 1\n'
    elif event == 'editor':
        args.append('-i')
        hook = 'edit-todo'
        r.env['GIT_SEQUENCE_EDITOR'] = '.git/hooks/edit-todo'
        script += b'exit 1\n'
    elif event == 'current':
        hook = 'post-checkout'
    elif event == 'forward':
        # No mail: the last cleanup transaction runs after reattachment.
        hook = 'post-checkout'
        script = b'''cat >.git/hooks/reference-transaction <<'END'
#!/bin/sh
test "$1" = committed && grep -q ' AUTO_MERGE$' || exit 0
git update-ref refs/heads/peer HEAD && git symbolic-ref HEAD refs/heads/peer
END
chmod +x .git/hooks/reference-transaction
'''
    r.write('.git/hooks/'+hook, b'#!/bin/sh\n'+script).chmod(0o755)
    args.extend(['main', 'main'] if event == 'current' else ['topic'])
    code, _, err = r.call(TOOLS[1], args)
    assert code and b'HEAD changed' in err and b'Applied autostash' not in err, (event, err)
    if event == 'tip':
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert r.setup('rev-parse', 'main') == r.setup('rev-parse', 'topic')
    else:
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
    assert (r.root/'file').read_bytes() == (b'base\n' if event == 'forward' else b'main\n')
    assert r.setup('show', receipt.read_text().strip()+':file') == b'private edit\n'
    r.setup('fsck', '--strict')


def check_saved_receipt(base, kind, backend, event):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    r.write('file', b'peer edit\n')
    r.setup('stash', 'push', '-q')
    if event != 'insert':
        r.write('file', b'private edit\n')
    apply = backend == 'apply'
    receipt = r.root/'.git'/('rebase-apply' if apply else 'rebase-merge')/'autostash'
    hook = 'post-rewrite' if event in ('rewrite', 'insert') else 'pre-rebase'
    script = b'#!/bin/sh\np=.git/' + receipt.parent.name.encode() + b'/autostash\n'
    if event != 'insert':
        script += b'cp "$p" .git/original\n'
    script += {'remove': b'rm "$p"', 'lock': b'echo peer >"$p.lock"'}.get(event, b'git rev-parse stash >"$p"')
    r.write('.git/hooks/'+hook, script+b'\nexit 1\n').chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--apply' if apply else '--merge', '--autostash', 'topic'])
    assert code and b'Applied autostash' not in err and (r.root/'file').read_bytes() == b'main\n', err
    if event != 'insert':
        saved = (r.root/'.git/original').read_bytes().strip()
        assert r.setup('show', saved.decode()+':file') == b'private edit\n'
        if event != 'lock':
            assert saved in err and b'autostash changed' in err, err
    if event == 'lock':
        assert receipt.with_suffix('.lock').read_bytes() == b'peer\n' and receipt.read_bytes().strip() == saved
    elif event == 'remove':
        assert not receipt.exists()
    else:
        assert receipt.read_bytes() == r.setup('rev-parse', 'stash')
        assert r.setup('show', 'stash:file') == b'peer edit\n'
    r.setup('fsck', '--strict')


def check_saved_identity(base, kind, backend):
    apply = backend == 'apply'
    directory = 'rebase-apply' if apply else 'rebase-merge'
    for hook in ('pre-rebase', 'post-rewrite'):
        r = Repo(base/hook, TOOLS[0], kind)
        divergence(r, False)
        r.write('file', b'private edit\n')
        receipt = r.root/'.git'/directory/'autostash'
        script = f'''#!/bin/sh
p=.git/{directory}/autostash
mv "$p" .git/original && cp .git/original "$p" || exit 2
exit 1
'''
        r.write('.git/hooks/'+hook, script.encode()).chmod(0o755)
        code, _, err = r.call(TOOLS[1], ['rebase', '--apply' if apply else '--merge', '--autostash', 'topic'])
        original = r.root/'.git/original'
        saved = original.read_bytes().strip()
        assert code and saved in err and b'Applied autostash' not in err, err
        assert receipt.read_bytes().strip() == saved and not receipt.samefile(original)
        assert (r.root/'file').read_bytes() == b'main\n'
        assert r.setup('show', saved.decode()+':file') == b'private edit\n'
        r.setup('fsck', '--strict')

    for action in ('continue', 'skip', 'abort', 'quit'):
        keys = ['autostash', '0001'] if apply else ['autostash']
        if action == 'abort':
            keys.append('directory')
        for key in keys:
            r = Repo(base/action/key, TOOLS[0], kind)
            args, data = series(r, backend)
            r.write('one', b'private edit\n')
            args.insert(1, '--autostash')
            assert r.call(TOOLS[0], args, data)[0] == 1
            journal = r.root/'.git'/directory
            saved = (journal/'autostash').read_bytes().strip()
            if action == 'continue':
                r.write('file', b'resolved\n')
                r.setup('add', 'file')
            # Substitute identical bytes after publication, later than post-rewrite.
            ref = {'abort': 'HEAD', 'quit': 'refs/stash'}.get(action, 'refs/heads/topic')
            script = f'''#!/bin/sh
test "$1" = committed && grep -q ' {ref}$' || exit 0
p=.git/{directory}
'''
            if key == 'directory':
                # All files, including the receipt, retain the very same inodes.
                peer = shutil.copytree(journal, r.root/'.git/peer', copy_function=os.link)
                peer_inode = peer.stat().st_ino
                script += 'test ! -d .git/peer || { mv "$p" .git/old && mv .git/peer "$p"; }\n'
                entry = journal/'autostash'
            else:
                script += f'cp "$p/{key}" "$p/peer" && mv "$p/peer" "$p/{key}"\n'
                entry = journal/key
            r.write('.git/hooks/reference-transaction', script.encode()).chmod(0o755)
            old = entry.stat().st_ino
            expected = entry.read_bytes()
            code, _, err = r.call(TOOLS[1], ['rebase', '--'+action])
            assert code and b'Applied autostash' not in err, (action, key, err)
            if key == 'directory':
                assert journal.stat().st_ino == peer_inode and entry.stat().st_ino == old
            else:
                assert entry.stat().st_ino != old
            assert entry.read_bytes() == expected and (r.root/'one').read_bytes() == b'first\n'
            assert r.setup('show', saved.decode()+':one') == b'private edit\n'
            if key != '0001':
                assert saved in err, err
            else:
                assert b'apply rebase state changed' in err, err
            if action == 'quit':
                assert r.setup('rev-parse', 'stash').strip() == saved
            r.setup('fsck', '--strict')


def check_saved_retirement(base, kind, backend):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    apply = backend == 'apply'
    journal = r.root/'.git'/('rebase-apply' if apply else 'rebase-merge')
    r.write('file', b'private edit\n')
    # A veto owns only the receipt, not other files created while the hook ran.
    r.write('.git/hooks/pre-rebase', b'#!/bin/sh\necho peer >.git/'+journal.name.encode()+b'/other\nexit 1\n').chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--apply' if apply else '--merge', '--autostash', 'topic'])
    assert code and b'unexpected journal entry' in err and (journal/'other').read_bytes() == b'peer\n', err
    assert (r.root/'file').read_bytes() == b'private edit\n'
    original = (journal/'autostash').read_bytes().strip()
    assert r.setup('show', original.decode()+':file') == b'private edit\n'
    r.setup('fsck', '--strict')

    # Even after --quit publishes the stash, a substituted receipt belongs to the peer.
    r = Repo(base/'quit', TOOLS[0], kind)
    args, data = series(r, backend)
    r.write('one', b'peer edit\n')
    peer = r.setup('stash', 'create').strip()
    r.write('one', b'private edit\n')
    args.insert(1, '--autostash')
    assert r.call(TOOLS[0], args, data)[0] == 1
    journal = r.root/'.git'/journal.name
    original = (journal/'autostash').read_bytes().strip()
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = committed && grep -q ' refs/stash$' || exit 0
echo %s >.git/%s/autostash
''' % (peer, journal.name.encode())).chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
    assert code and original in err and r.setup('rev-parse', 'stash').strip() == original, err
    assert (journal/'autostash').read_bytes().strip() == peer and r.setup('show', 'stash:one') == b'private edit\n'
    r.setup('fsck', '--strict')


def check_verifier_paths(base, kind):
    from scenarios.sequence import signature_inputs, signature_object
    r = Repo(base, TOOLS[0], kind)
    calls = signature_inputs(r)
    oid = signature_object(r, 'signed')
    r.setup('branch', 'side', oid)
    for path, error in (('%(prefix)/verifier', b'config installation prefix'),
                        ('~no-such-verifier-user/helper', b'failed to expand user dir')):
        # An expansion failure must not run a same-named executable from the checkout.
        r.write(path, b'#!/bin/sh\necho unexpected >>.git/calls\n').chmod(0o755)
        commands = [['verify-commit', '-v', oid], ['merge', '--verify-signatures', 'side']]
        if path.startswith('%'):
            commands.append(['pull', '--verify-signatures', '.', 'side'])
        for args in commands:
            before = r.state(raw=True)
            code, out, err = r.call(TOOLS[1], ['-c', 'gpg.program='+path, *args])
            assert code == 128 and not out and error in err, (args, code, out, err)
            assert not calls.exists() and before == r.state(raw=True)
    # ENOENT creating detached verification material is not a missing executable.
    r.env['TMPDIR'] = str(r.root/'absent')
    before = r.state(raw=True)
    code, out, err = r.call(TOOLS[1], ['verify-commit', oid, oid])
    assert code == 128 and not out and b'cannot create' in err and not calls.exists()
    assert before == r.state(raw=True)
    del r.env['TMPDIR']
    r.setup('fsck', '--strict')


def check_verifier_peer(base, kind):
    from scenarios.sequence import signature_inputs, signature_object
    r = Repo(base, TOOLS[0], kind)
    calls = signature_inputs(r)
    start = r.setup('rev-parse', 'HEAD')
    original, signed, peer = [signature_object(r, s) for s in ('one', 'two', 'bad')]
    r.setup('replace', original, signed)
    ref = 'refs/replace/'+original
    r.env.update(PEER_GIT=str(r.git), PEER_REF=ref, PEER_NEW=peer, PEER_OLD=signed)
    with (r.root/'.git/provider').open('ab') as out:
        out.write(b'"$PEER_GIT" update-ref "$PEER_REF" "$PEER_NEW" "$PEER_OLD"\n')
    code, _, err = r.call(TOOLS[1], ['merge', '--verify-signatures', original])
    assert code == 128 and b'merge replacement changed during verification' in err and calls.read_bytes() == b'two\n'
    assert r.setup('rev-parse', ref).strip().decode() == peer and r.setup('rev-parse', 'HEAD') == start
    assert r.call(r.git, ['rev-parse', '-q', '--verify', 'ORIG_HEAD'])[0] == 1
    assert not r.setup('ls-files') and not (r.root/'.git/MERGE_HEAD').exists()
    r.setup('fsck', '--strict')


def check_signer_headers(base, kind):
    from scenarios.sequence import signature_inputs, signature_object
    # These deliberately malformed objects already fail fsck. Keep them separate
    # from the clean comparison fixtures and require identical findings afterward.
    r = Repo(base, TOOLS[0], kind)
    calls = signature_inputs(r)
    for tag in (False, True):
        key, other = (b'tagger ', b'committer ') if tag else (b'committer ', b'tagger ')
        good = b'Example <example@example.org> 1700000000 +0000\n'
        invalid = [b'', key+b'bad\n', key+b'> <\n', key+b'open <a\n', key+b'bad\n <a>\n',
                   key+b'bad\0 <a>\n', other+good, key+b'bad\n'+key+good]
        ids = [signature_object(r, 'tip', signer=s, tag=tag) for s in invalid]
        ids.append(signature_object(r, (key+good).decode().strip(), signer=b'', tag=tag))
        ids.append(signature_object(r, 'tip', b'-----BEGIN SSH SIGNATURE-----', b'', tag))
        ids.append(signature_object(r, 'tip', b'-----BEGIN SIGNED MESSAGE-----', b'', tag))
        command = 'verify-tag' if tag else 'verify-commit'
        before = r.state(raw=True)
        damaged = r.call(r.git, ['fsck', '--full', '--strict'])
        assert damaged[0] == 1
        for args in ([command, '-v', *ids], [command, '--raw', *ids]):
            git = r.call(r.git, args)
            assert git[0] == 1 and not git[2] and not calls.exists(), git
            assert r.call(TOOLS[1], args) == git and not calls.exists()
        if not tag:
            for oid in (ids[0], ids[4], ids[-1]):
                args = ['merge', '--verify-signatures', '--ff-only', oid]
                git = r.call(r.git, args)
                assert git[0] == 128 and b'does not have a GPG signature' in git[2] and not calls.exists(), git
                assert r.call(TOOLS[1], args) == git and not calls.exists()
        assert r.state(raw=True) == before
        assert r.call(r.git, ['fsck', '--full', '--strict']) == damaged
        # A date and a nonempty address are not prerequisites for split_ident_line.
        valid = [signature_object(r, 'ok', signer=key+s, tag=tag) for s in (b'<>\n', b'Test <t>\n', good+key+b'bad\n')]
        for tool in TOOLS:
            assert r.call(tool, [command, *valid])[0] == 0
            assert calls.read_bytes() == b'ok\n'*len(valid)
            calls.unlink()


def check_graph_dates(base, kind):
    import time
    from scenarios.sequence import merge_spine
    # A renewed date is wall-clock time. Check each producer independently, not same-second IDs.
    for index, tool in enumerate(TOOLS):
        for event in ('reset', 'both', 'continue'):
            r = Repo(base/str(index)/event, TOOLS[0], kind)
            r.env.update(GIT_AUTHOR_DATE='1600000000 -0730', GIT_COMMITTER_DATE='1600000200 +0130',
                         GIT_AUTHOR_NAME='Original')
            merge_spine(r)
            r.env.update(GIT_SEQUENCE_EDITOR=':', GIT_COMMITTER_DATE='1700001000 +0200')
            args = ['rebase', '-ir', '--reset-author-date', 'start']
            if event != 'reset':
                args.append('--committer-date-is-author-date')
            if event == 'continue':
                r.env['GIT_SEQUENCE_EDITOR'] = 'echo break >new && cat "$1" >>new && mv new "$1"; :'
                assert r.call(TOOLS[0], args)[0] == 0
                args = ['rebase', '--continue']
            start = int(time.time())
            code, _, err = r.call(tool, args)
            end = int(time.time())
            assert code == 0 and not (r.root/'.git/rebase-merge').exists(), err
            for rev in ('HEAD', 'HEAD^', 'HEAD^2', 'HEAD^^2'):
                author, committer, name = r.setup('log', '-1', '--format=%at %ct %an', rev).split()
                assert start <= int(author) <= end and name == b'Original', (event, rev, author, name)
                if event == 'reset':
                    assert committer == b'1700001000', (event, rev, committer)
                else:
                    assert start <= int(committer) <= end and committer == author, (event, rev, author, committer)
            r.setup('fsck', '--full', '--strict')

    # Redirect the detached checkout at the first dated merge, not an earlier reset or pick.
    r = Repo(base/'redirect', TOOLS[0], kind)
    merge_spine(r)
    old = r.setup('rev-parse', 'main')
    editor = '''awk '/^merge/ && ++n==1 {print "break"} {print}' "$1" >new && mv new "$1"; :'''
    r.env.update(GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0200', TEST_GIT=str(r.git))
    assert r.call(TOOLS[0], ['rebase', '-ir', '--committer-date-is-author-date', 'start'])[0] == 0
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = preparing && grep -q ' HEAD$' || exit 0
tail -1 .git/rebase-merge/done 2>/dev/null | grep -q '^merge -C ' || exit 0
mkdir .git/fired 2>/dev/null || exit 0
"$TEST_GIT" update-ref refs/heads/peer HEAD && "$TEST_GIT" symbolic-ref HEAD refs/heads/peer
''').chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
    assert code == 128 and (r.root/'.git/fired').exists(), err
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n' and r.setup('rev-parse', 'main') == old
    assert r.setup('rev-parse', 'peer') == r.setup('rev-parse', 'start')
    assert (r.root/'.git/rebase-merge/done').read_bytes().splitlines()[-1].startswith(b'merge -C ')
    r.setup('fsck', '--full', '--strict')


def check_graph_updates(base, kind):
    from scenarios.sequence import merge_spine
    for event in ('replace', 'remove', 'write', 'occupied', 'missing'):
        r = Repo(base/event/'repo', TOOLS[0], kind)
        merge_spine(r)
        r.setup('branch', 'middle', 'HEAD^')
        old = r.setup('rev-parse', 'main', 'topic', 'middle')
        r.env.update(GIT_SEQUENCE_EDITOR=':', GIT_COMMITTER_DATE='1700001000 +0000')
        args = ['rebase', '-fir', '--update-refs', 'start']
        journal = r.root/'.git/rebase-merge'
        path = journal/'update-refs'
        if event == 'occupied':
            r.setup('worktree', 'add', '-q', '../peer', 'topic')
            r.env['GIT_SEQUENCE_EDITOR'] = 'cp "$1" .git/seen; :'
            code, _, err = r.call(TOOLS[1], args)
            assert code == 0 and not journal.exists(), err
            seen = (r.root/'.git/seen').read_bytes()
            assert b'# Ref refs/heads/topic checked out at ' in seen and b'update-ref refs/heads/topic' not in seen
            assert r.setup('rev-parse', 'topic') == r.setup('-C', '../peer', 'rev-parse', 'HEAD') == old.splitlines(True)[1]
            assert r.setup('rev-parse', 'middle') == r.setup('rev-parse', 'HEAD^') != old.splitlines(True)[2]
        elif event == 'missing':
            r.env['GIT_SEQUENCE_EDITOR'] = '''awk '{print} /^update-ref/ && ++n==1 {print "break"}' "$1" >new && mv new "$1"; :'''
            assert r.call(TOOLS[0], args)[0] == 0
            data = path.read_bytes()
            path.unlink()
            before = r.state(raw=True)
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 128 and b'missing update-ref reservation' in err and r.state(raw=True) == before, err
            path.write_bytes(data)
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 0 and not journal.exists(), err
            assert r.setup('rev-parse', 'middle', 'topic') == r.setup('rev-parse', 'HEAD^', 'HEAD^^2')
        else:
            action = {'replace': 'cp .git/saved "$p.new" && mv "$p.new" "$p"',
                      'write': 'echo foreign >"$p"', 'remove': 'rm "$p"'}[event]
            command = 'p=.git/rebase-merge/update-refs; cp "$p" .git/saved && '+action
            code, _, err = r.call(TOOLS[1], args+['-x', command])
            assert code == 128 and b'update-refs changed during rebase' in err, err
            assert r.setup('rev-parse', 'main', 'topic', 'middle') == old
            assert (journal/'done').read_bytes().endswith(b'exec '+command.encode()+b'\n')
            assert (journal/'git-rebase-todo').read_bytes().startswith(b'update-ref refs/heads/topic\n')
            saved = (r.root/'.git/saved').read_bytes()
            assert not path.exists() if event == 'remove' else path.read_bytes() == (b'foreign\n' if event == 'write' else saved)
            path.write_bytes(saved)
            assert r.call(TOOLS[1], ['rebase', '--abort'])[0] == 0
            assert r.setup('rev-parse', 'main', 'topic', 'middle') == old and not journal.exists()
        r.setup('fsck', '--full', '--strict')


def check_graph_exec(base, kind):
    from scenarios.sequence import merge_spine
    label = 'refs/rewritten/onto'
    commands = {
        'redirect': '"$TEST_GIT" branch peer HEAD && "$TEST_GIT" symbolic-ref HEAD refs/heads/peer',
        'move': '"$TEST_GIT" update-ref '+label+' topic',
        'delete': '"$TEST_GIT" update-ref -d '+label,
        'symbolic': '"$TEST_GIT" symbolic-ref '+label+' refs/heads/start',
        'cleanup': 'echo peer >.git/rebase-merge/refs-to-delete',
        'replace': 'cp .git/rebase-merge/refs-to-delete tmp && mv tmp .git/rebase-merge/refs-to-delete',
    }
    for mode, command in commands.items():
        for generated in (False, True):
            r = Repo(base/mode/str(generated), TOOLS[0], kind)
            merge_spine(r)
            main = r.setup('rev-parse', 'main')
            onto = r.setup('rev-parse', 'start')
            r.env.update(TEST_GIT=str(r.git), GIT_COMMITTER_DATE='1700001000 +0000')
            args = ['rebase', '-i', '-f', '-r', 'start']
            if generated:
                args[1:1] = ['--exec', command]
                r.env['GIT_SEQUENCE_EDITOR'] = ':'
            else:
                r.env['CMD'] = command
                r.env['GIT_SEQUENCE_EDITOR'] = (
                    '''awk '{print} !s && /^pick / {print "exec " ENVIRON["CMD"];s=1}' "$1" >new && mv new "$1"; :''')
            code, out, err = r.call(TOOLS[1], args)
            expected = b'HEAD changed during rebase' if mode == 'redirect' else b'rebase label changed during exec'
            if mode in ('cleanup', 'replace'):
                expected = b'refs-to-delete changed during exec'
            assert code == 128 and not out and expected in err, (mode, code, out, err)
            directory = r.root/'.git/rebase-merge'
            assert (directory/'done').read_bytes().splitlines()[-1] == b'exec '+command.encode()
            assert (directory/'git-rebase-todo').read_bytes().startswith(b'label topic\n')
            assert r.setup('rev-parse', 'main') == main
            assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'topic^{tree}')
            assert not r.setup('diff', '--cached', '--name-status') and not r.setup('diff', '--name-status')
            if mode == 'redirect':
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
                r.setup('update-ref', '--no-deref', 'HEAD', 'HEAD')
            elif mode == 'move':
                assert r.setup('rev-parse', label) == r.setup('rev-parse', 'topic')
            elif mode == 'delete':
                assert not r.setup('for-each-ref', label)
            elif mode in ('cleanup', 'replace'):
                cleanup = directory/'refs-to-delete'
                original = (label+'\n').encode()
                assert cleanup.read_bytes() == (b'peer\n' if mode == 'cleanup' else original)
                cleanup.write_bytes(original)
            else:
                assert r.setup('symbolic-ref', label) == b'refs/heads/start\n'
            r.setup('update-ref', '--no-deref', label, onto.strip().decode())
            code, _, err = r.call(TOOLS[1], ['rebase', '--abort'])
            assert code == 0 and r.setup('rev-parse', 'HEAD') == main, err
            assert not directory.exists() and not r.setup('for-each-ref', 'refs/rewritten')
            r.setup('fsck', '--strict')


def check_instruction_format(base, kind):
    from scenarios.sequence import divergence, merge_spine
    for mode, pattern in (('newline', '%s%nexec false'), ('nul', '%x00'), ('return', '%x0d'),
                          ('body', '%B'), ('graph', '%s%x0aexec false'), ('signature', '%G?')):
        r = Repo(base/mode, TOOLS[0], kind)
        if mode == 'graph':
            merge_spine(r)
            args = ['rebase', '-i', '-f', '-r', 'start']
        else:
            divergence(r, False)
            args = ['rebase', '-i', '-f', 'HEAD^']
        r.setup('config', 'rebase.instructionFormat', pattern)
        r.env['GIT_SEQUENCE_EDITOR'] = 'echo ran >.git/editor; :'
        before = r.state(raw=True)
        code, out, err = r.call(TOOLS[1], args)
        expected = b'signature in rebase instruction format' if mode == 'signature' else b'invalid multiline rebase instruction'
        assert code == 128 and not out and expected in err, (mode, code, out, err)
        assert r.state(raw=True) == before and not (r.root/'.git/editor').exists()
        assert not (r.root/'.git/rebase-merge').exists()
        r.setup('fsck', '--strict')


def check_generated_labels(base, kind):
    from scenarios.sequence import generated_labels, merge_spine
    peers = {'collision': 'same-a-2', 'point': 'branch-point-2', 'path': 'feature-api-v2', 'reserved': 'onto-2'}
    if kind.endswith('-files'):
        peers['case'] = None
    for mode, key in peers.items():
        r = Repo(base/mode, TOOLS[0], kind)
        if key is None:
            merge_spine(r)
            r.setup('branch', '-m', 'topic', 'Onto')
            r.setup('config', 'core.ignorecase', 'true')
            args = ['rebase', '-f', '-i', '-r', 'start']
        else:
            args, _ = next(generated_labels(mode)(r))
            r.setup('update-ref', 'refs/rewritten/'+key, 'HEAD')
        r.env['GIT_SEQUENCE_EDITOR'] = 'echo ran >.git/editor; :'
        before = r.state(raw=True)
        code, out, err = r.call(TOOLS[1], args)
        assert code == 128 and not out and b'rebase label already exists' in err, err
        assert r.state(raw=True) == before and not (r.root/'.git/editor').exists()
        assert not (r.root/'.git/rebase-merge').exists()
        r.setup('fsck', '--strict')


def check_root_checkpoint(base, kind):
    for stage in ('editor', 'exec', 'continue'):
        for event in ('delete', 'move', 'replace'):
            if stage == 'continue' and event == 'replace':
                continue
            r = Repo(base/stage/event, TOOLS[0], kind)
            divergence(r, False)
            r.setup('mktree', data=b'')
            original = r.setup('rev-parse', 'HEAD')
            directory = r.root/'.git/rebase-merge'
            marker = directory/'squash-onto'
            change = {'delete': 'rm "$p"', 'move': 'echo "$OLD" >"$p"',
                      'replace': 'cp "$p" copy && mv copy "$p"'}[event]
            command = 'p=.git/rebase-merge/squash-onto; '+change
            args = ['rebase', '-f', '-i', '-r', '--root']
            r.env.update(OLD=original.strip().decode(), GIT_SEQUENCE_EDITOR=':', GIT_COMMITTER_DATE='1700001000 +0000')
            if stage == 'editor':
                r.env['GIT_SEQUENCE_EDITOR'] = command+'; :'
            elif stage == 'exec':
                args.extend(['-x', command])
            else:
                r.env['GIT_SEQUENCE_EDITOR'] = '''awk '{print} /^reset / {print "break"}' "$1" >new && mv new "$1"; :'''
                code, _, err = r.call(TOOLS[0], args)
                assert code == 0 and (directory/'done').read_bytes().endswith(b'break\n'), err
                if event == 'delete':
                    marker.unlink()
                else:
                    marker.write_bytes(original)
                args = ['rebase', '--continue']
                before = r.state(raw=True)
            code, out, err = r.call(TOOLS[1], args)
            assert code == 128 and not out, (stage, event, code, err)
            if stage == 'continue':
                assert b'rebase root checkpoint' in err and r.state(raw=True) == before, err
            else:
                assert b'squash-onto changed' in err, err
            onto = (directory/'onto').read_bytes()
            assert r.setup('rev-parse', 'main') == original != onto
            if event == 'delete':
                assert not marker.exists()
            else:
                assert marker.read_bytes() == (original if event == 'move' else onto)
            if stage == 'editor':
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            elif stage == 'exec':
                assert (directory/'git-rebase-todo').read_bytes().startswith(b'pick ')
                assert r.setup('rev-list', '--count', 'HEAD') == b'1\n'
            marker.write_bytes(onto)
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue' if stage == 'continue' else '--abort'])
            assert code == 0 and not directory.exists(), err
            assert r.setup('rev-list', '--count', 'HEAD') == b'2\n'
            if stage != 'continue':
                assert r.setup('rev-parse', 'HEAD') == original
            r.setup('fsck', '--strict')


def check_update_history(base, kind):
    from scenarios.sequence import merge_spine, saved_checkpoint

    def check(r, path, branch, rows, row, reason, substitute='main^'):
        old = r.setup('rev-parse', 'main')
        original = path.read_bytes()
        expected = rows[row]
        rows[row] = r.setup('rev-parse', substitute)
        assert rows[row] != expected
        path.write_bytes(b''.join(rows))
        before = r.state(raw=True)
        for action in ('--continue', '--skip'):
            code, out, err = r.call(TOOLS[1], ['rebase', action])
            assert code == 128 and not out and reason in err, (action, code, err)
            assert b'Successfully rebased' not in err and b'Updated the following refs' not in err
            assert r.state(raw=True) == before and r.setup('rev-parse', 'main') == old
        # Only put back the exact reservation written by the fixture's producer.
        path.write_bytes(original)
        code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
        assert code == 0 and not path.parent.exists(), err
        assert r.setup('rev-parse', branch) == expected and not r.setup('status', '--short')
        assert r.setup('reflog', '-1', '--format=%H', branch) == expected
        r.setup('fsck', '--full', '--strict')

    mapping = b'update-ref checkpoint disagrees with rewritten-list'
    history = b'update-ref checkpoint disagrees with rebase history'
    for mode in ('initial', 'pick', 'reword', 'siblings', 'before', 'after', 'reset', 'fork', 'repeat',
                 'exec-pair', 'before-exec', 'new'):
        r = Repo(base/mode, TOOLS[0], kind)
        path, branch, rows, row = saved_checkpoint(r, mode, r.git)
        reason = mapping if mode in ('pick', 'reword', 'repeat', 'before-exec', 'new') else history
        check(r, path, branch, rows, row, reason)

    # An exec can legitimately replace HEAD. Still reject non-commit targets before publication.
    for obj in ('main^{tree}', 'main:file'):
        r = Repo(base/obj, TOOLS[0], kind)
        path, branch, rows, row = saved_checkpoint(r, 'exec', r.git)
        check(r, path, branch, rows, row, b'update-ref checkpoint is not a commit', obj)

    for mode, producer in (('git', TOOLS[0]), ('native', TOOLS[1])):
        r = Repo(base/mode, TOOLS[0], kind)
        merge_spine(r)
        r.setup('branch', 'mid', 'main^')
        r.env.update(GIT_SEQUENCE_EDITOR='awk \'{print} /^update-ref refs\\/heads\\/mid$/{print "break"}\' "$1" >tmp && mv tmp "$1"; :',
                     GIT_COMMITTER_DATE='1700001000 +0000')
        code, _, err = r.call(producer, ['rebase', '-fir', '--update-refs', 'start'])
        assert code == 0, err
        path = r.root/'.git/rebase-merge/update-refs'
        rows = path.read_bytes().splitlines(keepends=True)
        row = rows.index(b'refs/heads/mid\n')+2
        assert rows[row] == r.setup('rev-parse', 'HEAD') != r.setup('rev-parse', 'mid')
        check(r, path, 'mid', rows, row, mapping, 'other')
        assert r.setup('rev-parse', 'main^') == r.setup('rev-parse', 'mid')


def check_label_history(base, kind):
    from scenarios.sequence import merge_spine

    def refuse(r, action, reason):
        before = r.state(raw=True)
        code, out, err = r.call(TOOLS[1], ['rebase', action])
        assert code == 128 and not out and reason in err and b'Successfully rebased' not in err, (action, code, err)
        assert r.state(raw=True) == before, (action, reason)

    for action in ('--abort', '--quit', '--continue', '--skip'):
        for event in ('extra', 'torn', 'pending', 'duplicate', 'initial', 'alias', 'missing'):
            if event == 'missing' and action in ('--abort', '--quit'):
                continue
            r = Repo(base/action/event, TOOLS[0], kind)
            divergence(r, False)
            r.env.update(GIT_SEQUENCE_EDITOR='printf "%s\\n" "$PROGRAM" >"$1"; :',
                         PROGRAM='label home\nlabel twin\nbreak\nreset home\npick main\nlabel future')
            r.setup('rebase', '-ir', 'topic')
            journal = r.root/'.git/rebase-merge'
            path = journal/'refs-to-delete'
            saved = path.read_bytes()
            assert saved == b'refs/rewritten/home\nrefs/rewritten/twin\n'
            peer = 'refs/rewritten/'+('future' if event == 'pending' else 'peer')
            r.setup('update-ref', peer, 'main^')
            target = r.setup('rev-parse', peer)
            reason = b'cleanup ref has no completed label'
            if event in ('extra', 'pending'):
                path.write_bytes(saved+peer.encode()+b'\n')
            elif event == 'torn':
                path.write_bytes(saved+peer.encode())
                reason = b'incomplete refs-to-delete'
            elif event == 'duplicate':
                path.write_bytes(saved+b'refs/rewritten/twin\n')
                reason = b'duplicate rebase cleanup ref'
            elif event == 'missing':
                path.unlink()
                reason = b'missing rebase label or cleanup entry'
            else:
                r.setup('update-ref', 'refs/rewritten/twin', 'main^')
                if event == 'initial':
                    r.setup('update-ref', 'refs/rewritten/home', 'main^')
                reason = b'rebase label changed since it was recorded'
            refuse(r, action, reason)
            assert r.setup('rev-parse', peer) == target
            # Restore only known fixture damage. Quit must never touch an unrelated or future label.
            path.write_bytes(saved)
            for label in ('home', 'twin'):
                r.setup('update-ref', 'refs/rewritten/'+label, 'topic')
            code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
            assert code == 0 and not journal.exists() and r.setup('rev-parse', peer) == target, err
            assert r.setup('for-each-ref', '--format=%(refname)', 'refs/rewritten/') == peer.encode()+b'\n'
            r.setup('fsck', '--strict', '--full')

        for mode, producer in (('git', TOOLS[0]), ('native', TOOLS[1]), ('updates', TOOLS[0])):
            r = Repo(base/action/mode, TOOLS[0], kind)
            merge_spine(r)
            r.env.update(GIT_SEQUENCE_EDITOR='awk \'{print} /^label other/{print "break"}\' "$1" >tmp && mv tmp "$1"; :',
                         GIT_COMMITTER_DATE='1700001000 +0000')
            args = ['rebase', '-fir', 'start']
            if mode == 'updates':
                args.insert(2, '--update-refs')
            code, _, err = r.call(producer, args)
            assert code == 0, err
            journal = r.root/'.git/rebase-merge'
            label = 'refs/rewritten/topic'
            tip = r.setup('rev-parse', label)
            old = r.setup('rev-parse', 'topic')
            assert tip != old and old.strip()+b' '+tip in (journal/'rewritten-list').read_bytes()
            r.setup('update-ref', label, 'other')
            refuse(r, action, b'rebase label disagrees with rewritten-list')
            assert r.setup('rev-parse', label) == r.setup('rev-parse', 'other')
            r.setup('update-ref', label, tip.strip().decode())
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 0 and not journal.exists(), err
            assert r.setup('rev-parse', 'main^^2') == tip and r.setup('show', 'main:topic') == b'topic\n'
            assert r.setup('rev-parse', 'topic') == (tip if mode == 'updates' else old)
            assert not r.setup('for-each-ref', 'refs/rewritten/') and not r.setup('status', '--short')
            r.setup('fsck', '--strict', '--full')


def check_rebase_publication(base, kind):
    from scenarios.sequence import merge_spine

    def install(r, trigger, command):
        r.env['TEST_GIT'] = str(r.git)
        script = ('#!/bin/sh\ntest "$1" = committed && grep -q " '+trigger+'$" && '
                  'mkdir .git/fired 2>/dev/null || exit 0\n'+command+' && echo hit >.git/fired/result\n')
        r.write('.git/hooks/reference-transaction', script.encode()).chmod(0o755)

    def refuse(r, args):
        code, _, err = r.call(TOOLS[1], args)
        assert code == 128 and (r.root/'.git/fired/result').read_bytes() == b'hit\n', (args, code, err)
        assert b'Successfully rebased' not in err and b'Updated the following refs' not in err, err
        return err

    for backend in ('--merge', '--apply', '--rebase-merges'):
        directory = '.git/rebase-apply' if backend == '--apply' else '.git/rebase-merge'
        redirect = '"$TEST_GIT" update-ref refs/heads/peer HEAD && "$TEST_GIT" symbolic-ref HEAD refs/heads/peer'
        r = Repo(base/backend/'abort', TOOLS[0], kind)
        divergence(r, True)
        old = r.setup('rev-parse', 'main')
        assert r.call(r.git, ['rebase', backend, 'topic'])[0] == 1
        install(r, '00* REBASE_HEAD', redirect)
        err = refuse(r, ['rebase', '--abort'])
        assert b'HEAD changed during rebase' in err and (r.root/directory).is_dir(), err
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
        assert r.setup('rev-parse', 'peer') == r.setup('rev-parse', 'main') == old
        assert not r.setup('status', '--short')
        if backend == '--rebase-merges':
            assert r.setup('rev-parse', 'refs/rewritten/onto') == r.setup('rev-parse', 'topic')
        r.setup('fsck', '--full', '--strict')

        for phase in ('save', 'cleanup') if backend == '--rebase-merges' else ('save',):
            for event, command in {
                'delete': '"$TEST_GIT" update-ref -d refs/stash',
                'move': '"$TEST_GIT" update-ref refs/stash main',
                'alias': '"$TEST_GIT" update-ref refs/heads/peer refs/stash && "$TEST_GIT" symbolic-ref refs/stash refs/heads/peer',
                'redirect': redirect,
                'expire': '"$TEST_GIT" -c core.hooksPath=/dev/null reflog expire --expire=all refs/stash',
                'append': ('"$TEST_GIT" -c core.hooksPath=/dev/null reflog write refs/stash '
                           '"$("$TEST_GIT" rev-parse refs/stash)" "$("$TEST_GIT" rev-parse main)" newer'),
                'clean': ':',
            }.items():
                if event in ('expire', 'append') and phase != 'cleanup':
                    continue
                r = Repo(base/backend/phase/event, TOOLS[0], kind)
                divergence(r, True)
                r.write('file', b'unsaved work\n')
                assert r.call(r.git, ['rebase', backend, '--autostash', 'topic'])[0] == 1
                receipt = r.root/directory/'autostash'
                saved = receipt.read_bytes()
                stages = r.setup('ls-files', '-u')
                conflict = (r.root/'file').read_bytes()
                install(r, 'refs/stash' if phase == 'save' else '00* refs/rewritten/onto', command)
                if event == 'clean':
                    code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
                    assert code == 0 and b'Your changes are safe in the stash' in err and not receipt.parent.exists(), err
                    assert (r.root/'.git/fired/result').read_bytes() == b'hit\n'
                    assert r.setup('rev-parse', 'refs/stash') == saved
                else:
                    err = refuse(r, ['rebase', '--quit'])
                    assert b'Your changes are safe in the stash' not in err and receipt.read_bytes() == saved, err
                    if event == 'redirect':
                        assert b'HEAD changed during rebase' in err
                        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
                        assert r.setup('rev-parse', 'refs/stash') == saved
                    else:
                        assert saved.strip() in err, err
                        if event == 'delete':
                            assert r.call(r.git, ['show-ref', '--verify', '-q', 'refs/stash'])[0] == 1
                        elif event == 'move':
                            assert r.setup('rev-parse', 'refs/stash') == r.setup('rev-parse', 'main') != saved
                        elif event in ('expire', 'append'):
                            assert b'reflog changed' in err and r.setup('rev-parse', 'refs/stash') == saved
                            latest = r.setup('reflog', '-1', '--format=%H', 'refs/stash')
                            assert latest == (b'' if event == 'expire' else r.setup('rev-parse', 'main'))
                        else:
                            assert r.setup('symbolic-ref', 'refs/stash') == b'refs/heads/peer\n'
                            assert r.setup('rev-parse', 'peer') == saved
                assert r.setup('ls-files', '-u') == stages and stages and (r.root/'file').read_bytes() == conflict
                assert r.setup('show', saved.strip().decode()+':file') == b'unsaved work\n'
                r.setup('fsck', '--full', '--strict')

    def inspect_ref(r, ref, event):
        if event == 'alias':
            assert r.setup('symbolic-ref', ref) == b'refs/heads/main\n'
            assert r.setup('rev-parse', ref) == r.setup('rev-parse', 'main')
        elif event == 'delete':
            assert r.call(r.git, ['show-ref', '--verify', '-q', ref])[0] == 1
        else:
            assert r.setup('rev-parse', ref) == r.setup('rev-parse', 'HEAD^')

    # A committed hook can displace its own update or an earlier successful one.
    for phase in ('own', 'later', 'partial'):
        for event, command in {
            'move': '"$TEST_GIT" update-ref refs/heads/mid HEAD^',
            'delete': '"$TEST_GIT" update-ref -d refs/heads/mid',
            'alias': '"$TEST_GIT" symbolic-ref refs/heads/mid refs/heads/main',
        }.items():
            r = Repo(base/phase/event, TOOLS[0], kind)
            divergence(r, False)
            r.setup('branch', 'mid')
            r.setup('branch', 'tail')
            old = r.setup('rev-parse', 'main')
            if phase == 'partial':
                r.setup('branch', 'early')
                r.write('.git/hooks/post-rewrite', b'#!/bin/sh\n"$TEST_GIT" update-ref refs/heads/early topic\n').chmod(0o755)
            install(r, 'refs/heads/mid' if phase == 'own' else 'refs/heads/tail', command)
            args = ['rebase', '--update-refs', 'topic']
            if event == 'delete':
                args.insert(1, '-q')
            err = refuse(r, args)
            head = r.setup('rev-parse', 'main')
            assert head != old and r.setup('rev-parse', 'HEAD') == head
            assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            assert b'refs/heads/mid changed after rebase updated it to '+head.strip() in err and b'do not retry' in err
            inspect_ref(r, 'refs/heads/mid', event)
            if phase == 'partial':
                assert b'update_ref failed for ref \'refs/heads/early\'' in err
                assert r.setup('rev-parse', 'early') == r.setup('rev-parse', 'topic')
            # Refuse immediately on displacement, but do not undo an already committed sibling.
            assert r.setup('rev-parse', 'tail') == (old if phase == 'own' else head)
            journal = r.root/'.git/rebase-merge'
            assert (journal/'git-rebase-todo').read_bytes() == b''
            assert b'refs/heads/mid\n'+old+head in (journal/'update-refs').read_bytes()
            before = r.setup('for-each-ref', '--format=%(refname) %(objectname) %(symref)')
            code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
            assert code == 0 and not journal.exists(), err
            assert r.setup('for-each-ref', '--format=%(refname) %(objectname) %(symref)') == before
            assert not r.setup('status', '--short')
            r.setup('fsck', '--full', '--strict')

    for operation in ('--continue', '--abort', '--quit'):
        for event, command in {
            'redirect': '"$TEST_GIT" update-ref refs/heads/peer HEAD && "$TEST_GIT" symbolic-ref HEAD refs/heads/peer',
            'recreate': '"$TEST_GIT" update-ref refs/rewritten/onto HEAD',
            'late': '"$TEST_GIT" update-ref refs/rewritten/onto HEAD',
            'move': '"$TEST_GIT" update-ref refs/heads/topic HEAD^',
            'delete': '"$TEST_GIT" update-ref -d refs/heads/topic',
            'alias': '"$TEST_GIT" symbolic-ref refs/heads/topic refs/heads/main',
        }.items():
            if operation != '--continue' and event not in ('redirect', 'recreate'):
                continue
            r = Repo(base/operation/event, TOOLS[0], kind)
            merge_spine(r)
            r.env.update(GIT_SEQUENCE_EDITOR='awk \'{print} /^label onto/{print "break"}\' "$1" >tmp && mv tmp "$1"; :',
                         GIT_COMMITTER_DATE='1700001000 +0000')
            r.setup('rebase', '-fir', '--update-refs', 'start')
            journal = r.root/'.git/rebase-merge'
            assert (journal/'refs-to-delete').read_bytes() == b'refs/rewritten/onto\n'
            # Match deletion only; the other label is also created during --continue.
            install(r, '00* refs/rewritten/other' if event == 'late' else '00* refs/rewritten/onto', command)
            err = refuse(r, ['rebase', operation])
            if operation == '--continue':
                assert not journal.exists() and b'journal is already retired' in err and b'do not replay' in err, (event, err)
            else:
                assert (journal/'refs-to-delete').read_bytes() == b'refs/rewritten/onto\n'
            if event == 'redirect':
                assert b'HEAD changed during rebase label cleanup' in err
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
                assert r.setup('rev-parse', 'peer') == r.setup('rev-parse', 'start' if operation == '--quit' else 'main')
                if operation == '--continue':
                    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/rewritten/') == (
                        b'refs/rewritten/other\nrefs/rewritten/topic\n')
            elif event in ('recreate', 'late'):
                assert b'refs/rewritten/onto reappeared during rebase label cleanup' in err
                assert r.setup('rev-parse', 'refs/rewritten/onto') == r.setup('rev-parse', 'HEAD')
            else:
                assert b'refs/heads/topic changed after rebase updated it' in err
                inspect_ref(r, 'refs/heads/topic', event)
            if journal.exists():
                # The peer owns any recreated label. Remove it from the fixture's cleanup list before quitting.
                (journal/'refs-to-delete').write_bytes(b'')
                before = r.setup('for-each-ref', '--format=%(refname) %(objectname) %(symref)')
                code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
                assert code == 0 and not journal.exists(), err
                assert r.setup('for-each-ref', '--format=%(refname) %(objectname) %(symref)') == before
            assert not r.setup('status', '--short')
            r.setup('fsck', '--full', '--strict')


def check_graph_ownership(base, kind):
    from scenarios.sequence import merge_spine
    for mode, action in (('cancel', ': >"$1"; :'), ('fail', 'false; exit 1; :'), ('accept', ':')):
        r = Repo(base/mode, TOOLS[0], kind)
        merge_spine(r)
        old = r.setup('rev-parse', 'HEAD', 'main', 'ORIG_HEAD')
        r.env['GIT_SEQUENCE_EDITOR'] = 'echo peer >.git/rebase-merge/refs-to-delete; '+action
        code, _, err = r.call(TOOLS[1], ['rebase', '-ir', 'start'])
        assert code == 128 and b'refs-to-delete changed during rebase editor' in err, (mode, code, err)
        cleanup = r.root/'.git/rebase-merge/refs-to-delete'
        assert cleanup.read_bytes() == b'peer\n' and r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        assert r.setup('rev-parse', 'HEAD', 'main', 'ORIG_HEAD') == old
        cleanup.unlink()
        code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
        assert code == 0 and not cleanup.parent.exists() and not r.setup('status', '--short'), err
        r.setup('fsck', '--full', '--strict')

    for hook, ordinal in (('prepare-commit-msg', 1), ('post-commit', 1), ('post-commit', 3),
                          ('post-commit', 4), ('post-rewrite', 1)):
        for event, command in {
            'write': 'echo peer >"$p"',
            'replace': 'cp "$p" .git/new && mv .git/new "$p"',
            'delete': 'rm "$p"',
            'move': '"$TEST_GIT" update-ref refs/rewritten/onto other',
        }.items():
            r = Repo(base/hook/str(ordinal)/event, TOOLS[0], kind)
            merge_spine(r)
            old = r.setup('rev-parse', 'main')
            r.env.update(GIT_SEQUENCE_EDITOR=':', TEST_GIT=str(r.git), GIT_COMMITTER_DATE='1700001000 +0000')
            script = ('#!/bin/sh\necho hit >>.git/count\ntest "$(wc -l <.git/count)" -eq '+str(ordinal)+
                      ' || exit 0\np=.git/rebase-merge/refs-to-delete\ncp "$p" .git/saved && '+command+'\n')
            r.write('.git/hooks/'+hook, script.encode()).chmod(0o755)
            code, _, err = r.call(TOOLS[1], ['rebase', '-fir', 'start'])
            published = hook == 'post-rewrite'
            action = b'rebase publication' if published else b'pick commit' if ordinal == 1 else b'merge commit'
            reason = b'rebase label' if event == 'move' else b'refs-to-delete'
            assert code == 128 and reason+b' changed during '+action in err, (event, hook, ordinal, code, err)
            assert b'Successfully rebased' not in err and (r.root/'.git/count').read_bytes() == b'hit\n'*ordinal
            journal = r.root/'.git/rebase-merge'
            cleanup = journal/'refs-to-delete'
            saved = (r.root/'.git/saved').read_bytes()
            assert saved.startswith(b'refs/rewritten/onto\n')
            assert (journal/'msgnum').read_bytes().strip() == {1: b'3', 3: b'9', 4: b'10'}[4 if published else ordinal]
            todo = (journal/'git-rebase-todo').read_bytes().strip()
            if published or ordinal == 4:
                assert not todo
            else:
                assert todo.startswith(b'label topic' if ordinal == 1 else b'merge -C ')
            if event == 'delete':
                assert not cleanup.exists()
            else:
                assert cleanup.read_bytes() == (b'peer\n' if event == 'write' else saved)
            target = 'other' if event == 'move' else 'start'
            assert r.setup('rev-parse', 'refs/rewritten/onto') == r.setup('rev-parse', target)
            tip = r.setup('rev-parse', 'HEAD')
            if published:
                assert b'do not replay the completed commits' in err
                assert old != tip == r.setup('rev-parse', 'main')
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            else:
                assert r.setup('rev-parse', 'main') == old and r.call(r.git, ['symbolic-ref', '-q', 'HEAD'])[0] == 1
            # Restore the known fixture, never abort a branch that was already published.
            if event == 'move':
                r.setup('update-ref', 'refs/rewritten/onto', 'start')
            else:
                cleanup.write_bytes(saved)
            code, _, err = r.call(TOOLS[1], ['rebase', '--quit' if published else '--abort'])
            assert code == 0 and not journal.exists() and not r.setup('status', '--short'), (hook, ordinal, err)
            assert r.setup('rev-parse', 'HEAD') == (tip if published else old)
            assert not r.setup('for-each-ref', 'refs/rewritten/')
            r.setup('fsck', '--full', '--strict')

    # Resume a Git journal. The cleanup file can change inside the label transaction itself.
    for operation in ('--continue', '--abort', '--quit'):
        r = Repo(base/operation, TOOLS[0], kind)
        merge_spine(r)
        r.env['GIT_SEQUENCE_EDITOR'] = 'printf "label onto\\nbreak\\nlabel another\\n" >"$1"; :'
        r.setup('rebase', '-ir', 'start')
        journal = r.root/'.git/rebase-merge'
        cleanup = journal/'refs-to-delete'
        assert cleanup.read_bytes() == b'refs/rewritten/onto\n'
        script = b'''#!/bin/sh
if test "$1" = committed && grep -q ' refs/rewritten/' ; then
    echo peer >.git/rebase-merge/refs-to-delete
fi
'''
        hook = r.write('.git/hooks/reference-transaction', script)
        hook.chmod(0o755)
        code, _, err = r.call(TOOLS[1], ['rebase', operation])
        assert code == 128 and b'refs-to-delete changed during' in err, (operation, code, err)
        assert cleanup.read_bytes() == b'peer\n' and b'Successfully rebased' not in err
        hook.unlink()
        names = r.setup('for-each-ref', '--format=%(refname)', 'refs/rewritten/')
        assert names == (b'refs/rewritten/another\nrefs/rewritten/onto\n' if operation == '--continue' else b'')
        cleanup.write_bytes(names)
        code, _, err = r.call(TOOLS[1], ['rebase', '--quit'])
        assert code == 0 and not journal.exists() and not r.setup('for-each-ref', 'refs/rewritten/'), err
        r.setup('fsck', '--full', '--strict')


def check_graph_worktree(base, kind):
    from scenarios.sequence import merge_spine
    # A successful callback is not consent to discard either layer at the next fork.
    for event, (source, change, status) in {
        'local': ('post-commit', 'echo local >topic', b' M topic'),
        'stage': ('prepare-commit-msg', 'echo staged >topic && "$TEST_GIT" add topic', b'M  topic'),
        'both': ('post-commit', 'echo staged >topic && "$TEST_GIT" add topic && echo local >topic', b'MM topic'),
        'editor': ('editor', 'echo local >topic', b' M topic'),
        'other': ('editor', 'echo local >file', b' M file'),
        'add': ('post-commit', 'echo local >new && "$TEST_GIT" add new', b'A  new'),
        'remove': ('post-commit', 'rm file', b' D file'),
        'delete': ('prepare-commit-msg', '"$TEST_GIT" rm -q file', b'D  file'),
        'index': ('post-commit', 'echo topic-extra >topic', b''),
        'label': ('post-commit', 'echo topic-extra >topic', b''),
    }.items():
        r = Repo(base/event, TOOLS[0], kind)
        merge_spine(r)
        journal = r.root/'.git/rebase-merge'
        old = r.setup('rev-parse', 'main', 'topic', 'other')
        r.env.update(GIT_SEQUENCE_EDITOR=':', TEST_GIT=str(r.git), GIT_COMMITTER_DATE='1700001000 +0000')
        expected = b'rebase reset left pending; save your changes before continuing'
        if event in ('index', 'label'):
            # Force a content comparison without depending on the stat clock.
            r.write('.git/info/attributes', b'topic filter=peer\n')
            r.env['GIT_SEQUENCE_EDITOR'] = 'printf "label onto\\npick topic\\nlabel topic\\nreset onto\\n" >"$1"; :'
            if event == 'index':
                move = 'cp .git/index .git/new && mv .git/new .git/index'
                expected = b'index changed while checking rebase worktree'
            else:
                move = '"$TEST_GIT" update-ref refs/rewritten/onto other'
                expected = b'rebase label changed before reset'
            r.setup('config', 'filter.peer.clean', 'if test -d .git/once && mkdir .git/fired 2>/dev/null; then '+
                    move+'; fi; sed "s/-extra$//"')
        if source == 'editor':
            r.env.update(GIT_SEQUENCE_EDITOR='sed "/topic/s/^pick /reword /" "$1" >todo && mv todo "$1"; :',
                         GIT_EDITOR=change+' && echo revised >>"$1"; :')
        else:
            r.write('.git/hooks/'+source, ('#!/bin/sh\nmkdir .git/once 2>/dev/null || exit 0\n'+change+'\n').encode()).chmod(0o755)
        code, _, err = r.call(TOOLS[1], ['rebase', '-fir', 'start'])
        assert code == 128 and expected in err and b'Successfully rebased' not in err, (event, code, err)
        assert (journal/'done').read_bytes().endswith(b'label topic\n')
        assert (journal/'git-rebase-todo').read_bytes().lstrip().startswith(b'reset ')
        assert r.setup('rev-parse', 'main', 'topic', 'other') == old
        assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'refs/rewritten/topic')
        if event in ('index', 'label'):
            assert (r.root/'.git/fired').is_dir() and (r.root/'topic').read_bytes() == b'topic-extra\n'
            if event == 'label':
                assert r.setup('rev-parse', 'refs/rewritten/onto') == r.setup('rev-parse', 'other')
                r.setup('update-ref', 'refs/rewritten/onto', 'start')
        else:
            assert r.setup('status', '--short') == status+b'\n', event
            if event in ('stage', 'both'):
                assert r.setup('show', ':topic') == b'staged\n'
            if event in ('local', 'both', 'editor', 'other', 'add'):
                assert (r.root/status[3:].decode()).read_bytes() == b'local\n'
            if event == 'add':
                assert r.setup('show', ':new') == b'local\n'
        # Explicitly clear the injected changes only after checking their contents.
        r.setup('restore', '--source=HEAD', '--staged', '--worktree', '.')
        abort = event in ('index', 'label', 'remove', 'delete')
        code, _, err = r.call(TOOLS[1], ['rebase', '--abort' if abort else '--continue'])
        assert code == 0 and not journal.exists() and not r.setup('status', '--short'), (event, err)
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        if abort:
            assert r.setup('rev-parse', 'main', 'topic', 'other') == old
        else:
            assert r.setup('rev-parse', 'main^{tree}') == r.setup('rev-parse', old.splitlines()[0].decode()+'^{tree}')
            assert r.setup('log', '-2', '--first-parent', '--format=%s') == b'second\nfirst\n'
        r.setup('fsck', '--full', '--strict')


def check_graph_reload(base, kind):
    from scenarios.sequence import reset_program, merge_spine
    # A todo edit or an amendment forces a fresh plan even if the reset row was untouched.
    for event in ('amend', 'append', 'reword'):
        for tag in (False, True):
            r = Repo(base/event/str(tag), TOOLS[0], kind)
            key = 'v1' if tag else 'topic'
            ref = 'refs/tags/v1' if tag else 'refs/heads/topic'
            move = '"$TEST_GIT" update-ref '+ref+' extra'
            change = ('echo noop >>.git/rebase-merge/git-rebase-todo' if event == 'append' else
                      '"$TEST_GIT" commit -q --amend -m revised')
            action = 'reword extra' if event == 'reword' else 'exec '+move+' && '+change
            reset_program(r, action+'\nreset '+key)
            r.env.update(TEST_GIT=str(r.git), GIT_EDITOR=move+' && echo revised >>"$1"; :')
            old = r.setup('rev-parse', 'main')
            original = r.setup('rev-parse', ref).strip().decode()
            target = r.setup('rev-parse', 'topic')
            code, _, err = r.call(TOOLS[1], ['rebase', '-ir', 'HEAD'])
            assert code == 128 and b'rebase reset target changed' in err, (event, key, err)
            journal = r.root/'.git/rebase-merge'
            assert (journal/'git-rebase-todo').read_bytes().splitlines()[0] == b'reset '+key.encode()
            assert (journal/'end').read_bytes() == b'2\n' and (journal/'msgnum').read_bytes() == b'1\n'
            assert r.setup('rev-parse', 'main') == old and r.setup('rev-parse', ref) == r.setup('rev-parse', 'extra')
            assert r.setup('rev-parse', 'HEAD') != r.setup('rev-parse', 'extra')
            assert not r.setup('diff', '--cached', '--name-status') and not r.setup('diff', '--name-status')
            r.setup('update-ref', ref, original)
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 0 and not journal.exists() and r.setup('rev-parse', 'main') == target, err
            r.setup('fsck', '--full', '--strict')

    for event, change in {
        'move': '"$TEST_GIT" update-ref refs/rewritten/onto other',
        'delete': '"$TEST_GIT" update-ref -d refs/rewritten/onto',
        'cleanup': 'cp .git/rebase-merge/refs-to-delete tmp && mv tmp .git/rebase-merge/refs-to-delete',
        'reservation': 'echo peer >.git/rebase-merge/update-refs',
    }.items():
        r = Repo(base/event, TOOLS[0], kind)
        merge_spine(r)
        old = r.setup('rev-parse', 'main', 'topic', 'other')
        editor = 'sed "/topic/s/^pick /reword /" "$1" >new && mv new "$1"; :'
        r.env.update(TEST_GIT=str(r.git), GIT_SEQUENCE_EDITOR=editor, GIT_COMMITTER_DATE='1700001000 +0000',
                     GIT_EDITOR='cp .git/rebase-merge/update-refs .git/saved && '+change+' && echo edited >>"$1"; :')
        code, _, err = r.call(TOOLS[1], ['rebase', '-ir', '--update-refs', 'start'])
        expected = {'cleanup': b'refs-to-delete changed during reword', 'reservation': b'update-refs changed'}.get(
            event, b'label changed during reword')
        assert code == 128 and expected in err, (event, err)
        journal = r.root/'.git/rebase-merge'
        assert (journal/'done').read_bytes().splitlines()[-1].startswith(b'reword ')
        assert (journal/'git-rebase-todo').read_bytes().startswith(b'update-ref refs/heads/topic\n')
        assert r.setup('rev-parse', 'main', 'topic', 'other') == old
        if event == 'reservation':
            assert (journal/'update-refs').read_bytes() == b'peer\n'
            (journal/'update-refs').write_bytes((r.root/'.git/saved').read_bytes())
        if event == 'cleanup':
            assert (journal/'refs-to-delete').read_bytes() == b'refs/rewritten/onto\n'
        if event in ('move', 'delete'):
            if event == 'move':
                assert r.setup('rev-parse', 'refs/rewritten/onto') == r.setup('rev-parse', 'other')
            else:
                assert not r.setup('for-each-ref', 'refs/rewritten/onto')
            r.setup('update-ref', 'refs/rewritten/onto', 'start')
        assert r.call(TOOLS[1], ['rebase', '--abort'])[0] == 0
        assert not journal.exists() and r.setup('rev-parse', 'HEAD', 'topic', 'other') == old
        r.setup('fsck', '--full', '--strict')


    # The final merge was already editable. A peer's cleanup list must survive even with only a pick left.
    for event in ('replace', 'write', 'redirect'):
        r = Repo(base/'tail'/event, TOOLS[0], kind)
        merge_spine(r)
        r.write('last', b'last\n')
        r.setup('add', 'last')
        r.setup('commit', '-qm', 'last')
        original = r.setup('rev-parse', 'main')
        editor = 'sed "/second/s/^merge -C/merge -c/" "$1" >new && mv new "$1"; :'
        action = {'replace': 'cp "$p" tmp && mv tmp "$p"', 'write': 'echo peer >"$p"',
                  'redirect': '"$TEST_GIT" update-ref refs/rewritten/onto topic'}[event]
        r.env.update(GIT_SEQUENCE_EDITOR=editor, TEST_GIT=str(r.git), GIT_COMMITTER_DATE='1700001000 +0000',
                     GIT_EDITOR='p=.git/rebase-merge/refs-to-delete; cp "$p" .git/saved && '+action+' && echo edited >>"$1"; :')
        code, _, err = r.call(TOOLS[1], ['rebase', '-ir', 'start'])
        reason = b'label changed' if event == 'redirect' else b'refs-to-delete changed'
        assert code == 128 and reason+b' during reword' in err and b'Successfully rebased' not in err, err
        journal = r.root/'.git/rebase-merge'
        assert r.setup('rev-parse', 'main') == original
        assert (journal/'git-rebase-todo').read_bytes().startswith(b'pick '+original.strip()+b' ')
        saved = (r.root/'.git/saved').read_bytes()
        assert (journal/'refs-to-delete').read_bytes() == (b'peer\n' if event == 'write' else saved)
        if event == 'redirect':
            assert r.setup('rev-parse', 'refs/rewritten/onto') == r.setup('rev-parse', 'topic')
            r.setup('update-ref', 'refs/rewritten/onto', 'start')
        (journal/'refs-to-delete').write_bytes(saved)
        assert r.call(TOOLS[1], ['rebase', '--abort'])[0] == 0 and not journal.exists()
        assert r.setup('rev-parse', 'HEAD') == original
        r.setup('fsck', '--full', '--strict')


def check_reset_targets(base, kind):
    from scenarios.sequence import reset_program
    for event, change in {
        'move': 'update-ref refs/heads/topic extra', 'delete': 'update-ref -d refs/heads/topic',
        'shadow': 'update-ref refs/rewritten/topic extra', 'tag': 'update-ref refs/tags/v1 extra',
    }.items():
        for tail in ('', '\npick extra'):
            r = Repo(base/event/('pick' if tail else 'end'), TOOLS[0], kind)
            key = 'v1' if event == 'tag' else 'topic'
            todo = 'reset '+key+tail
            reset_program(r, 'exec "$TEST_GIT" '+change+'\n'+todo)
            r.env['TEST_GIT'] = str(r.git)
            before = r.setup('rev-parse', 'HEAD')
            original = r.setup('rev-parse', key).strip().decode()
            code, out, err = r.call(TOOLS[1], ['rebase', '-ir', 'HEAD'])
            assert code == 128 and not out, (event, code, err)
            if event == 'shadow':
                assert b'rebase label changed before reset' in err, err
            elif event != 'delete':
                assert b'rebase reset target changed' in err, err
            directory = r.root/'.git/rebase-merge'
            assert (directory/'done').read_bytes().splitlines() == [('exec "$TEST_GIT" '+change).encode()]
            pending = (directory/'git-rebase-todo').read_bytes().splitlines()
            assert pending[0] == ('reset '+key).encode() and len(pending) == 1+bool(tail), pending
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'main') == before
            assert not r.setup('diff', '--cached', '--name-status') and not r.setup('diff', '--name-status')
            if event == 'delete':
                assert not r.setup('for-each-ref', 'refs/heads/topic')
            elif event == 'shadow':
                assert r.setup('rev-parse', 'refs/rewritten/topic') == r.setup('rev-parse', 'extra')
                r.setup('update-ref', '-d', 'refs/rewritten/topic')
            else:
                assert r.setup('rev-parse', key) == r.setup('rev-parse', 'extra')
            r.setup('update-ref', 'refs/tags/v1' if event == 'tag' else 'refs/heads/topic', original)
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 0 and not directory.exists(), err
            assert r.setup('rev-parse', 'HEAD^' if tail else 'HEAD') == r.setup('rev-parse', 'topic')
            r.setup('fsck', '--strict')

    # A label made directly at an external reset must not be adopted as slot zero.
    for event in ('label', 'fork'):
        r = Repo(base/event, TOOLS[0], kind)
        reset_program(r, 'label onto\nreset topic\nlabel side\nreset onto\nbreak\nreset side\npick extra')
        r.setup('rebase', '-ir', 'HEAD')
        name = 'refs/rewritten/side' if event == 'label' else 'refs/heads/topic'
        original = r.setup('rev-parse', name).strip().decode()
        r.setup('update-ref', name, 'extra')
        before = r.state(raw=True)
        code, out, err = r.call(TOOLS[1], ['rebase', '--continue'])
        assert code == 128 and not out and b'rebase label no longer matches its external fork' in err, err
        assert r.state(raw=True) == before
        r.setup('update-ref', name, original)
        code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
        assert code == 0 and r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic'), err
        assert not r.setup('for-each-ref', 'refs/rewritten')
        r.setup('fsck', '--strict')


def check_spine_resets(base, kind):
    from scenarios.sequence import rebase_spine, merge_spine
    for mode in ('break-7', 'break-10'):
        for event in ('move', 'delete'):
            r = Repo(base/mode/event, TOOLS[0], kind)
            args, _ = next(rebase_spine(mode)(r))
            r.setup(*args)
            ref = 'refs/rewritten/branch-point'
            original = r.setup('rev-parse', ref)
            assert original == r.setup('rev-parse', 'HEAD')
            if event == 'move':
                r.setup('update-ref', ref, 'topic')
            else:
                r.setup('update-ref', '-d', ref)
            before = r.state(raw=True)
            code, out, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 128 and not out and r.state(raw=True) == before, (event, code, err)
            r.setup('update-ref', ref, original.strip().decode())
            code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
            assert code == 0 and not (r.root/'.git/rebase-merge').exists(), err
            for name in ('HEAD^2^', 'HEAD^^2^', 'HEAD~3'):
                assert r.setup('rev-parse', name) == original, name
            assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'saved^{tree}')
            assert not r.setup('for-each-ref', 'refs/rewritten')
            r.setup('fsck', '--strict')

    # Never drop an empty pick if its label would then designate a different fork.
    r = Repo(base/'filtered', TOOLS[0], kind)
    merge_spine(r)
    r.setup('switch', '-qc', 'empty', 'start^')
    r.setup('commit', '--allow-empty', '-qm', 'empty')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-ff', '-qm', 'third', 'empty')
    r.env['GIT_SEQUENCE_EDITOR'] = 'touch seen; :'
    before = r.state(raw=True)
    code, out, err = r.call(TOOLS[1], ['rebase', '-f', '-i', '-r', '--root', '--no-keep-empty'])
    assert code == 128 and not out and b'filtered rebase branch label' in err, (code, err)
    assert not (r.root/'seen').exists() and r.state(raw=True) == before
    r.setup('fsck', '--strict')


def check_branch_resets(base, kind):
    from scenarios.sequence import rebase_branches
    for mode in ('break-2', 'break-5', 'break-8', 'cousins-5'):
        r = Repo(base/mode, TOOLS[0], kind)
        args, _ = next(rebase_branches(mode)(r))
        r.setup(*args)
        original = r.setup('rev-parse', 'HEAD').strip().decode()
        r.setup('reset', '-q', '--hard', 'topic')
        before = r.state(raw=True)
        code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
        assert code == 128 and b'HEAD changed after rebase reset' in err, err
        assert r.state(raw=True) == before
        r.setup('reset', '-q', '--hard', original)
        code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
        assert code == 0 and not (r.root/'.git/rebase-merge').exists(), err
        assert r.setup('rev-parse', 'HEAD^{tree}') == r.setup('rev-parse', 'saved^{tree}')
        assert not r.setup('for-each-ref', 'refs/rewritten')
        r.setup('fsck', '--strict')


def check_private_joins(base, kind):
    from scenarios.sequence import amend_before_join
    r = Repo(base/'amend-conflict', TOOLS[0], kind)
    steps = amend_before_join(r, b'stage\n')
    r.setup(*next(steps)[0])
    args = next(steps)[0]
    code, _, err = r.call(TOOLS[1], args)
    assert code == 1 and (r.root/'.git/MERGE_HEAD').exists(), err
    # The amendment is published before its merge stops, and the staged text survives as one side.
    assert r.setup('show', 'HEAD:file') == r.setup('show', ':2:file') == b'stage\n'
    assert r.setup('show', 'HEAD:new') == b'new\n' and b'stage\n' in (r.root/'file').read_bytes()
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    code, _, err = r.call(TOOLS[1], ['rebase', '--continue'])
    assert code == 0 and r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'first'), err
    r.setup('fsck', '--strict')
    for event in ('ambiguous', 'reset', 'redirect', 'peer', 'lock'):
        r = Repo(base/event, TOOLS[0], kind)
        args = direct_rebase_draft(r, 'merge-series')
        git = r.root/'.git'
        journal = git/'rebase-merge'
        draft = git/'COMMIT_EDITMSG'
        lock = draft.with_suffix('.lock')
        r.env['GIT_COMMITTER_DATE'] = '1700001000 +0000'
        main = r.setup('rev-parse', 'main')
        if event == 'ambiguous':
            # Both stored parents of the private first join are best common ancestors.
            r.setup('switch', '-qc', 'both', 'topic')
            r.setup('merge', '-qm', 'opposite', 'start')
            r.setup('switch', '-q', 'main')
            r.env['GIT_SEQUENCE_EDITOR'] = r.env['GIT_SEQUENCE_EDITOR'].replace('saved other', 'saved both')
            old = draft.read_bytes()
            code, _, err = r.call(TOOLS[1], args)
            assert code == 128 and b'non-unique rebase merge base' in err, err
            assert not journal.exists() and draft.read_bytes() == old
            assert r.setup('rev-parse', 'HEAD') == main and not r.setup('status', '--porcelain')
            assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            r.setup('fsck', '--strict')
            continue
        r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho hook >>"$1"\necho ran >>.git/prepared\n').chmod(0o755)
        action = {'reset': 'git reset -q --hard start',
                  'redirect': 'git update-ref refs/heads/side HEAD && git symbolic-ref HEAD refs/heads/side',
                  'peer': 'echo peer >.git/COMMIT_EDITMSG', 'lock': 'echo held >.git/COMMIT_EDITMSG.lock'}[event]
        r.write('.git/hooks/post-commit', ('#!/bin/sh\n'+action+'\n').encode()).chmod(0o755)
        code, _, err = r.call(TOOLS[1], args)
        assert code == 128 and journal.is_dir() and r.setup('rev-parse', 'main') == main, err
        assert (git/'prepared').read_bytes() == b'ran\n'
        assert draft.read_bytes() == (b'peer\n' if event == 'peer' else b'join\nhook\n')
        if event in ('reset', 'redirect'):
            assert b'HEAD changed during rebase' in err and not r.setup('status', '--porcelain'), err
            assert not (r.root/'next').exists()
            assert (journal/'done').read_bytes() == b'merge -C '+main.strip()+b' topic\n'
            assert (journal/'git-rebase-todo').read_bytes() == b'merge -C '+r.setup('rev-parse', 'saved').strip()+b' other\n'
            if event == 'reset':
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'start')
            else:
                assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/side\n'
                assert r.setup('log', '-1', '--format=%B') == b'join\nhook\n\n'
        else:
            assert r.setup('show', ':next') == b'next\n'
            assert r.setup('log', '-1', '--format=%B') == b'join\nhook\n\n'
            if event == 'lock':
                assert lock.read_bytes() == b'held\n' and b'COMMIT_EDITMSG.lock' in err
                lock.unlink()
            else:
                assert not lock.exists() and b'commit message changed before saving draft' in err
            assert r.call(TOOLS[1], ['rebase', '--abort'])[0] == 0
            assert r.setup('rev-parse', 'HEAD') == main and not r.setup('status', '--porcelain')
        r.setup('fsck', '--strict')


def check_direct_rebase_draft(base, trace, kind):
    for mode in ('pick', 'interactive', 'empty', 'merge', 'merge-hook', 'series', 'resume'):
        events = ['create', 'replace', 'remove', 'held', 'pre-rebase', 'post-checkout']
        if mode == 'pick':
            events.extend(['post-index-change', 'reference-transaction'])
        if mode == 'series':
            events = ['post-commit']
        if mode == 'resume':
            events = ['post-index-change']
        for event in events:
            trial = base/mode/event
            r = Repo(trial, TOOLS[0], kind)
            args = direct_rebase_draft(r, mode)
            git = r.root/'.git'
            draft = git/'COMMIT_EDITMSG'
            lock = draft.with_suffix('.lock')
            journal = git/'rebase-merge'
            head = r.setup('rev-parse', 'main')
            tree = r.setup('rev-parse', 'main^{tree}')
            if event == 'held':
                lock.write_bytes(b'held\n')
                before = r.state(raw=True)
                code, _, err = r.call(TOOLS[1], args)
                assert code == 128 and b'COMMIT_EDITMSG.lock' in err, (mode, err)
                assert r.state(raw=True) == before and not journal.exists()
                assert lock.read_bytes() == b'held\n'
                r.setup('fsck', '--strict')
                continue
            if event in ('create', 'replace', 'remove'):
                if event == 'create':
                    draft.unlink()
                edit = draft.unlink if event == 'remove' else lambda: draft.write_bytes(b'peer\n')
                stopped_peer(trial, trace, r, [TOOLS[1], *args], 'after-create', lock, edit)
            else:
                wait = b'test -e .git/events && test -e last || exit 0\n' if mode == 'resume' else b''
                hook = r.write('.git/hooks/'+event, b'#!/bin/sh\n'+wait+b'''if ! test -e .git/hit; then
    echo peer >.git/COMMIT_EDITMSG
    touch .git/hit
fi
''')
                hook.chmod(0o755)
                code, _, err = r.call(TOOLS[1], args)
                assert code == 128 and b'commit message changed before saving draft' in err, (mode, event, err)
                assert (git/'hit').exists()
                hook.unlink()
            assert not lock.exists() and journal.is_dir()
            assert r.setup('rev-parse', 'main') == head
            if mode in ('series', 'resume'):
                assert len((git/'events').read_bytes().splitlines()) == 1
                assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'topic')
                assert r.setup('show', ':last') == b'last\n'
            else:
                assert not (git/'events').exists()
                target = 'start' if mode.startswith('merge') else 'upstream' if mode == 'empty' else 'topic'
                assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', target)
            assert not draft.exists() if event == 'remove' else draft.read_bytes() == b'peer\n'
            code, _, err = r.call(TOOLS[1], ['rebase', '--abort'])
            assert code == 0 and not journal.exists(), (mode, event, err)
            assert r.setup('rev-parse', 'HEAD') == head and r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            assert r.setup('write-tree') == tree and not r.setup('status', '--porcelain')
            assert not draft.exists() if event == 'remove' else draft.read_bytes() == b'peer\n'
            r.setup('fsck', '--strict')


def check_reword_draft(base, kind, trace=None):
    for mode, body in (('normal', AUTO_BODY), ('exhausted', AUTO_FULL)):
        for event in ('replace', 'create', 'remove'):
            r = Repo(base/mode/event, TOOLS[0], kind)
            args = rebase_draft(r, 'reword', body)
            original = r.setup('rev-parse', 'main')
            draft = r.root/'.git/COMMIT_EDITMSG'
            if event == 'create':
                draft.unlink()
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\ntouch hook-ran\n').chmod(0o755)
            r.env['GIT_EDITOR'] = 'touch editor-ran; :'
            if trace is None:
                action = b'rm .git/COMMIT_EDITMSG' if event == 'remove' else b'echo peer >.git/COMMIT_EDITMSG'
                r.write('.git/hooks/pre-commit', b'#!/bin/sh\n'+action+b'\n').chmod(0o755)
                code, _, err = r.call(TOOLS[1], args)
                assert code == 128 and b'commit message changed during rebase pre-commit hook' in err, (mode, event, err)
            else:
                edit = draft.unlink if event == 'remove' else lambda: draft.write_bytes(b'peer\n')
                stopped_peer(base/mode/event, trace, r, [TOOLS[1], *args], 'after-create', draft.with_suffix('.lock'), edit)
            assert (r.root/'.git/rebase-merge').is_dir()
            assert not (r.root/'hook-ran').exists() and not (r.root/'editor-ran').exists()
            assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'main') == original
            assert not draft.exists() if event == 'remove' else draft.read_bytes() == b'peer\n'
            assert r.call(TOOLS[1], ['rebase', '--abort'])[0] == 0
            assert not draft.exists() if event == 'remove' else draft.read_bytes() == b'peer\n'
            assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
            assert r.setup('rev-parse', 'HEAD') == original and not (r.root/'.git/rebase-merge').exists()
            r.setup('fsck', '--strict')


def check_checkout_hook(base, kind):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, 'rebase')
    original = r.setup('rev-parse', 'topic')
    r.write('.git/hooks/post-checkout', b'#!/bin/sh\ngit symbolic-ref HEAD refs/heads/main\n').chmod(0o755)
    code, _, err = r.call(TOOLS[1], args, data)
    assert code and b'HEAD changed' in err and r.setup('rev-parse', 'topic') == original, err
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n'
    assert not (r.root/'one').exists() and not r.setup('status', '--porcelain')
    assert (r.root/'.git/rebase-merge').is_dir()
    r.setup('fsck', '--strict')


def check_initial_total(base, trace, r, source):
    check_initial_file(base, trace, r, source, '--continue', 'rebase-merge', 'end', b'3\n', 'done')


def check_initial_file(base, trace, r, source, action, directory, key, content, extra):
    cmd = [TOOLS[1], 'rebase', action]
    path = '.git/'+directory+'/'+key
    for fault in (None, 'close', 'rename'):
        trial = base/str(fault)
        root = shutil.copytree(source, trial/'repo')
        target = root/path
        site = None if not fault else (*next(e for e in events if e[0] == fault and
                                            e[2] == path + ('.lock' if fault == 'close' else '')), errno.EIO)
        p, observed = io_errors.run(trace, trial, root, cmd, r.env, b'', site, 'rebase')
        if not fault:
            events = observed
            assert p.returncode == 1 and target.read_bytes() == content, p
        else:
            assert p.returncode == 128 and not target.exists(), p
        assert not target.with_suffix('.lock').exists()

    for gate, name in [('after-create', extra), ('before-exclusive', key)]:
        opening_peer(base/gate, trace, r, source, cmd, gate, key, name, directory)


def opening_peer(trial, trace, r, source, cmd, gate, key, name, directory='rebase-merge'):
    root = shutil.copytree(source, trial/'repo')
    target = root/'.git'/directory/key
    lock = target.with_name(key+'.lock')
    peer = target.with_name(name)

    def create():
        with peer.open('xb') as out:
            out.write(b'peer\n')

    stopped_peer(trial, trace, r, cmd, gate, lock, create)
    assert peer.read_bytes() == b'peer\n' and (name == key or not target.exists())
    return root


def stopped_peer(trial, trace, r, cmd, gate, lock, edit):
    root = trial/'repo'
    hit, go = trial/'hit', trial/'go'
    path = str(lock.relative_to(root/'.git'))
    env = dict(r.env, **trace, OV_OP=gate, OV_PATH=path if gate == 'after-create' else path.removesuffix('.lock'),
               OV_HIT=str(hit), OV_GO=str(go))
    with subprocess.Popen(cmd, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        try:
            deadline = time.monotonic() + 15
            while not hit.exists():
                assert p.poll() is None and time.monotonic() < deadline, gate
                time.sleep(.003)
            assert lock.exists() or lock.suffix != '.lock'
            edit()
        finally:
            go.touch()
            _, err = p.communicate(timeout=15)
    assert p.returncode == 128 and (lock.suffix != '.lock' or not lock.exists()), err


def check_rebase_opening(base, trace, kind):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, 'detach')
    cmd = [TOOLS[1], *args]
    old = r.setup('rev-parse', 'HEAD')

    def unchanged(root):
        assert (root/'file').read_bytes() == b'main\n'
        branch = subprocess.run([r.git, 'symbolic-ref', 'HEAD'], cwd=root, env=r.env, check=True, capture_output=True)
        assert branch.stdout == b'refs/heads/main\n'
        head = subprocess.run([r.git, 'rev-parse', 'HEAD'], cwd=root, env=r.env, check=True, capture_output=True)
        assert head.stdout == old
        subprocess.run([r.git, 'diff', '--cached', '--exit-code'], cwd=root, env=r.env, check=True, capture_output=True)

    probe = base/'probe'
    clean = shutil.copytree(r.root, probe/'repo')
    p, events = io_errors.run(trace, probe, clean, cmd, r.env, data, None, 'rebase')
    assert p.returncode == 1, p
    # The journal is built in private and appears in one rename, or not at all.
    private = '.git/.fori-stage-#/.fori-stage-#/'
    sites = [e for e in events if e[2].startswith(private) or e[0] == 'rename' and e[2] == '.git/rebase-merge']
    assert {op for op, _, _ in sites} == {'write', 'close', 'rename'} and sites[-1][2] == '.git/rebase-merge', sites
    for i, site in enumerate(sites):
        trial = base/str(i)
        root = shutil.copytree(r.root, trial/'repo')
        p, _ = io_errors.run(trace, trial, root, cmd, r.env, data, (*site, errno.EIO), 'rebase')
        assert p.returncode == 128 and not (root/'.git/rebase-merge').exists(), (site, p)
        assert not list((root/'.git').glob('.fori-stage-*')), site
        unchanged(root)
        assert subprocess.run(cmd, cwd=root, env=r.env, input=data, capture_output=True).returncode == 1, site

    # A journal that a peer publishes first stays as it is.
    trial = base/'peer'
    root = shutil.copytree(r.root, trial/'repo')
    journal = root/'.git/rebase-merge'

    def publish():
        journal.mkdir()
        (journal/'onto').write_bytes(b'peer\n')

    stopped_peer(trial, trace, r, cmd, 'before-exclusive', journal, publish)
    assert [(f.name, f.read_bytes()) for f in journal.iterdir()] == [('onto', b'peer\n')]
    unchanged(root)

    # Older releases and Git create the files in place and can stop between them.
    for key, files in (('orig-head', ['head-name']), ('onto', ['head-name', 'orig-head'])):
        trial = base/('partial-'+key)
        root = shutil.copytree(r.root, trial/'repo')
        (root/'.git/rebase-merge').mkdir()
        for name in files:
            shutil.copyfile(clean/'.git/rebase-merge'/name, root/'.git/rebase-merge'/name)
        for i, tool in enumerate(TOOLS):
            code, state, err = recover(trial/str(i), root, r, 'rebase', 'skip', tool)
            assert code == 1, err
            if not i:
                expected = state
            else:
                assert not difference(expected, state), difference(expected, state)
        # An older interrupted checkout or subsequent user edit is not a clean start.
        for staged in (False, True):
            (root/'file').write_bytes(b'peer\n')
            if staged:
                subprocess.run([r.git, 'add', 'file'], cwd=root, env=r.env, check=True)
            before = snapshot(r.git, trial, r.env, r.algo, raw=True)
            p = subprocess.run([TOOLS[1], 'rebase', '--skip'], cwd=root, env=r.env, capture_output=True, timeout=15)
            assert p.returncode == 1 and snapshot(r.git, trial, r.env, r.algo, raw=True) == before, p

    r.write('.git/info/attributes', b'file filter=peer\n')
    r.setup('config', 'filter.peer.smudge', 'if test -f .git/rebase-merge/onto; then echo peer >.git/rebase-merge/onto; fi; cat')
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'initial rebase journal changed' in err, err
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/main\n' and r.setup('rev-parse', 'HEAD') == old
    assert (r.root/'.git/rebase-merge/onto').read_bytes() == b'peer\n'


def check_lost_pick(base, trace, kind):
    # Exercise both the empty append and a failed lock publication. The
    # detached single-pick case has no surviving todo rows at all.
    cases = [('detach', TOOLS[0]), ('custom', TOOLS[0]), ('short', TOOLS[0]), ('keep', TOOLS[0])]
    cases.extend((case, tool) for case in ('rebase', 'last') for tool in TOOLS)
    for case, producer in cases:
        native = producer == TOOLS[1]
        work = base/(case + ('-native' if native else '-git'))
        r = Repo(work/'seed', TOOLS[0], kind)
        short = case == 'short'
        if case in ('short', 'keep'):
            case = 'rebase'
            args, data = series(r, case)
            args = ['-c', 'rebase.abbreviateCommands=true', *args] if short else ['rebase', '--empty=keep', 'main']
        elif case == 'last':
            phase, args, data = list(phases(r, 'rebase', producer))[-1]
            assert phase == 'continue'
        elif case == 'custom':
            # Only the producer knows the original comment prefix.
            case = 'detach'
            args, data = series(r, case)
            args = ['-c', 'core.commentChar=;', *args]
        else:
            args, data = series(r, case)
        _, _, events = run(work/'probe', trace, r, producer, args, data)
        path = '.git/rebase-merge/done' + ('.lock' if native else '')
        sites = [pair for pair in events if pair[1] == path]
        assert len(sites) == (2 if case == 'rebase' else 1), events
        for pos, site in enumerate(sites, 2 if case == 'last' else 0):
            cut = work/str(pos)
            source, code, _ = run(cut, trace, r, producer, args, data, (*site, 'error'))
            assert code == (128 if native else 1), (site, code)
            journal = source/'.git/rebase-merge'
            backup = (journal/'git-rebase-todo.backup').read_bytes()
            plan = [line for line in backup.splitlines(keepends=True) if line.startswith(b'pick ')]
            if short:
                assert not plan and backup.startswith(b'p ')
                plan = [b'pick ' + line[2:] for line in backup.splitlines(keepends=True) if line.startswith(b'p ')]
            assert (journal/'git-rebase-todo').read_bytes() == b''.join(plan[pos+1:])
            if native and not pos:
                assert not (journal/'done').exists()
            else:
                assert (journal/'done').read_bytes() == b''.join(plan[:pos])
            missing = plan[pos].split()[1]
            original = (journal/'orig-head').read_bytes()
            branch = (journal/'head-name').read_bytes()
            variants = ['recount', 'absent', 'repair']
            if not native:
                variants.extend(['verb', 'partial-id'])
            for event in variants:
                trial = cut/event
                repo = shutil.copytree(source, trial/'repo')
                state = repo/'.git/rebase-merge'

                def call(tool, *argv, editor=':'):
                    return subprocess.run([tool, *argv], cwd=repo, env=dict(r.env, GIT_SEQUENCE_EDITOR=editor),
                                          capture_output=True, timeout=15)

                def git(*argv):
                    p = call(r.git, *argv)
                    p.check_returncode()
                    return p.stdout

                staged = native and not pos
                if event == 'recount':
                    # A failed continue by the other client can leave end
                    # agreeing with the truncated files. No synthetic count.
                    if not staged:
                        (repo/'unrelated').write_bytes(b'local edit\n')
                        git('add', 'unrelated')
                    p = call(r.git, 'rebase', '--continue')
                    assert p.returncode == 1 and b'you have staged changes' in p.stderr, p
                    assert (state/'end').read_bytes() == f'{len(plan)-1}\n'.encode()
                    git('restore', '--staged', '--worktree', 'one' if staged else 'unrelated')
                elif staged:
                    git('restore', '--staged', '--worktree', 'one')
                if event == 'repair':
                    # With the original count, an explicit repair must reach
                    # the intended conflict or publish the missing final pick.
                    editor = f'{{ echo pick {missing.decode()}; sed -n p "$1"; }} >"$1.new" && mv "$1.new" "$1" && :'
                    call(TOOLS[1], 'rebase', '--edit-todo', editor=editor).check_returncode()
                    p = call(TOOLS[1], 'rebase', '--continue')
                    if case == 'last':
                        p.check_returncode()
                        check_completion(snapshot(r.git, trial, r.env, r.algo))
                        git('fsck', '--strict')
                        continue
                    assert p.returncode == 1 and git('ls-files', '-u', 'file'), p
                    if case == 'rebase':
                        assert git('show', 'HEAD:one') == b'first\n'
                    assert git('rev-parse', 'REBASE_HEAD').strip() == plan[0 if case == 'detach' else 1].split()[1]
                    continue
                if event == 'absent':
                    (state/'end').unlink()
                elif event in ('verb', 'partial-id'):
                    # Even with end intact a partial append must not count
                    # as a completed operation. Keep its bytes for diagnosis.
                    with (state/'done').open('ab') as out:
                        out.write(plan[pos][:1 if event == 'verb' else 10])
                before = snapshot(r.git, trial, r.env, r.algo, raw=True)
                for action in ('--continue', '--edit-todo', '--continue'):
                    p = call(TOOLS[1], 'rebase', action, editor='touch editor-ran; :')
                    assert p.returncode == 1 and b'incomplete rebase todo' in p.stderr and missing in p.stderr, p
                    assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before, (site, event, action)
                assert (state/'git-rebase-todo.backup').read_bytes() == backup
                call(TOOLS[1], 'rebase', '--abort').check_returncode()
                assert not state.exists() and git('symbolic-ref', 'HEAD') == branch
                assert git('rev-parse', 'HEAD') == original and not git('status', '--porcelain')
                git('fsck', '--strict')


def check_program_gap(base, trace, kind):
    for mode in ('interactive', 'exec', 'short-exec', 'updates'):
        work = base/mode
        r = Repo(work/'seed', TOOLS[0], kind)
        args, data = series(r, 'rebase')
        r.env['GIT_SEQUENCE_EDITOR'] = ':'
        if mode == 'interactive':
            args.insert(1, '-i')
        elif mode == 'updates':
            r.setup('branch', 'mid', 'topic~2')
            args.insert(1, '--update-refs')
        else:
            args[1:1] = ['-x', 'echo ran >>exec-log']
            if mode == 'short-exec':
                args = ['-c', 'rebase.abbreviateCommands=true', *args]
        _, _, events = run(work/'probe', trace, r, r.git, args, data)
        sites = [e for e in events if e[1] == '.git/rebase-merge/done']
        assert len(sites) == {'interactive': 2, 'updates': 4}.get(mode, 3), events
        # The update-ref and its blank separator have separate append sites.
        positions = (0, 3) if mode == 'updates' else range(len(sites))
        for pos in positions:
            trial = work/str(pos)
            root, code, _ = run(trial, trace, r, r.git, args, data, (*sites[pos], 'error'))
            journal = root/'.git/rebase-merge'
            assert code == 1 and journal.exists(), (sites[pos], code)
            backup = (journal/'git-rebase-todo.backup').read_bytes()
            plan = backup.split(b'\n\n# Rebase ', 1)[0].splitlines()
            missing = plan[pos]
            is_exec = missing.startswith((b'exec ', b'x '))
            reason = b'exec is missing' if is_exec else missing.split()[1]
            if mode == 'short-exec':
                assert plan[0].startswith(b'p ') and plan[1].startswith(b'x ')

            def call(tool, *argv):
                env = dict(r.env, GIT_SEQUENCE_EDITOR='touch editor-ran; :')
                return subprocess.run([tool, *argv], cwd=root, env=env, capture_output=True, timeout=15)

            if is_exec:
                # With the original total intact, an explicit reinsertion must
                # run exactly once. A partial append is not a completed exec.
                repaired = shutil.copytree(root, work/'repair')
                editor = '''{ echo 'exec echo ran >>exec-log'; sed -n p "$1"; } >"$1.new" && mv "$1.new" "$1" && :'''
                subprocess.run([TOOLS[1], 'rebase', '--edit-todo'], cwd=repaired,
                               env=dict(r.env, GIT_SEQUENCE_EDITOR=editor), capture_output=True, check=True, timeout=15)
                p = subprocess.run([TOOLS[1], 'rebase', '--continue'], cwd=repaired, env=r.env,
                                   capture_output=True, timeout=15)
                assert p.returncode == 1 and (repaired/'exec-log').read_bytes() == b'ran\n', p
                stopped = subprocess.check_output([r.git, 'rev-parse', 'REBASE_HEAD'], cwd=repaired,
                                                  env=r.env, timeout=15)
                assert stopped.strip() == plan[2].split()[1]
                subprocess.run([TOOLS[1], 'rebase', '--abort'], cwd=repaired, env=r.env,
                               capture_output=True, check=True, timeout=15)
                subprocess.run([r.git, 'fsck', '--strict'], cwd=repaired, env=r.env,
                               capture_output=True, check=True, timeout=15)
                done = journal/'done'
                prefix = done.read_bytes()
                done.write_bytes(prefix + b'exec echo')
                before = snapshot(r.git, trial, r.env, r.algo, raw=True)
                for action in ('--continue', '--skip', '--edit-todo'):
                    p = call(TOOLS[1], 'rebase', action)
                    assert p.returncode == 1 and reason in p.stderr, (mode, action, p)
                    assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
                done.write_bytes(prefix)

            # Use a real staged refusal to reduce end without executing a command.
            (root/'unrelated').write_bytes(b'local edit\n')
            call(r.git, 'add', 'unrelated').check_returncode()
            p = call(r.git, 'rebase', '--continue')
            assert p.returncode == 1 and b'you have staged changes' in p.stderr, p
            assert int((journal/'end').read_bytes()) == len([row for row in plan if row])-1
            call(r.git, 'restore', '--staged', '--worktree', 'unrelated').check_returncode()
            log = root/'exec-log'
            if log.exists():
                assert log.read_bytes() == b'ran\n' and pos == 2
            before = snapshot(r.git, trial, r.env, r.algo, raw=True)
            for action in (['--skip'] if is_exec else []) + ['--edit-todo', '--continue']:
                p = call(TOOLS[1], 'rebase', action)
                assert p.returncode == 1 and b'incomplete rebase todo' in p.stderr and reason in p.stderr, p
                assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before, (mode, pos, action)
            assert (journal/'git-rebase-todo.backup').read_bytes() == backup
            call(TOOLS[1], 'rebase', '--abort').check_returncode()
            assert not journal.exists() and call(r.git, 'symbolic-ref', 'HEAD').stdout == b'refs/heads/topic\n'
            assert call(r.git, 'rev-parse', 'HEAD').stdout == r.setup('rev-parse', 'topic')
            call(r.git, 'fsck', '--strict').check_returncode()


def progress_series(base, trace, kind, producer, mode):
    r = Repo(base/'seed', TOOLS[0], kind)
    # Identical titles and authors must not authenticate adjacent picks.
    for name in ('base', 'first', 'second', 'third'):
        r.write(name, name.encode()+b'\n')
        r.setup('add', name)
        r.setup('commit', '-qm', 'same')
    r.setup('branch', 'topic')
    r.setup('branch', 'mid', 'HEAD~')
    if mode != 'revert':
        r.setup('reset', '-q', '--hard', 'topic~3')
    r.write('extra', b'extra\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'same')
    if mode in ('revert', 'cherry-pick'):
        args = [mode, 'topic~3..topic']
        if mode == 'revert' and producer == TOOLS[1]:
            args.insert(1, '--reference')
    else:
        r.setup('switch', '-q', 'topic')
        args = ['rebase', '-i', 'main']
        if mode == 'update-ref':
            args.insert(2, '--update-refs')
            r.env['GIT_SEQUENCE_EDITOR'] = ':'
        else:
            edit = ('awk \'{print} NR==1 {print "exec echo ran >>exec-log"}\'' if mode == 'exec'
                    else f"sed '2s/^pick /{mode} /'")
            r.env['GIT_SEQUENCE_EDITOR'] = edit + ' "$1" >tmp && mv tmp "$1"; :'
    clean = base/'probe'
    root = shutil.copytree(r.root, clean/'repo')
    p, _ = io_errors.run(trace, clean, root, [producer, *args], r.env, b'', None, args[0])
    p.check_returncode()
    assert (root/'exec-log').exists() == (mode == 'exec')
    assert (root/'second').exists() == (mode != 'revert')
    if mode == 'update-ref':
        mid = subprocess.check_output([r.git, 'rev-parse', 'mid'], cwd=root, env=r.env, timeout=10)
        assert mid != r.setup('rev-parse', 'mid')
    return r, args, writes(clean/'io.log', root)


def check_interactive_progress(base, trace, kind):
    for mode in ('exec', 'fixup', 'squash', 'update-ref'):
        for i, producer in enumerate(TOOLS):
            work = base/mode/str(i)
            r, args, events = progress_series(work, trace, kind, producer, mode)
            pos = 2 if mode == 'update-ref' else 1
            for file in (('done.lock', 'msgnum.lock') if i else ('done',)):
                site = [e for e in events if e[1] == '.git/rebase-merge/'+file][pos]
                trial = work/file
                root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
                assert code == (128 if i else 1), (mode, site, code)
                journal = root/'.git/rebase-merge'
                done = (journal/'done').read_bytes().splitlines()
                assert len(done) == pos + (file == 'msgnum.lock'), (mode, done)
                assert int((journal/'msgnum').read_bytes()) == pos
                assert not (root/'exec-log').exists()
                before = snapshot(r.git, trial, r.env, r.algo, raw=True)
                for action in ('--continue', '--skip'):
                    p = subprocess.run([TOOLS[1], 'rebase', action], cwd=root, env=r.env,
                                       capture_output=True, timeout=15)
                    if mode == 'update-ref':
                        reason = b'incomplete update-ref checkpoint' if file == 'msgnum.lock' else b'missing pending update-ref'
                        assert p.returncode == 128 and reason in p.stderr, p
                    else:
                        assert p.returncode == 1 and b'incomplete rebase todo' in p.stderr, p
                    assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before, (mode, site, action)
                subprocess.run([TOOLS[1], 'rebase', '--abort'], cwd=root, env=r.env, check=True,
                               capture_output=True, timeout=15)
                assert not journal.exists()
                assert subprocess.check_output([r.git, 'rev-parse', 'HEAD'], cwd=root, env=r.env,
                                               timeout=10) == r.setup('rev-parse', 'topic')
                subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True,
                               capture_output=True, timeout=15)


def check_replay_row(base, kind, producer, command):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, command)
    assert r.call(producer, args, data)[0] == 1
    journal = r.root/'.git/sequencer'
    todo = journal/'todo'
    original = todo.read_bytes()
    current, tail = original.splitlines(keepends=True)
    assert current.endswith(b' second\n')
    # A displaced first row is not a request to consume its successor.
    for action in ('--skip', '--continue'):
        if action == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        for damaged, error in [(tail, b'does not match the pending operation'),
                               (b'# no command\n', b'missing current sequencer command')]:
            todo.write_bytes(damaged)
            before = r.state(raw=True)
            code, _, err = r.call(TOOLS[1], [command, action])
            assert code == 128 and error in err, (command, action, code, err)
            assert r.state(raw=True) == before
    # An explicit repair with full IDs and a comment is still valid.
    marker = 'CHERRY_PICK_HEAD' if command == 'cherry-pick' else 'REVERT_HEAD'
    full = r.setup('rev-parse', marker).strip()
    todo.write_bytes(b'# repaired\n' + current.replace(current.split()[1], full, 1) + tail)
    code, _, err = r.call(TOOLS[1], [command, '--continue'])
    assert code == 0 and not journal.exists(), (command, code, err)
    assert (r.root/'file').read_bytes() == b'resolved\n'
    assert (r.root/'three').exists() == (command == 'cherry-pick')
    assert (r.root/'one').exists() == (command == 'cherry-pick')
    r.setup('fsck', '--strict')


def check_pick_overlap(base, trace, kind, producer, conflict, first):
    r = Repo(base/'seed', TOOLS[0], kind)
    for path, body in [('file', b'base\nline\nlast\n'), ('one', b'first\n'),
                       ('file', b'second\nline\nlast\n'), ('three', b'third\n')]:
        r.write(path, body)
        r.setup('add', path)
        r.setup('commit', '-qm', 'same')
    r.setup('branch', 'topic')
    r.setup('reset', '-q', '--hard', 'topic~3')
    local = b'opposing\nline\nlast\n' if conflict else b'base\nline\nlocal\n'
    r.write('file', local)
    r.setup('commit', '-qam', 'same')
    # On the first row the starting commit itself touched the same file.
    args = ['cherry-pick', 'topic~2..topic' if first else 'topic~3..topic']
    probe = base/'probe'
    root = shutil.copytree(r.root, probe/'repo')
    p, _ = io_errors.run(trace, probe, root, [producer, *args], r.env, b'', None, args[0])
    assert p.returncode == int(conflict), p
    events = writes(probe/'io.log', root)
    todos = [e for e in events if e[1] == '.git/sequencer/todo.lock']
    pending = events[todos[0 if first else 1][0]]
    assert pending[1].startswith('.git/objects/'), events
    # The file was already different from both source versions before the
    # first pick. A genuine merged pick changes it again, without matching either.
    for site in ([pending] if conflict else [pending, todos[-1]]):
        trial = base/str(site[0])
        root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
        assert code == 128 and (root/'one').exists() != first and not (root/'three').exists(), site
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'cherry-pick', '--continue'], cwd=root, env=r.env,
                           capture_output=True, timeout=15)
        if site == pending:
            assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
            assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
            assert (root/'file').read_bytes() == local
            subprocess.run([TOOLS[1], 'cherry-pick', '--abort'], cwd=root, env=r.env,
                           capture_output=True, check=True, timeout=15)
            assert not (root/'one').exists() and (root/'file').read_bytes() == local
        else:
            p.check_returncode()
            assert (root/'file').read_bytes() == b'second\nline\nlocal\n' and (root/'three').exists()
        subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True,
                       capture_output=True, timeout=15)


def check_pick_tree(base, trace, kind, producer, mode):
    r = Repo(base/'seed', TOOLS[0], kind)
    args = ['cherry-pick']
    if mode == 'empty':
        # The first and second picks have identical metadata and trees. The
        # last -x line, not an inherited origin, identifies the current one.
        r.setup('commit', '--allow-empty', '-qm', 'base')
        inherited = r.setup('rev-parse', 'HEAD').strip().decode()
        for _ in range(2):
            r.setup('commit', '--allow-empty', '-qm', f'same\n\n(cherry picked from commit {inherited})')
        args.extend(['-x', '--allow-empty'])
    else:
        for content in (b'base\nx\ny\nz\nlast\n', b'first\nx\ny\nz\nlast\n',
                        b'first\nx\nsecond\nz\nlast\n' if mode == 'independent' else b'second\nx\ny\nz\nlast\n'):
            r.write('file', content)
            r.setup('add', 'file')
            r.setup('commit', '-qm', 'same')
    r.write('three', b'third\n')
    r.setup('add', 'three')
    r.setup('commit', '-qm', 'third')
    r.setup('branch', 'topic')
    r.setup('reset', '-q', '--hard', 'topic~3')
    if mode == 'rename':
        r.setup('mv', 'file', 'moved')
        r.setup('commit', '-qm', 'rename')
    elif mode != 'empty':
        r.write('file', b'base\nx\ny\nz\nlocal\n')
        r.setup('commit', '-qam', 'local')
    args.append('topic~3..topic')
    probe = base/'probe'
    root = shutil.copytree(r.root, probe/'repo')
    p, _ = io_errors.run(trace, probe, root, [producer, *args], r.env, b'', None, args[0])
    p.check_returncode()
    events = writes(probe/'io.log', root)
    _, second, third = [e for e in events if e[1] == '.git/sequencer/todo.lock']
    pending = events[second[0]]
    if mode == 'empty':
        if producer == TOOLS[0] and kind.endswith('-reftable'):
            assert pending[1].startswith('.git/reftable/') and pending[1].endswith('-#.temp'), events
        else:
            assert pending[1] == ('.git/MERGE_MSG.lock' if producer == TOOLS[0] else '.git/index.lock'), events
    elif mode != 'rename':
        assert pending[1].startswith('.git/objects/'), events
    # For a rename both cuts follow publication, first of row one then two.
    # Otherwise isolate the two sides of the middle pick.
    for site in ([second, third] if mode == 'rename' else [pending, third]):
        trial = base/str(site[0])
        root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
        assert code == 128 and not (root/'three').exists(), (site, code)
        if mode == 'same' and site == third:
            # Reconstruction is read-only even if attributes changed after the cut.
            attrs = root/'.git/info/attributes'
            attrs.parent.mkdir(exist_ok=True)
            attrs.write_bytes(b'file merge=peer\n')
            before = snapshot(r.git, trial, r.env, r.algo, raw=True)
            p = subprocess.run([TOOLS[1], '-c', 'merge.peer.driver=touch ran', 'cherry-pick', '--continue'],
                               cwd=root, env=r.env, capture_output=True, timeout=15)
            assert p.returncode == 128 and b'custom merge driver' in p.stderr and not (root/'ran').exists(), p
            assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
            attrs.unlink()
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'cherry-pick', '--continue'], cwd=root, env=r.env,
                           capture_output=True, timeout=15)
        if site == pending:
            assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, (mode, site, p)
            assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
            subprocess.run([TOOLS[1], 'cherry-pick', '--abort'], cwd=root, env=r.env,
                           capture_output=True, check=True, timeout=15)
            assert not (root/'three').exists()
        else:
            p.check_returncode()
            assert (root/'three').read_bytes() == b'third\n'
            assert not (root/'.git/sequencer').exists()
            if mode == 'empty':
                log = subprocess.check_output([r.git, 'log', '--format=%B'], cwd=root, env=r.env, timeout=15)
                for ref in ('topic~2', 'topic~1', 'topic'):
                    origin = b'(cherry picked from commit ' + r.setup('rev-parse', ref).strip() + b')'
                    assert log.count(origin) == 1, log
            elif mode == 'rename':
                assert not (root/'file').exists() and (root/'moved').read_bytes() == b'second\nx\ny\nz\nlast\n'
            else:
                expected = b'first\nx\nsecond\nz\nlocal\n' if mode == 'independent' else b'second\nx\ny\nz\nlocal\n'
                assert (root/'file').read_bytes() == expected
        subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True,
                       capture_output=True, timeout=15)


def check_pick_root(base, trace, kind, producer, forward):
    r = Repo(base/'seed', TOOLS[0], kind)
    for name in ('first', 'second'):
        r.write(name, b'file\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
        r.setup('tag', name)
    r.setup('switch', '--orphan', 'new')
    if not forward:
        r.write('other', b'other\n')
        r.setup('add', 'other')
        r.setup('commit', '-qm', 'local')
    args = ['cherry-pick', *(['--ff'] if forward else []), 'first', 'second']
    probe = base/'probe'
    root = shutil.copytree(r.root, probe/'repo')
    p, _ = io_errors.run(trace, probe, root, [producer, *args], r.env, b'', None, args[0])
    p.check_returncode()
    _, site = [e for e in writes(probe/'io.log', root) if e[1] == '.git/sequencer/todo.lock']
    root, code, _ = run(base/'cut', trace, r, producer, args, b'', (*site, 'error'))
    assert code == 128 and (root/'first').exists() and not (root/'second').exists()
    subprocess.run([TOOLS[1], 'cherry-pick', '--continue'], cwd=root, env=r.env, check=True,
                   capture_output=True, timeout=15)
    assert (root/'first').exists() and (root/'second').exists() and (root/'other').exists() != forward
    tip = subprocess.check_output([r.git, 'rev-parse', 'HEAD'], cwd=root, env=r.env, timeout=15)
    assert (tip == r.setup('rev-parse', 'second')) == forward
    subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True,
                   capture_output=True, timeout=15)


def check_revert_row(base, trace, kind, producer, mode):
    r = Repo(base/'seed', TOOLS[0], kind)
    for path, text in [('file', b'base'), ('one', b'first'), ('file', b'second')]:
        r.write(path, text+b'\nx\ny\nz\nlast\n')
        r.setup('add', path)
        r.setup('commit', '-qm', text.decode())
    r.setup('branch', 'topic')
    source = r.setup('rev-parse', 'topic').strip()
    command = ['revert', *(['--reference'] if mode == 'reference' else [])]
    args = [*command, 'topic', 'topic~1']
    # A real earlier revert supplies even the abbreviated reference and date.
    r.setup(*command, 'topic')
    prior = r.setup('rev-parse', 'HEAD').strip()
    r.setup('reset', '--hard', 'topic')
    if mode == 'rename':
        r.setup('mv', 'file', 'moved')
        r.setup('commit', '-qm', 'rename')
    elif mode == 'manual':
        r.write('file', b'local\nx\ny\nz\nlast\n')
        r.setup('commit', '-qam', 'local')
    else:
        # Make the inverse tree new, so the cut precedes any checkout.
        r.write('local', b'local\n')
        r.setup('add', 'local')
        r.setup('commit', '-qm', 'local')
    start = r.setup('rev-parse', 'HEAD').strip()

    def git(root, *cmd):
        return subprocess.check_output([r.git, *cmd], cwd=root, env=r.env, timeout=15)

    def refuse(trial):
        root = trial/'repo'
        tip = git(root, 'rev-parse', 'HEAD')
        assert git(root, 'show', '-s', '--format=%B', 'HEAD') == git(root, 'show', '-s', '--format=%B', prior)
        assert source.startswith((root/'.git/sequencer/todo').read_bytes().split()[1])
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'revert', '--continue'], cwd=root, env=r.env, capture_output=True, timeout=15)
        assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr and source in p.stderr, p
        assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
        subprocess.run([TOOLS[1], 'revert', '--quit'], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)
        assert git(root, 'rev-parse', 'HEAD') == tip and (root/'one').is_file()
        assert not (root/'.git/sequencer').exists() and not git(root, 'status', '--porcelain')
        git(root, 'fsck', '--strict')

    trial = base/'cut'
    if mode == 'manual':
        assert r.call(producer, args)[0] == 1 and r.setup('ls-files', '-u', 'file')
        root = shutil.copytree(r.root, trial/'repo')
        # Identical commit IDs, but only the actual resolution has saved stages.
        for dest in (root, r.root):
            if dest == r.root:
                git(dest, 'reset', '--hard', 'HEAD')
            (dest/'file').write_bytes(b'manual\nx\ny\nz\nlast\n')
            git(dest, 'add', 'file')
            git(dest, 'commit', '-C', prior)
        assert git(root, 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        undo = git(root, 'ls-files', '--resolve-undo').splitlines()
        assert len(undo) == 3 and not r.setup('ls-files', '--resolve-undo')
        refuse(base/'seed')
        # Keep the commit and reflog, but replace the saved conflict's base.
        stale = shutil.copytree(root, base/'stale/repo')
        records = [b'0 '+b'0'*len(source)+b'\tfile', undo[0].replace(undo[0].split()[1], undo[2].split()[1]),
                   *undo[1:]]
        subprocess.run([r.git, 'update-index', '--index-info'], input=b'\n'.join(records)+b'\n',
                       cwd=stale, env=r.env, check=True, capture_output=True, timeout=15)
        git(stale, 'add', 'file')
        assert git(stale, 'ls-files', '--resolve-undo').splitlines() == records[1:]
        refuse(base/'stale')
    else:
        probe = base/'probe'
        root = shutil.copytree(r.root, probe/'repo')
        p, _ = io_errors.run(trace, probe, root, [producer, *args], r.env, b'', None, 'revert')
        p.check_returncode()
        events = writes(probe/'io.log', root)
        first, second = [e for e in events if e[1] == '.git/sequencer/todo.lock']
        site = second if mode == 'rename' else events[first[0]]
        assert mode == 'rename' or site[1].startswith('.git/objects/'), events
        root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
        assert code == 128 and (root/'one').is_file(), (site, code)
        if mode != 'rename':
            assert git(root, 'rev-parse', 'HEAD').strip() == start
            wrong = shutil.copytree(root, base/'wrong/repo')
            (wrong/'file').write_bytes(b'second\nx\ny\nz\nlocal\n')
            git(wrong, 'commit', '-a', '-C', prior)
            refuse(base/'wrong')
            git(root, *command, 'topic')
        assert git(root, 'rev-parse', 'HEAD') == git(base/'probe/repo', 'rev-parse', 'HEAD^')
    committed = git(root, 'rev-parse', 'HEAD').strip()
    subprocess.run([TOOLS[1], 'revert', '--continue'], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)
    assert git(root, 'rev-parse', 'HEAD^', 'HEAD~2').splitlines() == [committed, start]
    assert not (root/'one').exists() and not (root/'.git/sequencer').exists()
    path = 'moved' if mode == 'rename' else 'file'
    assert (root/path).read_bytes() == (b'manual' if mode == 'manual' else b'base')+b'\nx\ny\nz\nlast\n'
    assert not git(root, 'status', '--porcelain')
    git(root, 'fsck', '--strict')


def check_pick_resolution(base, trace, kind, producer):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, 'cherry-pick')
    assert r.call(producer, args, data)[0] == 1
    r.write('file', b'manual resolution\n')
    r.setup('add', 'file')
    args = ['cherry-pick', '--continue']
    _, _, events = run(base/'probe', trace, r, producer, args, b'')
    site = next(e for e in events if e[1] == '.git/sequencer/todo.lock')
    root, code, _ = run(base/'cut', trace, r, producer, args, b'', (*site, 'error'))
    assert code == 128 and not (root/'three').exists()
    committed = subprocess.check_output([r.git, 'rev-parse', 'HEAD'], cwd=root, env=r.env, timeout=15)
    subprocess.run([TOOLS[1], *args], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)
    assert subprocess.check_output([r.git, 'rev-parse', 'HEAD^'], cwd=root, env=r.env, timeout=15) == committed
    assert (root/'file').read_bytes() == b'manual resolution\n' and (root/'three').exists()
    subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True,
                   capture_output=True, timeout=15)


def expected_tail(r, base, command, *tail):
    # Independent history oracle: apply only the rows explicitly retained.
    root = shutil.copytree(r.root, base/'expected')
    subprocess.run([r.git, command, *tail], cwd=root, env=r.env, capture_output=True, check=True, timeout=15)
    return subprocess.check_output([r.git, 'rev-parse', 'HEAD'], cwd=root, env=r.env, timeout=15).strip()


def ambiguous_replay(r, trial, command, source, tip, expected, *, manual=False):
    root = trial/'repo'
    before = snapshot(r.git, trial, r.env, r.algo, raw=True)
    p = subprocess.run([TOOLS[1], command, '--continue'], cwd=root, env=r.env, capture_output=True, timeout=15)
    assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
    for choice in (source, b'--skip', b'--continue', b'--abort'):
        assert b'git '+command.encode()+b' '+choice in p.stderr, p
    assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before

    def git(repo, *args):
        return subprocess.check_output([r.git, *args], cwd=repo, env=r.env, timeout=15)

    if manual:
        # A real resolution committed after the cut must still authorize the tail.
        copy = shutil.copytree(root, trial/'manual')
        p = subprocess.run([r.git, command, source], cwd=copy, env=r.env, capture_output=True, timeout=15)
        assert p.returncode == 1 and git(copy, 'ls-files', '-u', 'file'), p
        (copy/'file').write_bytes(b'manual\n')
        git(copy, 'add', 'file')
        git(copy, 'commit', '--no-edit')
        resolved = git(copy, 'rev-parse', 'HEAD').strip()
        subprocess.run([TOOLS[1], command, '--continue'], cwd=copy, env=r.env, check=True,
                       capture_output=True, timeout=15)
        assert git(copy, 'rev-parse', 'HEAD~1', 'HEAD~2').splitlines() == [resolved, tip]
        subject = b'third\n' if command == 'cherry-pick' else b'Revert "first"\n'
        assert git(copy, 'show', '-s', '--format=%s', 'HEAD') == subject
        assert not (copy/'.git/sequencer').exists() and (copy/'file').read_bytes() == b'manual\n'
        assert (copy/('three' if command == 'cherry-pick' else 'one')).exists() == (command == 'cherry-pick')
        git(copy, 'fsck', '--strict')

    # An interrupted checkout can have left an unstaged conflict file.
    # Preserve it on both paths; it is not authority to overwrite user edits.
    dirty = git(root, 'diff', '--binary')
    if manual:
        assert not dirty
    abort = shutil.copytree(root, trial/'abort')
    for dest, action, target in ((abort, '--abort', tip), (root, '--skip', expected)):
        subprocess.run([TOOLS[1], command, action], cwd=dest, env=r.env, check=True, capture_output=True, timeout=15)
        assert git(dest, 'rev-parse', 'HEAD', 'main').splitlines() == [target, target]
        assert git(dest, 'symbolic-ref', 'HEAD') == b'refs/heads/main\n'
        refs = references(r.git, dest, r.env)
        assert not refs.keys() & {'error', b'CHERRY_PICK_HEAD', b'REVERT_HEAD'}, refs
        auto = (b'', git(dest, 'rev-parse', 'HEAD^{tree}').strip(), b'') if action == '--skip' else None
        assert refs.get(b'AUTO_MERGE') == auto, refs
        assert not (dest/'.git/sequencer').exists() and not git(dest, 'diff', '--cached')
        assert git(dest, 'diff', '--binary') == dirty and not git(dest, 'ls-files', '--others')
        git(dest, 'fsck', '--strict')


def check_stale_reset(base, trace, kind, producer, command, mode):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, _ = series(r, command)
    pick = command == 'cherry-pick'
    tip = r.setup('rev-parse', 'HEAD').strip()
    if mode in ('conflict', 'skip', 'prior'):
        args = [command, 'topic~1', 'topic' if pick else 'topic~2']
    if mode in ('skip', 'prior'):
        expected = expected_tail(r, base, command, args[2])
    if mode == 'prior':
        assert r.call(producer, args[:2])[0] == 1 and r.setup('ls-files', '-u', 'file')
        marker = r.setup('rev-parse', 'AUTO_MERGE').strip()
        r.setup(command, '--quit')
    # Leave exactly the same reset subject and ORIG_HEAD as a skip, but
    # before this sequencer exists. A stale matching draft is independent.
    if mode == 'draft':
        r.setup('reset', '--hard', 'HEAD')
        r.write('.git/COMMIT_EDITMSG', b'first\n')
    else:
        r.setup('reset', '--hard', tip.decode())
    if mode == 'prior':
        assert r.setup('cat-file', '-t', marker) == b'tree\n'
    if mode == 'skip':
        assert r.call(producer, args)[0] == 1 and r.setup('ls-files', '-u', 'file')
        args = [command, '--skip']
    probe = base/'probe'
    root = shutil.copytree(r.root, probe/'repo')
    p, _ = io_errors.run(trace, probe, root, [producer, *args], r.env, b'', None, command)
    assert p.returncode == (0 if mode == 'skip' else 1), (command, mode, p)
    events = writes(probe/'io.log', root)
    todo = next(e for e in events if e[1] == '.git/sequencer/todo.lock')
    site = todo if mode == 'skip' else events[todo[0]]
    if mode == 'prior':
        assert site[1] == 'file', events
        assert subprocess.check_output([r.git, 'rev-parse', 'AUTO_MERGE'], cwd=root, env=r.env,
                                       timeout=15).strip() == marker
        # Cut one producer at the index publication and the other at checkout.
        if producer == TOOLS[0]:
            site = next(e for e in events[todo[0]:] if e[1] == '.git/index.lock')
    elif mode != 'skip':
        assert site[1].startswith('.git/objects/'), events
    trial = base/'cut'
    root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
    assert code == 128, (site, code)
    row = (root/'.git/sequencer/todo').read_bytes().splitlines()[0]
    source = 'topic~1' if mode in ('conflict', 'skip', 'prior') else ('topic~2' if pick else 'topic')
    assert r.setup('rev-parse', source).startswith(row.split()[1]), row
    assert subprocess.check_output([r.git, 'rev-parse', 'HEAD', 'ORIG_HEAD'], cwd=root, env=r.env,
                                   timeout=15).splitlines() == [tip, tip]
    if mode == 'draft':
        assert (root/'.git/COMMIT_EDITMSG').read_bytes() == b'first\n'
    if mode in ('skip', 'prior'):
        ambiguous_replay(r, trial, command, r.setup('rev-parse', source).strip(), tip, expected,
                         manual=mode == 'skip')
        if mode == 'skip':
            assert (root/'file').read_bytes() == b'opposing edit\n'
        assert (root/('three' if pick else 'one')).exists() == pick
        return
    before = snapshot(r.git, trial, r.env, r.algo, raw=True)
    p = subprocess.run([TOOLS[1], command, '--continue'], cwd=root, env=r.env, capture_output=True, timeout=15)
    assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, (site, p)
    assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
    subprocess.run([TOOLS[1], command, '--abort'], cwd=root, env=r.env, check=True,
                   capture_output=True, timeout=15)
    assert subprocess.check_output([r.git, 'rev-parse', 'HEAD'], cwd=root, env=r.env, timeout=15).strip() == tip
    subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)


def check_nil_reset(base, kind):
    # Preserve the ordinary comparison separately. Even the matching -x draft
    # and resolve-undo records are reusable after a previous empty resolution.
    trial = base/'cut'
    r = Repo(trial, TOOLS[0], kind)
    range_stop(r)
    r.setup('checkout', 'HEAD', '--', 'file')
    interrupted(r, 'cherry-pick', '--continue')
    r.setup('reset')
    source = r.setup('rev-parse', 'topic~1').strip()
    assert source in (r.root/'.git/COMMIT_EDITMSG').read_bytes()
    tip = r.setup('rev-parse', 'HEAD').strip()
    expected = expected_tail(r, base, 'cherry-pick', '-x', 'topic')
    ambiguous_replay(r, trial, 'cherry-pick', b'-x '+source, tip, expected)
    assert (r.root/'extra').read_bytes() == b'next\n'


def check_empty_reset(base, trace, kind, producer):
    r = Repo(base/'seed', TOOLS[0], kind)
    r.write('base', b'base\n')
    r.setup('add', 'base')
    r.setup('commit', '-qm', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'first')
    r.write('second', b'second\n')
    r.setup('add', 'second')
    r.setup('commit', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('reset', '--hard', 'topic~2')
    r.setup('reset', '--hard', r.setup('rev-parse', 'HEAD').strip().decode())
    for option in ('--ff', '--allow-empty'):
        args = ['cherry-pick', option, 'topic~2..topic']
        probe = base/option/'probe'
        root = shutil.copytree(r.root, probe/'repo')
        p, _ = io_errors.run(trace, probe, root, [producer, *args], r.env, b'', None, args[0])
        p.check_returncode()
        events = writes(probe/'io.log', root)
        site = events[next(n for n, path in events if path == '.git/sequencer/todo.lock')]
        if option == '--ff':
            assert site[1] == '.git/index.lock', events
        elif kind.endswith('-files'):
            assert site[1] == '.git/AUTO_MERGE.lock', events
        elif producer == TOOLS[0]:
            assert site[1].startswith('.git/reftable/') and site[1].endswith('-#.temp'), events
        else:
            assert site[1] == '.git/reftable/tmp', events
        trial = base/option/'cut'
        root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
        assert code == 128 and not (root/'second').exists(), site
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'cherry-pick', '--continue'], cwd=root, env=r.env,
                           capture_output=True, timeout=15)
        assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
        assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
        subprocess.run([TOOLS[1], 'cherry-pick', '--abort'], cwd=root, env=r.env,
                       check=True, capture_output=True, timeout=15)
        subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)


def check_resolution_row(base, trace, kind, producer):
    r = Repo(base/'seed', TOOLS[0], kind)
    for line in (b'base', b'first', b'second'):
        r.write('file', line+b'\nx\ny\nz\nlast\n')
        r.setup('add', 'file')
        r.setup('commit', '-qm', 'same')
    r.write('three', b'third\n')
    r.setup('add', 'three')
    r.setup('commit', '-qm', 'third')
    r.setup('branch', 'topic')
    r.setup('reset', '--hard', 'topic~3')
    r.write('file', b'local\nx\ny\nz\nlast\n')
    r.setup('commit', '-qam', 'local')
    assert r.call(producer, ['cherry-pick', 'topic~3..topic'])[0] == 1
    r.write('file', b'first\nx\ny\nz\nmanual\n')
    r.setup('add', 'file')
    undo = r.setup('ls-files', '--resolve-undo')
    assert len(undo.splitlines()) == 3
    args = ['cherry-pick', '--continue']
    _, _, events = run(base/'probe', trace, r, producer, args, b'')
    todo = next(e for e in events if e[1] == '.git/sequencer/todo.lock')
    pending = events[todo[0]]
    assert pending[1].startswith('.git/objects/'), events
    # Same resolved HEAD and same path on either side of publishing row two.
    # Only row one matches the saved conflict stages.
    for site in (todo, pending):
        trial = base/str(site[0])
        root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
        assert code == 128 and not (root/'three').exists(), site
        row = (root/'.git/sequencer/todo').read_bytes().splitlines()[0]
        assert r.setup('rev-parse', 'topic~2' if site == todo else 'topic~1').startswith(row.split()[1]), row
        assert (root/'file').read_bytes() == b'first\nx\ny\nz\nmanual\n'
        assert subprocess.check_output([r.git, 'ls-files', '--resolve-undo'], cwd=root, env=r.env, timeout=15) == undo
        for damage in (('missing', 'duplicate') if site == todo else ()):
            damaged = base/damage
            copy = shutil.copytree(root, damaged/'repo')
            if damage == 'missing':
                subprocess.run([r.git, 'update-index', '--clear-resolve-undo'], cwd=copy, env=r.env,
                               check=True, capture_output=True, timeout=15)
            else:
                # A second record for the same path must not be ignored after a match.
                index = copy/'.git/index'
                data = index.read_bytes()
                image = parse_index(data, copy, r.algo)
                key, = (k for k in image if isinstance(k, tuple) and k[2] == b'REUC')
                record = image[key]
                assert record.startswith(b'file\0')
                body = data[:-hashlib.new(r.algo).digest_size]
                offset = key[1]
                body = body[:offset+4]+(2*len(record)).to_bytes(4, 'big')+record+body[offset+8:]
                index.write_bytes(body+hashlib.new(r.algo, body).digest())
            before = snapshot(r.git, damaged, r.env, r.algo, raw=True)
            p = subprocess.run([TOOLS[1], *args], cwd=copy, env=r.env, capture_output=True, timeout=15)
            assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
            assert snapshot(r.git, damaged, r.env, r.algo, raw=True) == before
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], *args], cwd=root, env=r.env, capture_output=True, timeout=15)
        if site == pending:
            assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
            assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
            subprocess.run([TOOLS[1], 'cherry-pick', '--abort'], cwd=root, env=r.env,
                           check=True, capture_output=True, timeout=15)
        else:
            p.check_returncode()
            assert (root/'file').read_bytes() == b'second\nx\ny\nz\nmanual\n' and (root/'three').exists()
        subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)


def check_modify_delete(base, trace, kind, producer):
    # A real skip and a reset before the series can leave the same journal.
    # The modify/delete marker tree is HEAD itself in both cases.
    r = Repo(base/'seed', TOOLS[0], kind)
    for name in ('base', 'first', 'second', 'third'):
        r.write(name, name.encode()+b'\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
    r.setup('branch', 'topic')
    r.write('third', b'local\n')
    r.setup('commit', '-qam', 'other')
    tip = r.setup('rev-parse', 'HEAD').strip()
    args = ['revert', 'topic~3..topic']
    expected = expected_tail(r, base, 'revert', 'topic~1', 'topic~2')
    for skip in (False, True):
        work = base/str(skip)
        if skip:
            assert r.call(producer, args)[0] == 1 and r.setup('ls-files', '-u', 'third')
            assert r.setup('rev-parse', 'AUTO_MERGE') == r.setup('rev-parse', 'HEAD^{tree}')
            cmd = ['revert', '--skip']
        else:
            r.setup('reset', '--hard', tip.decode())
            cmd = args
        probe = work/'probe'
        root = shutil.copytree(r.root, probe/'repo')
        p, _ = io_errors.run(trace, probe, root, [producer, *cmd], r.env, b'', None, 'revert')
        assert p.returncode == (0 if skip else 1), p
        events = writes(probe/'io.log', root)
        todo = next(e for e in events if e[1] == '.git/sequencer/todo.lock')
        site = todo if skip else events[todo[0]]
        if not skip:
            assert site[1] == '.git/AUTO_MERGE.lock' or site[1].startswith('.git/reftable/'), events
        trial = work/'cut'
        root, code, _ = run(trial, trace, r, producer, cmd, b'', (*site, 'error'))
        assert code == 128, (site, code)
        rows = (root/'.git/sequencer/todo').read_bytes().splitlines()
        assert len(rows) == 3 and r.setup('rev-parse', 'topic').startswith(rows[0].split()[1])
        ambiguous_replay(r, trial, 'revert', r.setup('rev-parse', 'topic').strip(), tip, expected)
        assert not (root/'.git/sequencer').exists() and (root/'third').read_bytes() == b'local\n'
        assert not (root/'first').exists() and not (root/'second').exists()
        assert subprocess.check_output([r.git, 'rev-parse', 'HEAD~2'], cwd=root, env=r.env, timeout=15).strip() == tip
        subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True, capture_output=True, timeout=15)


def check_replay_progress(base, trace, kind):
    check_nil_reset(base/'nil-reset', kind)
    for i, producer in enumerate(TOOLS):
        check_modify_delete(base/'modify-delete'/str(i), trace, kind, producer)
        check_resolution_row(base/'manual-row'/str(i), trace, kind, producer)
        check_empty_reset(base/'empty-reset'/str(i), trace, kind, producer)
        check_stale_reset(base/'draft'/str(i), trace, kind, producer, 'cherry-pick', 'draft')
        for command in ('cherry-pick', 'revert'):
            for mode in ('clean', 'conflict', 'skip', 'prior'):
                check_stale_reset(base/'reset'/str(i)/command/mode, trace, kind, producer, command, mode)
        for mode in ('same', 'independent', 'rename', 'empty'):
            check_pick_tree(base/'tree'/mode/str(i), trace, kind, producer, mode)
        for mode in ('rename', 'prior', 'reference', 'manual'):
            check_revert_row(base/'inverse'/mode/str(i), trace, kind, producer, mode)
        check_pick_resolution(base/'resolution'/str(i), trace, kind, producer)
        for forward in (False, True):
            check_pick_root(base/'root'/str(forward)/str(i), trace, kind, producer, forward)
        for command in ('cherry-pick', 'revert'):
            check_replay_row(base/'row'/command/str(i), kind, producer, command)
        for conflict in (False, True):
            for first in (False, True):
                work = base/'local'/str(conflict)/str(first)/str(i)
                check_pick_overlap(work, trace, kind, producer, conflict, first)
    print('PASS ambiguous replay refusals', kind, 'cherry-pick revert GF FG', file=sys.stderr, flush=True)
    print('PASS replay evidence', kind, 'reset draft manual modify-delete GF FG', file=sys.stderr, flush=True)
    # The opposing edit makes the pending revert's path differ from both
    # sides. The last revert's attribution belongs to a different source.
    for i, producer in enumerate(TOOLS):
        work = base/'opposing'/str(i)
        r = Repo(work/'seed', TOOLS[0], kind)
        args, data = series(r, 'revert')
        _, _, events = run(work/'probe', trace, r, producer, args, data)
        n = [n for n, path in events if path == '.git/sequencer/todo.lock'][1]
        assert events[n][1].startswith('.git/objects/'), events
        trial = work/'cut'
        root, code, _ = run(trial, trace, r, producer, args, data, (*events[n], 'error'))
        assert code == 128, code
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'revert', '--continue'], cwd=root, env=r.env,
                           capture_output=True, timeout=15)
        assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
        assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
    for command in ('cherry-pick', 'revert'):
        for i, producer in enumerate(TOOLS):
            work = base/command/str(i)
            r, args, events = progress_series(work, trace, kind, producer, command)
            todos = [e for e in events if e[1] == '.git/sequencer/todo.lock']
            assert len(todos) == 3, events
            # Between publishing todo and starting checkout, HEAD still
            # describes the previous row. Abort-safety names that same tip.
            n, _ = todos[1]
            pending = events[n]
            assert pending[1].startswith('.git/objects/'), events
            safety = next(e for e in events if e[0] > n and e[1].startswith('.git/sequencer/abort-safety'))
            for site in (pending, safety, todos[2]):
                trial = work/str(site[0])
                root, code, _ = run(trial, trace, r, producer, args, b'', (*site, 'error'))
                assert code == 128, (command, site, code)
                journal = root/'.git/sequencer'
                assert not (journal/'done').exists()
                assert len((journal/'todo').read_bytes().splitlines()) == 2
                before = snapshot(r.git, trial, r.env, r.algo, raw=True)

                def resume(action):
                    return subprocess.run([TOOLS[1], command, action], cwd=root, env=r.env,
                                          capture_output=True, timeout=15)

                p = resume('--continue')
                if site == pending:
                    assert p.returncode == 128 and b'cannot verify the pending pick' in p.stderr, p
                    assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before
                    # An explicit skip still consumes exactly the requested row.
                    resume('--skip').check_returncode()
                else:
                    p.check_returncode()
                assert not journal.exists()
                for name in ('first', 'second', 'third'):
                    skipped = site == pending and name == 'second'
                    assert (root/name).exists() == ((command == 'cherry-pick') != skipped), (command, site, name)
                subprocess.run([r.git, 'fsck', '--strict'], cwd=root, env=r.env, check=True,
                               capture_output=True, timeout=15)


def check_rescheduled_pick(base, trace, kind):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, 'rebase')
    # A stopped start can leave the first tree staged before writing end.
    _, _, events = run(base/'start', trace, r, TOOLS[1], args, data)
    site = next(pair for pair in events if pair[1] == '.git/rebase-merge/end.lock')
    root, code, _ = run(base/'staged', trace, r, TOOLS[1], args, data, (*site, 'error'))
    assert code == 128 and not (root/'.git/rebase-merge/end').exists()
    for i, tool in enumerate(TOOLS):
        code, state, err = recover(base/f'refused{i}', root, r, 'rebase', 'continue', tool)
        assert code == 1 and b'you have staged changes' in err, err
        if not i:
            expected = state
        else:
            assert not difference(expected, state), difference(expected, state)

    check_initial_total(base/'total', trace, r, root)

    # If todo advanced but done did not, restoring the staged files must not
    # allow the next continue to lose the first pick.
    site = next(pair for pair in events if pair[1] == '.git/rebase-merge/done.lock')
    root, code, _ = run(base/'gap', trace, r, TOOLS[1], args, data, (*site, 'error'))
    assert code == 128 and not (root/'.git/rebase-merge/done').exists()
    cmd = [TOOLS[1], 'rebase', '--continue']
    p = subprocess.run(cmd, cwd=root, env=r.env, capture_output=True, timeout=15)
    assert p.returncode == 1 and b'you have staged changes' in p.stderr, p
    assert (root/'.git/rebase-merge/end').read_bytes() == b'3\n'
    subprocess.run([r.git, 'restore', '--staged', '--worktree', 'one'], cwd=root, env=r.env, check=True)
    before = snapshot(r.git, base/'gap', r.env, r.algo, raw=True)
    p = subprocess.run(cmd, cwd=root, env=r.env, capture_output=True, timeout=15)
    assert p.returncode == 1 and b'incomplete rebase todo' in p.stderr, p
    assert snapshot(r.git, base/'gap', r.env, r.algo, raw=True) == before

    assert r.call(TOOLS[0], args, data)[0] == 1
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    args = ['rebase', '--continue']
    _, _, events = run(base/'clean', trace, r, TOOLS[0], args, b'')
    site = next(pair for pair in events if pair[1] == '.git/rebase-merge/author-script.lock')
    root, code, _ = run(base/'cut', trace, r, TOOLS[0], args, b'', (*site, 'error'))
    journal = root/'.git/rebase-merge'
    assert code == 1 and not (journal/'author-script').exists()
    todo = (journal/'git-rebase-todo').read_bytes()
    assert todo and (journal/'done').read_bytes().endswith(todo)
    for i, tool in enumerate(TOOLS):
        code, state, err = recover(base/f'retried{i}', root, r, 'rebase', 'continue', tool)
        assert code == 0, err
        check_completion(state)
        if not i:
            expected = state
        else:
            assert not difference(expected, state), difference(expected, state)

    def refused():
        before = snapshot(r.git, base/'cut', r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], *args], cwd=root, env=r.env, capture_output=True, timeout=15)
        assert p.returncode in (1, 128), p
        assert snapshot(r.git, base/'cut', r.env, r.algo, raw=True) == before

    for name, data in [('end', b'4\n'), ('msgnum', b'2\n'), ('rewritten-list', b''),
                       ('git-rebase-todo.backup', todo), ('author-script', b'peer\n'),
                       ('message', b'peer\n'), ('extra', b'peer\n'), ('../MERGE_MSG', b'peer\n'),
                       ('../REBASE_HEAD.lock', b'peer\n'), ('../../file', b'peer\n')]:
        path = journal/name
        old = path.read_bytes() if path.exists() else None
        path.write_bytes(data)
        refused()
        if old is None:
            path.unlink()
        else:
            path.write_bytes(old)
    subprocess.run([r.git, 'update-ref', 'REBASE_HEAD', 'HEAD'], cwd=root, env=r.env, check=True)
    refused()


def check_branch_publication(base, trace, kind, backend='rebase'):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, backend)
    original = r.setup('rev-parse', 'topic').strip()
    assert r.call(TOOLS[1], args, data)[0] == 1
    conflict = r.setup('rev-parse', 'AUTO_MERGE').strip()
    apply = backend == 'apply'
    directory = '.git/rebase-apply' if apply else '.git/rebase-merge'
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    args = ['rebase', '--continue']
    clean, _, events = run(base/'clean', trace, r, TOOLS[1], args, b'')
    # Interrupt the final HEAD transaction, after the branch reflog landed.
    path = '.git/logs/HEAD' if kind.endswith('-files') else '.git/reftable/tmp'
    if apply and kind.endswith('-reftable'):
        # The first table after am_next moves topic. Interrupt its compaction.
        last = max(n for n, p in events if p == '.git/rebase-apply/next.lock')
        n = [n for n, p in events if n > last and p == path][1]
    else:
        n = next(n for n, p in reversed(events) if p == path)
    root, code, _ = run(base/'cut', trace, r, TOOLS[1], args, b'', (n, path, 'error'))
    assert code == 128, (events, code)

    def git(repo, *args):
        return subprocess.run([r.git, *args], cwd=repo, env=r.env, capture_output=True, check=True).stdout.strip()

    tip = git(clean, 'rev-parse', 'topic')
    assert tip != original and git(root, 'rev-parse', 'topic', 'HEAD') == tip + b'\n' + tip
    assert git(root, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD'
    auto = git(root, 'rev-parse', 'AUTO_MERGE')
    assert auto == (conflict if apply else git(root, 'rev-parse', 'HEAD^{tree}'))
    if apply:
        assert auto != git(root, 'rev-parse', 'HEAD^{tree}')
        assert (root/'.git/MERGE_LABELS').read_bytes() == b'constructed fake ancestor\nHEAD\nsecond\n'
    for i, tool in enumerate(TOOLS):
        dest = base/str(i)
        code, state, err = recover(dest, root, r, 'rebase', 'abort', tool)
        assert not code, err
        repo = dest/'repo'
        assert git(repo, 'symbolic-ref', 'HEAD') == b'refs/heads/topic'
        assert git(repo, 'rev-parse', 'topic', 'topic@{1}') == original + b'\n' + tip
        assert not (repo/directory).exists() and not git(repo, 'status', '--porcelain')
        assert not (repo/'.git/MERGE_LABELS').exists() and b'AUTO_MERGE' not in state['references']
        git(repo, 'fsck', '--strict')
        if not i:
            expected = state
        else:
            assert not difference(expected, state), difference(expected, state)

    def refused(action='abort'):
        before = snapshot(r.git, base/'cut', r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'rebase', '--'+action], cwd=root, env=r.env, capture_output=True, timeout=15)
        assert p.returncode in (1, 128), p
        assert snapshot(r.git, base/'cut', r.env, r.algo, raw=True) == before

    # A finished pick is not a new pick. Git refuses after refreshing the
    # clean index and retiring the old conflict; the journal stays abortable.
    journal = root/directory
    if apply:
        refused('continue')
    for action in (('skip',) if apply else ('continue', 'skip')):
        oracle = base/(action+'-git')
        native = base/(action+'-native')
        g, left, _ = recover(oracle, root, r, 'rebase', action, TOOLS[0])
        f, right, err = recover(native, root, r, 'rebase', action, TOOLS[1])
        assert g == f == 1 and b'Do not replay' in err, (g, f, err)
        assert not difference(left, right), difference(left, right)
        assert b'AUTO_MERGE' not in right['references'] and 'repo/.git/MERGE_LABELS' not in right
        repo = native/'repo'
        assert git(repo, 'rev-parse', 'topic', 'HEAD') == tip + b'\n' + tip
        assert git(repo, 'rev-parse', '--abbrev-ref', 'HEAD') == b'HEAD'
        assert {p.name: p.read_bytes() for p in (repo/directory).iterdir()} == {
            p.name: p.read_bytes() for p in journal.iterdir()}
        before = snapshot(r.git, native, r.env, r.algo, raw=True)
        repeat = subprocess.run([TOOLS[1], 'rebase', '--'+action], cwd=repo, env=r.env, capture_output=True)
        assert repeat.returncode == 1 and snapshot(r.git, native, r.env, r.algo, raw=True) == before
        # Either client can own the next explicit abort, including a handoff.
        g, left, _ = recover(base/(action+'-abort-git'), repo, r, 'rebase', 'abort', TOOLS[0])
        f, right, err = recover(base/(action+'-abort-native'), oracle/'repo', r, 'rebase', 'abort', TOOLS[1])
        assert g == f == 0 and not difference(left, right), (g, f, err, difference(left, right))
        git(base/(action+'-abort-native')/'repo', 'fsck', '--strict')

    check_cleanup_faults(base/'cleanup', trace, r, root, apply, published=True)

    def protected():
        refused('continue')
        refused('skip')
        refused()

    if apply:
        changes = [('last', b'4\n'), ('next', b'3\n'), ('abort-safety', original+b'\n'),
                   ('rewritten', (journal/'rewritten').read_bytes().splitlines(True)[0]),
                   ('0002', (journal/'0001').read_bytes()), ('patch-merge-index', b'invalid'),
                   ('patch', b'diff --git a/other b/other\n'), ('0003', (journal/'0003').read_bytes().splitlines(True)[0]),
                   ('../MERGE_LABELS', b'constructed fake ancestor\nHEAD\nthird\n'),
                   ('../MERGE_LABELS', b'peer\n')]
    else:
        changes = [('end', b'4\n'), ('msgnum', b'2\n'), ('git-rebase-todo', b'break\n'),
                   ('rewritten-list', b''), ('done', b''), ('git-rebase-todo.backup', b'')]
    for name, edit in changes:
        path = journal/name
        prior = path.read_bytes()
        assert prior != edit
        path.write_bytes(edit)
        protected()
        path.write_bytes(prior)
    for path in [journal/'draft', root/'.git/index.lock', root/'.git/MERGE_LABELS.lock', root/'.git/hooks/reference-transaction']:
        path.write_bytes(b'#!/bin/sh\nexit 0\n')
        path.chmod(0o755)
        protected()
        path.unlink()
    (root/'file').write_bytes(b'private edit\n')
    protected()
    git(root, 'add', 'file')
    protected()
    git(root, 'restore', '--staged', '--worktree', 'file')
    git(root, 'update-ref', 'AUTO_MERGE', 'HEAD~1^{tree}')
    protected()
    if apply:
        git(root, 'update-ref', 'AUTO_MERGE', 'HEAD^{tree}')
        protected()
    git(root, 'update-ref', 'AUTO_MERGE', auto.decode())
    # Even the same final ID is not a publication receipt after a peer round trip.
    git(root, 'update-ref', 'refs/heads/topic', 'main')
    git(root, 'update-ref', 'refs/heads/topic', 'HEAD')
    protected()


def check_cleanup_faults(base, trace, r, source, apply, *, published):
    cmd = [TOOLS[1], 'rebase', '--skip' if apply else '--continue']
    auto = subprocess.check_output([r.git, 'rev-parse', 'AUTO_MERGE'], cwd=source, env=r.env).strip()
    trial = base/'late'
    repo = shutil.copytree(source, trial/'repo')
    draft = repo/'.git'/('rebase-apply/rewritten' if apply else 'rebase-merge/rewritten-list')
    index = repo/'.git/index'
    old = index.read_bytes()
    stopped_peer(trial, trace, r, cmd, 'after-create', index.with_suffix('.lock'), lambda: draft.write_bytes(b'peer\n'))
    assert draft.read_bytes() == b'peer\n' and index.read_bytes() == old
    assert subprocess.check_output([r.git, 'rev-parse', 'AUTO_MERGE'], cwd=repo, env=r.env).strip() == auto

    if apply:
        assert (repo/'.git/MERGE_LABELS').exists()
        trial = base/'late-labels'
        repo = shutil.copytree(source, trial/'repo')
        labels = repo/'.git/MERGE_LABELS'
        stopped_peer(trial, trace, r, cmd, 'after-create', labels.with_suffix('.lock'), lambda: labels.write_bytes(b'peer\n'))
        assert labels.read_bytes() == b'peer\n'
        assert subprocess.check_output([r.git, 'rev-parse', 'AUTO_MERGE'], cwd=repo, env=r.env).strip() == auto

    events = check_refresh_faults(base, trace, r, source, cmd)
    # A second fault can land after label retirement but before deleting AUTO_MERGE.
    if published and apply and (source/'.git/reftable').is_dir():
        site = next(e for e in events if e[0] == 'rename' and e[2] == '.git/reftable/tables.list')
        trial = base/'second'
        repo = shutil.copytree(source, trial/'repo')
        p, _ = io_errors.run(trace, trial, repo, cmd, r.env, b'', (*site, errno.EIO), 'rebase')
        assert p.returncode == 128 and not (repo/'.git/MERGE_LABELS').exists(), p
        assert subprocess.check_output([r.git, 'rev-parse', 'AUTO_MERGE'], cwd=repo, env=r.env).strip() == auto
        g, left, _ = recover(base/'git', repo, r, 'rebase', 'abort', TOOLS[0])
        f, right, err = recover(base/'native', repo, r, 'rebase', 'abort', TOOLS[1])
        assert g == f == 0 and not difference(left, right), (g, f, err, difference(left, right))


def check_apply_publication(base, trace, kind):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, 'apply')
    assert r.call(TOOLS[1], args, data)[0] == 1
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    r.write('.git/hooks/post-rewrite', b'#!/bin/sh\ncat >.git/mapping\n').chmod(0o755)
    args = ['rebase', '--continue']
    clean, _, events = run(base/'clean', trace, r, TOOLS[1], args, b'')
    mapping = (clean/'.git/mapping').read_bytes()
    assert len(mapping.splitlines()) == 3
    sites = [(n, path) for n, path in events if path == '.git/rebase-apply/rewritten.lock']
    assert len(sites) == 2, events
    for number, (n, path) in enumerate(sites, 2):
        trial = base/str(number)
        root, code, _ = run(trial, trace, r, TOOLS[1], args, b'', (n, path, 'error'))
        assert code == 128
        journal = root/'.git/rebase-apply'
        assert (journal/'next').read_bytes() == f'{number}\n'.encode()
        assert (journal/'rewritten').read_bytes() == b''.join(mapping.splitlines(True)[:number-1])
        for i, tool in enumerate(TOOLS):
            dest = trial/str(i)
            code, state, err = recover(dest, root, r, 'rebase', 'skip', tool)
            assert not code and (dest/'repo/.git/mapping').read_bytes() == mapping, err
            check_completion(state)
            assert not (dest/'repo/.git/rebase-apply').exists()
            subprocess.run([r.git, 'fsck', '--strict'], cwd=dest/'repo', env=r.env, check=True, capture_output=True)
            if i == 0:
                expected = state
            else:
                assert not difference(expected, state), difference(expected, state)

        peer = shutil.copytree(root, trial/'peer')
        hook = peer/'.git/hooks/reference-transaction'
        hook.write_bytes(b'''#!/bin/sh
if test "$1" = preparing && grep -q ' AUTO_MERGE$' && mkdir .git/fired 2>/dev/null; then
    echo peer >.git/rebase-apply/final-commit
fi
exit 0
''')
        hook.chmod(0o755)
        p = subprocess.run([TOOLS[1], 'rebase', '--skip'], cwd=peer, env=r.env, capture_output=True, timeout=15)
        assert p.returncode == 128 and b'apply rebase state changed' in p.stderr, p
        assert (peer/'.git/rebase-apply/final-commit').read_bytes() == b'peer\n'
        assert (peer/'.git/rebase-apply/rewritten').read_bytes() == (journal/'rewritten').read_bytes()

        def refused(action='--skip'):
            before = snapshot(r.git, trial, r.env, r.algo, raw=True)
            p = subprocess.run([TOOLS[1], 'rebase', action], cwd=root, env=r.env, capture_output=True, timeout=15)
            assert p.returncode == (1 if action == '--continue' else 128) and b'apply rebase head changed' in p.stderr, p
            assert snapshot(r.git, trial, r.env, r.algo, raw=True) == before

        refused('--continue')
        for name in ('final-commit', 'author-script', 'abort-safety', 'rewritten'):
            receipt = journal/name
            old = receipt.read_bytes()
            if name == 'rewritten':
                receipt.write_bytes(mapping)
            elif name == 'abort-safety':
                receipt.write_bytes((journal/'original-commit').read_bytes())
            elif name == 'author-script':
                receipt.write_bytes(old.replace(b"GIT_AUTHOR_NAME='", b"GIT_AUTHOR_NAME='Other "))
            else:
                receipt.write_bytes(old+b'\nextra\n')
            assert receipt.read_bytes() != old
            refused()
            receipt.write_bytes(old)
        (root/'file').write_bytes(b'peer\n')
        refused()
        subprocess.run([r.git, 'add', 'file'], cwd=root, env=r.env, check=True)
        refused()
        subprocess.run([r.git, 'restore', '--staged', '--worktree', 'file'], cwd=root, env=r.env, check=True)
        subprocess.run([r.git, 'reflog', 'expire', '--expire=all', 'HEAD'], cwd=root, env=r.env, check=True)
        refused()


def check_late_apply_head(base, kind):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, 'apply')
    assert r.call(TOOLS[0], args, data)[0] == 1
    # A new operation ref after am_next does not belong to the finishing rebase.
    r.write('.git/hooks/post-rewrite', b'#!/bin/sh\ngit update-ref REBASE_HEAD main\n').chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--skip'])
    assert code and b'REBASE_HEAD' in err and (r.root/'.git/rebase-apply').is_dir(), err
    assert r.setup('rev-parse', 'REBASE_HEAD') == r.setup('rev-parse', 'main')
    r.setup('fsck', '--strict')


def check_interrupted_apply(base, trace, kind):
    for producer, suffix in zip(TOOLS, ('', '.lock')):
        work = base/('native' if suffix else 'git')
        r = Repo(work/'seed', TOOLS[0], kind)
        phase, args, data = list(phases(r, 'apply', producer))[-1]
        assert phase == 'continue'
        _, _, events = run(work/'probe', trace, r, producer, args, data)
        # Stop after the resolution, while starting the next mail, and after the last pick.
        journal = '.git/rebase-apply/'
        cuts = [site for site in events if site[1] in (journal+'next'+suffix, journal+'original-commit'+suffix)]
        assert len(cuts) == 3, cuts
        for i, site in enumerate(cuts):
            trial = work/str(i)
            root, code, _ = run(trial, trace, r, producer, args, data, (*site, 'error'))
            assert code and (root/'.git/MERGE_LABELS').is_file()
            before = {p.name: p.read_bytes() for p in (root/journal).iterdir()}
            for j, tool in enumerate(TOOLS):
                dest = trial/str(j)
                result, state, err = recover(dest, root, r, 'rebase', 'skip', tool)
                assert result == 1 and b'AUTO_MERGE' not in state['references'], err
                assert not (dest/'repo/.git/MERGE_LABELS').exists()
                assert {p.name: p.read_bytes() for p in (dest/'repo'/journal).iterdir()} == before
                if not j:
                    expected = state
                else:
                    assert not difference(expected, state), difference(expected, state)
            if suffix and not i:
                check_cleanup_faults(work/'peers', trace, r, root, True, published=False)
                check_interrupted_damage(work/'peers', r, root, [TOOLS[1], 'rebase', '--skip'])


def check_refresh_faults(base, trace, r, source, cmd):
    trial = base/'baseline'
    repo = shutil.copytree(source, trial/'repo')
    # Even a byte-identical rewrite of the journal or checkout is a regression.
    def retained():
        raw = snapshot(r.git, trial, r.env, r.algo, raw=True)
        def keep(path):
            return (path.startswith('repo/.git/rebase-') or path.startswith('repo/.git/logs/')
                    or path.startswith('repo/.git/refs/') or path == 'repo/.git/HEAD'
                    or path.startswith('repo/') and not path.startswith('repo/.git'))
        return {k: v for k, v in raw.items() if keep(k[0] if isinstance(k, tuple) else k)}

    before = retained()
    p, events = io_errors.run(trace, trial, repo, cmd, r.env, b'', None, 'rebase')
    assert p.returncode == 1 and not (repo/'.git/MERGE_LABELS').exists(), p
    assert retained() == before
    for op in ('write', 'close', 'rename'):
        trial = base/op
        repo = shutil.copytree(source, trial/'repo')
        path = '.git/index' if op == 'rename' else '.git/index.lock'
        site = next(e for e in events if e[0] == op and e[2] == path)
        logs = base/(op+'-logs')
        logs.mkdir()
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p, _ = io_errors.run(trace, logs, repo, cmd, r.env, b'', (*site, errno.EIO), 'rebase')
        after = snapshot(r.git, trial, r.env, r.algo, raw=True)
        # Creating and removing index.lock updates only the parent directory timestamps.
        parent = ('repo/.git', 'identity')
        assert before.pop(parent)[0] == after.pop(parent)[0]
        assert p.returncode == 128 and before == after, (op, p)
    return events


def check_interrupted_damage(base, r, source, cmd, partial=False):
    extra = ('branch', 'other', 'author-script', 'original-commit', 'final-commit', 'stages') if partial else ('undo', 'unrelated')
    for event in ('file', 'staged', 'auto', 'operation', *extra, 'reflog', 'labels', 'observer', 'draft',
                  'next', 'last', 'abort-safety', '0001', '0003', 'patch', 'patch-merge-index', 'rewritten',
                  'MERGE_LABELS.lock', 'MERGE_MSG', 'index.lock'):
        trial = base/event
        repo = shutil.copytree(source, trial/'repo')

        def git(*args):
            subprocess.run([r.git, *args], cwd=repo, env=r.env, check=True, capture_output=True)

        if event in ('file', 'staged'):
            (repo/'file').write_bytes(b'peer\n')
            if event == 'staged':
                git('add', 'file')
        elif event == 'auto':
            git('update-ref', 'AUTO_MERGE', 'HEAD^{tree}')
        elif event == 'operation':
            git('update-ref', 'REBASE_HEAD', 'main')
        elif event == 'branch':
            git('update-ref', 'refs/heads/topic', 'main')
        elif event == 'other':
            (repo/'one').write_bytes(b'private edit\n')
        elif event == 'stages':
            blob = r.setup('rev-parse', 'main:file').strip()
            subprocess.run([r.git, 'update-index', '--index-info'], input=b'100644 '+blob+b' 3\tfile\n',
                           cwd=repo, env=r.env, check=True)
        elif event == 'undo':
            git('update-index', '--clear-resolve-undo')
        elif event == 'unrelated':
            blob = r.setup('rev-parse', 'main:file').strip()
            rows = b'0 ' + b'0'*len(blob) + b'\tone\n100644 ' + blob + b' 2\tone\n'
            subprocess.run([r.git, 'update-index', '--index-info'], input=rows, cwd=repo, env=r.env, check=True)
            git('add', 'one')
            git('diff', '--cached', '--exit-code')
            undo = subprocess.check_output([r.git, 'ls-files', '--resolve-undo'], cwd=repo, env=r.env)
            assert b'\tone\n' in undo and b'\tfile\n' in undo
        elif event == 'reflog':
            git('reflog', 'expire', '--expire=all', 'HEAD')
        elif event == 'observer':
            hook = repo/'.git/hooks/post-index-change'
            hook.write_bytes(b'#!/bin/sh\ntouch fired\n')
            hook.chmod(0o755)
        elif event == 'labels':
            (repo/'.git/MERGE_LABELS').write_bytes(b'constructed fake ancestor\nHEAD\nfirst\n')
        elif event.endswith('.lock') or event == 'MERGE_MSG':
            (repo/'.git'/event).write_bytes(b'peer\n')
        else:
            (repo/'.git/rebase-apply'/event).write_bytes(b'peer\n')
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run(cmd, cwd=repo, env=r.env, capture_output=True, timeout=15)
        assert p.returncode in (1, 128) and snapshot(r.git, trial, r.env, r.algo, raw=True) == before, (event, p)


def check_partial_header(base, trace, r, args, data, events):
    journal = '.git/rebase-apply/'
    cmd = [TOOLS[1], 'rebase', '--skip']
    for name in ('head-name', 'onto', 'orig-head'):
        site = next(e for e in events if e[1] == journal+name)
        trial = base/name
        root, code, _ = run(trial, trace, r, TOOLS[0], args, data, (*site, 'error'))
        assert code and (root/journal/name).read_bytes() == b'' and b'<<<<<<<' in (root/'file').read_bytes()
        before = {p.name: p.read_bytes() for p in (root/journal).iterdir()}
        for j, tool in enumerate(TOOLS):
            dest = trial/str(j)
            result, state, err = recover(dest, root, r, 'rebase', 'skip', tool)
            repo = dest/'repo'
            assert result == 1 and (repo/'file').read_bytes() == b'opposing edit\n', err
            assert b'AUTO_MERGE' not in state['references'] and not (repo/'.git/MERGE_LABELS').exists()
            assert {p.name: p.read_bytes() for p in (repo/journal).iterdir()} == before
            if not j:
                expected = state
            else:
                assert not difference(expected, state), difference(expected, state)
        if name == 'head-name':
            check_interrupted_damage(base/'damage', r, root, cmd, partial=True)
        if name != 'orig-head':
            continue
        for peer in ('file', journal+'final-commit'):
            case = base/Path(peer).name
            repo = shutil.copytree(root, case/'repo')
            stopped_peer(case, trace, r, cmd, 'after-create', repo/'.git/index.lock',
                         lambda: (repo/peer).write_bytes(b'peer\n'))
            assert (repo/peer).read_bytes() == b'peer\n' and (repo/'.git/index').read_bytes() == (root/'.git/index').read_bytes()
            assert (repo/'.git/MERGE_LABELS').is_file()
        logs = base/'logs'
        logs.mkdir()
        repo = shutil.copytree(root, base/'baseline/repo')
        p, writes = io_errors.run(trace, logs, repo, cmd, r.env, b'', None, 'rebase')
        assert p.returncode == 1 and not (repo/'.git/MERGE_LABELS').exists(), p
        for op, path in [('write', 'file'), ('write', '.git/index.lock'), ('close', '.git/index.lock'), ('rename', '.git/index')]:
            cut = next(e for e in writes if e[0] == op and e[2] == path)
            case = base/(op+'-'+Path(path).name)
            repo = shutil.copytree(root, case/'repo')
            original = (repo/'file').stat().st_ino
            before = snapshot(r.git, case, r.env, r.algo)
            log = logs/case.name
            log.mkdir()
            p, _ = io_errors.run(trace, log, repo, cmd, r.env, b'', (*cut, errno.EIO), 'rebase')
            assert p.returncode == 128 and (repo/'file').stat().st_ino == original, (cut, p)
            after = snapshot(r.git, case, r.env, r.algo)
            assert not difference(before, after), (cut, difference(before, after))


def check_apply_opening(base, trace, kind):
    r = Repo(base/'seed', TOOLS[0], kind)
    args, data = series(r, 'apply')
    _, _, events = run(base/'clean', trace, r, TOOLS[0], args, data)
    check_partial_header(base/'partial', trace, r, args, data, events)
    last = next(n for n, path in events if path == '.git/rebase-apply/last')
    site = next((n, path, 'error') for n, path in events if n > last and path == '.git/index.lock')
    root, code, _ = run(base/'cut', trace, r, TOOLS[0], args, data, site)
    assert code and not (root/'.git/rebase-apply/original-commit').exists()
    check_initial_file(base/'mapping', trace, r, root, '--skip', 'rebase-apply', 'rewritten', b'', 'original-commit')
    for event in ('staged', 'unstaged', 'extra', 'counter', 'mapping', 'mail', 'observer'):
        trial = base/event
        repo = shutil.copytree(root, trial/'repo')
        journal = repo/'.git/rebase-apply'
        if event in ('staged', 'unstaged'):
            (repo/'file').write_bytes(b'private edit\n')
            if event == 'staged':
                subprocess.run([r.git, 'add', 'file'], cwd=repo, env=r.env, check=True)
        elif event == 'observer':
            hook = repo/'.git/hooks/post-index-change'
            hook.write_bytes(b'#!/bin/sh\ntouch fired\n')
            hook.chmod(0o755)
        else:
            key = dict(extra='draft', counter='last', mapping='rewritten', mail='0001')[event]
            (journal/key).write_bytes(b'peer\n')
        before = snapshot(r.git, trial, r.env, r.algo, raw=True)
        p = subprocess.run([TOOLS[1], 'rebase', '--skip'], cwd=repo, env=r.env, capture_output=True, timeout=15)
        assert p.returncode == 1 and snapshot(r.git, trial, r.env, r.algo, raw=True) == before, (event, p)


def check_apply_rewrite_receipt(base, kind):
    for action in ('continue', 'skip'):
        r = Repo(base/action, TOOLS[0], kind)
        args, data = series(r, 'apply')
        r.write('one', b'private edit\n')
        args.insert(1, '--autostash')
        assert r.call(TOOLS[0], args, data)[0] == 1
        journal = r.root/'.git/rebase-apply'
        receipt = journal/'autostash'
        saved = receipt.read_bytes().strip()
        original = r.setup('rev-parse', 'topic')
        if action == 'continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            edit = b'git rev-parse main >"$p.peer"'
        else:
            # Equal contents do not authorize retiring a peer's replacement.
            edit = b'cp "$p" "$p.peer"'
        r.write('.git/hooks/post-rewrite', b'#!/bin/sh\np=.git/rebase-apply/autostash\n' + edit +
                b' && mv "$p.peer" "$p"\n').chmod(0o755)
        inode = receipt.stat().st_ino
        code, _, err = r.call(TOOLS[1], ['rebase', '--'+action])
        assert code and b'Applied autostash' not in err and receipt.stat().st_ino != inode, err
        if action == 'continue':
            assert b'autostash changed during rebase; verify the original commit ' + saved in err, err
            assert receipt.read_bytes() == r.setup('rev-parse', 'main')
        else:
            assert b'apply rebase state changed' in err and receipt.read_bytes().strip() == saved, err
        assert r.setup('rev-parse', 'topic') == original and (r.root/'one').read_bytes() == b'first\n'
        assert r.setup('show', saved.decode()+':one') == b'private edit\n'
        r.setup('fsck', '--strict')


def check_apply_peers(base, kind):
    r = Repo(base/'checkout', TOOLS[0], kind)
    args, data = series(r, 'apply')
    original = r.setup('rev-parse', 'HEAD')
    r.write('.git/info/attributes', b'file filter=peer\n')
    r.setup('config', 'filter.peer.smudge', 'if test -d .git/rebase-apply; then echo peer >.git/rebase-apply/0001; fi; cat')
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'apply rebase state changed' in err, err
    assert (r.root/'.git/rebase-apply/0001').read_bytes() == b'peer\n'
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/topic\n' and r.setup('rev-parse', 'HEAD') == original

    r = Repo(base/'checkout-ref', TOOLS[0], kind)
    args, data = series(r, 'apply')
    r.write('.git/info/attributes', b'file filter=peer\n')
    r.setup('config', 'filter.peer.smudge', 'if test -d .git/rebase-apply; then git update-ref REBASE_HEAD main; fi; cat')
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'REBASE_HEAD changed during rebase' in err, err
    assert r.setup('rev-parse', 'REBASE_HEAD') == r.setup('rev-parse', 'main')
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/topic\n'

    r = Repo(base/'operation', TOOLS[0], kind)
    args, data = series(r, 'apply')
    assert r.call(TOOLS[0], args, data)[0] == 1
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
test "$1" = committed && grep -Eq ' 0+ REBASE_HEAD$' || exit 0
git -c core.hooksPath=/dev/null update-ref REBASE_HEAD main
''').chmod(0o755)
    code, _, err = r.call(TOOLS[1], ['rebase', '--skip'])
    assert code == 128 and b'REBASE_HEAD appeared' in err, err
    assert r.setup('rev-parse', 'REBASE_HEAD') == r.setup('rev-parse', 'main')
    assert (r.root/'.git/rebase-apply/next').read_bytes() == b'2\n'

    for action, ref, key in [('skip', '', '0001'), ('continue', 'HEAD', 'final-commit'),
                             ('skip', 'REBASE_HEAD', 'next'), ('skip', 'AUTO_MERGE', 'final-commit'),
                             ('continue', 'HEAD', '0003'), ('abort', 'HEAD', 'draft'),
                             ('skip', 'refs/heads/topic', 'rewritten'), ('continue', 'REBASE_HEAD', 'patch')]:
        r = Repo(base/(action+'-'+key), TOOLS[0], kind)
        args, data = series(r, 'apply')
        assert r.call(TOOLS[0], args, data)[0] == 1
        args = ['rebase', '--'+action]
        if action == 'continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        hook = 'reference-transaction' if ref else 'post-rewrite'
        script = '#!/bin/sh\n'
        if ref:
            script += f'test "$1" = committed && grep -q " {ref}$" || exit 0\n'
        if key == 'patch':
            script += 'test -f .git/rebase-apply/original-commit || exit 0\n'
        script += f'echo peer >.git/rebase-apply/{key}\n'
        r.write('.git/hooks/'+hook, script.encode()).chmod(0o755)
        code, _, err = r.call(TOOLS[1], args, data)
        assert code in (1, 128) and b'apply rebase state changed' in err, (action, ref, key, err)
        assert (r.root/'.git/rebase-apply'/key).read_bytes() == b'peer\n'
        r.setup('fsck', '--strict')


def check_apply_receipts(base, kind):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, 'apply')
    assert r.call(TOOLS[0], args, data)[0] == 1
    journal = r.root/'.git/rebase-apply'
    source = r.setup('rev-parse', 'REBASE_HEAD')
    assert (journal/'0002').read_bytes().startswith(b'From ' + source.strip() + b' ')

    def refused(action):
        before = r.state(raw=True)
        code, _, err = r.call(TOOLS[1], ['rebase', action])
        assert code and b'not supported by fori' not in err and r.state(raw=True) == before, err
        return err

    # No counter may silently select a different mail or imply completion.
    for name, replacement in [('next', None), ('next', b''), ('next', b'3\n'), ('next', b'4\n'),
                              ('last', b'1\n'), ('original-commit', b''), ('author-script', b''), ('abort-safety', source)]:
        path = journal/name
        old = path.read_bytes()
        if replacement is None:
            path.unlink()
        else:
            path.write_bytes(replacement)
        refused('--skip')
        path.write_bytes(old)

    # A failed abort may already have restored all later changes into the index.
    r.setup('read-tree', '--reset', '-u', 'topic')
    assert b'interrupted abort' in refused('--continue')
    r.setup('update-ref', 'REBASE_HEAD', 'topic')
    refused('--skip')
    r.setup('update-ref', '-d', 'REBASE_HEAD')
    lock = r.root/'.git/REBASE_HEAD.lock'
    with lock.open('xb') as peer:
        peer.write(b'foreign')
    assert b'REBASE_HEAD.lock' in refused('--skip') and lock.read_bytes() == b'foreign'
    lock.unlink()
    # am can stop between writing original-commit and publishing REBASE_HEAD.
    (journal/'final-commit').unlink()
    refused('--continue')
    code, _, err = r.call(TOOLS[1], ['rebase', '--skip'])
    assert not code and not journal.exists(), err
    assert r.setup('log', '--format=%s', 'main..topic') == b'third\nfirst\n'
    assert (r.root/'file').read_bytes() == b'opposing edit\n' and (r.root/'three').read_bytes() == b'third\n'
    r.setup('fsck', '--strict')


def check_replay_messages(base, kind):
    # The scenario comparison records wording separately. Check ordering and advice explicitly.
    r = Repo(base/'refs', TOOLS[0], kind)
    for args, data in rebase_updates(False)(r):
        code, _, err = r.call(TOOLS[1], args, data)
        assert not code and err.index(b'Successfully rebased') < err.index(b'Updated the following refs'), err
    for enabled in (True, False):
        r = Repo(base/str(enabled), TOOLS[0], kind)
        for args, data in replay_gitlink('rebase', enabled)(r):
            code, _, err = r.call(TOOLS[1], args, data)
            tip = r.setup('-C', 'sub', 'rev-parse', '--short', 'HEAD').strip()
            hint = b'go to submodule (sub), and either merge commit ' + tip
            assert code == 1 and (hint in err) == enabled, err


def check_torn_receipt(base, kind, command, action):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, command)
    assert r.call(TOOLS[0], args, data)[0] == 1
    receipt = r.root/'.git/sequencer/abort-safety'
    assert receipt.read_bytes().strip() == r.setup('rev-parse', 'HEAD').strip()
    receipt.write_bytes(b'')
    if action == '--continue':
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
    before = r.state(raw=True)
    assert r.call(TOOLS[1], [command, '--abort'])[0] != 0
    assert r.state(raw=True) == before
    code, _, err = r.call(TOOLS[1], [command, action])
    assert not code and not receipt.parent.exists(), err
    assert not r.setup('status', '--porcelain')
    assert (r.root/'file').read_bytes() == (b'resolved\n' if action == '--continue' else b'opposing edit\n')
    assert (r.root/'three').exists() == (command == 'cherry-pick')
    assert (r.root/'one').exists() == (command == 'cherry-pick')
    r.setup('fsck', '--strict')


def check_late_message_lock(base, kind):
    r = Repo(base, TOOLS[0], kind)
    series(r, 'rebase')
    topic = r.setup('rev-parse', 'topic').strip()
    # The exec runs after preflight, just before the clean pick.
    r.env['GIT_SEQUENCE_EDITOR'] = (
        'printf "exec printf peer >.git/MERGE_MSG.lock\\npick %s third\\n" ' + topic.decode() + ' >"$1"; :')
    code, _, err = r.call(TOOLS[1], ['rebase', '-i', 'main'])
    lock = r.root/'.git/MERGE_MSG.lock'
    assert code == 1 and b'MERGE_MSG' in err and lock.read_bytes() == b'peer', err
    assert r.setup('rev-parse', 'topic').strip() == topic
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'main')
    assert (lock.parent/'rebase-merge/git-rebase-todo').read_bytes() == b'pick ' + topic + b' third\n'
    lock.unlink()
    assert r.call(TOOLS[1], ['rebase', '--skip'])[0] == 0
    assert r.setup('log', '--format=%s', 'main..topic') == b'third\n'
    r.setup('fsck', '--strict')


def check_message_lock(base, kind, action):
    r = Repo(base, TOOLS[0], kind)
    args, data = series(r, 'rebase')
    assert r.call(TOOLS[0], args, data)[0] == 1
    if action == '--continue':
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
    lock = r.root/'.git/MERGE_MSG.lock'
    with lock.open('xb') as peer:
        peer.write(b'foreign')
    inode = lock.stat().st_ino
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], ['rebase', action])
    assert code == 1 and b'MERGE_MSG.lock' in err and b'Successfully rebased' not in err, err
    assert lock.stat().st_ino == inode and lock.read_bytes() == b'foreign'
    assert r.state(raw=True) == before, action
    lock.unlink()
    code, _, err = r.call(TOOLS[1], ['rebase', action])
    assert not code and not (lock.parent/'rebase-merge').exists(), err
    assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/topic\n'
    expected = b'third\nsecond\nfirst\n' if action == '--continue' else b'third\nfirst\n'
    assert r.setup('log', '--format=%s', 'main..topic') == expected
    assert (r.root/'file').read_bytes() == (b'resolved\n' if action == '--continue' else b'opposing edit\n')
    r.setup('fsck', '--strict')


def check_promised_series(base, kind, command):
    r = Repo(base, TOOLS[0], kind)
    steps = promised_series(command, 'clean')(r)
    args, data = next(steps)
    client = ['-C', '../partial']
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'missing' in err and r.state(raw=True) == before, err
    del r.env['GIT_NO_LAZY_FETCH']

    # Refuse only the second merge after both private downloads succeeded.
    r.setup(*client, 'config', 'merge.sample.driver', 'false')
    second = 'a' if command == 'revert' else 'd/b'
    attrs = r.write('../partial/.git/info/attributes', (second+' merge=sample\n').encode())
    trace = base.parent/('packets-'+command)
    r.env['GIT_TRACE_PACKET'] = str(trace)
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'not supported by fori yet: custom merge driver' in err, err
    assert r.state(raw=True) == before
    del r.env['GIT_TRACE_PACKET']
    wants = {line.split(b'want ')[1].split()[0] for line in trace.read_bytes().splitlines() if b'want ' in line}
    assert wants == {r.setup('rev-parse', 'main~2:'+path).strip() for path in ('a', 'd/b')}, wants
    attrs.unlink()
    assert not r.call(TOOLS[1], args, data)[0]
    assert next(steps, None) is None


def check_promised_peer(base, kind, event):
    r = Repo(base, TOOLS[0], kind)
    steps = promised_series('cherry-pick', 'continue')(r)
    args, data = next(steps)
    assert r.call(TOOLS[0], args, data)[0] == 1
    args, data = next(steps)
    client = ['-C', '../partial']
    root = base/'partial'
    git = root/'.git'
    action = {
        'todo': 'echo foreign >.git/sequencer/todo',
        'message': 'echo foreign >.git/MERGE_MSG',
        'squash': 'echo foreign >.git/SQUASH_MSG',
        'draft': 'echo foreign >.git/COMMIT_EDITMSG',
        'index': 'echo foreign >peer && git add peer',
        'head': 'git branch peer HEAD && git symbolic-ref HEAD refs/heads/peer',
        'marker': 'git update-ref CHERRY_PICK_HEAD HEAD',
    }[event]
    r.write('../gate', ('#!/bin/sh\nset -e\n'+action+'\nexec git upload-pack "$@"\n').encode()).chmod(0o755)
    r.setup(*client, 'config', 'remote.origin.uploadpack', '../gate')
    old = r.setup(*client, 'rev-parse', 'HEAD')
    marker = r.setup(*client, 'rev-parse', 'CHERRY_PICK_HEAD')
    packs = set((git/'objects/pack').iterdir())
    todo = (git/'sequencer/todo').read_bytes()
    message = (git/'MERGE_MSG').read_bytes()
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'replay state changed while fetching' in err, (event, err)
    assert set((git/'objects/pack').iterdir()) == packs
    assert r.setup(*client, 'rev-parse', 'HEAD') == old
    assert r.setup(*client, 'rev-parse', 'CHERRY_PICK_HEAD') == (old if event == 'marker' else marker)
    assert (git/'sequencer/todo').read_bytes() == (b'foreign\n' if event == 'todo' else todo)
    assert (git/'MERGE_MSG').read_bytes() == (b'foreign\n' if event == 'message' else message)
    if event in ('squash', 'draft'):
        assert (git/('SQUASH_MSG' if event == 'squash' else 'COMMIT_EDITMSG')).read_bytes() == b'foreign\n'
    assert r.setup(*client, 'show', ':a') == b'resolved\n'
    if event == 'index':
        assert r.setup(*client, 'show', ':peer') == b'foreign\n'
    if event == 'head':
        assert r.setup(*client, 'symbolic-ref', 'HEAD') == b'refs/heads/peer\n'
    r.setup(*client, 'fsck', '--strict')


def check_promised_refusal(base, kind):
    for command in ('cherry-pick', 'revert'):
        check_promised_series(base.parent/('series-'+command), kind, command)
    for event in ('todo', 'message', 'squash', 'draft', 'index', 'head', 'marker'):
        check_promised_peer(base.parent/('promised-'+event), kind, event)
    r = Repo(base, TOOLS[0], kind)
    steps = promised_replay('rebase')(r)
    args, data = next(steps)
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'missing' in err and r.state(raw=True) == before, err
    del r.env['GIT_NO_LAZY_FETCH']

    # A later strategy refusal must discard even a successful private download.
    r.setup('-C', '../partial', 'config', 'merge.sample.driver', 'false')
    attrs = r.write('../partial/.git/info/attributes', b'a merge=sample\n')
    trace = base.parent/'promised-packets'
    r.env['GIT_TRACE_PACKET'] = str(trace)
    before = r.state(raw=True)
    code, _, err = r.call(TOOLS[1], args, data)
    assert code == 128 and b'not supported by fori yet: custom merge driver' in err, err
    assert b'want ' in trace.read_bytes() and r.state(raw=True) == before
    del r.env['GIT_TRACE_PACKET']
    attrs.unlink()
    assert not r.call(TOOLS[1], args, data)[0]
    assert next(steps, None) is None


def check_pending_merge_locks(base, kind, conflict):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, conflict)
    git = r.root/'.git'
    cmd = ['merge', '--no-ff', 'topic'] if conflict else ['merge', '--no-commit', '--no-ff', 'topic']
    names = ['MERGE_LABELS'] if conflict else ['MERGE_MODE', 'MERGE_MSG', 'MERGE_HEAD']
    if not conflict and kind.endswith('-files'):
        names.append('AUTO_MERGE')
    before = (git/'index').read_bytes()
    for name in names:
        lock = git/(name + '.lock')
        with lock.open('xb') as out:
            out.write(b'peer')
        code, _, err = r.call(TOOLS[1], cmd)
        assert code == 128 and lock.name.encode() in err, err
        assert lock.read_bytes() == b'peer' and (git/'index').read_bytes() == before
        assert not (r.root/'topic').exists() and not (git/'ORIG_HEAD').exists()
        assert (r.root/'file').read_bytes() == b'main\n'
        assert not any((git/file).exists() for file in names)
        lock.unlink()
    assert r.call(TOOLS[1], cmd)[0] == (1 if conflict else 0)
    assert (git/'MERGE_MODE').read_bytes() == b'no-ff'
    assert (git/'MERGE_HEAD').read_bytes().strip() == r.setup('rev-parse', 'topic').strip()
    assert (git/'MERGE_MSG').read_bytes()
    if conflict:
        assert (git/'MERGE_LABELS').read_bytes() and r.setup('ls-files', '-u')
    else:
        assert (r.root/'topic').read_bytes() == b'topic\n'


def check_pop_drop_lock(base, kind):
    r = Repo(base, TOOLS[0], kind)
    divergence(r, False)
    r.write('file', b'saved\n')
    r.write('extra', b'untracked edit\n')
    r.setup('stash', 'push', '-qu')
    oid = r.setup('rev-parse', 'stash').strip()
    log = r.root/'.git/logs/refs/stash'
    before = log.read_bytes()
    lock = log.with_suffix('.lock')
    with lock.open('xb') as out:
        out.write(b'peer')
    for first in (True, False):
        code, _, err = r.call(TOOLS[1], ['stash', 'pop', '-q'])
        assert code == 128 and b'git stash apply ' + oid in err and b'entry kept' in err, err
        assert (b'applied but not dropped' in err) == first, err
        assert log.read_bytes() == before and r.setup('rev-parse', 'stash').strip() == oid
        assert (r.root/'file').read_bytes() == b'saved\n' and (r.root/'extra').read_bytes() == b'untracked edit\n'
        if first:
            assert lock.read_bytes() == b'peer'
            lock.unlink()


def writes(log, root):
    # Git's unpublished table carries both a salt and a temporary suffix.
    temp = r'(/reftable/0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}\.temp\.\w{6}$'
    return [(n, re.sub(temp, r'\1#.temp', path)) for op, n, path in io_errors.sites(log, root) if op == 'write']


def run(base, trace, r, producer, args, data, site=None):
    root = shutil.copytree(r.root, base/'repo')
    if args[-1] in ('--continue', '--abort'):
        # A copied worktree has new inodes. Refresh clean entries before tracing;
        # unmerged entries at the abort checkpoint are expected.
        for path in root.iterdir():
            if path.is_file():
                os.utime(path, (1700000000, 1700000000))
        refresh = subprocess.run([r.git, 'update-index', '--refresh', '--ignore-missing'], cwd=root,
                                 env=r.env, capture_output=True, timeout=10)
        assert refresh.returncode in (0, 1), refresh
    log, marker = base/'log', base/'hit'
    log.touch()
    env = dict(r.env, **trace, OV_IO_LOG=str(log))
    if site:
        n, path, fault = site
        env.update(OV_IO_OP='write', OV_IO_NTH=str(n), OV_IO_HIT=str(marker), OV_IO_ERR=str(errno.EIO))
        if fault == 'kill':
            env['OV_IO_KILL'] = '1'
    p = subprocess.run([producer, *args], cwd=root, env=env, input=data, capture_output=True, timeout=20)
    observed = writes(log, root)
    if site:
        assert marker.is_dir() and observed[n-1:n] == [(n, path)], (args, site, observed[n-1:n])
        assert p.returncode != 125 and (p.returncode >= 0 or (fault == 'kill' and p.returncode == -signal.SIGKILL)), p
    else:
        expected = 0 if args[-1] in ('--continue', '--abort') else (128 if args[0] == 'am' else 1)
        assert observed and p.returncode == expected, (args, p, observed)
    return root, p.returncode, observed


def recover(base, root, r, command, action, tool):
    dest = shutil.copytree(root, base/'repo')
    env = dict(r.env, GIT_SEQUENCE_EDITOR='echo break >> "$1"; :') if action == 'edit-todo' else r.env
    p = subprocess.run([tool, command, '--'+action], cwd=dest, env=env, capture_output=True, timeout=15)
    assert p.returncode >= 0, p
    return p.returncode, snapshot(r.git, base, r.env, r.algo), p.stderr


def check_completion(state, *, revert=False):
    # Even identical exits and snapshots cannot prove the pending row ran.
    head = state['references'][b'HEAD'][1]
    subjects = (b'Revert "first"', b'Revert "second"', b'Revert "third"') if revert else (b'third', b'second', b'first')
    for expected in (*subjects, b'opposing'):
        commit = state['objects'][head][1]
        assert commit.partition(b'\n\n')[2].splitlines()[0] == expected, (head, expected)
        head = next(line[7:] for line in commit.splitlines() if line.startswith(b'parent '))
    assert state['repo/file'][1] == b'resolved\n'
    for path, data in [('repo/one', b'first\n'), ('repo/three', b'third\n')]:
        if revert:
            assert path not in state, path
        else:
            assert state[path][1] == data, path


INDEX = 'repo/.git/index'
AUTO = 'repo/.git/AUTO_MERGE'


def logical_index(state):
    mode, image = state[INDEX]
    assert image['checksum']
    result = {}
    for slot, entry in image.items():
        if isinstance(slot, int):
            # A copied worktree has different inodes. Keep every staged field.
            result[slot] = {k: v for k, v in entry.items() if k != 'stat'}
        elif isinstance(slot, tuple) and slot[2] == b'TREE':
            rows, raw = entry
            # These fixtures contain only root-level files.
            if rows == ((b'', -1, 0, ''),) and raw == b'\0-1 0\n':
                continue
            if len(rows) == 1:
                name, count, children, oid = rows[0]
                if (not name and not children and raw == b'\0%d 0\n' % count + bytes.fromhex(oid)
                        and verified_subtree(image, b'', count, oid, state['objects'])):
                    continue
            result[slot] = entry
        else:
            result[slot] = entry
    return mode, result


def protected(state):
    # A refusal must preserve all refs (including operation refs), logs,
    # recovery files, worktree bytes and staged entries, not just HEAD.
    files = {k: v for k, v in state.items() if k.startswith('repo/') and k != INDEX}
    return state['references'], files, logical_index(state)


def lifetime(state, before, action):
    result = state.copy()
    result[INDEX] = logical_index(state)
    refs = result['references'] = state['references'].copy()
    objects = result['objects'] = state['objects'].copy()
    # A retained AUTO_MERGE must still name the original, readable tree.
    auto = refs.get(b'AUTO_MERGE')
    if auto and auto == before['references'].get(b'AUTO_MERGE') and objects.get(auto[1], (None,))[0] == b'tree':
        del refs[b'AUTO_MERGE']
        if result.get(AUTO) == before.get(AUTO):
            result.pop(AUTO, None)
    # Only redundant, same-tip reset entries can differ in lifetime. Never
    # discard a prior log entry or a transition between distinct commits.
    if action in ('skip', 'abort'):
        for path in ('repo/.git/logs/HEAD', 'repo/.git/logs/refs/heads/main', 'repo/.git/logs/refs/heads/topic'):
            if path not in before or path not in state:
                continue
            old, new = before[path][1], state[path][1]
            extra = new.removeprefix(old)
            tip = before['references'].get(os.fsencode(path.split('/logs/')[1]))
            if tip and new.startswith(old) and extra.startswith(tip[1]+b' ') and re.fullmatch(
                    rb'([0-9a-f]{40}|[0-9a-f]{64}) \1 [^\n]+\t(?:reset: moving to \1|am --abort)\n', extra):
                result[path] = state[path][0], old
    return result


def classify(before, left, right, action, g, f, err):
    locks = {k: v for k, v in before.items() if k.startswith('repo/.git/') and k.endswith('.lock')}
    if any(right.get(k) != v for k, v in locks.items()):
        return None
    if 'error' in right['objects'] or 'error' in right['references']:
        return None
    if f and protected(before) == protected(right) and before['objects'].items() <= right['objects'].items():
        if b'Before retrying' in err and any(os.fsencode(k[5:]) in err for k in locks):
            return 'foreign-lock'
        if action == 'continue' and any(reason in err for reason in (
                b'cannot verify the pending pick', b'index matches the', b'unfinished pick', b'incomplete rebase todo')):
            if not g:
                try:
                    check_completion(left)
                except (AssertionError, KeyError, StopIteration):
                    pass
                else:
                    return None
            return 'unverified-progress'
        if b'branch changed during rebase' in err and before['references'][b'HEAD'][0]:
            return 'attached-branch'
        if b'am after moving HEAD' in err:
            saved = before.get('repo/.git/rebase-apply/abort-safety')
            if saved and saved[1].strip() != before['references'][b'HEAD'][1]:
                return 'moved-branch'
        if g and b'invalid rebase head-name' in err and 'repo/.git/rebase-apply/head-name' not in before:
            return 'missing-head-name'
        if b'Needed a single revision' in err and 'repo/.git/rebase-apply/applying' in before:
            last = before.get('repo/.git/rebase-apply/last', (None, b''))[1].strip()
            if not last and action in ('abort', 'quit', 'skip'):
                return 'incomplete-mail-count'
        if g and b'malformed object name' in err:
            if before.get('repo/.git/sequencer/abort-safety', (None, None))[1] == b'':
                return 'incomplete-abort-safety'
    if g != f or b'not supported by fori' in err:
        return None
    if (b'AUTO_MERGE' in left['references'] and b'AUTO_MERGE' not in right['references']
            and any(v['stage'] for k, v in right[INDEX][1].items() if isinstance(k, int))):
        return None
    a, b = (lifetime(state, before, action) for state in (left, right))
    reasons = []
    if left[INDEX] != right[INDEX]:
        reasons.append('stat/TREE')
    if left['references'] != right['references']:
        reasons.append('AUTO_MERGE')
    if any(left.get(k) != right.get(k) for k in left.keys() | right.keys() if k.startswith('repo/.git/logs/')):
        reasons.append('same-tip-log')
    # A tree unique to one reader is scratch only if neither a commit, a
    # reference, the journal nor a containing tree can reach it.
    for state, other, original in ((a, b, left), (b, a, right)):
        objects = state['objects']
        for oid in objects.keys() - other['objects'].keys():
            if (objects[oid][0] != b'tree' or oid in before['objects']
                    or any(oid in ref for ref in original['references'].values())
                    or any(oid in data or bytes.fromhex(oid.decode()) in data for kind, data in objects.values()
                           if kind in (b'tree', b'commit', b'tag'))
                    or any(oid in repr(value).encode() for key, value in state.items() if key.startswith('repo/.git/'))):
                return None
            del objects[oid]
            reasons.append('unreachable-tree')
    if a == b and reasons:
        return '+'.join(reasons)
    return None


def diagnostic_excerpt(err, reason):
    text = err.decode(errors='replace')
    if reason == 'foreign-lock' and 'Before retrying' not in text[:140]:
        # A long checkout path can push the recovery hint beyond the first line.
        start = text.index('Before retrying')
        return text[start:start+140]
    return text[:140]


def check_lock_excerpt(base, kind):
    r = Repo(base/('long-path-'*16), TOOLS[0], kind)
    list(phases(r, 'rebase', r.git))
    r.write('.git/index.lock', b'foreign')
    before = r.state()
    g, left, _ = recover(base/'git', r.root, r, 'rebase', 'continue', r.git)
    f, right, err = recover(base/('candidate-'*16), r.root, r, 'rebase', 'continue', TOOLS[1])
    reason = classify(before, left, right, 'continue', g, f, err)
    assert reason == 'foreign-lock' and err.index(b'Before retrying') >= 140, err
    saved = diagnostic_excerpt(err, reason)
    assert len(saved) <= 140 and saved.startswith("Before retrying 'git rebase --continue'")
    assert saved in err.decode(errors='replace') and diagnostic_excerpt(err, None) == err.decode(errors='replace')[:140]
    assert classify(before, left, right, 'continue', g, f, err[:140]) != 'foreign-lock'


def classifier_controls(state):
    # Use the real staged resolution. Only a cache refresh may disappear.
    mode, image = state[INDEX]
    slot = next(i for i, e in image.items() if isinstance(i, int) and e['path'] == b'file')
    def edited(**fields):
        return {**state, INDEX: (mode, {**image, slot: dict(image[slot], **fields)})}
    stale = edited(stat=('stale', *image[slot]['stat'][1:]))
    fresh = edited(stat=('match', *image[slot]['stat'][1:]))
    assert classify(state, stale, fresh, 'continue', 1, 1, b'') == 'stat/TREE'
    lock = 'repo/.git/index.lock'
    held = {**state, lock: (0o100644, b'foreign')}
    err = b"hint: Before retrying 'git am --abort', check .git/index.lock"
    assert classify(held, state, held, 'abort', 0, 128, err) == 'foreign-lock'
    damaged = [edited(oid='0'*len(image[slot]['oid'])), edited(stage=2),
               {**state, 'repo/file': (0o100644, b'lost')},
               {**state, 'references': {k: v for k, v in state['references'].items() if k != b'HEAD'}},
               {**state, 'objects': {k: v for k, v in state['objects'].items() if k != state['references'][b'HEAD'][1]}}]
    for bad in damaged:
        assert not classify(state, stale, bad, 'continue', 1, 1, b'')
        assert not classify(held, state, {**bad, lock: held[lock]}, 'abort', 0, 128, err)
    assert not classify(held, state, state, 'abort', 0, 128, err)
    # The snapshot also contains the abort trial's copy, outside the protected repository.
    journal, = (k for k in ('repo/.git/sequencer/todo', 'repo/.git/rebase-merge/git-rebase-todo',
                            'repo/.git/rebase-apply/next') if k in held)
    assert not classify(held, state, {k: v for k, v in held.items() if k != journal}, 'abort', 0, 128, err)
    # An extra, unreferenced tree is harmless; a missing pre-existing one is not.
    oid = b'a' * len(state['references'][b'HEAD'][1])
    scratch = {**state, 'objects': {**state['objects'], oid: (b'tree', b'')}}
    assert classify(state, scratch, state, 'quit', 0, 0, b'') == 'unreachable-tree'
    assert not classify(scratch, scratch, state, 'quit', 0, 0, b'')
    retained = {**scratch, 'references': {**state['references'], b'AUTO_MERGE': (b'', oid, b'')},
                AUTO: (0o100644, oid+b'\n')}
    retired = {k: v for k, v in scratch.items() if k != AUTO}
    retired['references'] = {k: v for k, v in state['references'].items() if k != b'AUTO_MERGE'}
    assert classify(retained, retired, retained, 'abort', 0, 0, b'') == 'AUTO_MERGE'
    assert not classify(retained, retained, {**retired, 'objects': state['objects']}, 'abort', 0, 0, b'')
    log = 'repo/.git/logs/HEAD'
    prior = {**state, log: (0o100644, b'prior\n')}
    head = state['references'][b'HEAD'][1]
    extra = head+b' '+head+b' author\tam --abort\n'
    assert classify(prior, prior, {**prior, log: (0o100644, b'prior\n'+extra)}, 'abort', 0, 0, b'') == 'same-tip-log'
    assert not classify(prior, prior, {**prior, log: (0o100644, extra)}, 'abort', 0, 0, b'')
    invalid = {**image, ('extension', 0, b'TREE'): (((b'', 1, 0, oid.decode()),), b'\0001 0\n'+bytes.fromhex(oid.decode()))}
    assert not classify(state, state, {**state, INDEX: (mode, invalid)}, 'continue', 1, 1, b'')


def check_retained(before, left, right, picks):
    # Prove the gap from the source branch, independently of either counter.
    journal = 'repo/.git/rebase-merge/'
    end = journal + 'end'
    require(len(picks) == 3 and before[end][1] == b'3\n' and journal+'done' not in before,
            'wrong initial rebase progress')
    require(before[journal+'git-rebase-todo.backup'][1].startswith(b''.join(picks) + b'\n# Rebase ')
            and before[journal+'git-rebase-todo'][1] == b''.join(picks[1:]), 'wrong first pick gap')
    require('error' not in before['references'] and 'error' not in before['objects']
            and before[INDEX][1]['checksum'], 'invalid interrupted snapshot')
    # No stat/TREE, log, object or other allowances, even in combination.
    require(right == {k: v for k, v in before.items() if k not in ('log', 'hit')}, 'refusal changed state')
    require(left == {**right, end: (before[end][0], b'2\n')}, 'not an isolated total difference')


def check_restored(start, restored):
    require('error' not in start['references'] and start['references'] == restored['references'],
            'abort failed to restore references')
    require('error' not in start['objects'] and start['objects'].items() <= restored['objects'].items(),
            'abort lost objects')
    require(start[INDEX] == restored[INDEX], 'abort failed to restore index')

    def worktree(state):
        return {k: v for k, v in state.items() if k.startswith('repo/') and not k.startswith('repo/.git/')}

    require(worktree(start) == worktree(restored), 'abort failed to restore worktree')
    require('repo/.git/rebase-merge' not in restored, 'abort left rebase journal')


def compare(trace, r, producer, args, data, actions, key, site, *, verify_total=False):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        root, status, _ = run(base, trace, r, producer, args, data, site)
        before = snapshot(r.git, base, r.env, r.algo)
        row = dict(case=key, site=site, producer=status, controls={}, classified={})
        failed = False
        for action in actions:
            (g, left, ge), (f, right, fe) = [recover(base/(action+str(i)), root, r, args[0], action, tool)
                                            for i, tool in enumerate(TOOLS)]
            for path, contents in before.items():
                if path.startswith('repo/.git/') and path.endswith('.lock'):
                    assert right.get(path) == contents, (action, path)
            delta = difference(left, right)
            result = [g, f]
            if delta or g != f or b'not supported by fori' in fe:
                if verify_total and action == 'continue':
                    picks = r.setup('log', '--reverse', '--format=pick %H # %s', 'main..topic').splitlines(True)
                    check_retained(before, left, right, picks)
                    reason = KEEPS_TOTAL
                elif action == 'edit-todo' and not g and not f and counted_total(before, left, right):
                    reason = COUNTS_EDIT
                else:
                    reason = classify(before, left, right, action, g, f, fe)
                if reason:
                    row['classified'][action] = reason
                else:
                    failed = True
                result.extend([delta, ge.decode(errors='replace')[:140], diagnostic_excerpt(fe, reason)])
            row['controls'][action] = result
            if action == 'continue' and not f:
                if key[0] in ('cherry-pick', 'rebase', 'am'):
                    check_completion(right)
                elif key[0] == 'revert' and TOOLS[0] != TOOLS[1]:
                    check_completion(right, revert=True)
            if verify_total and action == 'abort':
                require(left == right, 'different abort snapshots')
                check_restored(r.state(), right)
                # The independent abort control starts before the refused continue.
                # Also abort both actual refused checkouts and require the same result.
                for i, tool in enumerate(TOOLS):
                    dest = base/('continue'+str(i))
                    subprocess.run([tool, 'rebase', '--abort'], cwd=dest/'repo', env=r.env,
                                   check=True, capture_output=True, timeout=15)
                    require(snapshot(r.git, dest, r.env, r.algo) == right, 'abort after refusal differs')
        if verify_total:
            check_total(row)
        return row, failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind')
    parser.add_argument('--case', choices=CASES)
    parser.add_argument('--producer', choices=('GF', 'FG'))
    parser.add_argument('--probe', action='store_true', help='trace only, without injection')
    parser.add_argument('--sites', type=int, nargs='+', help='focus on selected write numbers')
    parser.add_argument('-j', type=int, default=4)
    opts = parser.parse_args()
    signal.alarm(570)
    failed = False
    with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(opts.j) as pool:
        base = Path(tmp).resolve()
        trace = overlap.build_trace(base, io_errors=True)
        for tool in TOOLS:
            overlap.require_dynamic(tool, trace, base)
        if opts.case in (None, 'detach') and opts.producer != 'GF' and TOOLS[0] != TOOLS[1]:
            check_retry(base/'retry', trace, opts.kind)
            print('PASS native sequence guards', opts.kind, 'detach FG', file=sys.stderr, flush=True)
        for name in ([opts.case] if opts.case else CASES):
            actions = ['continue', 'abort', 'quit', 'skip']
            if name in ('rebase', 'detach'):
                actions.append('edit-todo')
            for direction, producer in zip(('GF', 'FG'), TOOLS):
                if opts.producer and direction != opts.producer:
                    continue
                r = Repo(base/name/direction, overlap.GIT, opts.kind)
                for phase, args, data in phases(r, name, producer):
                    key = [name, direction, phase]
                    _, _, events = run(r.base/phase, trace, r, producer, args, data)
                    print(json.dumps(dict(case=key, writes=events)), flush=True)
                    if opts.probe:
                        continue
                    sites = [(n, path, fault) for n, path in events if not opts.sites or n in opts.sites
                             for fault in ('error', 'kill')]
                    assert sites, key
                    tasks = [pool.submit(compare, trace, r, producer, args, data, actions, key, site,
                                         verify_total=TOOLS[0] != TOOLS[1] and first_done(opts.kind, key, site, events))
                             for site in sites]
                    for site, task in zip(sites, tasks):
                        try:
                            row, mismatched = task.result()
                        except Exception as error:
                            row, mismatched = dict(case=key, site=site, error=repr(error)), True
                        print(json.dumps(row), flush=True)
                        failed |= mismatched
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
