"""Standalone native safety checks for peer changes during am, apply, diff and format-patch."""
import argparse
import array
import fcntl
import os
from pathlib import Path
import resource
import select
import shutil
import subprocess
import tempfile
import termios
import time

from run import Repo


def series(repo):
    repo.write('p', b'base\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    repo.write('p', b'incoming\n')
    repo.setup('commit', '-qam', 'incoming')
    mail = repo.setup('format-patch', '--stdout', '-1')
    repo.setup('reset', '--hard', 'HEAD^')
    return mail, repo.setup('rev-parse', 'HEAD')


def consumed(reader, child):
    pending = array.array('i', [0])
    deadline = time.monotonic() + 10
    while True:
        fcntl.ioctl(reader, termios.FIONREAD, pending, True)
        if not pending[0]:
            return
        assert child.poll() is None and time.monotonic() < deadline
        time.sleep(.01)


def check(repo, client):
    mail, head = series(repo)
    read, write = os.pipe()
    with os.fdopen(read, 'rb') as reader, os.fdopen(write, 'wb') as writer, subprocess.Popen(
        [client, 'am'], cwd=repo.root, env=repo.env, stdin=reader, stderr=subprocess.PIPE
    ) as child:
        try:
            # Wait for consumption, not a fixed delay. Keep EOF pending until add finishes.
            writer.write(mail)
            writer.flush()
            consumed(reader, child)
            repo.write('peer', b'unrelated\n')
            repo.setup('add', 'peer')
            index = (repo.root / '.git/index').read_bytes()
            writer.close()
            _, err = child.communicate(timeout=10)
            assert child.returncode == 128 and b'index changed while preparing am' in err, err
        finally:
            if child.poll() is None:
                child.kill()
    assert repo.setup('rev-parse', 'HEAD') == head
    assert (repo.root / '.git/index').read_bytes() == index
    assert (repo.root / 'p').read_bytes() == b'base\n'
    assert not (repo.root / '.git/rebase-apply').exists()


def original_peer(repo, client):
    mail, head = series(repo)
    for data in (mail, b' \n'):
        for change in ('create', 'replace', 'remove', 'session'):
            if change == 'create':
                repo.setup('update-ref', '-d', 'ORIG_HEAD')
            else:
                repo.setup('update-ref', 'ORIG_HEAD', 'HEAD')
            read, write = os.pipe()
            with os.fdopen(read, 'rb') as reader, subprocess.Popen(
                [client, 'am'], cwd=repo.root, env=repo.env, stdin=reader,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE
            ) as child, os.fdopen(write, 'wb') as writer:
                writer.write(data)
                writer.flush()
                consumed(reader, child)
                if change == 'session':
                    repo.write('.git/rebase-apply/foreign', b'peer\n')
                elif change == 'remove':
                    repo.setup('update-ref', '-d', 'ORIG_HEAD')
                else:
                    repo.setup('update-ref', 'ORIG_HEAD', 'HEAD@{1}')
                before = repo.state(raw=True)
                original = repo.call(repo.git, ['rev-parse', '--verify', '--quiet', 'ORIG_HEAD'])
                writer.close()
                out, err = child.communicate(timeout=10)
            assert child.returncode == 128 and not out and err, (change, out, err)
            assert repo.call(repo.git, ['rev-parse', '--verify', '--quiet', 'ORIG_HEAD']) == original
            assert repo.state(raw=True) == before and repo.setup('rev-parse', 'HEAD') == head, change
            if change == 'session':
                assert (repo.root / '.git/rebase-apply/foreign').read_bytes() == b'peer\n'
                shutil.rmtree(repo.root / '.git/rebase-apply')


def rule_preflight(repo, client):
    repo.setup('commit', '--allow-empty', '-qm', 'base')
    repo.write('d/.gitattributes', b'*.txt ident\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'rules')
    repo.write('d/sub/f.txt', b'hello $Id$\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'content')
    series = repo.setup('format-patch', '--stdout', '-2')
    repo.setup('reset', '--soft', 'HEAD~2')
    repo.setup('commit', '-qm', 'combined')
    combined = repo.setup('format-patch', '--stdout', '-1')
    repo.setup('reset', '--hard', 'HEAD~')
    repo.setup('config', 'filter.test.clean', 'touch invoked; cat')
    repo.setup('config', 'filter.test.smudge', 'touch invoked; cat')
    repo.setup('config', 'merge.test.driver', 'touch invoked')

    def refused(mail, *args):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['am', *args], mail)
        assert code == 128 and not out and err and repo.state(raw=True) == before, (args, code, out, err)
        assert not (repo.root / 'invoked').exists()

    for mail in (series, combined):
        assert mail.count(b'+*.txt ident\n') == 1
        for attr in (b'filter=test', b'merge=test', b'working-tree-encoding=unknown', b'conflict-marker-size=999999'):
            refused(mail.replace(b'+*.txt ident', b'+*.txt ' + attr), '-3')
        refused(mail.replace(b'+*.txt ident', b'+*.txt filter=test'))
        refused(mail, '--whitespace=fix')
    refused(combined.replace(b'+*.txt ident', b'+*.txt working-tree-encoding=UTF-16LE'))
    repo.write('d/sub/.gitattributes', b'*.txt filter=test\n')
    refused(series)
    (repo.root / 'd/sub/.gitattributes').unlink()
    # Removing a local override exposes an inherited driver to the next letter.
    repo.write('.gitattributes', b'*.txt filter=test\n')
    repo.write('d/.gitattributes', b'*.txt !filter\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'override')
    repo.setup('rm', 'd/.gitattributes')
    repo.setup('commit', '-qm', 'inherit')
    remove = repo.setup('format-patch', '-1', '--stdout')
    repo.setup('reset', '--hard', 'HEAD~')
    refused(remove + series[series.index(b'\nFrom ') + 1:])
    # A CRLF checkout no longer round-trips if the same letter drops text.
    repo.setup('rm', '.gitattributes')
    repo.write('d/.gitattributes', b'*.txt text eol=crlf\n')
    repo.setup('commit', '-qam', 'old rules')
    repo.write('d/.gitattributes', b'*.txt ident\n')
    repo.write('d/f.txt', b'hello $Id$\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'file')
    incompatible = repo.setup('format-patch', '--stdout', '-1')
    repo.setup('reset', '--hard', 'HEAD~')
    refused(incompatible)


def foreign_mail(repo, client):
    _, head = series(repo)
    patch = b'diff --git a/p b/p\n--- a/p\n+++ b/p\n@@ -1 +1 @@\n-base\n+changed\n'
    letter = b'Topic\n\nAuthor: A <a@example.org>\nDate: Fri, 13 Feb 2009 23:31:30 +0000\n\n' + patch
    repo.write('stack/first', letter)
    repo.write('outside/second', letter)
    (repo.root / 'stack/link').symlink_to('../outside/second')
    (repo.root / 'stack/dir').symlink_to('../outside')
    for member in (b'../outside/second', b'link', b'dir/second', b'missing', b'.git/config'):
        repo.write('stack/series', b'# This series applies on GIT commit base\nfirst\n' + member + b'\n')
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['am', 'stack/series'])
        assert code == 128 and not out and err and before == repo.state(raw=True), (member, err)
    journal = repo.root / '.git/rebase-apply'
    code, out, err = repo.call(client, ['am'], letter)
    assert code == 128 and out and b'empty ident name' in err and repo.setup('show', ':p') == b'changed\n'
    assert (journal / '0001').read_bytes() == letter
    assert repo.call(client, ['am', '--continue'])[0] == 128 and repo.setup('rev-parse', 'HEAD') == head
    assert repo.call(client, ['am', '--abort'])[0] == 0 and not journal.exists()
    assert (repo.root / 'p').read_bytes() == repo.setup('show', ':p') == b'base\n'
    hg = b'# User A <a@example.org>\n# Date 1234567890 25200\nTopic\ncontinued\n\n' + patch.replace(b'-base', b'-wrong')
    results = []
    for writer, reader in ((repo.git, client), (client, repo.git)):
        assert repo.call(writer, ['am', '--patch-format=hg'], hg)[0] == 128
        image = {p.name: p.read_bytes() for p in journal.iterdir()}
        repo.write('p', b'resolved\n')
        repo.setup('add', 'p')
        assert repo.call(reader, ['am', '--continue'])[0] == 0 and not journal.exists()
        results.append((image, repo.setup('cat-file', 'commit', 'HEAD')))
        repo.setup('reset', '--hard', head.strip().decode())
    assert results[0] == results[1]


def empty_dirty(repo, client):
    series(repo)
    repo.write('staged', b'keep\n')
    repo.setup('add', 'staged')
    assert repo.call(repo.git, ['am'])[0] == 128
    journal = repo.root / '.git/rebase-apply'
    assert (journal / 'last').read_bytes() == b'0\n'
    for name, value in [('dirtyindex', b'f\n'), ('next', b'2\n'), ('0001', b'foreign'), ('next.lock', b'peer')]:
        path = journal / name
        prior = path.read_bytes() if path.exists() else None
        path.write_bytes(value)
        for action in ('--abort', '--quit'):
            before = repo.state(raw=True)
            code, out, err = repo.call(client, ['am', action])
            assert code == 128 and not out and err and repo.state(raw=True) == before, (name, action, err)
        if prior is None:
            path.unlink()
        else:
            path.write_bytes(prior)
    assert repo.call(client, ['am', '--quit']) == (0, b'', b'')
    assert not journal.exists() and repo.setup('show', ':staged') == b'keep\n'


def split_journal(repo, client):
    journal = repo.root / '.git/rebase-apply'
    journal.mkdir()
    args = ['mailsplit', '-d4', '-o.git/rebase-apply', '-b', '--']
    for marker in (journal / 'foreign', journal / 'next', journal.with_suffix('.lock')):
        marker.write_bytes(b'peer\n')
        before = repo.state(raw=True)
        code, out, err = repo.call(client, args, LETTER)
        assert code == 128 and not out and err and repo.state(raw=True) == before, (marker, err)
        marker.unlink()
    read, write = os.pipe()
    with os.fdopen(read, 'rb') as reader, subprocess.Popen(
        [client, *args], cwd=repo.root, env=repo.env, stdin=reader, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    ) as child, os.fdopen(write, 'wb') as writer:
        writer.write(LETTER)
        writer.flush()
        consumed(reader, child)
        (journal / 'applying').touch()
        writer.close()
        out, err = child.communicate(timeout=10)
    assert child.returncode == 128 and not out and err and list(journal.iterdir()) == [journal / 'applying']
    (journal / 'applying').unlink()
    assert repo.call(client, args, LETTER * 2) == (0, b'2\n', b'')
    assert (journal / '0001').read_bytes() == (journal / '0002').read_bytes() == LETTER


def maildir_inputs(repo, client):
    mail, _ = series(repo)
    repo.write('other/one', mail)
    repo.write('out/keep', b'keep')
    for action in ('subdir', 'leaf', 'fifo', 'empty', 'later'):
        box = repo.root / action
        box.mkdir()
        if action == 'subdir':
            (box / 'new').symlink_to('../other')
        else:
            (box / 'new').mkdir()
            member = box / 'new/one'
            if action == 'leaf':
                member.symlink_to('../../other/one')
            elif action == 'fifo':
                os.mkfifo(member)
            else:
                member.touch()
                if action == 'later':
                    repo.write('later/cur/one', mail)
        for args in (['am', action], ['mailsplit', '-oout', action]):
            result = subprocess.run([client, *args], cwd=repo.root, env=repo.env, capture_output=True, timeout=10)
            assert result.returncode in (1, 128) and not result.stdout and result.stderr, (action, result)
            if action == 'later' and args[0] == 'mailsplit':
                assert (repo.root / 'out/0001').read_bytes() == mail
                (repo.root / 'out/0001').unlink()
            assert list((repo.root / 'out').iterdir()) == [repo.root / 'out/keep']
            assert not (repo.root / '.git/rebase-apply').exists()
            assert (repo.root / 'p').read_bytes() == b'base\n'


def interactive(repo, client, action):
    mail, head = series(repo)
    repo.write('mail', mail)
    git = repo.root / '.git'
    journal = git / 'rebase-apply'
    staging = action.startswith('stage')
    with subprocess.Popen([client, 'am', '-i', 'mail'], cwd=repo.root, env=repo.env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            prompt = b''
            deadline = time.monotonic() + 10
            while not prompt.endswith(b'[a]ccept all: '):
                assert select.select([child.stdout], [], [], max(0, deadline - time.monotonic()))[0]
                part = os.read(child.stdout.fileno(), 4096)
                assert part, prompt
                prompt += part
            if staging:
                repo.write('peer', b'unrelated\n')
                repo.setup('add', 'peer')
                if action.startswith('stage-patch'):
                    (journal / 'patch').write_bytes(b'peer')
            elif action == 'refresh':
                os.utime(repo.root / 'p', (1700000000,) * 2)
                old = (git / 'index').read_bytes()
                repo.setup('update-index', '--refresh')
                assert old != (git / 'index').read_bytes()
            elif action == 'detach':
                repo.setup('update-ref', '--no-deref', 'HEAD', head.strip().decode())
            elif action == 'replace':
                journal.rename(git / 'saved')
                shutil.copytree(git / 'saved', journal)
                (journal / 'foreign').write_bytes(b'peer')
            elif action == 'quit':
                repo.setup('am', '--quit')
            else:
                (journal / action).write_bytes(b'2\n' if action == 'next' else b'peer')
            index = (git / 'index').read_bytes()
            before = {p.name: p.read_bytes() for p in journal.glob('*')}
            _, err = child.communicate(b'n\n' if action == 'next' else b'y\n', timeout=10)
            if action == 'refresh':
                assert child.returncode == 0 and repo.setup('show', 'HEAD:p') == b'incoming\n', err
                assert not journal.exists()
                return
            assert child.returncode == 128, (action, err)
        finally:
            if child.poll() is None:
                child.kill()
    assert repo.setup('rev-parse', 'HEAD') == head
    assert (git / 'index').read_bytes() == index
    assert (repo.root / 'p').read_bytes() == b'base\n'
    assert not (git / 'rebase-apply.lock').exists()
    if staging:
        before['dirtyindex'] = b't\n'
    assert {p.name: p.read_bytes() for p in journal.glob('*')} == before
    if staging:
        abort = client if action.endswith('-native') else repo.git
        assert repo.call(abort, ['am', '--abort'])[0] == 0
        assert repo.setup('show', ':peer') == b'unrelated\n'
        assert not journal.exists()
    if action == 'quit':
        assert not journal.exists()


def output_peer(repo, client, action, trailing):
    repo.write('input', b'right\n')
    folder = repo.root / 'out'
    folder.mkdir()
    dest = folder / 'report'
    if action not in ('create', 'link', 'parent'):
        dest.write_bytes(b'base\n')
    args = ['-', 'input', '--output=out/report'] if trailing else ['--output', 'out/report', '-', 'input']
    read, write = os.pipe()
    with os.fdopen(read, 'rb') as reader, os.fdopen(write, 'wb') as writer, subprocess.Popen(
        [client, 'diff', '--no-index', *args], cwd=repo.root, env=repo.env, stdin=reader,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE
    ) as child:
        try:
            writer.write(b'left\n')
            writer.flush()
            consumed(reader, child)
            if action == 'parent':
                folder.rename(repo.root / 'previous')
                folder.mkdir()
            elif action == 'link':
                dest.symlink_to('../input')
            elif action == 'replace':
                repo.write('peer', b'peer\n').replace(dest)
            else:
                dest.write_bytes(b'peer\n')
            writer.close()
            out, err = child.communicate(timeout=10)
            assert child.returncode == 128 and not out and err and b'not supported' not in err, (action, out, err)
        finally:
            if child.poll() is None:
                child.kill()
    if action == 'parent':
        assert not list(folder.iterdir()) and not list((repo.root / 'previous').iterdir())
    else:
        assert list(folder.iterdir()) == [dest]
        if action == 'link':
            assert dest.is_symlink() and os.readlink(dest) == '../input'
        else:
            assert dest.read_bytes() == b'peer\n'
    assert (repo.root / 'input').read_bytes() == b'right\n'


def external_child(repo, client):
    from scenarios.nested import external_gitdir
    list(external_gitdir(repo))
    index = repo.base / 'external/.git/index'

    def image():
        st = index.stat()
        assert not index.with_name('index.lock').exists()
        return st.st_dev, st.st_ino, st.st_mtime_ns, index.read_bytes()

    before = image()
    expected = repo.call(repo.git, ['--no-optional-locks', 'diff', '-p'])
    assert expected[0] == 0 and b'-dirty' in expected[1]
    assert repo.call(client, ['diff', '-p']) == expected and image() == before

    def refused():
        code, out, err = repo.call(client, ['diff', '-p'])
        assert code == 128 and not out and err and image() == before, (code, out, err)

    # Refuse helper-capable scans before a filter can cause a side effect.
    repo.write('sub/.gitattributes', b'f filter=probe\n')
    repo.setup('-C', 'sub', 'config', 'filter.probe.clean', 'echo started > ran; cat')
    refused()
    assert not (repo.root / 'sub/ran').exists()
    repo.setup('-C', 'sub', 'config', '--unset', 'filter.probe.clean')
    repo.setup('-C', 'sub', 'config', 'core.fsmonitor', './monitor')
    repo.write('sub/monitor', b'#!/bin/sh\necho started > ran\n').chmod(0o755)
    refused()
    assert not (repo.root / 'sub/ran').exists()
    repo.setup('-C', 'sub', 'config', '--unset', 'core.fsmonitor')
    link = repo.root / 'sub/.git'
    link.rename(link.with_name('saved'))
    link.symlink_to('saved')
    refused()
    link.unlink()
    link.with_name('saved').rename(link)
    # Restoring the bytes with a different stat would require a real refresh.
    os.utime(repo.write('sub/f', b'one\n'), (1577880100,) * 2)
    assert repo.call(client, ['--no-optional-locks', 'diff', '-p']) == (0, b'', b'')
    refused()


def output_guard(repo, client):
    a = repo.write('left/a', b'one\n')
    repo.write('right/a', b'two\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    a.write_bytes(b'changed\n')
    report = repo.write('report', b'prior\n')
    (repo.root / 'alias').symlink_to('report')
    os.link(report, repo.root / 'shared')
    (repo.root / 'dir').symlink_to('left')
    for name in ('alias', 'shared', 'left/a', 'right/a', 'left/new', 'dir/new', '.git/index', '.git/config'):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['diff', '--no-index', '--output=' + name, 'left', 'right'])
        assert code == 128 and not out and err and repo.state(raw=True) == before, (name, code, err)
    for args in (['--output=left/a', '--no-index', 'left/a', 'right/a'], ['--output=alias'], ['--output=shared'], ['--output=.git/index']):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['diff', *args])
        assert code == 128 and not out and err and repo.state(raw=True) == before, (args, code, err)
    # As in Git, the last of two outputs gets the diff and the first stays empty.
    assert repo.call(client, ['diff', '--output=one', '--output=two']) == (0, b'', b'')
    one, two = repo.root/'one', repo.root/'two'
    assert one.read_bytes() == b'' and two.read_bytes() == repo.setup('diff')
    one.unlink(), two.unlink()
    for action in ('echo peer >result', 'echo peer >swap && mv swap result', 'rm result'):
        result = repo.write('result', b'base\n')
        repo.setup('config', 'diff.external', action + '; echo rendered; :')
        code, out, err = repo.call(client, ['diff', '--output=result'])
        assert code == 128 and not out and err and b'not supported' not in err, (action, code, err)
        assert not result.exists() if action == 'rm result' else result.read_bytes() == b'peer\n'
    assert not list(repo.root.glob('tmp_fori_*'))
    repo.setup('fsck', '--full', '--strict')


LETTER = b'From abc Mon Sep 17 00:00:00 2001\nSubject: new\n\nbody\n---\n+new\n'


def trailer_batch(repo, client):
    names = [f'm{i}' for i in range(80)]
    for name in names:
        repo.write(name, b'Title\n')
    (repo.root / names[0]).chmod(0o755)
    args = [client, 'interpret-trailers', '--trailer=Key=value', '--in-place', *names]
    result = subprocess.run(args, cwd=repo.root, env=repo.env, capture_output=True,
                            preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (48, 48)))
    assert (result.returncode, result.stdout, result.stderr) == (0, b'', b''), result
    assert all((repo.root / name).read_bytes() == b'Title\n\nKey: value\n' for name in names)
    assert (repo.root / names[0]).stat().st_mode & 0o777 == 0o755
    assert not list(repo.root.glob('tmp_fori_*'))


def trailer_peers(repo, client):
    args = ['interpret-trailers', '--in-place', '--trailer=k=ok']
    for i, action in enumerate(('echo peer >b', 'rm b && echo peer >b', 'rm b', 'ln b shared',
                                'rm b && ln -s other b', 'echo peer >a')):
        folder = f'case{i}'
        for name in ('a', 'b', 'other'):
            repo.write(f'{folder}/{name}', b'original\n')
        root = repo.root / folder
        # The last driver changes the first input; the others change the next one.
        when = 'test -f ran' if i == 5 else 'test ! -f ran'
        cmd = f'cd {folder}; if {when}; then {action}; fi; touch ran; echo'
        code, out, err = repo.call(client, ['-c', 'trailer.k.cmd=' + cmd, *args, f'{folder}/a', f'{folder}/b'])
        assert code == 128 and not out and err and (root / 'ran').exists(), (action, code, err)
        assert (root / 'a').read_bytes() == (b'peer\n' if i == 5 else b'original\n')
        assert (root / 'other').read_bytes() == b'original\n'
        if i == 2:
            assert not os.path.lexists(root / 'b')
        else:
            assert (root / 'b').read_bytes() == (b'peer\n' if i < 2 else b'original\n')
        if i == 3:
            assert (root / 'b').samefile(root / 'shared')
        if i == 4:
            assert (root / 'b').is_symlink()
        assert not list(root.glob('tmp_fori_*'))

    repo.write('first', b'original\n')
    repo.write('dir/msg', b'original\n')
    (repo.root / 'alias').symlink_to('dir')
    repo.write('next/msg', b'peer\n')
    cmd = 'rm alias && ln -s next alias; echo'
    code, out, err = repo.call(client, ['-c', 'trailer.k.cmd=' + cmd, *args, 'first', 'alias/msg'])
    assert code == 128 and not out and err and os.readlink(repo.root / 'alias') == 'next'
    assert (repo.root / 'first').read_bytes() == (repo.root / 'dir/msg').read_bytes() == b'original\n'
    assert (repo.root / 'next/msg').read_bytes() == b'peer\n'

    repo.write('readonly', b'old\n')
    (repo.root / 'readonly').chmod(0o444)
    (repo.root / 'link').symlink_to('first')
    for name in ('missing', 'readonly', 'link', 'case3/shared', '.git/HEAD', '.git/config'):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['-c', 'trailer.k.cmd=touch invoked; echo', *args, 'first', name])
        assert code == 128 and not out and err and repo.state(raw=True) == before, (name, code, err)
        assert not (repo.root / 'invoked').exists()

    repo.write('last', b'Title\n\nk: text; unsafe\n')
    before = repo.state(raw=True)
    code, out, err = repo.call(client, ['-c', 'trailer.k.command=echo $ARG', 'interpret-trailers',
                                       '--in-place', 'first', 'last'])
    assert code == 128 and not out and b'unsafe legacy' in err and repo.state(raw=True) == before

    for name in ('first', '.git/COMMIT_EDITMSG'):
        repo.write(name, b'original\n')
        result = subprocess.run([client, *args, name], cwd=repo.root, env=dict(repo.env, GIT_INDEX_FILE=name),
                                capture_output=True)
        assert result.returncode == 128 and not result.stdout and result.stderr, result
        assert (repo.root / name).read_bytes() == b'original\n'


def mailinfo_peers(repo, client):
    for leaf in ('message', 'patch'):
        for action in ('edit', 'replace', 'remove', 'create', 'link', 'symlink', 'parent'):
            folder = repo.root / f'{leaf}-{action}'
            folder.mkdir()
            path = folder / leaf
            for name in ('message', 'patch'):
                if name != leaf or action != 'create':
                    (folder / name).write_bytes(b'old bytes')
            read, write = os.pipe()
            with os.fdopen(read, 'rb') as reader, subprocess.Popen(
                [client, 'mailinfo', folder / 'message', folder / 'patch'], cwd=repo.root, env=repo.env,
                stdin=reader, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ) as child, os.fdopen(write, 'wb') as writer:
                writer.write(LETTER)
                writer.flush()
                consumed(reader, child)
                if action == 'parent':
                    folder.rename(repo.root / (folder.name + '-old'))
                    folder.mkdir()
                if action in ('remove', 'replace', 'symlink'):
                    path.unlink()
                if action == 'link':
                    os.link(path, folder / 'alias')
                elif action == 'symlink':
                    (folder / 'peer').write_bytes(b'peer bytes')
                    path.symlink_to('peer')
                elif action != 'remove':
                    path.write_bytes(b'peer edit')
                before = repo.state(raw=True)
                writer.close()
                out, err = child.communicate(timeout=10)
                assert child.returncode == 128 and not out and err and b'not supported' not in err, (leaf, action, err)
                assert files_state(repo, before) == files_state(repo, repo.state(raw=True)), (leaf, action)
    repo.write('old', b'keep')
    (repo.root / 'alias').symlink_to('old')
    for first, second in [('old', './old'), ('old', 'alias'), ('old', 'missing/patch'),
                          ('old', '.git/HEAD'), ('.git/index', 'old'), ('new', './new')]:
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['mailinfo', first, second], LETTER)
        assert code == 128 and not out and err and before == repo.state(raw=True), (first, second, err)


