"""Standalone native safety checks for peer changes during am and apply."""
import argparse
import array
import fcntl
import os
from pathlib import Path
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
            pending = array.array('i', [0])
            deadline = time.monotonic() + 10
            while True:
                fcntl.ioctl(reader, termios.FIONREAD, pending, True)
                if not pending[0]:
                    break
                assert child.poll() is None and time.monotonic() < deadline
                time.sleep(.01)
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
        for hook in ('applypatch-msg', 'pre-applypatch', 'post-applypatch', 'reference-transaction'):
            hooks(Repo(Path(directory) / hook, args.upstream, 'sha256-reftable'), client, hook)
        hooks(Repo(Path(directory) / 'abort', args.upstream, 'sha1-files'), client, 'reference-transaction', True)
