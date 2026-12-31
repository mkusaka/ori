"""Signatures on the commits that merge and rebase create."""
from . import step
from .sequence import amend_before_join, divergence, interrupted, replay_signer, signed_commits, signed_history


def keys(r):
    path = r.root/'.git/signed-keys'
    return path.read_text().split('|')[:-1] if path.exists() else []


def break_signer(r, mode):
    if 'missing' in mode:
        r.setup('config', 'gpg.openpgp.program', './.git/absent')
    elif 'format' in mode:
        r.setup('config', 'gpg.format', 'unknown')
    else:
        r.write('.git/broken', b'')


def repair_signer(r):
    (r.root/'.git/broken').unlink(missing_ok=True)
    replay_signer(r)


def merge(mode):
    # Configuration, options and the key of each signature.
    config, args, expected = {
        'config': (True, [], ['configured']),
        'option': (False, ['-SABC'], ['ABC']),
        'default': (False, ['-S'], ['configured']),
        'long': (True, ['--gpg-sign=ABC', '--no-commit', '--commit'], ['ABC']),
        'off': (True, ['--no-gpg-sign'], []),
        'edit': (True, ['--edit', '--signoff'], ['configured']),
        'ours': (True, ['-s', 'ours'], ['configured']),
        'forward': (True, [], []),
        'no-forward': (True, ['--no-ff'], ['configured']),
        'squash': (True, ['--squash'], []),
        'octopus': (True, ['other'], ['configured']),
        'tag': (True, ['-SABC'], ['ABC']),
        'autostash': (True, ['--autostash'], ['configured']),
        'ssh': (True, [], ['configured']),
        'x509': (True, ['-SABC'], ['ABC']),
        'conflict': (True, ['--no-gpg-sign'], ['configured']),
        'conflict-option': (False, ['-SABC'], []),
    }[mode]

    def run(r):
        divergence(r, mode.startswith('conflict'))
        r.setup('branch', 'other', 'main~')
        r.setup('switch', '-q', 'other')
        r.write('other', b'other\n')
        r.setup('add', 'other')
        r.setup('commit', '-qm', 'other')
        r.setup('switch', '-q', 'main')
        r.env['GIT_EDITOR'] = ':'
        replay_signer(r, mode if mode in ('ssh', 'x509') else 'openpgp')
        target = 'topic'
        if mode == 'tag':
            r.setup('tag', '-sm', 'release', 'release', 'topic')
            r.write('.git/signer', (r.root/'.git/signer').read_bytes().replace(b'\n', b"""
test "$1" != --keyid-format=long || { cat >/dev/null; printf '[GNUPG:] %s\\n' NEWSIG 'GOODSIG ABC Test' \\
    'VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC'; exit; }
""", 1))
            (r.root/'.git/signed-keys').unlink()
            target = 'release'
        if mode in ('forward', 'no-forward'):
            r.setup('reset', '-q', '--hard', 'main~')
        if mode == 'autostash':
            r.write('file', b'main\nlocal\n')
        r.setup('config', 'commit.gpgSign', str(config).lower())
        r.setup('tag', 'start')
        yield step('merge', *args, target)
        if mode.startswith('conflict'):
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            yield step('merge', '--continue')
        assert keys(r) == expected
        if mode not in ('forward', 'squash'):
            assert signed_commits(r)[-1] == bool(expected)
        if mode == 'tag':
            assert b'\nmergetag ' in r.setup('cat-file', 'commit', 'HEAD')
    return run


def merge_failure(mode):
    def run(r):
        divergence(r, mode == 'conflict')
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', 'true')
        r.env['GIT_EDITOR'] = ':'
        r.setup('tag', 'start')
        if mode == 'conflict':
            interrupted(r, 'merge', 'topic')
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        elif mode == 'autostash':
            r.write('file', b'main\nlocal\n')
        break_signer(r, mode)
        yield step('merge', *(['--continue'] if mode == 'conflict' else
                              ['--autostash', 'topic'] if mode == 'autostash' else ['topic']))
        assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'start')
        assert (r.root/'.git/MERGE_HEAD').exists() and (r.root/'.git/MERGE_MSG').exists()
        repair_signer(r)
        yield step('merge', '--abort' if mode == 'abort' else '--continue')
        assert signed_commits(r)[-1:] == ([] if mode == 'abort' else [True])
    return run