def split_peers(repo, client):
    for action in ('create', 'parent', 'edit-draft', 'replace-draft', 'link-draft', 'kill', 'finish'):
        folder = repo.root / action
        folder.mkdir()
        path = folder / '0002'
        read, write = os.pipe()
        with os.fdopen(read, 'rb') as reader, subprocess.Popen(
            [client, 'mailsplit', '-o' + action], cwd=repo.root, env=repo.env,
            stdin=reader, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as child, os.fdopen(write, 'wb') as writer:
            # The next read proves the second envelope was processed, not just buffered.
            writer.write(LETTER * 2 + b'x' * 16384 + b'\n')
            writer.flush()
            consumed(reader, child)
            writer.write(b'end\n')
            writer.flush()
            consumed(reader, child)
            assert (folder / '0001').read_bytes() == LETTER and not path.exists(), action
            if action == 'kill':
                child.kill()
            elif action == 'parent':
                folder.rename(repo.root / 'moved')
                folder.mkdir()
                path.write_bytes(b'peer')
            elif action == 'create':
                path.write_bytes(b'peer')
            elif action.endswith('-draft'):
                draft, = folder.glob('tmp_fori_*')
                if action == 'replace-draft':
                    draft.unlink()
                if action == 'link-draft':
                    os.link(draft, folder / 'alias')
                else:
                    draft.write_bytes(b'peer')
                prior = draft.read_bytes()
            writer.close()
            out, err = child.communicate(timeout=10)
            if action == 'finish':
                assert (child.returncode, out, err) == (0, b'2\n', b'')
                assert path.read_bytes() == LETTER + b'x' * 16384 + b'\nend\n'
            elif action == 'kill':
                assert child.returncode < 0 and not out and not path.exists()
            else:
                assert child.returncode == 128 and not out and err, (action, out, err)
                if action.endswith('-draft'):
                    assert not path.exists() and draft.read_bytes() == prior, action
                else:
                    assert path.read_bytes() == b'peer', action
        if action in ('create', 'finish'):
            assert not list(folder.glob('tmp_fori_*'))


def empty_markers(repo, client):
    from scenarios.patches import option_changes
    option_changes(repo)
    repo.write('a', b'first\0text\nsame\nlast\n')
    plain = repo.setup('diff', '--text', '--', 'a')
    header, sep, body = plain.partition(b'@@ -1,3 +1,3 @@\n')
    assert sep and body == b'-one\n+first\0text\n same\n-three\n+last\n'
    before = repo.state(raw=True)
    for flags, expected in [
        (['--output-indicator-new=', '--output-indicator-old', '<'], b'<one\nfirst\0text\n same\n<three\nlast\n'),
        (['--output-indicator-context=', '--output-indicator-old='], b'one\n+first\0text\nsame\nthree\n+last\n'),
    ]:
        result = repo.call(client, ['diff', '--text', *flags, '--', 'a'])
        assert result == (0, header + sep + expected, b''), (flags, result)
        assert repo.state(raw=True) == before


def pair_inputs(repo, client):
    from scenarios.patches import pair_batches
    raw, single = pair_batches(repo)
    repo.setup('config', 'diff.probe.command', 'touch started')
    repo.setup('config', 'diff.probe.textconv', 'touch started')
    repo.write('.gitattributes', b'* diff=probe\n')
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    for flags, data in [(['--output=saved'], raw), (['--output', 'created'], raw), (['--ext-diff'], raw),
                        (['--textconv'], raw), (['-I['], raw), (['--stat'], raw[:-1]),
                        (['--word-diff'], raw + b'invalid\0'), (['-M'], raw), (['--relative=sub/'], raw),
                        (['-C', '--output=saved'], single), (['--rotate-to=f', '--textconv'], single),
                        (['-M', '--skip-to=f'], single + b'invalid\0')]:
        code, out, err = repo.call(client, ['diff-pairs', '-z', *flags], data)
        assert code and not out and err, (flags, code, out, err)
        assert repo.state(raw=True) == before
    for flags, data in [(['--line-prefix', '--output=saved'], raw), (['--src-prefix', '--ext-diff'], raw),
                        (['--word-diff'], raw), (['-M'], single), (['-C', '--skip-to=f'], single),
                        (['--rotate-to', '--output=saved'], single)]:
        args = ['diff-pairs', '-z', *flags]
        expected = repo.call(repo.git, args, data)
        assert expected[0] == 0 and expected[1] and repo.call(client, args, data) == expected
        assert repo.state(raw=True) == before
    assert (repo.root / 'saved').read_bytes() == b'peer\n'
    assert not (repo.root / 'created').exists() and not (repo.root / 'started').exists()


def plumbing_filters(repo, client):
    from scenarios.patches import detection_commit
    base = detection_commit(repo, {'a': b'old\n', 'b': b'longer\n'})
    repo.setup('reset', '--hard', base)
    repo.write('a', b'longer\n')
    repo.write('.gitattributes', b'a filter=probe\n')
    repo.setup('config', 'filter.probe.clean', 'echo cleaned >&2; cat')
    before = repo.state(raw=True)
    for command, revs in (('diff-files', []), ('diff-index', ['HEAD'])):
        for flags in (['--find-object=HEAD:b'], ['--find-object=HEAD:b', '-w'], ['--find-object=HEAD:b', '-R']):
            args = [command, '-p', *flags, *revs]
            for tool in (repo.git, client):
                assert repo.call(tool, args) == (0, b'', b'')
                assert repo.state(raw=True) == before
        for flags in (['--rotate-to=b'], ['--skip-to=b'], ['-M', '--find-object=HEAD:b'], ['--find-object=HEAD:a']):
            code, out, err = repo.call(client, [command, '-p', *flags, *revs])
            assert code == 128 and not out and b'clean filter before worktree selection' in err
            assert b'cleaned' not in err and repo.state(raw=True) == before
        # A stat-only hit needs no conversion. Prove the driver is active with a content search.
        for tool in (repo.git, client):
            assert repo.call(tool, [command, '--name-only', '--find-object=HEAD:a', *revs]) == (0, b'a\n', b'')
            assert repo.state(raw=True) == before
            assert repo.call(tool, [command, '--name-only', '-Glonger', *revs]) == (0, b'a\n', b'cleaned\n')
            assert repo.state(raw=True) == before


def stage_filters(repo, client):
    from scenarios.patches import stage_changes
    _, ours, _, _ = stage_changes(repo)
    repo.write('.gitattributes', b'f filter=probe\n')
    repo.setup('config', 'filter.probe.clean', 'echo cleaned >&2; cat')
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    for flags in (['-p', '--rotate-to=a'], ['-p', '--ours', '--find-object=' + ours],
                  ['--raw', '-C', '--skip-to=z'], ['--base', '-Gbase', '--rotate-to=f']):
        code, out, err = repo.call(client, ['diff-files', *flags])
        assert code == 128 and not out and b'clean filter before worktree selection' in err
        assert b'cleaned' not in err and repo.state(raw=True) == before
    for flags in (['--ours', '--cached'], ['--base', 'HEAD'], ['-n', 'bad']):
        code, out, err = repo.call(client, ['diff', '--output=saved', *flags])
        assert code in (128, 129) and not out and b'cleaned' not in err and repo.state(raw=True) == before
    for tool in (repo.git, client):
        args = ['diff-files', '--name-status', '--ours', '--find-object=' + ours, '--', 'f']
        assert repo.call(tool, args) == (0, b'M\tf\n', b'')
        assert repo.state(raw=True) == before
        code, out, err = repo.call(tool, ['diff-files', '--ours', '-p', '--', 'f'])
        assert code == 0 and b'+resolved' in out and b'cleaned' in err and repo.state(raw=True) == before
    assert (repo.root / 'saved').read_bytes() == b'peer\n'


def combined_options(repo, client):
    from scenarios.patches import searched_merge
    searched_merge(repo)
    repo.write('.gitattributes', b'a diff=probe\n')
    repo.setup('config', 'diff.probe.textconv', 'echo converted >&2; cat')
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    for flags in (['--output=saved', '--exit-code'], ['--output', 'new', '--rotate-to=a'],
                  ['-R', '--combined-all-paths'], ['--word-diff=plain', '-Inew']):
        code, out, err = repo.call(client, ['diff', '--cc', *flags, 'HEAD', 'HEAD^', 'HEAD^2'])
        assert code == 128 and not out and b'converted' not in err and repo.state(raw=True) == before
    for flags in (['--quiet', '-p'], ['--exit-code', '--raw'], ['--quiet', '--name-only'], ['--check', '--exit-code']):
        code, out, err = repo.call(client, ['diff', '--cc', *flags, 'HEAD^!'])
        assert code == 128 and not out and b'combined exit checks with textconv' in err
        assert b'converted' not in err and repo.state(raw=True) == before
    for flags in (['--cc', '-R'], ['-m', '-R'], ['--remerge-diff', '-R'], ['--remerge-diff', '--rotate-to=a']):
        code, out, err = repo.call(client, ['diff-tree', *flags, '--textconv', '-p', 'HEAD'])
        assert code == 128 and not out and b'diff-tree merge output options' in err
        assert b'converted' not in err and repo.state(raw=True) == before
    for flags in (['-m', '--format=%s', '--textconv'], ['--dd', '--output=saved'],
                  ['-m', '--format=%s', '--output', 'new'], ['--stdin', '--dd', '--textconv'],
                  ['--stdin', '--diff-merges=separate', '--output=saved']):
        code, out, err = repo.call(client, ['diff-tree', *flags, '-p', 'HEAD'], b'literal\n')
        assert code in (128, 129) and not out and b'converted' not in err and repo.state(raw=True) == before
    for flags in (['-m', '--textconv'], ['-m', '--format=%s', '--no-textconv'], ['--dd', '--format=%s']):
        args = ['diff-tree', *flags, '-p', 'HEAD', '--', 'a']
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and expected[1].count(b'diff --git') == (1 if '--dd' in flags else 2)
        assert expected[2].count(b'converted') == (4 if '--textconv' in flags else 0)
        assert repo.call(client, args, b'literal\n') == expected and repo.state(raw=True) == before
    external = ['-c', 'diff.external=echo helper-called >&2; true']
    for cmd, rev in (('diff', 'HEAD^!'), ('diff-tree', 'HEAD')):
        args = [cmd, '-R', '--cc', '-M', '-p', '--no-textconv', rev, '--', 'a']
        enabled = [cmd, '--ext-diff', *args[1:]]
        if cmd == 'diff-tree':
            # Plumbing ignores diff.external, but an active named driver still blocks reversal.
            expected = repo.call(repo.git, [*external, *enabled])
            assert expected == repo.call(repo.git, args) and not expected[2]
            assert repo.call(client, [*external, *enabled]) == expected and repo.state(raw=True) == before
        active = external if cmd == 'diff' else ['-c', 'diff.probe.command=echo helper-called >&2; true']
        code, out, err = repo.call(client, [*active, *enabled])
        assert code == 128 and not out and b'not supported' in err and b'helper-called' not in err
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and b'diff --cc a' in expected[1] and not expected[2]
        assert repo.call(client, args) == expected and repo.state(raw=True) == before
    for tool in (repo.git, client):
        ordinary = [*external, 'diff', '--ext-diff', '--no-textconv', '-p', 'HEAD^', 'HEAD', '--', 'a']
        assert repo.call(tool, ordinary) == (0, b'', b'helper-called\n') and repo.state(raw=True) == before
        for flags in (['--quiet', '--no-textconv'], ['--check', '-p']):
            assert repo.call(tool, ['diff', '--cc', *flags, 'HEAD^!']) == (0, b'', b'')
            assert repo.state(raw=True) == before
        code, out, err = repo.call(tool, ['diff', '--cc', '-p', 'HEAD^!', '--', 'a'])
        assert code == 0 and b'diff --cc a' in out and err.count(b'converted') == 3 and repo.state(raw=True) == before
    assert (repo.root / 'saved').read_bytes() == b'peer\n' and not (repo.root / 'new').exists()


def decorated_options(repo, client):
    from scenarios.patches import requests, width_merge
    from scenarios.revision import sign_tip
    merge, left, _ = width_merge(repo)
    repo.setup('reset', '--hard', left)
    signed = sign_tip(repo, b'PGP SIGNATURE')
    repo.setup('reset', '--hard', signed)
    repo.setup('config', 'log.showSignature', 'true')
    repo.write('saved', b'peer\n')
    calls = repo.root / 'calls'
    before = repo.state(raw=True)
    for flags in (['--format=%d', '--output=saved'], ['--format=%D', '--output', 'new'],
                  ['--format=%d%G?', '--output=saved'], ['--format=%d%G?', '--textconv'],
                  ['--format=%D', '--textconv'], ['--pretty=short', '--ext-diff']):
        code, out, err = repo.call(client, ['diff-tree', '--stdin', *flags, '-p'], requests(signed))
        assert code == 128 and not out and err and not calls.exists() and repo.state(raw=True) == before
    for args, data in ((['--format=%d', 'HEAD'], b''), (['--stdin', '--format=%D'], requests(signed)),
                       (['--format=%G?', '--diff-filter=D', 'HEAD'], b''),
                       (['--stdin', '--format=%G?', '--no-commit-id'], requests(signed)),
                       (['--stdin', '--format=%G?', '--diff-filter=D'], requests(signed, signed)),
                       (['--stdin', '--format=%%G?'], requests(signed)),
                       (['--stdin', '--format=%G?'], requests(signed + ' ' + left, signed))):
        command = ['diff-tree', '-s', *args]
        expected = repo.call(repo.git, command, data)
        assert expected[0] == 0 and not expected[2] and repo.call(client, command, data) == expected
        assert not calls.exists() and repo.state(raw=True) == before
    for tool in (repo.git, client):
        assert repo.call(tool, ['diff-tree', '-s', '--format=%G?%G?', 'HEAD']) == (0, b'GG\n', b'')
        assert calls.read_bytes() == b'check\n'
        calls.unlink()
    for args, data, count in ((['--format=%d%G?', '-p'], requests(signed), 1),
                              (['--format=%G?%GS%GK', '-s'], requests(signed, left, signed), 2),
                              (['--format=%G?', '--always', '--diff-filter=D'], requests(signed), 1)):
        command = ['diff-tree', '--stdin', *args]
        expected = repo.call(repo.git, command, data)
        assert expected[0] == 0 and not expected[2] and calls.read_bytes() == b'check\n' * count
        calls.unlink()
        assert repo.call(client, command, data) == expected and calls.read_bytes() == b'check\n' * count
        calls.unlink()
    # Replacing display parents must not replace the signed payload sent to the verifier.
    verifier = repo.root / 'verify'
    verifier.write_bytes(verifier.read_bytes().replace(b'cat >/dev/null', b'cat >payload'))
    original = repo.setup('cat-file', 'commit', left)
    for tool in (repo.git, client):
        result = repo.call(tool, ['diff-tree', '--stdin', '-s', '--format=%G? %P'], requests(signed + ' ' + merge))
        assert result == (0, b'G ' + merge.encode() + b'\n', b'') and calls.read_bytes() == b'check\n'
        payload = repo.root / 'payload'
        assert payload.read_bytes() == original
        payload.unlink()
        calls.unlink()
    assert (repo.root / 'saved').read_bytes() == b'peer\n' and not (repo.root / 'new').exists()


def remerge_options(repo, client):
    from scenarios.patches import requests, resolve_merge
    resolve_merge(repo)
    repo.write('.gitattributes', b'a diff=probe\n')
    repo.setup('config', 'diff.probe.textconv', 'echo converted >&2; cat')
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    for flags in (['--diff-merges=r', '--textconv', '--format=%s'], ['--diff-merges=remerge', '--output=saved'],
                  ['--remerge-diff', '--output=new'], ['--diff-merges', 'r', '--stdin'],
                  ['--remerge-diff', '--stdin', '--textconv'], ['--diff-merges=r', '-C', '-C', '--textconv'],
                  ['--remerge-diff', '-B', '--textconv']):
        code, out, err = repo.call(client, ['diff-tree', *flags, '-p', 'HEAD', '--', 'a'], b'literal\n')
        assert code in (128, 129) and not out and b'converted' not in err and repo.state(raw=True) == before
    merge, left, right = (repo.setup('rev-parse', name).strip().decode() for name in ('HEAD', 'HEAD^', 'HEAD^2'))
    data = requests('literal', merge, ' '.join((merge, right, left)), merge)
    for flags in (['--textconv'], ['--ext-diff'], ['--output=saved'], ['--output', 'new'],
                  ['-C', '-C', '--textconv'], ['-B', '--ext-diff'], ['-B', '-M', '--output=saved']):
        args = ['diff-tree', '--stdin', '--diff-merges=r', '-p', *flags]
        code, out, err = repo.call(client, args, data)
        assert code == 128 and not out and b'converted' not in err and repo.state(raw=True) == before
    for flags in (['--no-textconv'], ['--diff-filter=U'], ['-R', '--format=%s'], ['-C', '-C'], ['-B']):
        args = ['diff-tree', '--stdin', '--remerge-diff', '-p', *flags, '--', 'a']
        expected = repo.call(repo.git, args, data)
        assert expected[0] == 0 and expected[1].count(b'remerge CONFLICT') == 3 and not expected[2]
        before = repo.state(raw=True)
        assert repo.call(client, args, data) == expected and repo.state(raw=True) == before
    for flags in (['--diff-merges=r', '--no-textconv', '--format=%s'], ['--remerge-diff', '--textconv'],
                  ['--remerge-diff', '--no-textconv', '-R'], ['--diff-merges=r', '-C', '-C'], ['--remerge-diff', '-B']):
        args = ['diff-tree', *flags, '-p', 'HEAD', '--', 'a']
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and b'remerge CONFLICT' in expected[1]
        assert expected[2].count(b'converted') == (2 if '--textconv' in flags else 0)
        before = repo.state(raw=True)
        assert repo.call(client, args, b'literal\n') == expected and repo.state(raw=True) == before
    assert (repo.root / 'saved').read_bytes() == b'peer\n' and not (repo.root / 'new').exists()


def private_remerge(repo, client):
    from scenarios.patches import requests, transformed_merge
    merge, left, right = transformed_merge(repo)
    data = requests(merge, left, ' '.join((merge, right, left)), merge)
    for flags, marker in ((['-C', '-C', '-r', '--name-status'], b'C100\tdir/src\tdir/sub/add'),
                          (['-B', '-M', '-p'], b'dissimilarity index 100%'),
                          (['-R', '-B', '-M', '-p'], b'remerge CONFLICT'),
                          (['-t', '--name-status'], b'M\tdir\n')):
        args = ['diff-tree', '--stdin', '--remerge-diff', *flags]
        expected = repo.call(repo.git, args, data)
        assert expected[0] == 0 and expected[1].count(marker) >= 3 and not expected[2]
        # Include loose objects and temporary directories, not just refs and the index.
        before = repo.state(raw=True)
        assert repo.call(client, args, data) == expected and repo.state(raw=True) == before


def stream_literals(repo, client):
    from scenarios.patches import detection_commit, requests, stream_edits
    base, _, _, _, _, _ = stream_edits(repo)
    binary = detection_commit(repo, {'a.c': b'new\0data\n'}, base)
    # The compressed literal need not be identical. Check its framing and both exact trees.
    for flags in ([], ['--full-index'], ['--color=always'], ['--color-words']):
        args = ['diff-tree', '--stdin', '--no-commit-id', '--binary', '--line-prefix=|', *flags]
        before = repo.state(raw=True)
        code, out, err = repo.call(client, args, requests(binary))
        assert (code, err) == (0, b'') and before == repo.state(raw=True)
        lines = out.splitlines(keepends=True)
        assert all(line.startswith(b'|') for line in lines)
        patch = b''.join(line[1:] for line in lines)
        meta, literals = patch.split(b'GIT binary patch\n')
        assert b'\x1b' not in literals
        patch = meta.replace(b'\x1b[1m', b'').replace(b'\x1b[m', b'') + b'GIT binary patch\n' + literals
        for direction, expected in ((['-R'], base), ([], binary)):
            repo.setup('apply', '--cached', *direction, data=patch)
            assert repo.setup('write-tree') == repo.setup('rev-parse', expected + '^{tree}')


def replacement_patches(repo, client):
    from scenarios.patches import replacement_series
    _, mid, tip, other, _ = replacement_series(repo, chain=True)
    target = repo.setup('rev-parse', tip + '^{tree}')
    for control, parent in (([], other), (['--no-replace-objects'], mid)):
        args = [*control, 'format-patch', '--stdout', '-1', tip]
        before = repo.state(raw=True)
        code, mail, err = repo.call(client, args)
        assert (code, mail, err) == repo.call(repo.git, args) and repo.state(raw=True) == before
        assert not code and not err and mail.startswith(b'From ' + tip.encode() + b' ')
        repo.setup('--no-replace-objects', 'read-tree', parent)
        repo.setup('apply', '--cached', data=mail)
        assert repo.setup('write-tree') == target
        repo.setup('apply', '--cached', '-R', data=mail)
        assert repo.setup('write-tree') == repo.setup('--no-replace-objects', 'rev-parse', parent + '^{tree}')
        for command in (['diff', '-p', mid, tip], ['diff-tree', '-p', tip]):
            args = [*control, *command]
            code, patch, err = repo.call(client, args)
            assert (code, patch, err) == repo.call(repo.git, args) and not code and not err
            repo.setup('apply', '--cached', data=patch)
            assert repo.setup('write-tree') == target
            repo.setup('apply', '--cached', '-R', data=patch)
            assert repo.setup('write-tree') == repo.setup('--no-replace-objects', 'rev-parse', parent + '^{tree}')
    repo.setup('read-tree', tip)
    repo.write('saved', b'peer\n')
    # A cycle hidden behind a selected parent must fail before any mail is published.
    ref = 'refs/replace/' + other
    repo.setup('update-ref', ref, mid)
    before = repo.state(raw=True)
    for flags in (['--output=saved'], ['-o', 'series'], ['--stdout', '--no-walk']):
        code, out, err = repo.call(client, ['format-patch', *flags, '-1', tip])
        assert code == 128 and not out and b'replace depth too high' in err and repo.state(raw=True) == before
    code, out, err = repo.call(client, ['diff-tree', '-p', '--output=saved', tip])
    assert code == 128 and not out and b'diff --output' in err and repo.state(raw=True) == before
    for args in (['diff', '-p', '--output=saved', mid, tip], ['diff-tree', '-p', tip],
                 ['diff', '--quiet', mid, tip], ['diff-index', '--cached', mid], ['diff-tree', '--stdin', '-p']):
        code, out, err = repo.call(client, args, (tip + '\n').encode())
        assert code == 128 and not out and b'replace depth too high' in err and repo.state(raw=True) == before
    assert (repo.cwd / 'saved').read_bytes() == b'peer\n' and not (repo.cwd / 'series').exists()
    repo.setup('update-ref', '-d', ref, mid)


def shallow_patches(repo, client):
    from scenarios.patches import detection_commit, requests
    root = detection_commit(repo, {'file': b'contents\n', 'sub/other': b'more\n'})
    raw = repo.setup('cat-file', 'commit', root)
    # Model a depth-one clone: the parent named in the commit is not in the object store.
    parent = '1' * len(root)
    data = raw.replace(b'\n', f'\nparent {parent}\n'.encode(), 1)
    tip = repo.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=data).strip().decode()
    repo.write('.git/shallow', requests(tip))
    repo.setup('reset', '--hard', tip)
    assert repo.call(repo.git, ['cat-file', '-e', parent])[0] != 0
    tree = repo.setup('rev-parse', 'HEAD^{tree}')
    for args, data in ((['diff-tree', 'HEAD'], b''), (['diff-tree', '--root', '-r', '-p', 'HEAD'], b''),
                       (['diff-tree', '--stdin', '--root', '-r', '-p', '--format=%P'], requests(tip)),
                       (['format-patch', '--stdout', '-1', 'HEAD'], b'')):
        before = repo.state(raw=True)
        expected = repo.call(repo.git, args, data)
        assert expected[0] == 0 and not expected[2]
        actual = repo.call(client, args, data)
        assert actual == expected and before == repo.state(raw=True)
        if args == ['diff-tree', 'HEAD']:
            assert not actual[1]
            continue
        assert actual[1].count(b'new file mode') == 2
        repo.setup('read-tree', '--empty')
        repo.setup('apply', '--cached', data=actual[1])
        assert repo.setup('write-tree') == tree
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    code, out, err = repo.call(client, ['format-patch', '--output=saved', '--graph', '-1', 'HEAD'])
    assert code == 128 and not out and b'not supported' in err and repo.state(raw=True) == before


def external_selection(repo, client):
    from scenarios.patches import external_history
    external_history(repo, trusted=True)
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    tail = ['HEAD^', 'HEAD', '--', 'a.*', 'b.*']
    for cmd in (['diff-tree', '--ext-diff', '-p'], ['diff', '--no-ext-diff', '-p']):
        args = [*cmd, '--no-textconv', *tail]
        expected = repo.call(repo.git, args)
        assert expected[0] == 0 and expected[1].count(b'diff --git') == 2 and not expected[2]
        assert repo.call(client, args) == expected and repo.state(raw=True) == before
    repo.env['GIT_EXTERNAL_DIFF'] = './inspect'
    for trust in ('false', 'true'):
        repo.env['GIT_EXTERNAL_DIFF_TRUST_EXIT_CODE'] = trust
        for cmd in (['diff-tree', '--ext-diff'], ['diff']):
            for flags, calls in ((['--quiet', '-w'], 0), (['--raw', '-p', '-w'], 2), (['--name-status', '-w'], 0)):
                args = [*cmd, *flags, *tail]
                expected = repo.call(repo.git, args)
                assert expected[2].count(b'/2:') == calls + (2 if trust == 'true' else 0)
                assert repo.call(client, args) == expected and repo.state(raw=True) == before
    repo.env['GIT_EXTERNAL_DIFF'] = 'echo "$1" >&2; echo output; exit 2; :'
    for flags in (['-p'], ['--raw', '-p', '-w'], ['--name-status', '-w']):
        args = ['diff', '-M', '--output=saved', *flags, 'HEAD^', 'HEAD', '--', 'g.*']
        assert repo.call(client, args) == (128, b'', b'g.one\nfatal: external diff died, stopping at g.one\n')
        assert repo.state(raw=True) == before and (repo.cwd / 'saved').read_bytes() == b'peer\n'