def rebase_history(r, conflict=False):
    r.write('file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('switch', '-qc', 'topic')
    for name in ('first', 'second', 'third'):
        r.write('file' if conflict and name == 'second' else name, name.encode()+b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', name)
    r.setup('switch', '-q', 'main')
    r.write('file', b'main\n')
    r.setup('commit', '-qam', 'main')
    r.setup('tag', 'start')
    r.setup('switch', '-q', 'topic')


def todo(r, script):
    r.env['GIT_EDITOR'] = ':'
    r.env['GIT_SEQUENCE_EDITOR'] = 'sed "'+script+'" "$1" >.git/plan && mv .git/plan "$1"; :'


def rebase(mode):
    args = {
        'config': [], 'option': ['-SABC'], 'default': ['--gpg-sign'], 'long': ['-qSABC'], 'off': ['--no-gpg-sign'],
        'ssh': [], 'exec': ['-x', 'git cat-file commit HEAD >>seen'], 'signoff': ['--signoff'],
        'date': ['--committer-date-is-author-date'], 'root': ['--root', '--onto', 'main'],
        'autostash': ['--autostash'], 'hook': [], 'prepare': [], 'strategy': ['-Xtheirs'], 'verbose': ['-v'],
        'forward': [], 'update-refs': ['--update-refs'], 'keep': ['--keep-base', '--force-rebase'],
    }.get(mode, ['-i'])
    scripts = {
        'reword': '2s/^pick /reword /', 'edit': '2s/^pick /edit /', 'break': '2s/^/break\\n/',
        'squash': '2,3s/^pick /squash /', 'fixup': '2,3s/^pick /fixup /', 'fixup-one': '2s/^pick /fixup /',
        'fixup-use': '2s/^pick /fixup -C /', 'fixup-edit': '3s/^pick /fixup -c /', 'mixed': '2s/^pick /squash /;3s/^pick /reword /',
        'drop': '2s/^pick /drop /', 'reorder': '1{h;d;};3{G;}', 'reword-forward': '2s/^pick /reword /',
        'edit-forward': '2s/^pick /edit /', 'fixup-forward': '3s/^pick /fixup /',
    }

    def run(r):
        rebase_history(r)
        replay_signer(r, 'ssh' if mode == 'ssh' else 'openpgp')
        r.setup('config', 'commit.gpgSign', str(mode not in ('option', 'default', 'long')).lower())
        if mode in scripts:
            todo(r, scripts[mode])
        if mode == 'autostash':
            r.write('first', b'local\n')
        if mode == 'update-refs':
            r.setup('branch', 'middle', 'topic~')
        if mode == 'hook':
            r.write('.git/hooks/post-commit', b'#!/bin/sh\ngit rev-parse HEAD >>.git/seen\n').chmod(0o755)
        if mode == 'prepare':
            r.write('.git/hooks/prepare-commit-msg', b'#!/bin/sh\necho "note $2" >>"$1"\n').chmod(0o755)
        onto = 'main'
        if mode.endswith('forward'):
            onto = 'main~'
            r.setup('tag', '-f', 'start', 'main~')
        yield step('rebase', *args, *([] if mode == 'root' else [onto]))
        if mode in ('edit', 'edit-forward', 'break'):
            assert (r.root/'.git/rebase-merge/gpg_sign_opt').read_bytes() == b'-S\n'
            if mode != 'break':
                r.write('extra', b'extra\n')
                r.setup('add', 'extra')
            yield step('rebase', '--continue')
        assert not (r.root/'.git/rebase-merge').exists()
        commits = signed_commits(r)
        assert commits
        if mode == 'off':
            assert not any(commits) and not keys(r)
        elif mode.endswith('forward'):
            assert commits[0] is False and any(commits) == (mode != 'forward')
        else:
            assert all(commits)
            assert set(keys(r)) == {'ABC' if mode in ('option', 'long') else 'configured'}
    return run


def rebase_merges(mode):
    def run(r):
        rebase_history(r)
        r.setup('switch', '-qc', 'side', 'topic~2')
        r.write('side', b'side\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'side')
        r.setup('switch', '-q', 'topic')
        r.setup('merge', '-q', '--no-edit', 'side')
        r.write('after', b'after\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'after')
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', 'true')
        args = ['--rebase-merges']
        if mode == 'reword':
            todo(r, 's/^merge -C /merge -c /')
            args.append('-i')
        if 'strategy' in mode:
            args.append('-Xtheirs')
        if 'failure' in mode:
            # Sign only the picks. The program refuses to sign the merge.
            signer = r.root/'.git/signer'
            signer.write_bytes(signer.read_bytes().replace(b'\n', b'\ntest ! -f .git/MERGE_HEAD || exit 1\n', 1))
        yield step('rebase', *args, 'main')
        if 'failure' in mode:
            assert (r.root/'.git/MERGE_HEAD').exists()
            repair_signer(r)
            yield step('rebase', '--continue')
        assert all(signed_commits(r)) and len(signed_commits(r)) == 6
    return run


def rebase_stop(mode):
    saved, start = (False, ['-SABC']) if 'option' in mode else (True, [])
    if 'off' in mode:
        start = ['--no-gpg-sign']

    def run(r):
        rebase_history(r, True)
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', str(saved).lower())
        r.env['GIT_EDITOR'] = ':'
        if 'from-git' in mode:
            interrupted(r, 'rebase', *start, 'main')
        else:
            yield step('rebase', *start, 'main')
        # Later configuration does not replace the saved option.
        r.setup('config', 'commit.gpgSign', str(not saved).lower())
        r.setup('config', 'user.signingKey', 'later')
        action = '--skip' if 'skip' in mode else '--abort' if 'abort' in mode else '--continue'
        if 'todo' in mode:
            todo(r, '1s/^/exec echo run >>seen\\n/')
            yield step('rebase', '--edit-todo')
        if action == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        if 'to-git' in mode:
            r.setup('rebase', action)
        else:
            yield step('rebase', action)
        assert not (r.root/'.git/rebase-merge').exists()
        if action != '--abort':
            commits = signed_commits(r)
            assert len(commits) == (2 if action == '--skip' else 3)
            assert commits == [('off' not in mode)]*len(commits)
    return run


def rebase_failure(mode):
    scripts = {
        'reword': '1s/^pick /reword /', 'fixup': '2s/^pick /fixup /', 'squash': '2s/^pick /squash /',
        'fixup-chain': '2,3s/^pick /fixup /', 'edit': '1s/^pick /edit /',
    }

    def run(r):
        rebase_history(r, mode == 'resolution')
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', 'true')
        r.env['GIT_EDITOR'] = ':'
        args = []
        if mode in scripts:
            todo(r, scripts[mode])
            args = ['-i']
        if mode == 'resolution':
            interrupted(r, 'rebase', 'main')
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        elif mode in ('second', 'fixup', 'squash', 'fixup-chain'):
            # The first signature succeeds, and the program is gone afterwards.
            r.write('.git/signer', (r.root/'.git/signer').read_bytes()+b'touch .git/broken\n')
        if mode not in ('second', 'fixup', 'squash', 'fixup-chain'):
            break_signer(r, mode)
        yield step('rebase', *(['--continue'] if mode == 'resolution' else [*args, 'main']))
        assert (r.root/'.git/rebase-merge').exists()
        repair_signer(r)
        if mode == 'format':
            # Invalid configuration ends Git in the middle of the pick.
            yield step('rebase', '--continue')
        if mode in ('abort', 'format'):
            yield step('rebase', '--abort')
            assert r.setup('log', '-1', '--format=%s') == b'third\n'
            return
        if mode == 'skip':
            yield step('rebase', '--skip')
        else:
            yield step('rebase', '--continue')
        if (r.root/'.git/rebase-merge').exists():
            yield step('rebase', '--continue')
        assert not (r.root/'.git/rebase-merge').exists() and all(signed_commits(r))
    return run


def pull(mode):
    args, config, expected = {
        'merge': (['--no-rebase'], True, ['configured']),
        'merge-option': (['--no-rebase', '-qSABC'], False, ['ABC']),
        'merge-off': (['--no-rebase', '-S', '--no-gpg-sign'], True, []),
        'rebase': (['--rebase'], True, ['configured']*3),
        'rebase-option': (['--rebase', '--gpg-sign=ABC'], False, ['ABC']*3),
        'rebase-default': (['--rebase', '-S'], False, ['configured']*3),
        'rebase-off': (['--rebase', '--no-gpg-sign'], True, []),
        'forward': (['--ff-only', '-S'], True, []),
    }[mode]

    def run(r):
        rebase_history(r)
        if mode == 'forward':
            r.setup('reset', '-q', '--hard', 'main~')
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', str(config).lower())
        yield step('pull', *args, '.', 'main')
        assert keys(r) == expected
        assert signed_commits(r)[-1:] == ([] if mode == 'forward' else [bool(expected)])
    return run


def edited_resolution(command, mode):
    def run(r):
        target = signed_history(r, command)
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', str(mode == 'signed').lower())
        r.env['GIT_EDITOR'] = 'echo edited >>'
        yield step(command, '--edit', target)
        r.write('file', b'resolved\n')
        r.setup('add', 'file')
        if mode == 'refused':
            r.env['GIT_EDITOR'] = 'false'
            yield step(command, '--continue')
            r.env['GIT_EDITOR'] = 'echo edited >>'
        yield step(command, '--continue')
        assert r.setup('log', '--format=%B', 'start..').count(b'edited\n') == 3
        assert signed_commits(r) == [mode == 'signed']*3
    return run


def mail(mode):
    # Configuration, options at the start and on resume, signed commits.
    config, start, resume, signed = {
        'config': (True, [], [], [1, 1, 1]),
        'option': (False, ['-SABC'], [], [1, 0, 0]),
        'off': (True, ['--no-gpg-sign'], [], [0, 1, 1]),
        'late': (False, ['-SABC'], ['--gpg-sign=late'], [1, 1, 1]),
        'late-off': (True, [], ['--no-gpg-sign'], [1, 0, 0]),
        'ssh': (True, ['-3'], [], [1, 1, 1]),
        'skip': (True, ['--signoff'], [], [1, 1]),
        'abort': (True, [], [], []),
        'latin': (True, [], [], [1, 1, 1]),
    }[mode.removesuffix('-from-git').removesuffix('-to-git')]

    def run(r):
        rebase_history(r, True)
        r.write('.git/mbox', r.setup('format-patch', '--stdout', '-3'))
        r.setup('switch', '-q', 'main')
        replay_signer(r, 'ssh' if mode == 'ssh' else 'openpgp')
        r.setup('config', 'commit.gpgSign', str(config).lower())
        if mode == 'latin':
            r.setup('config', 'i18n.commitEncoding', 'ISO-8859-1')
        if mode.endswith('-from-git'):
            assert r.call(r.git, ('am', *start, '.git/mbox'))[0] in (1, 128)
        else:
            yield step('am', *start, '.git/mbox')
        action = '--skip' if mode == 'skip' else '--abort' if mode == 'abort' else '--continue'
        if action == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        if mode.endswith('-to-git'):
            r.setup('am', action, *resume)
        else:
            yield step('am', *resume, action)
        assert not (r.root/'.git/rebase-apply').exists()
        assert signed_commits(r) == [bool(n) for n in signed]
    return run


def mail_failure(mode):
    def run(r):
        rebase_history(r, mode == 'resolution')
        r.write('.git/mbox', r.setup('format-patch', '--stdout', '-3'))
        r.setup('switch', '-q', 'main')
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', 'true')
        if mode == 'resolution':
            r.call(r.git, ('am', '.git/mbox'))
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        head = r.setup('rev-parse', 'HEAD')
        break_signer(r, mode)
        yield step('am', '--continue' if mode == 'resolution' else '.git/mbox')
        assert r.setup('rev-parse', 'HEAD') == head and (r.root/'.git/rebase-apply').exists()
        repair_signer(r)
        yield step('am', '--'+mode if mode in ('skip', 'abort') else '--continue')
        assert signed_commits(r) == [True]*{'abort': 0, 'skip': 2}.get(mode, 3)
    return run


def apply_rebase(mode):
    config, args, signed = {
        'config': (True, [], True), 'option': (False, ['-SABC'], True), 'signoff': (True, ['--signoff'], True),
        # The am run by rebase still reads the configuration.
        'off': (True, ['--no-gpg-sign'], True), 'unsigned': (False, ['-S', '--no-gpg-sign'], False),
        'quiet': (False, ['-qS'], True),
    }[mode]

    def run(r):
        rebase_history(r)
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', str(config).lower())
        yield step('rebase', '--apply', *args, 'main')
        assert signed_commits(r) == [signed]*3
    return run


def apply_stop(mode):
    option = 'option' in mode

    def run(r):
        rebase_history(r, True)
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', str(not option).lower())
        args = ['--apply', *(['-SABC'] if option else ['--no-gpg-sign'] if 'off' in mode else []), 'main']
        if 'from-git' in mode:
            assert r.call(r.git, ('rebase', *args))[0] in (1, 128)
        else:
            yield step('rebase', *args)
        saved = r.root/'.git/rebase-apply/gpg_sign_opt'
        assert (saved.read_bytes() if saved.exists() else None) == (
            b'-SABC\n' if option else None if 'off' in mode else b'-S\n')
        action = '--skip' if 'skip' in mode else '--abort' if 'abort' in mode else '--continue'
        if action == '--continue':
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        if 'to-git' in mode:
            r.setup('rebase', action)
        else:
            yield step('rebase', action)
        assert not (r.root/'.git/rebase-apply').exists()
        if action == '--continue':
            assert signed_commits(r) == [True]*3
        elif action == '--skip':
            assert signed_commits(r) == [True, not option]
    return run


def apply_failure(mode):
    def run(r):
        rebase_history(r, mode == 'resolution')
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', 'true')
        if mode == 'resolution':
            r.call(r.git, ('rebase', '--apply', 'main'))
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
        if mode == 'second':
            r.write('.git/signer', (r.root/'.git/signer').read_bytes()+b'touch .git/broken\n')
        else:
            break_signer(r, mode)
        args = ['-q'] if mode == 'quiet' else []
        yield step('rebase', *(['--continue'] if mode == 'resolution' else ['--apply', *args, 'main']))
        assert (r.root/'.git/rebase-apply').exists()
        repair_signer(r)
        yield step('rebase', '--'+mode if mode in ('skip', 'abort') else '--continue')
        assert not (r.root/'.git/rebase-apply').exists()
        if mode != 'abort':
            assert signed_commits(r) == [True]*(2 if mode == 'skip' else 3)
    return run


def conflicting_merge(mode):
    def run(r):
        later = mode == 'later'
        path = 'third' if later else 'second'
        rebase_history(r, later)
        r.setup('switch', '-qc', 'side', 'topic~2')
        r.write(path, b'side\n')
        if mode == 'blocked':
            r.write('extra', b'extra\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'side')
        r.setup('switch', '-q', 'topic')
        assert r.call(r.git, ('merge', '--no-edit', 'side'))[0] == 1
        r.write(path, b'merged\n')
        r.setup('commit', '-qam', 'joined')
        r.write('after', b'after\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', 'after')
        signed = 'signed' in mode
        replay_signer(r)
        r.setup('config', 'commit.gpgSign', str(signed).lower())
        r.env['GIT_EDITOR'] = ':'
        if 'style' in mode:
            r.setup('config', 'merge.conflictStyle', 'diff3')
        if 'rerere' in mode:
            r.setup('config', 'rerere.enabled', 'true')
        if 'hook' in mode:
            r.write('.git/hooks/post-commit', b'#!/bin/sh\necho ran >>.git/seen\n').chmod(0o755)
            r.write('.git/hooks/post-rewrite', b'#!/bin/sh\ncat >>.git/seen\n').chmod(0o755)
        args = ['rebase', '--rebase-merges']
        if 'reword' in mode:
            todo(r, 's/^merge -C /merge -c /')
            args.append('-i')
        if mode == 'blocked':
            # The last pick before the merge leaves a file in its way.
            args += ['-x', 'test ! -f third || test -f after || test -f extra || echo local >extra']
        original = r.setup('rev-parse', 'HEAD')
        if 'from-git' in mode:
            interrupted(r, *args, 'main')
        else:
            yield step(*args, 'main')
        git = r.root/'.git'
        if mode == 'blocked':
            assert (r.root/'extra').read_bytes() == b'local\n' and not (git/'MERGE_MSG').exists()
            (r.root/'extra').unlink()
            yield step('rebase', '--continue')
        elif later:
            r.write('file', b'resolved\n')
            r.setup('add', 'file')
            yield step('rebase', '--continue')
        assert (git/'MERGE_HEAD').exists() and (git/'MERGE_MODE').read_bytes() == b'no-ff'
        assert (git/'MERGE_MSG').read_bytes() == b'joined\n'
        assert r.setup('ls-files', '-u', path).count(b'\n') == 2
        action = '--skip' if 'skip' in mode else '--abort' if 'abort' in mode else '--continue'
        if action == '--continue':
            r.write(path, b'resolved\n')
            r.setup('add', path)
        if 'to-git' in mode:
            r.setup('rebase', action)
        else:
            yield step('rebase', action)
        assert not (git/'rebase-merge').exists() and not (git/'MERGE_HEAD').exists()
        if action == '--abort':
            assert r.setup('rev-parse', 'HEAD') == original
            return
        joined = action == '--continue'
        assert len(r.setup('rev-list', '--parents', '-1', 'HEAD~').split()) == 2+joined
        assert signed_commits(r) == [signed]*(6 if joined else 4)
    return run


def amended_merge(r):
    steps = amend_before_join(r, b'stage\n')
    yield next(steps)
    yield next(steps)
    assert (r.root/'.git/MERGE_HEAD').exists()
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    yield step('rebase', '--continue')
    assert r.setup('rev-parse', 'HEAD^2') == r.setup('rev-parse', 'first')


cases = {
    'sequence.rebase-merge-conflict-amended': amended_merge,
    **{'sequence.rebase-merge-conflict-'+m: conflicting_merge(m) for m in (
        'plain', 'later', 'blocked', 'signed', 'style', 'style-signed', 'rerere', 'hook', 'reword', 'skip', 'abort',
        'from-git',
        'skip-from-git', 'abort-from-git', 'to-git', 'skip-to-git', 'abort-to-git', 'signed-to-git')},
    **{'am.sign-'+m: mail(m) for m in (
        'config', 'option', 'off', 'late', 'late-off', 'ssh', 'skip', 'abort', 'latin', 'config-from-git',
        'late-from-git', 'config-to-git', 'late-to-git')},
    **{'am.sign-failure-'+m: mail_failure(m) for m in (
        'program', 'missing', 'format', 'skip', 'abort', 'resolution')},
    **{'rebase.apply-sign-'+m: apply_rebase(m) for m in ('config', 'option', 'off', 'unsigned', 'signoff', 'quiet')},
    **{'rebase.apply-sign-stop-'+m: apply_stop(m) for m in (
        'config', 'option', 'off', 'config-skip', 'option-skip', 'abort', 'config-from-git', 'option-from-git',
        'off-from-git', 'config-to-git', 'option-to-git', 'off-to-git', 'option-skip-to-git')},
    **{'rebase.apply-sign-failure-'+m: apply_failure(m) for m in (
        'program', 'missing', 'format', 'second', 'skip', 'abort', 'quiet', 'resolution')},
    **{'pull.sign-'+m: pull(m) for m in (
        'merge', 'merge-option', 'merge-off', 'rebase', 'rebase-option', 'rebase-default', 'rebase-off', 'forward')},
    **{'sequence.sign-edit-'+c+'-'+m: edited_resolution(c, m)
       for c in ('cherry-pick', 'revert') for m in ('plain', 'signed', 'refused')},
    **{'merge.sign-'+m: merge(m) for m in (
        'config', 'option', 'default', 'long', 'off', 'edit', 'ours', 'forward', 'no-forward', 'squash', 'octopus',
        'tag', 'autostash', 'ssh', 'x509', 'conflict', 'conflict-option')},
    **{'merge.sign-failure-'+m: merge_failure(m) for m in (
        'program', 'missing', 'format', 'abort', 'conflict', 'autostash')},
    **{'sequence.rebase-sign-'+m: rebase(m) for m in (
        'config', 'option', 'default', 'long', 'off', 'ssh', 'exec', 'signoff', 'date', 'root', 'autostash', 'hook',
        'prepare', 'strategy', 'verbose', 'forward', 'update-refs', 'keep', 'reword', 'edit', 'break', 'squash',
        'fixup', 'fixup-one', 'fixup-use', 'fixup-edit', 'mixed', 'drop', 'reorder', 'reword-forward',
        'edit-forward', 'fixup-forward')},
    **{'sequence.rebase-sign-merges-'+m: rebase_merges(m) for m in (
        'plain', 'reword', 'strategy', 'failure', 'strategy-failure')},
    **{'sequence.rebase-sign-stop-'+m: rebase_stop(m) for m in (
        'config', 'option', 'off', 'skip', 'abort', 'todo', 'config-from-git', 'option-from-git', 'off-from-git',
        'config-to-git', 'option-to-git', 'off-to-git', 'skip-to-git')},
    **{'sequence.rebase-sign-failure-'+m: rebase_failure(m) for m in (
        'program', 'missing', 'format', 'second', 'skip', 'abort', 'reword', 'fixup', 'squash', 'fixup-chain', 'edit',
        'resolution')},
}