def conversion_selection(repo, client):
    from scenarios.patches import converted_history
    converted_history(repo)
    # Distinguish search order from display order, including a skipped destination.
    for flags, paths, calls in (
            (['-Ghit', '--skip-to=b.two', '-p'], ['a.*', 'b.*'], 'one one two two two two'),
            (['-Shit', '--pickaxe-all', '--name-only'], ['a.*', 'b.*'], 'one one'),
            (['-Ghit', '--check'], ['a.*', 'b.*'], 'one one two two'),
            (['-Ghit', '--diff-filter=D', '-p'], ['a.*'], 'one one'),
            (['-Gtwo', '-p'], ['c.*'], 'one two one two'),
            (['-Gone', '-p'], ['e.*'], ''),
            (['-Sone', '-p'], ['e.*'], 'one'),
            (['--quiet'], ['g.*'], 'one'),
            (['--numstat'], ['c.*'], ''),
            (['--no-textconv', '-Ghit', '-p'], ['a.*'], '')):
        args = ['diff', '-M', *flags, 'HEAD^', 'HEAD', '--', *paths]
        expected = repo.call(repo.git, args)
        assert expected[0] in (0, 1, 2) and expected[2].split() == calls.encode().split()
        before = repo.state(raw=True)
        assert repo.call(client, args) == expected and repo.state(raw=True) == before
    repo.write('saved', b'peer\n')
    before = repo.state(raw=True)
    for config, diagnostic in (('diff.external=echo external >&2; true', b'fatal: not supported by fori yet: external diff with pickaxe\n'),
                               ('diff.two.textconv=false', b'one\nfatal: unable to read files to diff: g.two\n')):
        args = ['-c', config, 'diff', '-M', '-Ghit', '-p', '--output=saved', 'HEAD^', 'HEAD', '--', 'g.*']
        assert repo.call(client, args) == (128, b'', diagnostic)
        assert repo.state(raw=True) == before


def conversion_passes(repo, client):
    from scenarios.patches import converted_history
    converted_history(repo)
    args = ['diff', '--raw', '-p', '--exit-code']
    tail = ['HEAD^', 'HEAD', '--', 'a.*']
    count = 'echo call >>calls; n=$(wc -l <calls); '
    # Show a change in only the record pass or only the patch pass.
    for first, second in (('cat', 'echo same; :'), ('echo same; :', 'cat')):
        program = count + f'if test "$n" -le 2; then {first} "$1"; else {second} "$1"; fi; :'
        repo.setup('config', 'diff.one.textconv', program)
        for flags in ([], ['--stat'], ['-Ihit']):
            command = [*args, *flags, *tail]
            repo.write('calls', b'')
            expected = repo.call(repo.git, command)
            assert (repo.cwd / 'calls').read_bytes() == b'call\n' * 4
            if not flags:
                assert expected[0] == 1 and expected[1].startswith(b':') == (first == 'cat')
                assert (b'diff --git ' in expected[1]) == (second == 'cat')
            repo.write('calls', b'')
            assert repo.call(client, command) == expected
            assert (repo.cwd / 'calls').read_bytes() == b'call\n' * 4
    repo.write('saved', b'peer\n')
    # Keep the failure counter outside the raw snapshot, including directory timestamps.
    with tempfile.TemporaryDirectory() as directory:
        calls = Path(directory) / 'calls'
        repo.env['CONVERSION_CALLS'] = str(calls)
        count = 'echo call >>"$CONVERSION_CALLS"; n=$(wc -l <"$CONVERSION_CALLS"); '
        for fail in range(1, 5):
            calls.write_bytes(b'')
            repo.setup('config', 'diff.one.textconv', count + f'test "$n" -ne {fail} || exit 1; cat')
            before = repo.state(raw=True)
            assert repo.call(client, [*args, '--output=saved', *tail]) == (
                128, b'', b'fatal: unable to read files to diff: a.one\n')
            assert calls.read_bytes() == b'call\n' * fail
            assert repo.state(raw=True) == before and (repo.cwd / 'saved').read_bytes() == b'peer\n'


def check_attributes(repo, client):
    from scenarios.patches import check_history
    parent, tip = check_history(repo)
    repo.write('.gitattributes', b'dir/h diff=probe conflict-marker-size=3\n')
    repo.setup('config', 'diff.probe.textconv', 'echo converted >&2; cat')
    repo.setup('config', 'diff.probe.command', 'echo external >&2; true')
    args = ['diff-tree', '--relative=dir', '--textconv', '--ext-diff']
    for flags in ([], ['-a'], ['--anchored=old'], ['--exit-code']):
        command = ['-c', 'core.bigFileThreshold=4', *args, '--check', *flags, parent, tip, '--', 'dir/h']
        expected = repo.call(repo.git, command)
        assert expected == (3 if '--exit-code' in flags else 2, b'h:1: leftover conflict marker\n', b'')
        before = repo.state(raw=True)
        assert repo.call(client, command) == expected and repo.state(raw=True) == before
    for flags, marker in ((['--textconv'], b'converted'), (['--ext-diff'], b'external')):
        command = ['diff-tree', '-p', *flags, parent, tip, '--', 'dir/h']
        expected = repo.call(repo.git, command)
        assert expected[0] == 0 and marker in expected[2]
        before = repo.state(raw=True)
        assert repo.call(client, command) == expected and repo.state(raw=True) == before


def combined_outputs(repo, client):
    from scenarios.patches import width_merge
    width_merge(repo)
    for mode in (['-c'], ['--diff-merges=cc'], ['-c', '-Gmerge'], ['--diff-merges=cc', '-Smerge'],
                 ['-c', '--inline=part'], ['--diff-merges=cc', '--attach=part', '--no-stat'],
                 ['--diff-merges=cc', '-Gmerge', '-C'], ['--diff-merges=cc', '-Smerge', '--rotate-to=z'],
                 ['--diff-merges=cc', '-Gmerge', '-C', '--rotate-to=a'],
                 ['-c', '--anchored=merge', '--skip-to=z'], ['-c', '--anchored=merge', '--inline=part']):
        args = ['format-patch', '--no-max-parents', *mode]
        expected = repo.setup(*args, '-1', '--stdout')
        assert b'\n@@@ ' in expected
        code, out, err = repo.call(client, [*args, '-1', '-o', 'combined'])
        assert (code, out, err) == (0, b'combined/0001-merge.patch\n', b'')
        assert (repo.root / 'combined/0001-merge.patch').read_bytes() == expected
        for flags in (['-1'], ['-2', '--reverse']):
            expected = repo.setup(*args, *flags, '--stdout')
            assert repo.call(client, [*args, *flags, '--output=series']) == (0, b'', b'')
            assert (repo.root / 'series').read_bytes() == expected
    # Combined hunks remain in the UTF-8 text part, not an opaque patch attachment.
    repo.write('a', 'caf\u00e9\n'.encode())
    repo.setup('add', 'a')
    tree = repo.setup('write-tree').strip().decode()
    merge = repo.setup('commit-tree', tree, '-p', 'HEAD^1', '-p', 'HEAD^2', '-m', 'combined').strip().decode()
    for dest in (['--output=series'], ['-o', 'combined']):
        before = repo.state(raw=True)
        args = ['format-patch', '--no-max-parents', '-1', '-c', '--inline=part', '--encoding=CP1252', *dest, merge]
        code, out, err = repo.call(client, args)
        assert code == 128 and not out and b'non-ASCII multipart text' in err, (args, code, out, err)
        assert repo.state(raw=True) == before


def sender_identity(repo, client):
    from scenarios.patches import output_series
    output_series(repo)
    repo.env['GIT_COMMITTER_DATE'] = 'bad'
    before = repo.state(raw=True)
    args = ['format-patch', '--stdout', '--from', '--cover-letter', '--thread', '-1']
    code, out, err = repo.call(client, args)
    ids = [line for line in out.splitlines() if line.startswith(b'Message-ID: ')]
    assert code == 0 and not err and len(ids) == 2 and all(line.endswith(b'.git.test@example.org>') for line in ids)
    for args in (['commit', '--allow-empty', '-qm', 'invalid'], ['format-patch', '--stdout', '--cover-letter', '-1']):
        code, out, err = repo.call(client, args)
        assert code == 128 and not out and b'invalid identity date' in err, (args, code, out, err)
        assert repo.state(raw=True) == before
    del repo.env['GIT_COMMITTER_EMAIL']
    code, out, err = repo.call(client, ['-c', 'user.useConfigOnly=true', 'format-patch', '--stdout', '--from', '-1'])
    assert code == 128 and not out and b'auto-detection is disabled' in err, (code, out, err)
    assert repo.state(raw=True) == before


def files_state(repo, state):
    # A draft is staged and removed again before an output is refused, so only
    # the times of its directory may differ.
    return {k: v for k, v in state.items()
            if not (isinstance(k, tuple) and k[1] == 'identity' and (repo.base/k[0]).is_dir())}


def patch_outputs(repo, client):
    for i in range(3):
        repo.write('p', f'{i}\n'.encode())
        repo.setup('add', 'p')
        repo.setup('commit', '-qm', f'change {i}')
    for layout in ('stream', 'numbered', 'named', 'nested'):
        actions = ('create', 'parent') if layout == 'nested' else ('edit', 'replace', 'remove', 'create', 'parent', 'link')
        for action in actions:
            folder = repo.root / f'{layout}-{action}'
            folder.mkdir()
            if layout == 'nested':
                args = ['--numbered-files', '-o', folder.name + '/new/dir']
                path = folder / 'new/dir/2'
            elif layout == 'stream':
                args = ['--output', f'{folder.name}/series']
                path = folder / 'series'
            elif layout == 'numbered':
                args = ['--numbered-files', '-o', folder.name]
                path = folder / '2'
            else:
                args = ['--cover-letter', '--output-directory=' + folder.name]
                path = folder / '0002-change-2.patch'
            if action != 'create' and layout != 'nested':
                path.write_bytes(b'original')
            read, write = os.pipe()
            with os.fdopen(read, 'rb') as reader, os.fdopen(write, 'wb') as writer, subprocess.Popen(
                [client, 'format-patch', '-2', '--signature-file=/dev/stdin', *args], cwd=repo.root,
                env=repo.env, stdin=reader, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ) as child:
                writer.write(b'signature\n')
                writer.flush()
                consumed(reader, child)
                if action == 'parent':
                    folder.rename(repo.root / (folder.name + '-old'))
                    folder.mkdir()
                if layout == 'nested':
                    path.parent.mkdir(parents=True)
                if action in ('remove', 'replace'):
                    path.unlink()
                if action == 'link':
                    os.link(path, folder / 'alias')
                elif action != 'remove':
                    path.write_bytes(b'peer edit')
                before = repo.state(raw=True)
                writer.close()
                out, err = child.communicate(timeout=10)
                assert child.returncode == 128 and not out and b'output' in err and b'not supported' not in err, (
                    layout, action, child.returncode, out, err)
                assert files_state(repo, repo.state(raw=True)) == files_state(repo, before), (layout, action)
    for token in ('--no-signature', '--stdout', '--no-signat', '-sn'):
        repo.write(token, b'peer data\n')
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '-1', '--output', token])
        expected = 128 if token == '--no-signat' else 129
        assert code == expected and not out and err and repo.state(raw=True) == before, (token, code, out, err)
        if expected == 129:
            assert err == b"error: option `output' requires a value\n", (token, err)
    for option in ('signature-file', 'description-file'):
        repo.write('input', b'not for publication\n')
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '-1', '--cover-letter', '-o', 'unsent',
                                            f'--{option}=input', f'--no-{option}'])
        assert code == 128 and not out and b'negating a selected' in err and repo.state(raw=True) == before, option
    repo.write('saved-series', b'keep original mail\n')
    for option in ('--max-count=2147483648', '-2147483648', '--skip=2147483648'):
        before = repo.state(raw=True)
        result = repo.call(client, ['format-patch', '--output=saved-series', option])
        assert result == (128, b'', b"fatal: '2147483648': not an integer\n"), (option, result)
        assert repo.state(raw=True) == before, option
    for args in (['--max-count-oldest=2', '--skip=1'], ['--max-count-oldest=2147483648'],
                 ['--no-walk', '--graph', '--root']):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--output=saved-series', *args])
        assert code == 128 and not out and err.startswith(b'fatal: ') and b'not supported' not in err, (args, err)
        assert repo.state(raw=True) == before, args
    for field in ('author', 'committer', 'grep'):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--output=saved-series', '-1', f'--{field}=['])
        assert code == 128 and not out and err.startswith(b'fatal: ') and b'not supported' not in err, (field, err)
        assert repo.state(raw=True) == before, field
    for option, error in (('--commit-list-format=bad', b"'bad' is not a valid format string"),
                          ('--from=Name\nCc: extra <a@example.org>', b'invalid From identity'),
                          ('--from=Name <first@example.org> <second@example.org>', b'complex From identity')):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--cover-letter', '--output=saved-series', '-2', option])
        assert code == 128 and not out and error in err, (option, code, err)
        assert repo.state(raw=True) == before, option
    # A bad final sender must not publish an earlier patch or replace an existing stream.
    for sender, reason in (('bad', b'invalid ident line: bad'), ('Name <a>\rCc: other', b'invalid From identity'),
                           ('Name <a>\nBcc: other', b'invalid From identity'), ('Name <a> <b>', b'complex From identity'),
                           ('Name <a> 123 +10000', b'oversized patch sender timezone')):
        for dest in (['--output=saved-series'], ['-o', 'unsent-sender']):
            before = repo.state(raw=True)
            args = ['format-patch', '--cover-letter', '-2', '--from=Test <test@example.org>', '--from=' + sender, *dest]
            code, out, err = repo.call(client, args)
            assert code == 128 and not out and reason in err, (args, code, out, err)
            assert repo.state(raw=True) == before, args
    for args in (('-G[',), ('-S[', '--pickaxe-regex'), ('-Gnew', '-Sold'), ('--find-object=HEAD', '--pickaxe-all')):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--output=saved-series', '--cover-letter', '-2', *args])
        assert code == 128 and not out and err.startswith(b'fatal: '), (args, code, err)
        assert repo.state(raw=True) == before, args
    for option in ('-S', '-G', '--find-object=missing', '--ignore-matching-lines=[',
                   '-Mbad', '--find-copies=50%junk', '-B2/3/4', '-l2147483648', '--diff-filter=Z',
                   '--output-indicator-new=xx', '--src-prefix'):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--output=saved-series', '-1', option])
        assert code == 129 and not out and err.startswith(b'error: '), (option, code, err)
        assert repo.state(raw=True) == before, option
    # A later conversion failure must not publish the already rendered tip.
    tree = repo.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    wide = repo.setup('commit-tree', tree, '-p', 'HEAD', '-m', '\u96ea').strip().decode()
    tip = repo.setup('commit-tree', tree, '-p', wide, '-m', 'plain').strip().decode()
    for args in (['--output=saved-series'], ['-o', 'unsent-latin']):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--encoding=ISO-8859-1', '--always', '-2', tip, *args])
        assert code == 128 and not out and b'unconvertible patch encoding' in err, (args, code, err)
        assert repo.state(raw=True) == before, args
    # Unsupported generated text or a selected fallback must fail before publishing any letter.
    body = repo.setup('commit-tree', tree, '-p', 'HEAD', '-m', 'café\n\ncafé').strip().decode()
    repo.setup('notes', 'add', '-m', '雪', tip)
    for flags, reason in (
            (['--encoding=ASCII', '--grep=雪', '-1', tip], b'unconvertible patch encoding'),
            (['--encoding=windows-1252', '--grep=雪', '--max-count-oldest=1', tip], b'unconvertible patch encoding'),
            (['--encoding=KOI8-R', '--notes', '-1', tip], b'unconvertible patch note'),
            (['--encoding=CP1252', '--inline=part', '-1', body], b'non-ASCII multipart text'),
            (['--encoding=windows-1252', '--cover-letter', '-1', body], b'non-ASCII cover'),
            (['--encoding=ASCII', '--from=René <a@example.org>', '-1', tip], b'non-ASCII patch sender'),
            (['--encoding=ASCII', '--signature=café', '-1', tip], b'non-ASCII patch signature'),
            (['--encoding=ASCII;other', '-1', tip], b'patch output encoding')):
        for destination in (['--output=saved-series'], ['-o', 'unsent-encoded']):
            before = repo.state(raw=True)
            code, out, err = repo.call(client, ['format-patch', '--always', *destination, *flags])
            assert code == 128 and not out and reason in err, (flags, code, out, err)
            assert repo.state(raw=True) == before, flags
    # A later unsupported merge must not leave the earlier non-merge patch behind.
    merge = repo.setup('commit-tree', tree, '-p', 'HEAD', '-p', wide, '-m', 'merge').strip().decode()
    child = repo.setup('commit-tree', tree, '-p', merge, '-m', 'child').strip().decode()
    for flags, reason in ((['-m', '--attach=part'], b'multipart parent diffs'),
                          (['--diff-merges=separate', '--inline=part'], b'multipart parent diffs'),
                          (['--diff-merges=cc', '-Stext', '--rotate-to=a', '--graph'], b'merge mail with patch IDs'),
                          (['--diff-merges=cc', '-Gtext', '-C', '--rotate-to=a', '--graph'], b'merge mail with patch IDs'),
                          (['--diff-merges', 'bad'], b"invalid value for '--diff-merges'"),
                          (['--remerge-diff'], b'--remerge-diff does not make sense')):
        for dest in (['--output=saved-series'], ['-o', 'unsent-merge']):
            before = repo.state(raw=True)
            args = ['format-patch', '--no-max-parents', '-2', '--always', child, *dest, *flags]
            code, out, err = repo.call(client, args)
            assert code == 128 and not out and reason in err, (args, code, out, err)
            assert repo.state(raw=True) == before, args
    # Zero is a valid patch serial but cannot share a file with the cover.
    repo.write('numbered/0', b'keep cover')
    for args in (['--numbered-files', '-o', 'numbered'], ['--filename-max-length=10', '-o', 'new']):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '--cover-letter', '--start-number=0', '-2', *args])
        assert code == 128 and not out and b'duplicate patch filename' in err, (args, code, out, err)
        assert repo.state(raw=True) == before, args
    repo.write('files/1', b'keep first')
    repo.write('target', b'keep target')
    (repo.root / 'files/2').symlink_to('../target')
    for args in (['--numbered-files', '-o', 'files'], ['--output=.git/index'], ['-o', '.git/new/dir'],
                 ['--output=.git/HEAD'], ['--output=files/2'], ['--output=stream-link/alias']):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['format-patch', '-2', *args])
        assert code == 128 and not out and err and repo.state(raw=True) == before, (args, code, out, err)
    assert not (repo.root / '.git/new').exists()
    result = subprocess.run([client, 'format-patch', '-2', '-o', 'alternate/sub'], cwd=repo.root,
                            env=dict(repo.env, GIT_INDEX_FILE='alternate'), capture_output=True, timeout=10)
    assert result.returncode == 128 and not result.stdout and b'metadata' in result.stderr, result
    assert not (repo.root / 'alternate').exists()
    repo.write('p', b'long subject\n')
    repo.setup('commit', '-qam', 'a' * 250)
    before = repo.state(raw=True)
    code, out, err = repo.call(client, ['format-patch', '-2', '--filename-max-length=1k', '-o', 'long'])
    assert code == 128 and not out and b'patch filename length' in err, (code, out, err)
    assert repo.state(raw=True) == before


def ancestor_guard(repo, client):
    mail, _ = series(repo)
    repo.write('held.lock', b'foreign lock\n')
    repo.write('occupied', b'peer\n')
    (repo.root / 'link').symlink_to('occupied')
    for name in ('held', 'occupied', 'link', 'p', 'p/child', '.git/index', '../outside'):
        before = repo.state(raw=True)
        code, out, err = repo.call(client, ['apply', '--index', '--apply', '--build-fake-ancestor=' + name], mail)
        assert code == 128 and not out and err and repo.state(raw=True) == before, (name, code, err)
    before = repo.state(raw=True)
    plain = b''.join(line for line in mail.splitlines(True) if not line.startswith(b'index '))
    code, out, err = repo.call(client, ['apply', '--apply', '--index', '--build-fake-ancestor=old'], plain)
    assert code == 128 and not out and b'information is lacking' in err and repo.state(raw=True) == before


def ancestor_peer(repo, client, action):
    mail, head = series(repo)
    # The primary index publication hook runs before the auxiliary index is linked.
    hook = repo.write('.git/hooks/post-index-change', b'#!/bin/sh\n' + action + b'\n')
    hook.chmod(0o755)
    code, out, err = repo.call(client, ['apply', '--index', '--apply', '--build-fake-ancestor=old'], mail)
    assert code == 128 and not out and err and b'not supported' not in err, (action, code, err)
    assert repo.setup('rev-parse', 'HEAD') == head and not (repo.root / '.git/index.lock').exists()
    assert repo.setup('show', ':p') == (repo.root / 'p').read_bytes() == b'incoming\n'
    peer, absent = ('old.lock', 'old') if action.endswith(b'.lock') else ('old', 'old.lock')
    assert (repo.root / peer).read_bytes() == b'peer\n' and not (repo.root / absent).exists()
    repo.setup('fsck', '--full', '--strict')


def moved_link(repo, client, placeholder):
    from scenarios.patches import link_mail

    mail = link_mail(repo, 'rename', placeholder=placeholder)
    source = repo.root / 'pointer'
    if not placeholder:
        source.unlink()
    # Neither worktree represents the indexed link as a physical symlink.
    mail = mail.split(b'\n-- \n')[0] + (
        b'\ndiff --git a/moved/child b/moved/child\nnew file mode 100644\n'
        b'--- /dev/null\n+++ b/moved/child\n@@ -0,0 +1 @@\n+new\n')
    head = repo.setup('rev-parse', 'HEAD')
    index = (repo.root / '.git/index').read_bytes()
    code, _, err = repo.call(client, ['am'], mail)
    assert code == 128 and b'beyond a symbolic link' in err, err
    assert repo.setup('rev-parse', 'HEAD') == head
    assert (repo.root / '.git/index').read_bytes() == index
    assert not os.path.lexists(repo.root / 'moved')
    assert not source.is_symlink() and source.exists() == placeholder
    if placeholder:
        assert source.read_bytes() == b'target'
    assert (repo.root / 'target').read_bytes() == b'keep this content\n'


def sparse_staged_abort(repo, client):
    for name in ('in/a', 'in/b', 'out/file'):
        repo.write(name, b'base\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    for name in ('in/a', 'in/b'):
        repo.write(name, b'next\n')
        repo.setup('commit', '-qam', name)
    mail = repo.setup('format-patch', '--stdout', '-2')
    repo.setup('reset', '--hard', 'HEAD~2')
    repo.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    repo.write('in/b', b'local\n')
    assert repo.call(repo.git, ['am'], mail)[0] == 128
    head = repo.setup('rev-parse', 'HEAD')
    assert head != repo.setup('rev-parse', 'ORIG_HEAD')
    repo.write('in/peer', b'unrelated\n')
    repo.setup('add', 'in/peer')
    assert b'S out/\n' in repo.setup('ls-files', '--sparse', '-t')
    repo.write('out/file', b'unsaved\n')
    index = (repo.root / '.git/index').read_bytes()
    code, _, err = repo.call(client, ['am', '--abort'])
    assert code == 128 and b'sparse am rewind with staged' in err, err
    assert (repo.root / '.git/index').read_bytes() == index
    assert (repo.root / '.git/rebase-apply/next').read_bytes() == b'2\n'
    assert repo.setup('rev-parse', 'HEAD') == head
    assert (repo.root / 'out/file').read_bytes() == b'unsaved\n'
    assert (repo.root / 'in/a').read_bytes() == b'next\n'
    assert (repo.root / 'in/b').read_bytes() == b'local\n'


def sparse_peer(repo, client):
    repo.write('in/a', b'base\n')
    repo.write('out/b', b'outside\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    repo.write('out/b', b'next\n')
    repo.setup('commit', '-qam', 'incoming')
    mail = repo.setup('format-patch', '--stdout', '-1')
    repo.setup('reset', '--hard', 'HEAD^')
    head = repo.setup('rev-parse', 'HEAD')
    repo.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    # Install a peer's already prepared index at the refresh notification.
    index = repo.root / '.git/index'
    before = index.read_bytes()
    repo.write('in/peer', b'unrelated\n')
    repo.setup('add', 'in/peer')
    peer = index.read_bytes()
    index.rename(repo.root / '.git/prepared')
    index.write_bytes(before)
    repo.write('out/b', b'outside\n')
    repo.write('.git/hooks/post-index-change', b'#!/bin/sh\nmv .git/prepared .git/index\n').chmod(0o755)
    code, _, err = repo.call(client, ['am'], mail)
    assert code == 128 and b'Dirty index' in err, err
    assert repo.setup('rev-parse', 'HEAD') == head and index.read_bytes() == peer
    assert (repo.root / 'out/b').read_bytes() == b'outside\n'
    assert (repo.root / '.git/rebase-apply/dirtyindex').read_bytes() == b't\n'
    assert repo.call(client, ['am', '--abort'])[0] == 0
    assert repo.setup('show', ':in/peer') == b'unrelated\n'


def retarget(repo, client):
    mail, head = series(repo)
    # Detach at the old tip after the proposal but before the ref locks.
    repo.write('.git/hooks/reference-transaction', b'#!/bin/sh\n'
               b'if test "$1" = preparing && read old new name && test "$name" = HEAD; then\n'
               b'    echo "$old" >.git/HEAD\nfi\n').chmod(0o755)
    code, _, err = repo.call(client, ['am'], mail)
    assert code == 128 and b'HEAD changed during am' in err, err
    assert repo.call(repo.git, ['symbolic-ref', '-q', 'HEAD'])[0] == 1
    assert repo.setup('rev-parse', 'HEAD') == head == repo.setup('rev-parse', 'main')
    assert repo.setup('show', ':p') == b'incoming\n'
    assert (repo.root / '.git/rebase-apply/next').read_bytes() == b'1\n'
    assert not (repo.root / '.git/HEAD.lock').exists()


def staged_callbacks(repo, client):
    repo.write('p', b'a\nb\nc\nd\n')
    repo.setup('add', 'p')
    repo.setup('commit', '-qm', 'base')
    base = repo.setup('rev-parse', 'HEAD').strip().decode()
    repo.write('p', b'incoming\nb\nc\nd\n')
    repo.setup('commit', '-qam', 'first')
    repo.write('q', b'second\n')
    repo.setup('add', 'q')
    repo.setup('commit', '-qm', 'second')
    mail = repo.setup('format-patch', '--stdout', '-2')
    git = repo.root / '.git'
    journal = git / 'rebase-apply'
    for i, (ref, phase) in enumerate([
        ('ORIG_HEAD', 'prepared'), ('ORIG_HEAD', 'committed'),
        ('refs/heads/main', 'prepared'), ('refs/heads/main', 'committed'),
        ('refs/heads/main', 'veto'), ('index', 'direct'), ('index', 'merge'),
        ('index', 'replace'), ('index', 'mode'), ('index', 'intent'),
        ('index', 'record'), ('REBASE_HEAD', 'committed'),
    ]):
        repo.setup('reset', '--hard', base)
        if phase == 'merge':
            repo.write('p', b'a\nb\nc\nlocal\n')
            repo.setup('commit', '-qam', 'local')
        head = repo.setup('rev-parse', 'HEAD')
        repo.write('peer', b'peer\n')
        hook = 'post-index-change' if ref == 'index' else 'reference-transaction'
        if phase == 'record':
            repo.write('.git/hooks/pre-applypatch', b'#!/bin/sh\ntouch .git/record\n').chmod(0o755)
            guard = 'test -f .git/record'
        elif ref == 'index':
            guard = 'test -f .git/rebase-apply/' + ('patch-merge-index' if phase == 'merge' else 'patch')
        else:
            when = 'prepared' if phase == 'veto' else phase
            guard = f'test "$1" = {when} && grep -q " {ref}$"'
            if ref == 'REBASE_HEAD':
                guard += ' && test -f .git/rebase-apply/patch'
        action = {'replace': 'cp peer p && git add p', 'mode': 'git update-index --chmod=+x p',
                  'intent': 'git add -N peer'}.get(phase, 'git add peer && rm peer')
        script = (f'#!/bin/sh\nset -e\n{guard} || exit 0\ntest ! -f .git/ran || exit 0\n'
                  f'touch .git/ran\n{action}\nexit {int(phase == "veto")}\n')
        path = repo.write('.git/hooks/' + hook, script.encode())
        path.chmod(0o755)
        code, _, err = repo.call(client, ['am', '-3'] if phase == 'merge' else ['am'], mail)
        path.unlink()
        if phase == 'record':
            (git / 'hooks/pre-applypatch').unlink()
        assert code == 128 and err and (git / 'ran').exists(), (ref, phase, code, err)
        (git / 'ran').unlink()
        assert (journal / 'dirtyindex').read_bytes() == b't\n' and (journal / 'next').read_bytes() == b'1\n'
        if ref in ('refs/heads/main', 'REBASE_HEAD') and phase == 'committed':
            assert repo.setup('log', '-1', '--format=%s') == b'first\n'
        else:
            assert repo.setup('rev-parse', 'HEAD') == head
        assert not repo.setup('ls-tree', 'HEAD', 'peer', 'q') and not (repo.root / 'q').exists()
        if phase == 'replace':
            assert repo.setup('show', ':p') == b'peer\n'
        elif phase == 'mode':
            assert repo.setup('ls-files', '-s', 'p').startswith(b'100755 ')
        elif phase == 'intent':
            assert repo.setup('ls-files', 'peer') == b'peer\n' and repo.setup('show', ':peer') == b''
        else:
            assert repo.setup('show', ':peer') == b'peer\n' and not (repo.root / 'peer').exists()
        before = repo.setup('ls-files', '-s'), repo.setup('rev-parse', 'HEAD')
        assert repo.call(client if i % 2 else repo.git, ['am', '--abort'])[0] == 0 and not journal.exists()
        assert before == (repo.setup('ls-files', '-s'), repo.setup('rev-parse', 'HEAD'))
        assert not (git / 'index.lock').exists() and not (git / 'rebase-apply.lock').exists()


def restore_refresh(repo, client):
    mail, base = series(repo)
    git = repo.root / '.git'
    for action in ('--abort', '--skip'):
        repo.setup('reset', '--hard', base.strip().decode())
        assert repo.call(client, ['am'], mail + mail)[0] == 128
        head = repo.setup('rev-parse', 'HEAD')
        repo.write('peer', b'only staged\n')
        os.utime(repo.root / 'p', (1000000000, 1000000000))
        hook = repo.write('.git/hooks/post-index-change', b'#!/bin/sh\nset -e\n'
                          b'test -f peer || exit 0\ngit -c core.hooksPath=/dev/null add peer\nrm peer\n')
        hook.chmod(0o755)
        code, _, err = repo.call(client, ['am', action])
        hook.unlink()
        assert code == 128 and b'index changed during am' in err, (action, code, err)
        assert not (repo.root / 'peer').exists() and (git / 'rebase-apply/dirtyindex').is_file()
        assert repo.call(client, ['am', '--abort'])[0] == 0
        assert repo.setup('rev-parse', 'HEAD') == head and repo.setup('show', ':peer') == b'only staged\n'


def transaction_boundaries(repo, client):
    mail, base = series(repo)
    git = repo.root / '.git'
    journal = git / 'rebase-apply'
    repo.write('peer', b'peer\n')
    path = repo.write('.git/hooks/reference-transaction', b'#!/bin/sh\nset -e\n'
                      b'test "$1" = prepared && grep -q " REBASE_HEAD$" || exit 0\ngit add peer\n')
    path.chmod(0o755)
    code, _, err = repo.call(client, ['am'], mail)
    assert code == 128 and err and not journal.exists() and repo.setup('show', ':peer') == b'peer\n'
    assert repo.setup('rev-parse', 'HEAD') == base and (repo.root / 'p').read_bytes() == b'base\n'
    path.unlink()
    repo.setup('reset', '--hard', 'HEAD')
    assert repo.call(client, ['am'], mail + mail)[0] == 128
    head = repo.setup('rev-parse', 'HEAD')
    repo.write('peer', b'only staged\n')
    path = repo.write('.git/hooks/reference-transaction', b'#!/bin/sh\nset -e\n'
                      b'test "$1" = prepared && grep -q " refs/heads/main$" || exit 0\ngit add peer\nrm peer\n')
    path.chmod(0o755)
    assert repo.call(client, ['am', '--abort'])[0] == 128 and (journal / 'dirtyindex').is_file()
    path.unlink()
    assert repo.call(client, ['am', '--abort'])[0] == 0 and not journal.exists()
    assert repo.setup('rev-parse', 'HEAD') == head and repo.setup('show', ':peer') == b'only staged\n'
    repo.setup('reset', '--hard', base.strip().decode())
    repo.setup('update-ref', 'REBASE_HEAD', 'HEAD')
    repo.write('.git/hooks/reference-transaction', b'#!/bin/sh\ncat >/dev/null\n').chmod(0o755)
    assert repo.call(client, ['am'], mail)[0] == 0
    assert repo.setup('rev-parse', 'REBASE_HEAD') == base


def rewind_callbacks(repo, client):
    repo.write('p', b'base\n')
    repo.setup('add', 'p')
    repo.setup('commit', '-qm', 'base')
    base = repo.setup('rev-parse', 'HEAD').strip().decode()
    repo.write('p', b'incoming\n')
    repo.setup('commit', '-qam', 'incoming')
    mail = repo.setup('format-patch', '--stdout', '-1')
    repo.write('q', b'next\n')
    repo.setup('add', 'q')
    repo.setup('commit', '-qm', 'next')
    mail = mail + mail + repo.setup('format-patch', '--stdout', '-1')
    git = repo.root / '.git'
    journal = git / 'rebase-apply'
    tables = repo.setup('rev-parse', '--show-ref-format').strip() == b'reftable'
    for action in ('--skip', '--abort'):
        cases = ('checkout', 'prepared', 'committed', 'veto', 'second-prepared', 'second-committed',
                 'message', 'labels', 'auto', 'original', 'past', 'replace', 'intent')
        for case in cases + (('redirect',) if action == '--abort' else ()):
            repo.setup('reset', '--hard', base)
            assert repo.call(repo.git, ['am'], mail)[0] == 128
            head = repo.setup('rev-parse', 'HEAD')
            repo.write('p', b'resolved\n')
            repo.setup('add', 'p')
            repo.write('peer', b'only staged\n')
            if case in ('message', 'past'):
                repo.write('.git/MERGE_MSG', b'original\n')
            hook = 'post-index-change'
            guard = 'test "$(git show :p)" != resolved'
            if case in ('prepared', 'committed', 'veto', 'redirect') or case.startswith('second-'):
                hook = 'reference-transaction'
                phase = 'prepared' if case in ('veto', 'redirect') else case.removeprefix('second-')
                ref = 'refs/heads/main' if case == 'redirect' else 'AUTO_MERGE'
                # A reftable update needs the stack lock, available only before prepare.
                if case == 'redirect' and tables:
                    phase, ref = 'preparing', 'HEAD'
                guard = f'test "$1" = {phase} && grep -q " {ref}$"'
                if case.startswith('second-'):
                    guard += ' && { test -e .git/first || { touch .git/first; exit 0; }; }'
            edit = {
                'message': 'echo peer >.git/MERGE_MSG',
                'labels': 'echo peer >.git/MERGE_LABELS',
                'auto': 'git update-ref AUTO_MERGE HEAD',
                'original': 'git update-ref ORIG_HEAD HEAD',
                'redirect': ('git -c core.hooksPath=/dev/null update-ref ORIG_HEAD HEAD' if tables
                             else 'git rev-parse HEAD >.git/ORIG_HEAD'),
                'past': 'echo peer >.git/rebase-apply/0001',
                'replace': 'cp peer p && git -c core.hooksPath=/dev/null add p',
                'intent': 'git -c core.hooksPath=/dev/null add -N peer',
            }.get(case, 'git -c core.hooksPath=/dev/null add peer && rm peer')
            script = (f'#!/bin/sh\nset -e\n{guard} || exit 0\ntest ! -f .git/ran || exit 0\n'
                      f'git show :p >.git/ran\n{edit}\nexit {int(case == "veto")}\n')
            path = repo.write('.git/hooks/' + hook, script.encode())
            path.chmod(0o755)
            code, _, err = repo.call(client, ['am', action])
            path.unlink()
            assert code == 128 and err, (action, case, code, err)
            assert (git / 'ran').read_bytes() == (b'base\n' if action == '--abort' else b'incoming\n')
            (git / 'ran').unlink()
            (git / 'first').unlink(missing_ok=True)
            assert repo.setup('rev-parse', 'HEAD') == head and not (repo.root / 'q').exists()
            assert (journal / 'next').read_bytes() == b'2\n'
            if case in ('message', 'labels'):
                assert (git / ('MERGE_MSG' if case == 'message' else 'MERGE_LABELS')).read_bytes() == b'peer\n'
            elif case in ('auto', 'original', 'redirect'):
                assert repo.setup('rev-parse', 'AUTO_MERGE' if case == 'auto' else 'ORIG_HEAD') == head
            elif case == 'past':
                assert (journal / '0001').read_bytes() == b'peer\n'
                assert (git / 'MERGE_MSG').read_bytes() == b'original\n'
            else:
                assert (journal / 'dirtyindex').read_bytes() == b't\n'
                if case == 'replace':
                    assert repo.setup('show', ':p') == b'only staged\n'
                elif case == 'intent':
                    assert repo.setup('ls-files', 'peer') == b'peer\n' and repo.setup('show', ':peer') == b''
                else:
                    assert not (repo.root / 'peer').exists() and repo.setup('show', ':peer') == b'only staged\n'
                before = repo.setup('ls-files', '-s')
                assert repo.call(client if action == '--abort' else repo.git, ['am', '--abort'])[0] == 0
                assert repo.setup('ls-files', '-s') == before and repo.setup('rev-parse', 'HEAD') == head
            if journal.exists():
                assert repo.call(client, ['am', '--quit'])[0] == 0
            assert not journal.exists() and not (git / 'index.lock').exists() and not (git / 'rebase-apply.lock').exists()
            for name in ('MERGE_MSG', 'MERGE_LABELS'):
                (git / name).unlink(missing_ok=True)
            repo.setup('update-ref', '-d', 'AUTO_MERGE')


def rewind_locks(repo, client):
    mail, _ = series(repo)
    assert repo.call(repo.git, ['am'], mail + mail)[0] == 128
    repo.write('p', b'resolved\n')
    repo.setup('add', 'p')
    for name in ('MERGE_MSG', 'MERGE_MODE', 'MERGE_RR', 'MERGE_LABELS', 'MERGE_HEAD', 'AUTO_MERGE'):
        if name == 'AUTO_MERGE':
            repo.setup('update-ref', name, 'HEAD^{tree}')
        else:
            repo.write('.git/' + name, b'original\n')
        lock = repo.write('.git/' + name + '.lock', b'peer\n')
        for action in ('--skip', '--abort'):
            before = repo.state(raw=True)
            code, out, err = repo.call(client, ['am', action])
            assert code == 128 and not out and err and before == repo.state(raw=True), (name, action, code, err)
            assert lock.read_bytes() == b'peer\n' and repo.setup('show', ':p') == b'resolved\n'
        lock.unlink()
        if name != 'AUTO_MERGE':
            (repo.root / '.git' / name).unlink()
    assert repo.call(client, ['am', '--abort'])[0] == 0


def merge_index_peer(repo, client):
    repo.write('p', b'a\nb\nc\nd\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    repo.write('p', b'incoming\nb\nc\nd\n')
    repo.setup('commit', '-qam', 'incoming')
    mail = repo.setup('format-patch', '--stdout', '-1')
    repo.setup('reset', '--hard', 'HEAD~')
    repo.write('p', b'a\nb\nc\nlocal\n')
    repo.setup('commit', '-qam', 'local')
    head = repo.setup('rev-parse', 'HEAD')
    journal = repo.root / '.git/rebase-apply'
    hook = repo.write('.git/hooks/post-index-change', b'#!/bin/sh\nf=.git/rebase-apply/patch-merge-index\n'
                      b'if test -f "$f"; then echo peer >"$f"; fi\n')
    hook.chmod(0o755)
    code, _, err = repo.call(client, ['am', '-3'], mail)
    hook.unlink()
    assert code == 128 and err and (journal / 'patch-merge-index').read_bytes() == b'peer\n', (code, err)
    assert (journal / 'next').read_bytes() == b'1\n' and repo.setup('rev-parse', 'HEAD') == head
    assert repo.setup('show', ':p') == (repo.root / 'p').read_bytes() == b'incoming\nb\nc\nlocal\n'
    # Explicit recovery after preserving the peer's replacement.
    (journal / 'patch-merge-index').rename(repo.root / 'saved')
    assert repo.call(client, ['am', '--continue'])[0] == 0 and not journal.exists()
    assert repo.setup('show', 'HEAD:p') == b'incoming\nb\nc\nlocal\n'
    assert (repo.root / 'saved').read_bytes() == b'peer\n'


def journal_versions(repo, client):
    repo.write('p', b'base\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    base = repo.setup('rev-parse', 'HEAD').strip().decode()
    for name in ('first', 'second'):
        repo.write('p', name.encode() + b'\n')
        repo.setup('commit', '-qam', name)
    mail = repo.setup('format-patch', '-2', '--stdout')
    git = repo.root / '.git'
    journal = git / 'rebase-apply'
    for hook, number, name, expected in (
        ('applypatch-msg', 1, '0002', 'base'),
        ('post-applypatch', 2, '0001', 'second'),
        ('applypatch-msg', 1, 'quiet', 'base'),
        ('pre-applypatch', 1, 'apply-opt', 'base'),
        ('applypatch-msg', 1, 'msg', 'base'),
        ('pre-applypatch', 1, 'info', 'base'),
        ('reference-transaction', 1, 'patch', 'base'),
        ('applypatch-msg', 1, 'unknown', 'second'),
        ('applypatch-msg', 1, '0003', 'first'),
    ):
        repo.setup('reset', '--hard', base)
        # Only the branch transaction, not the initial ORIG_HEAD update.
        phase = 'test "$1" = prepared && grep -q " refs/heads/main$" || exit 0\n' if hook == 'reference-transaction' else ''
        script = ('#!/bin/sh\nset -e\n' + phase + 'cd .git/rebase-apply\n'
                  f'test "$(cat next)" = {number} || exit 0\necho peer >{name}\n')
        path = repo.write('.git/hooks/' + hook, script.encode())
        path.chmod(0o755)
        code, _, err = repo.call(client, ['am'], mail)
        path.unlink()
        assert code == 128 and err and (journal / name).read_bytes() == b'peer\n', (hook, name, code, err)
        assert repo.setup('log', '-1', '--format=%s').strip() == expected.encode(), (hook, name)
        assert not (git / 'rebase-apply.lock').exists() and not (git / 'index.lock').exists()
        if expected == 'base':
            assert (journal / 'next').read_bytes() == b'1\n'
            assert (journal / 'author-script').is_file()
        shutil.rmtree(journal)

    # The ORIG_HEAD transaction itself can run hooks before the counters
    # are published. Prepared and committed callbacks bound both sides.
    for phase in ('prepared', 'committed'):
        repo.setup('reset', '--hard', base)
        repo.setup('update-ref', '-d', 'ORIG_HEAD')
        script = (f'#!/bin/sh\ntest "$1" = {phase} && grep -q " ORIG_HEAD$" || exit 0\n'
                  'echo peer >.git/rebase-apply/0002\n')
        hook = repo.write('.git/hooks/reference-transaction', script.encode())
        hook.chmod(0o755)
        code, out, err = repo.call(client, ['am'], mail)
        hook.unlink()
        assert code == 128 and not out and err and (journal / '0002').read_bytes() == b'peer\n', (phase, code, err)
        assert not (journal / 'next').exists() and not (journal / 'last').exists()
        assert repo.setup('rev-parse', 'HEAD').strip().decode() == base
        assert (repo.call(repo.git, ['rev-parse', '--verify', 'ORIG_HEAD'])[0] == 0) == (phase == 'committed')
        shutil.rmtree(journal)

    # A normal live session must not absorb unknown files into its cleanup
    # inventory, even if they predate this invocation.
    repo.setup('reset', '--hard', base)
    assert repo.call(repo.git, ['am'], mail + mail)[0] == 128
    for name in ('unknown', '0005', '00001', '0000', '0002.lock'):
        path = journal / name
        path.write_bytes(b'peer\n')
        code, out, err = repo.call(client, ['am', '--show-current-patch=raw'])
        assert code == 0 and not err and out == (journal / '0003').read_bytes()
        for action in ('--abort', '--quit', '--skip'):
            before = repo.state(raw=True)
            code, out, err = repo.call(client, ['am', action])
            assert code == 128 and not out and err and before == repo.state(raw=True), (name, action, err)
        path.unlink()
    assert repo.call(client, ['am', '--abort'])[0] == 0 and not journal.exists()
    assert repo.setup('rev-parse', 'HEAD').strip().decode() == base


def hooks(repo, client, hook, abort=False):
    mail, head = series(repo)
    if abort:
        assert repo.call(repo.git, ['am'], mail + mail)[0] == 128
        head = repo.setup('rev-parse', 'HEAD')
        assert head != repo.setup('rev-parse', 'ORIG_HEAD')
    git = repo.root / '.git'
    journal = git / 'rebase-apply'
    # A replacement can have valid counters and identical numbered mail.
    phase = (b'test "$1" = prepared && grep -q " refs/heads/main$" || exit 0\n'
             if hook == 'reference-transaction' else b'')
    repo.write('.git/hooks/' + hook, b'#!/bin/sh\nset -e\n' + phase + b'mv .git/rebase-apply .git/saved\n'
               b'cp -R .git/saved .git/rebase-apply\necho peer >.git/rebase-apply/foreign\n').chmod(0o755)
    code, _, err = repo.call(client, ['am', '--abort']) if abort else repo.call(client, ['am'], mail)
    assert code == 128, (hook, err)
    assert (journal / 'foreign').read_bytes() == b'peer\n'
    assert (journal / 'next').read_bytes() == (b'2\n' if abort else b'1\n')
    assert (journal / 'author-script').is_file()
    assert (repo.setup('rev-parse', 'HEAD') != head) == (hook == 'post-applypatch')
    expected = b'base\n' if abort or hook == 'applypatch-msg' else b'incoming\n'
    assert (repo.root / 'p').read_bytes() == expected == repo.setup('show', ':p')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True)
    parser.add_argument('--fori', required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        client = Path(args.fori).resolve()
        check(Repo(Path(directory) / 'repo', args.upstream, 'sha1-files'), client)
        original_peer(Repo(Path(directory) / 'original', args.upstream, 'sha256-reftable'), client)
        maildir_inputs(Repo(Path(directory) / 'maildir', args.upstream, 'sha1-files'), client)
        empty_dirty(Repo(Path(directory) / 'empty-dirty', args.upstream, 'sha1-files'), client)
        foreign_mail(Repo(Path(directory) / 'foreign', args.upstream, 'sha256-reftable'), client)
        rule_preflight(Repo(Path(directory) / 'rules', args.upstream, 'sha1-files'), client)
        split_journal(Repo(Path(directory) / 'split-journal', args.upstream, 'sha256-reftable'), client)
        external_child(Repo(Path(directory) / 'external-child', args.upstream, 'sha1-files'), client)
        output_guard(Repo(Path(directory) / 'output', args.upstream, 'sha1-files'), client)
        sender_identity(Repo(Path(directory) / 'sender', args.upstream, 'sha1-files'), client)
        patch_outputs(Repo(Path(directory) / 'format', args.upstream, 'sha256-reftable'), client)
        pair_inputs(Repo(Path(directory) / 'pairs', args.upstream, 'sha1-files'), client)
        plumbing_filters(Repo(Path(directory) / 'selection', args.upstream, 'sha256-reftable'), client)
        stage_filters(Repo(Path(directory) / 'stages', args.upstream, 'sha1-files'), client)
        combined_options(Repo(Path(directory) / 'combined-options', args.upstream, 'sha256-reftable'), client)
        remerge_options(Repo(Path(directory) / 'remerge-options', args.upstream, 'sha1-files'), client)
        private_remerge(Repo(Path(directory) / 'private-remerge', args.upstream, 'sha256-reftable'), client)
        decorated_options(Repo(Path(directory) / 'decorated-options', args.upstream, 'sha256-reftable'), client)
        stream_literals(Repo(Path(directory) / 'literals', args.upstream, 'sha256-reftable'), client)
        combined_outputs(Repo(Path(directory) / 'combined', args.upstream, 'sha1-files'), client)
        replacement_patches(Repo(Path(directory) / 'replacement-patches', args.upstream, 'sha256-reftable'), client)
        shallow_patches(Repo(Path(directory) / 'shallow-patches', args.upstream, 'sha256-reftable'), client)
        external_selection(Repo(Path(directory) / 'external-selection', args.upstream, 'sha256-reftable'), client)
        conversion_selection(Repo(Path(directory) / 'conversion-selection', args.upstream, 'sha256-reftable'), client)
        conversion_passes(Repo(Path(directory) / 'conversion-passes', args.upstream, 'sha256-reftable'), client)
        check_attributes(Repo(Path(directory) / 'check-attributes', args.upstream, 'sha256-reftable'), client)
        trailer_batch(Repo(Path(directory) / 'batch', args.upstream, 'sha256-reftable'), client)
        trailer_peers(Repo(Path(directory) / 'trailers', args.upstream, 'sha1-files'), client)
        mailinfo_peers(Repo(Path(directory) / 'info', args.upstream, 'sha1-files'), client)
        split_peers(Repo(Path(directory) / 'split', args.upstream, 'sha256-reftable'), client)
        for kind in ('sha1-files', 'sha256-reftable'):
            empty_markers(Repo(Path(directory) / f'markers-{kind}', args.upstream, kind), client)
        for trailing in (False, True):
            for action in ('edit', 'replace', 'create', 'link', 'parent'):
                output_peer(Repo(Path(directory) / f'output-{action}-{trailing}', args.upstream, 'sha256-reftable'),
                            client, action, trailing)
        ancestor_guard(Repo(Path(directory) / 'ancestor', args.upstream, 'sha1-files'), client)
        for i, action in enumerate((b'echo peer >old', b'rm old.lock && echo peer >old.lock', b'echo peer >old.lock')):
            ancestor_peer(Repo(Path(directory) / f'peer-{i}', args.upstream, 'sha256-reftable'), client, action)
        for placeholder in (False, True):
            moved_link(Repo(Path(directory) / f'link-{placeholder}', args.upstream, 'sha1-files'), client, placeholder)
        sparse_peer(Repo(Path(directory) / 'sparse', args.upstream, 'sha1-files'), client)
        sparse_staged_abort(Repo(Path(directory) / 'staged', args.upstream, 'sha256-reftable'), client)
        retarget(Repo(Path(directory) / 'late', args.upstream, 'sha1-files'), client)
        for action in ('stage', 'stage-native', 'stage-patch', 'stage-patch-native', 'refresh', 'detach',
                       'replace', 'quit', 'next', 'patch', 'patch.lock'):
            interactive(Repo(Path(directory) / action, args.upstream, 'sha1-files'), client, action)
        journal_versions(Repo(Path(directory) / 'versions', args.upstream, 'sha256-reftable'), client)
        rewind_callbacks(Repo(Path(directory) / 'rewind-hooks', args.upstream, 'sha256-reftable'), client)
        rewind_locks(Repo(Path(directory) / 'rewind-locks', args.upstream, 'sha1-files'), client)
        merge_index_peer(Repo(Path(directory) / 'merge-index', args.upstream, 'sha1-files'), client)
        staged_callbacks(Repo(Path(directory) / 'staged-callbacks', args.upstream, 'sha256-reftable'), client)
        transaction_boundaries(Repo(Path(directory) / 'transactions', args.upstream, 'sha1-files'), client)
        restore_refresh(Repo(Path(directory) / 'restore-refresh', args.upstream, 'sha1-files'), client)
        for hook in ('applypatch-msg', 'pre-applypatch', 'post-applypatch', 'reference-transaction'):
            hooks(Repo(Path(directory) / hook, args.upstream, 'sha256-reftable'), client, hook)
        hooks(Repo(Path(directory) / 'abort', args.upstream, 'sha1-files'), client, 'reference-transaction', True)
