"""Stop both clients around every deletion and rename in small path transactions."""
import os
import resource
import shlex
import shutil
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, TIMEOUT, argv, build_trace, check, require_dynamic
from writers import prepare


def trial(base, trace, seed, writer, left, reverse, stop=None, dirty=False):
    r = Repo(base, left, trace, False, seed=seed)
    first, _ = prepare(r, writer)
    removing = writer.startswith('module-rm')
    if removing:
        # Do not let discovery climb into the parent once the gitfile disappears.
        r.env['GIT_CEILING_DIRECTORIES'] = str(r.root)
        if dirty:
            (r.root/'sub/two').write_bytes(b'staged edit\n')
            r.git('-C sub add two')
            (r.root/'sub/two').write_bytes(b'local edit\n')
        second = '-C sub commit --allow-empty -qm peer'
    else:
        second = 'add two'
    if reverse:
        first, second = second, first
    if stop is None and removing and not reverse and not dirty:
        indexed = r.git('rev-parse :sub')
        committed = r.git('rev-parse HEAD:sub')
        head = r.git('-C sub rev-parse HEAD')
        status = r.git('--no-optional-locks -C sub status --porcelain')
        print(writer, 'baseline', left.name, ':sub', indexed, 'HEAD:sub', committed, 'private_tip', r.private_tip,
              'child HEAD', head, 'status', status, flush=True)
        check(indexed == committed == r.private_tip == head and not status, 'unexpected removal input')
    events = []
    gates = base/'gates'
    gates.mkdir()
    env = dict(r.env, **trace, OV_DELETE_DIR=str(gates), OV_MOVE_DIR=str(gates))
    removal_trace = base/'removal.trace'
    if stop is None and removing and not reverse and left == GIT:
        env['GIT_TRACE2_EVENT'] = str(removal_trace)
    peer = None
    relocate = dirty and left == FORI and writer == 'module-rm-embedded'
    with subprocess.Popen(argv(left, first), env=env, cwd=r.root, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, (writer, 'timeout', events))
                for marker in gates.iterdir():
                    phase = marker.name.rsplit('-', 2)[0]
                    events.append((phase, Path(os.readlink(marker)).name))
                    if len(events) == stop:
                        if relocate:
                            admin = r.dot/'modules/sub'
                            admin.parent.mkdir(exist_ok=True)
                            marker_path = r.root/'sub/.git'
                            marker_path.rename(admin)
                            marker_path.write_bytes(b'gitdir: ../.git/modules/sub\n')
                        else:
                            peer = r.run(second, exe=GIT if left == FORI else FORI)
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            _, err = proc.communicate(timeout=TIMEOUT)
    if stop is None:
        if proc.returncode and removal_trace.exists():
            try:
                removal_failure(r, trace, removal_trace)
            except (OSError, ValueError, KeyError, subprocess.TimeoutExpired) as exc:
                print('rm diagnostic failed', repr(exc), flush=True)
        check(not proc.returncode and events, (first, err, events))
        return events
    if relocate:
        check(len(events) >= stop, ('missed move', stop, events))
        check(proc.returncode in (0, 128) and b'not supported by fori yet' not in err, err)
        locks = list(admin.rglob('*.lock'))
        check(not locks, ('relocated locks', locks))
        check(r.git('-C sub show :two') == b'staged edit', 'lost staged edit')
        check((r.root/'sub/two').read_bytes() == b'local edit\n', 'lost local edit')
        if r.git('-C sub rev-parse HEAD') == r.private_tip:
            check(proc.returncode, 'missing successful commit')
        else:
            check(r.git('-C sub rev-parse HEAD^') == r.private_tip, 'wrong parent')
            check(r.git('-C sub show HEAD:two') == b'staged edit', 'lost commit')
        r.git('-C sub fsck --full --strict')
        return events[stop-1]
    check(peer is not None, ('missed stop', stop, events))
    for result, stderr in ((proc.returncode, err), (peer.returncode, peer.stderr)):
        check(result in (0, 1, 128) and b'not supported by fori yet' not in stderr, (first, second, result, stderr))
    mutation, other = (peer.returncode, proc.returncode) if reverse else (proc.returncode, peer.returncode)
    check(not mutation or not other, (first, second, err, peer.stderr))
    if removing:
        admin = 'sub/.git' if (r.root/'sub/.git').is_dir() else '.git/modules/sub'
        child = '--git-dir=' + admin + ' --work-tree=. '
        head = r.git(child + 'rev-parse HEAD')
        if not other:
            check(r.git(child + 'log -1 --format=%s') == b'peer', ('lost commit', head))
            check(r.git(child + 'rev-parse HEAD^') == r.private_tip, 'wrong parent')
        else:
            if head != r.private_tip:
                print('unexpected child tip', head, 'expected', r.private_tip, 'admin', admin,
                      'first', first, proc.returncode, err[:1000], 'second', second, peer.returncode,
                      peer.stderr[:1000], 'locks', sorted(str(p.relative_to(r.root)) for p in
                                                         (r.root/admin).rglob('*.lock')), flush=True)
                for command in ('log -2 --format=%H:%P:%s', 'reflog -2 --format=%H:%gs', 'fsck --full --strict'):
                    result = r.run(child + command, exe=GIT)
                    print(command, result.returncode, result.stdout[:1000], result.stderr[:1000], flush=True)
            check(head == r.private_tip, ('unexpected child tip', head))
        r.git(child + 'fsck --full --strict')
        if dirty:
            check(mutation and not other, ('expected dirty child refusal', err, peer.stderr))
            check(r.git(child + 'show HEAD:two') == b'staged edit', 'lost staged child edit')
            check((r.root/'sub/two').read_bytes() == b'local edit\n', 'lost unstaged child edit')
        elif mutation:
            check((r.root/'sub/two').read_bytes() == b'two\n', 'lost child file')
        else:
            check(not (r.root/'sub').exists() and not r.git('ls-files -- sub'), 'partial removal')
    else:
        for name, data in r.edits.items():
            path = name if mutation else 'out/' + name
            check((r.root/path).read_bytes() == data, ('lost local edit', path))
            if name == 'two' and not other:
                check(r.git('show :' + path) == data.rstrip(), ('lost staged edit', path))
    r.git('fsck --full --strict')
    return events[stop-1]


def removal_failure(r, trace, log):
    # Git suppresses the recursive gitfile check's stderr and treats failure as dirty.
    import json
    for line in log.read_bytes().splitlines():
        event = json.loads(line)
        if event['event'] in ('child_start', 'child_exit'):
            print('rm child', event['sid'], event['child_id'], event.get('argv', event.get('code')), flush=True)
    env = dict(r.env, **trace, GIT_DIR='.git')
    for args in (['submodule', 'foreach', '--quiet', '--recursive', 'test -f .git'],
                 ['--no-optional-locks', 'status', '--porcelain', '--ignore-submodules=none', '-uall']):
        probe = subprocess.run([GIT, *args], env=env, cwd=r.root/'sub', stdin=subprocess.DEVNULL,
                               capture_output=True, timeout=TIMEOUT)
        print('rm diagnostic', args, probe.returncode, probe.stdout[:500], probe.stderr[:1000], flush=True)


def limited(repo, args, data=b'', *, cap=256):
    def limit():
        resource.setrlimit(resource.RLIMIT_NOFILE, (cap, cap))

    result = subprocess.run(argv(FORI, args), input=data, cwd=repo.root, env=repo.env,
                            preexec_fn=limit, capture_output=True, timeout=TIMEOUT)
    check(not result.returncode, (args, result.returncode, result.stderr[:400]))


def nested_repo(base, count):
    r = Repo(base, FORI, {}, False)
    r.git('init -q dir/sub')
    r.git('-C dir/sub commit --allow-empty -qm base')
    tip = r.git('-C dir/sub rev-parse HEAD').decode()
    r.git('submodule add ./dir/sub dir/sub')
    r.git('submodule absorbgitdirs')
    admin, root = r.dot/'modules/dir/sub', r.root/'dir/sub'
    entries, manifest = [], []
    for i in range(count):
        name = f'm{i}'
        child, git = root/name, admin/'modules'/name
        child.mkdir()
        (git/'objects/info').mkdir(parents=True)
        (git/'refs').mkdir()
        (git/'objects/info/alternates').write_text(str(admin/'objects') + '\n')
        (git/'HEAD').write_text(tip + '\n')
        (git/'config').write_text('[core]\n bare = false\n worktree = ' + os.path.relpath(child, git) + '\n')
        (child/'.git').write_text('gitdir: ' + os.path.relpath(git, child) + '\n')
        entries.append(f'160000 {tip}\t{name}\n')
        manifest.append(f'[submodule "{name}"]\n path = {name}\n url = ./{name}\n')
    (root/'.gitmodules').write_text(''.join(manifest))
    r.git('-C dir/sub update-index --index-info', ''.join(entries).encode())
    r.git('-C dir/sub add .gitmodules')
    r.git('-C dir/sub config submodule.active .')
    r.git('commit -qm base')
    return r, admin, tip


def nested_move(base):
    # Lower the local descriptor ceiling to reproduce exhaustion with a small fixture.
    count, cap = (1500, 256) if os.getenv('GITHUB_ACTIONS') == 'true' else (24, 32)
    r, admin, tip = nested_repo(base, count)
    limited(r, 'mv dir/sub top', cap=cap)
    for i in range(count):
        child, git = r.root/f'top/m{i}', admin/f'modules/m{i}'
        check((child/'.git').read_text() == 'gitdir: ' + os.path.relpath(git, child) + '\n', ('gitfile', i))
        worktree = (git/'config').read_text().split('worktree = ', 1)[1].strip()
        check((git/worktree).resolve() == child, ('config', i, worktree))
    check(r.git(f'-C top/m{count-1} rev-parse HEAD').decode() == tip, 'wrong nested head')
    check(not list(r.root.rglob('*.lock')) and not list(admin.rglob('tmp_fori_*')), 'leaked move files')
    r.git('fsck --full --strict')
    print(f'PASS descriptor limit {cap}, nested move {count}', flush=True)


def edited_gitfile(base, trace):
    r, admin, _ = nested_repo(base, 1)
    gates = base/'gates'
    gates.mkdir()
    env = dict(r.env, **trace, OV_MOVE_DIR=str(gates))
    dot = r.root/'top/m0/.git'
    edit = None
    with subprocess.Popen(argv(FORI, 'mv dir/sub top'), cwd=r.root, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, 'nested move timeout')
                for marker in gates.iterdir():
                    if marker.name.startswith('rename-after-') and Path(os.readlink(marker)).name == 'top':
                        original = dot.read_bytes()
                        edit = original.replace(b'/m0', b'/m1')
                        check(edit != original, 'expected nested gitfile')
                        dot.write_bytes(edit)
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            _, err = proc.communicate(timeout=TIMEOUT)
    check(edit and proc.returncode == 128 and b'submodule file changed' in err and dot.read_bytes() == edit,
          ('lost gitfile edit', err))
    check(not list(r.root.rglob('*.lock')) and not list(admin.rglob('tmp_fori_*')), 'leaked move files')
    print('PASS nested move retained in-place gitfile edit', flush=True)


def move_preimages(base, trace):
    for change in ('create', 'late', 'replace', 'edit', 'remove', 'symlink', 'parent', 'directory-parent',
                   'batch-parent', 'batch-source', 'batch-target', 'source-parent', 'skip-one', 'skip-batch'):
        r = Repo(base/change, FORI, trace, False)
        dest = r.root/'out'
        dest.mkdir()
        source = r.root/'one'
        command = 'mv -f one out'
        if change in ('skip-one', 'skip-batch'):
            # -k skips bad operands, not a peer change to a selected destination.
            command = 'mv -kf missing one out' if change == 'skip-one' else 'mv -kf two missing one out'
        elif change.startswith('batch-'):
            # The peer edits the last operand. Even the first must not move.
            command = 'mv -f two one out'
        elif change in ('directory-parent', 'source-parent'):
            (r.root/'folder').mkdir()
            r.git('mv one folder/one')
            r.git('commit -qm nested')
            if change == 'directory-parent':
                source = r.root/'folder'
                command = 'mv folder out'
            else:
                source = r.root/'folder/one'
                command = 'mv folder/one out'
        target = dest/source.name
        if change in ('replace', 'edit', 'remove', 'symlink', 'batch-target', 'skip-one', 'skip-batch'):
            target.write_bytes(b'prior\n')
        index = r.dot/'index'
        before = index.read_bytes()
        saved = r.root/'saved'

        def peer():
            if change == 'source-parent':
                source.parent.rename(saved)
                source.parent.mkdir()
                source.write_bytes(b'peer\n')
            elif change.endswith('parent'):
                dest.rename(saved)
                dest.mkdir()
            elif change == 'batch-source':
                source.write_bytes(b'peer\n')
            elif change == 'remove':
                target.unlink()
            elif change == 'symlink':
                target.unlink()
                target.symlink_to('../two')
            else:
                if change in ('replace', 'batch-target'):
                    target.unlink()
                target.write_bytes(b'peer!\n')

        gate = 'before-exclusive one' if change == 'late' else 'after-create index.lock'
        status, _ = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=peer,
                              success=(False, True))
        check(not r.errors and status == 128, (change, status, r.errors))
        check(index.read_bytes() == before and not (r.dot/'index.lock').exists(), ('changed index', change))
        check((r.root/'two').read_bytes() == b'two\n' and not (dest/'two').exists(), ('partial move', change))
        if change == 'source-parent':
            check((saved/'one').read_bytes() == b'one\n', 'moved detached source')
        if change in ('source-parent', 'batch-source'):
            check(source.read_bytes() == b'peer\n' and not target.exists(), ('lost source', change))
        else:
            original = source/'one' if source.is_dir() else source
            check(original.read_bytes() == b'one\n', ('lost original', change))
            if change.endswith('parent'):
                check(not any(saved.iterdir()) and not any(dest.iterdir()), ('moved into replaced parent', change))
            elif change == 'remove':
                check(not target.exists(), 'recreated deleted destination')
            elif change == 'symlink':
                check(target.is_symlink() and os.readlink(target) == '../two', 'replaced peer symlink')
            else:
                check(target.read_bytes() == b'peer!\n', ('lost target', change))
        r.git('fsck --full --strict')

    count, cap = (1500, 256) if os.getenv('GITHUB_ACTIONS') == 'true' else (24, 32)
    r = Repo(base/'batch', FORI, {}, False)
    names = [f'd{i}/file{i}' for i in range(count)]
    for name in names:
        path = r.root/name
        path.parent.mkdir()
        path.write_bytes(name.encode())
    r.git('add .')
    (r.root/'out').mkdir()
    limited(r, ['mv', *names, 'out'], cap=cap)
    check(len(r.git('ls-files out').splitlines()) == count, 'incomplete batch index')
    for name in names:
        check((r.root/'out'/Path(name).name).read_bytes() == name.encode(), ('wrong file', name))
    r.git('fsck --full --strict')


def skipped_move(base, trace):
    for change in ('source', 'destination', 'parent', 'index'):
        r = Repo(base/change, FORI, trace, False)
        source = r.root/'outside/nest'
        target = r.root/'inside/nest'
        source.mkdir(parents=True)
        target.parent.mkdir()
        (target.parent/'keep').write_bytes(b'keep\n')
        (source/'a').write_bytes(b'staged\n')
        (source/'b').write_bytes(b'second\n')
        r.git('add .')
        r.git('commit -qm sparse')
        r.git('sparse-checkout set --cone --sparse-index inside')
        check(not source.parent.exists(), 'source not collapsed')
        index = r.dot/'index'
        prior = index.read_bytes()
        peer = r.base/'peer'
        peer.mkdir()
        marker = {'source': source/'a', 'destination': target/'b',
                  'parent': peer/'b', 'index': r.root/'two'}[change]
        command = 'mv --sparse outside/nest inside'

        def edit():
            if change == 'parent':
                target.parent.rename(r.root/'saved')
                target.parent.symlink_to(peer, target_is_directory=True)
            marker.parent.mkdir(parents=True, exist_ok=True)
            marker.write_bytes(b'peer\n')

        if change == 'index':
            edit()
        before_lock = change == 'index'
        status, _ = r.overlap(command, 'create index.lock' if before_lock else 'after-create index.lock',
                              'add two' if before_lock else 'rev-parse HEAD', pause_candidate=True,
                              receipt=None if before_lock else edit, success=(False, True))
        check(not r.errors and status == 128, (change, status, r.errors))
        check(marker.read_bytes() == b'peer\n', ('lost peer edit', change))
        check(not (target/'a').exists() and not (peer/'nest').exists(), ('partial checkout', change))
        check(not (r.dot/'index.lock').exists(), ('leaked index lock', change))
        if before_lock:
            check(r.git('show :two') == b'peer', 'lost staged peer edit')
        else:
            check(index.read_bytes() == prior, ('changed index', change))
            if change == 'parent':
                target.parent.unlink()
                (r.root/'saved').rename(target.parent)
            else:
                marker.unlink()
                marker.parent.rmdir()
        retry = r.run(command, exe=FORI)
        check(not retry.returncode and (target/'a').read_bytes() == b'staged\n'
              and (target/'b').read_bytes() == b'second\n', (change, retry.stderr))
        check(r.git('show :two') == (b'peer' if before_lock else b'two'), 'retry changed unrelated entry')
        r.git('fsck --full --strict')
    print('PASS skipped move retained peer paths and index, retry succeeded', flush=True)


def dirty_move_advice(base):
    for exe, label in ((GIT, 'git'), (FORI, 'fori')):
        for source, leaf in (('file', 'file'), ('dir', 'dir/child')):
            r = Repo(base/label/source, exe, {}, False)
            for name in ('inside/file', 'inside/dir/child', 'outside/keep'):
                path = r.root/name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'base\n')
            r.git('add .')
            r.git('commit -qm sparse')
            r.git('sparse-checkout set --cone --no-sparse-index inside')
            r.env['GIT_ADVICE'] = 'false'
            (r.root/'inside'/leaf).write_bytes(b'local change\n')
            result = r.run(f'mv --sparse inside/{source} outside', exe=exe)
            check(not result.returncode and f'outside/{leaf}\n'.encode() in result.stderr
                  and b'hint:' not in result.stderr, (label, source, result.stderr))
            check((r.root/'outside'/leaf).read_bytes() == b'local change\n', 'lost local change')
            check(r.git(f'show :outside/{leaf}') == b'base', 'staged local change')
    print('PASS dirty move preserved edits and path notice without hints', flush=True)


def tracking_peers(base, trace):
    for field, action in [('merge', '--set-upstream-to=main'), ('remote', '--unset-upstream'),
                          ('description', '--set-upstream-to=main')]:
        r = Repo(base/field, FORI, trace, False)
        r.git('branch topic')
        r.git('config branch.topic.remote old')
        r.git('config branch.topic.merge refs/heads/old')
        r.git('config branch.autoSetupRebase always')
        independent = field == 'description'
        config = r.dot/'config'
        receipt = []
        result = r.overlap('branch ' + action + ' topic', 'create config.lock', 'config branch.topic.' + field + ' peer',
                           pause_candidate=True, success=(independent, True),
                           receipt=lambda: receipt.append((config.stat().st_ino, config.read_bytes())))
        check(not r.errors and result == (0 if independent else 128, 0), (field, result, r.errors))
        if independent:
            check(r.git('config branch.topic.remote') == b'.' and r.git('config branch.topic.description') == b'peer'
                  and r.git('config branch.topic.merge') == b'refs/heads/main'
                  and r.git('config branch.topic.rebase') == b'true', 'partial tracking update')
        else:
            check(receipt == [(config.stat().st_ino, config.read_bytes())], ('overwrote peer', field))
        check(not (r.dot/'config.lock').exists(), 'tracking lock left behind')
    r = Repo(base/'editor', FORI, {}, False)
    r.git('branch topic')
    r.git('config branch.topic.description original')
    r.env['GIT_EDITOR'] = 'git config branch.topic.description peer && echo edited >'
    result = r.run('branch --edit-description topic', exe=FORI)
    check(result.returncode == 128 and r.git('config branch.topic.description') == b'peer', result.stderr)
    check(not (r.dot/'config.lock').exists(), 'description lock left behind')
    print('PASS tracking config kept conflicting and independent peer edits', flush=True)


def archive_list_peer(base, trace):
    r = Repo(base, FORI, trace, False)
    target = r.root/'formats'
    receipt = []
    result = r.overlap('archive --list -o formats', 'link formats',
                       '-c tar.peer.command=cat archive --list -o formats', pause_candidate=True,
                       receipt=lambda: receipt.append((target.stat().st_ino, target.read_bytes())),
                       success=(False, True), expected_stdout=b'')
    check(not r.errors and result == (128, 0), (result, r.errors))
    check(receipt == [(target.stat().st_ino, target.read_bytes())] and b'peer\n' in target.read_bytes(), receipt)
    check(not list(r.root.glob('tmp_fori_*')), 'archive list temporary file left behind')
    link = r.root/'formats-link'
    link.symlink_to(target.name)
    before = (target.stat().st_ino, link.lstat().st_ino, set(r.root.iterdir()))
    for name in (target.name, link.name):
        result = r.run('archive --list -o ' + name, exe=FORI)
        check(result.returncode == 128 and not result.stdout, (name, result))
        check(receipt == [(target.stat().st_ino, target.read_bytes())] and link.is_symlink(), 'archive list replaced peer')
        check(before == (target.stat().st_ino, link.lstat().st_ino, set(r.root.iterdir())), 'archive list residue')
    print('PASS archive list retained existing output and symbolic link', flush=True)


def sparse_status_peer(base):
    r = Repo(base, FORI, {}, False)
    for name in ('inside', 'outside'):
        (r.root/name).mkdir()
        (r.root/name/'a').write_bytes(b'base\n')
    r.git('add .')
    r.git('commit -qm files')
    r.git('sparse-checkout set --cone --sparse-index inside')
    index = r.dot/'index'
    peer = r.dot/'peer'
    peer.write_bytes(index.read_bytes())
    r.env['GIT_INDEX_FILE'] = str(peer)
    r.git('update-index --assume-unchanged one')
    del r.env['GIT_INDEX_FILE']
    expected = peer.read_bytes(), peer.stat().st_ino
    check(expected[0] != index.read_bytes(), 'peer did not change the index')
    (r.root/'outside').mkdir()
    (r.root/'outside/a').write_bytes(b'changed\n')
    hook = r.dot/'watch'
    hook.write_text('''#!/bin/sh
set -e
test ! -e .git/index.lock
echo query >>.git/count
mv .git/peer .git/index
printf 'token\\0outside/a\\0'
''')
    hook.chmod(0o755)
    result = r.run('-c core.fsmonitor=.git/watch -c core.fsmonitorHookVersion=2 status --porcelain', exe=FORI)
    check(result.returncode == 0 and result.stdout == b' M outside/a\n', result)
    check((r.dot/'count').read_bytes() == b'query\n', 'repeated monitor during expansion')
    check((index.read_bytes(), index.stat().st_ino) == expected, 'stale sparse refresh replaced peer')
    check(not (r.dot/'index.lock').exists(), 'left sparse refresh lock')
    print('PASS sparse refresh preserved the peer index', flush=True)


def special_rule_sources(base):
    r = Repo(base, FORI, {}, False)
    index = r.dot / 'index'
    original = index.read_bytes()
    pending = r.root / 'pending'
    pending.write_bytes(b'keep this edit\n')
    for key, leaf, command in [('core.excludesFile', 'exclude', ['clean', '-fd']),
                               ('core.attributesFile', 'attributes', ['add', 'pending'])]:
        for local in (True, False):
            source = r.dot / 'info' / leaf if local else base / leaf
            source.parent.mkdir(exist_ok=True)
            args = command if local else ['-c', f'{key}={source}', *command]
            for link in (False, True):
                source.write_bytes(b'pending\n')
                fifo = base / 'replacement'
                os.mkfifo(fifo)
                if link:
                    alias = base / 'alias'
                    alias.symlink_to(fifo)
                    alias.replace(source)
                else:
                    fifo.replace(source)
                # No writer connects. A blocking open would stall before fstat.
                result = subprocess.run(argv(FORI, args), cwd=r.root, env=r.env,
                                        capture_output=True, timeout=10)
                check(result.returncode == 128 and b'not a regular file' in result.stderr,
                      (leaf, local, link, result.returncode, result.stderr))
                check(source.is_fifo() and source.is_symlink() == link, (leaf, 'replacement lost'))
                check(index.read_bytes() == original and not (r.dot / 'index.lock').exists(), leaf)
                check(pending.read_bytes() == b'keep this edit\n', (leaf, 'worktree changed'))
                source.unlink()
                if link:
                    fifo.unlink()
    r.git('fsck --strict')
    print('PASS nonregular ignore and attribute sources stopped before clean or add', flush=True)


def saved_stash_cleanup(base):
    r = Repo(base, FORI, {}, True)
    cmd, data = prepare(r, 'push-quiet')
    hook = r.dot/'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('''#!/bin/sh
if test "$1" = committed && grep -q ' refs/stash$'; then
    (set -C; echo peer >.git/index.lock)
fi
''')
    hook.chmod(0o755)
    result = r.run(cmd, data, exe=FORI)
    tip = r.git('rev-parse refs/stash')
    check(result.returncode == 128 and b'git stash apply ' + tip in result.stderr
          and b"Check 'git status' before retrying" in result.stderr, result.stderr)
    check(r.git('show stash:two') == b'saved' and r.git('show stash^3:extra') == b'untracked edit', 'lost input')
    check((r.dot/'index.lock').read_bytes() == b'peer\n', 'lost peer lock')
    check((r.root/'extra').read_bytes() == b'untracked edit\n', 'cleaned before checking peer lock')
    print('PASS post-save cleanup failure named the saved stash and retained the peer lock', flush=True)


def stash_cut_peer(base, trace):
    for peer in ('peer', 'peer^{}'):
        r = Repo(base/peer, FORI, trace, True)
        for label in ('original', 'selected', 'peer'):
            (r.root/'two').write_text(label + '\n')
            r.git('stash push -qm ' + label)
            r.git('tag -am ' + label + ' ' + label + ' refs/stash')
        r.git('stash clear')
        r.git('stash store original')
        r.git('stash store selected^{}')
        tip, peeled = r.oid(peer), r.oid('peer^{}')
        check(peeled != r.oid('original^{}'), 'indistinguishable tag targets')
        r.overlap('stash drop', 'create tables.list.lock', 'stash store ' + peer, pause_candidate=True)
        check(not r.errors and not list(r.dot.rglob('*.lock')), (peer, r.errors))
        check(r.oid('refs/stash') == tip and r.oid('refs/stash@{1}') == r.oid('original'), 'lost peer stash')
        expected = [tip + ' refs/stash']
        if tip != peeled:
            expected.append(peeled + ' refs/stash^{}')
        check(r.git('show-ref -d refs/stash').decode().splitlines() == expected, 'stale stash peel')
        r.git('fsck --strict')


def stash_selector_guards(base, table, trace):
    r = Repo(base, FORI, trace, table)
    for msg in ('first', 'second'):
        (r.root/'two').write_text(msg + '\n')
        r.git('stash push -qm ' + msg)
    tip = r.oid('refs/stash')
    r.git('branch peer ' + tip)
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    for name in ('reference-transaction', 'post-index-change', 'post-checkout'):
        hook = hooks/name
        hook.write_text('#!/bin/sh\ntouch unexpected\n')
        hook.chmod(0o755)

    def unchanged(selector, message):
        def image():
            return {p: (p.stat().st_ino, p.read_bytes()) for p in r.root.rglob('*') if p.is_file()}
        before = image()
        for action in ('drop', 'pop', 'branch restored'):
            result = r.run('stash ' + action + ' ' + selector, exe=FORI)
            check(result.returncode == 128 and message in result.stderr, (action, selector, result.stderr))
            check(image() == before, (action, selector, 'changed repository before refusal'))

    lock = r.dot/'index.lock'
    lock.write_bytes(b'peer')
    result = r.run('stash pop -q stash', exe=FORI)
    check(result.returncode == 128 and tip.encode() in result.stderr, result.stderr)
    check(r.oid('refs/stash') == tip and lock.read_bytes() == b'peer', 'bare pop lost saved tip or peer lock')
    lock.unlink()
    r.env['GIT_TEST_DATE_NOW'] = '1750000000'
    unchanged('stash@{now}', b'timestamp boundary')
    unchanged('1750000000', b'epoch-numbered stash')
    if not table:
        ref = r.dot/'refs/stash'
        ref.write_text(r.oid('stash@{1}') + '\n')
        try:
            unchanged('0', b'tip changed')
        finally:
            ref.write_text(tip + '\n')
    r.git('-c core.hooksPath=/dev/null symbolic-ref refs/stash refs/heads/peer')
    unchanged('0', b'symbolic stash')
    check(r.oid('refs/heads/peer') == tip, 'changed redirected stash')
    r.git('fsck --strict')

    r = Repo(base/'pop', FORI, trace, table)
    for msg in ('peer', 'selected'):
        (r.root/'two').write_text(msg + '\n')
        r.git('stash push -qm ' + msg)
    selected, peer = r.oid('refs/stash'), r.oid('stash@{1}')
    status = r.overlap('stash pop -q stash', 'create index.lock', 'stash store ' + peer,
                       pause_candidate=True, success=(False, True))
    check(status == (128, 0) and not r.errors and selected.encode() in r.gated_stderr, (status, r.gated_stderr))
    check(r.oid('refs/stash') == peer and r.oid('stash@{1}') == selected, 'bare pop removed a stash')
    check((r.root/'two').read_bytes() == b'selected\n' and not list(r.dot.rglob('*.lock')), 'bare pop replay')
    r.git('fsck --strict')


def stash_slot_peers(base, trace):
    for table in (False, True):
        for case in ('store', 'clear', 'push', 'missing', 'changed', 'committed', 'interactive', 'manual'):
            r = Repo(base/str(table)/case, FORI, {}, table)
            (r.root/'two').write_text('original\n')
            r.git('stash push -qm original')
            old = r.oid('refs/stash')
            r.git('branch peer ' + old)
            (r.root/'two').write_text('pending\n')
            new = r.git('stash create pending').decode()
            cmd = 'stash store ' + new
            if case == 'store':
                for suffix in ('^1', '^2'):
                    parent = r.oid(new + suffix)
                    obj = r.dot/'objects'/parent[:2]/parent[2:]
                    aside = r.base/'saved-parent'
                    obj.rename(aside)
                    try:
                        result = r.run(cmd, exe=FORI)
                        check(result.returncode == 128 and parent.encode() in result.stderr, (suffix, result.stderr))
                    finally:
                        aside.rename(obj)
                    check(r.oid('refs/stash') == old, (suffix, 'stored incomplete stash'))
                # A syntactically valid parent ID is not evidence the commit exists.
                before = r.git('reflog show --format=%H:%gs refs/stash')
                index = (r.dot/'index').read_bytes()
                for suffix in ('^1', '^2'):
                    parent = r.oid(old + suffix)
                    obj = r.dot/'objects'/parent[:2]/parent[2:]
                    aside = r.base/'saved-parent'
                    obj.rename(aside)
                    try:
                        for verb in ('show', 'drop', 'apply', 'pop'):
                            result = r.run('stash ' + verb, exe=FORI)
                            check(result.returncode == 128 and parent.encode() in result.stderr,
                                  (suffix, verb, result.stderr))
                    finally:
                        aside.rename(obj)
                    check(r.oid('refs/stash') == old and r.git('reflog show --format=%H:%gs refs/stash') == before,
                          (suffix, 'removed incomplete stash'))
                    check((r.dot/'index').read_bytes() == index and (r.root/'two').read_bytes() == b'pending\n',
                          (suffix, 'changed live state'))
            phase = 'preparing'
            action = 'symbolic-ref refs/stash refs/heads/peer'
            if case == 'clear':
                cmd = 'stash clear'
            if case == 'missing':
                r.git('stash clear')
            if case == 'changed':
                action = 'update-ref refs/stash HEAD'
            if case in ('push', 'committed'):
                cmd = 'stash push -q'
            answers = b''
            if case == 'interactive':
                cmd, answers = 'stash push -p', b'y\n'
            if case == 'manual':
                cmd, answers = 'stash push -pq --no-auto-advance', b'n\ny\nq\n'
            if case in ('committed', 'interactive', 'manual'):
                phase = 'committed'
                action = 'update-ref refs/heads/peer refs/stash && git -c core.hooksPath=/dev/null ' + action
            hook = r.dot/'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_text(f'''#!/bin/sh
if test "$1" = {phase} && grep ' refs/stash$' >.git/observed; then
    git -c core.hooksPath=/dev/null {action} && echo yes >.git/swapped || exit 1
fi
''')
            hook.chmod(0o755)
            result = r.run(cmd, answers, exe=FORI)
            if case == 'changed':
                # Another writer moved the stash first. As in Git, both entries stay.
                check(result.returncode == 0 and (r.dot/'swapped').read_bytes() == b'yes\n', (case, result.stderr))
                check(r.git('show refs/stash:two') == b'pending' and r.oid('refs/stash@{1}') == r.oid(), case)
                r.git('fsck --strict')
                continue
            check(result.returncode == 128 and (r.dot/'swapped').read_bytes() == b'yes\n', (case, result.stderr))
            observed = (r.dot/'observed').read_text().split()
            check(observed[0] == (old if case == 'clear' else '0' * len(old)), (case, observed))
            check((r.root/'two').read_text() == 'pending\n', (case, 'cleaned peer worktree'))
            if case == 'changed':
                check(r.oid('refs/stash') == r.oid(), case)
            else:
                check(r.git('symbolic-ref refs/stash') == b'refs/heads/peer', case)
            if phase == 'committed':
                check(r.git('show refs/stash:two') == b'pending' and b'git stash apply' in result.stderr, case)
            else:
                check(r.oid('refs/heads/peer') == old, (case, 'changed peer target'))
            r.git('fsck --strict')
        stash_committed_peers(base/str(table)/'committed', table)
        stash_log_peers(base/str(table)/'log', table)
        stash_filter_peers(base/str(table)/'filter', table)
        stash_exchange_peers(base/str(table)/'exchange', table)
        stash_selector_guards(base/str(table)/'selectors', table, trace)
    stash_cut_peer(base/'cut', trace)
    print('PASS stash publication retained peer slots and hook observations', flush=True)


def stash_committed_peers(base, table):
    # A single store and the last import have no later append to detect displacement.
    for command in ('store', 'import', 'push'):
        for change in ('delete', 'advance', 'alias'):
            r = Repo(base/command/change, FORI, {}, table, algorithm='sha256' if table else 'sha1')
            head = r.oid()
            path = r.root/'two'
            path.write_bytes(b'pending\n')
            saved = r.git('stash create pending').decode()
            cmd = 'stash store -q ' + saved
            if command == 'import':
                r.git('mktree')
                r.git(cmd)
                r.git('stash export --to-ref refs/heads/transfer')
                r.git('stash clear')
                cmd = 'stash import transfer'
            elif command == 'push':
                cmd = 'stash push'
            entries = r.git('ls-files -s')
            action = {'delete': 'update-ref -d refs/stash', 'advance': 'update-ref refs/stash HEAD',
                      'alias': 'update-ref refs/heads/peer refs/stash && peer symbolic-ref refs/stash refs/heads/peer'}[change]
            hook = r.dot/'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_text(f'''#!/bin/sh
peer () {{ git -c core.hooksPath=/dev/null "$@"; }}
if test "$1" = committed && grep ' refs/stash$' >.git/observed; then
    peer {action} && echo yes >.git/swapped || exit 1
fi
''')
            hook.chmod(0o755)
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and (r.dot/'swapped').read_bytes() == b'yes\n', (cmd, change, p.stderr))
            published = (r.dot/'observed').read_text().split()[1]
            check(command == 'push' or published == saved, (cmd, published))
            check(b'git stash apply ' + published.encode() in p.stderr and b'stash@{0}' not in p.stderr,
                  (cmd, change, p.stderr))
            check(b'Saved working directory' not in p.stdout and r.git('show ' + published + ':two') == b'pending', cmd)
            check(path.read_bytes() == b'pending\n' and r.git('ls-files -s') == entries and r.oid() == head, cmd)
            if change == 'delete':
                check(r.run('rev-parse --verify refs/stash').returncode != 0, cmd)
            elif change == 'alias':
                check(r.git('symbolic-ref refs/stash') == b'refs/heads/peer' and r.oid('peer') == published, cmd)
            else:
                check(r.oid('refs/stash') == head, cmd)
            check(not list(r.dot.rglob('*.lock')), cmd)
            hook.unlink()
            if change == 'alias':
                r.git('symbolic-ref --delete refs/stash')
            retry = r.run('stash store ' + published, exe=FORI)
            check(not retry.returncode and r.oid('refs/stash') == published, (cmd, retry.stderr))
            r.git('fsck --strict')


def stash_log_peers(base, table):
    # The committed hook can remove the log entry while leaving the direct tip intact.
    for command in ('push', 'patch', 'store', 'import'):
        changes = ('expire', 'delete', 'drop')
        if command == 'import':
            changes += ('earlier',)
        for change in changes:
            r = Repo(base/command/change, FORI, {}, table, algorithm='sha256' if table else 'sha1')
            head = r.oid()
            path = r.root/'two'
            path.write_bytes(b'older\n')
            r.git('stash push -qm older')
            older = r.oid('refs/stash')
            path.write_bytes(b'pending\n')
            cmd, data = 'stash push -m pending', b''
            if command == 'patch':
                cmd, data = 'stash push -p', b'y\n'
            if command == 'store':
                cmd = 'stash store -q ' + r.git('stash create pending').decode()
            if command == 'import':
                r.git('mktree')
                r.git('stash push -qm pending')
                r.git('stash export --to-ref refs/heads/transfer')
                r.git('stash clear')
                path.write_bytes(b'pending\n')
                cmd = 'stash import transfer'
            entries = r.git('ls-files -s')
            action = {'expire': 'expire --expire=all refs/stash', 'delete': 'delete refs/stash@{0}',
                      'drop': 'drop refs/stash', 'earlier': 'delete refs/stash@{1}'}[change]
            count = 2 if command == 'import' else 1
            hook = r.dot/'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_text(f'''#!/bin/sh
if test "$1" = committed && grep ' refs/stash$' >>.git/observed &&
   test "$(wc -l <.git/observed)" -eq {count}; then
    git -c core.hooksPath=/dev/null reflog {action} && echo yes >.git/edited || exit 1
fi
''')
            hook.chmod(0o755)
            p = r.run(cmd, data, exe=FORI)
            check(p.returncode == 128 and (r.dot/'edited').read_bytes() == b'yes\n', (cmd, change, p.stderr))
            observed = (r.dot/'observed').read_text().splitlines()
            saved = observed[-1].split()[1]
            check(len(observed) == count and r.oid('refs/stash') == saved, (cmd, change, observed))
            check(b'git stash apply ' + saved.encode() in p.stderr and b'stash@{0}' not in p.stderr, p.stderr)
            check(b'Saved working directory' not in p.stdout and r.git('show ' + saved + ':two') == b'pending', cmd)
            check(path.read_bytes() == b'pending\n' and r.git('ls-files -s') == entries and r.oid() == head, cmd)
            log = r.git('reflog show --format=%H refs/stash')
            expected = {'delete': older.encode(), 'earlier': saved.encode()}.get(change, b'')
            check(log == expected, (cmd, change, log))
            if change == 'earlier':
                check(older.encode() in p.stderr, p.stderr)
            check(not list(r.dot.rglob('*.lock')), cmd)
            hook.unlink()
            r.git('update-ref refs/stash ' + older + ' ' + saved)
            retry = r.run('stash store ' + saved, exe=FORI)
            check(not retry.returncode and r.oid('stash@{0}') == saved, (cmd, retry.stderr))
            r.git('fsck --strict')


def stash_filter_peers(base, table):
    for change, action in [('delete', 'update-ref -d refs/stash'), ('advance', 'update-ref refs/stash HEAD'),
                           ('expire', 'reflog expire --expire=all refs/stash')]:
        r = Repo(base/change, FORI, {}, table, algorithm='sha256' if table else 'sha1')
        path = r.root/'two'
        path.write_bytes(b'pending\n')
        head, entries = r.oid(), r.git('ls-files -s')
        (r.dot/'info').mkdir(exist_ok=True)
        (r.dot/'info/attributes').write_text('two filter=sample\n')
        r.git(['config', 'filter.sample.smudge', f'''if test ! -e .git/changed; then
    git rev-parse --verify refs/stash >.git/saved && git {action} && echo yes >.git/changed || exit 1
fi
cat'''])
        p = r.run('stash push -q', exe=FORI)
        check(p.returncode == 128 and (r.dot/'changed').read_bytes() == b'yes\n', (change, p.stderr))
        saved = (r.dot/'saved').read_bytes().strip()
        check(b'git stash apply ' + saved in p.stderr and b'stash@{0}' not in p.stderr, p.stderr)
        check(r.git('show ' + saved.decode() + ':two') == b'pending', change)
        check(r.oid() == head and r.git('ls-files -s') == entries and not list(r.dot.rglob('*.lock')), change)
        if change == 'delete':
            check(r.run('rev-parse --verify refs/stash').returncode != 0, change)
        elif change == 'advance':
            check(r.oid('refs/stash') == head, change)
        else:
            check(r.oid('refs/stash').encode() == saved and not r.git('stash list'), change)
        # Reset may have completed, or checkout may already have restored the original.
        check(path.read_bytes() in (b'two\n', b'pending\n'), (change, path.read_bytes()))
        r.git('config --unset filter.sample.smudge')
        r.git('restore -- two')
        r.git('stash apply ' + saved.decode())
        check(path.read_bytes() == b'pending\n', change)
        r.git('fsck --strict')


def stash_exchange_peers(base, table):
    for case in ('redirect', 'replace', 'create', 'symbolic', 'advance', 'delete', 'alias'):
        r = Repo(base/case, FORI, {}, table)
        r.git('mktree')
        head = r.oid()
        r.git('branch peer')
        for message in ('first', 'second'):
            (r.root/'two').write_text(message + '\n')
            r.git('stash push -qm ' + message)
        first, last = r.oid('stash@{1}'), r.oid('refs/stash')
        (r.root/'two').write_text('pending\n')
        importing = case in ('advance', 'delete', 'alias')
        if importing:
            r.git('stash export --to-ref refs/heads/transfer')
            r.git('stash clear')
            target, phase, cmd = 'refs/stash', 'committed', 'stash import transfer'
        else:
            target, phase, cmd = 'refs/heads/outgoing', 'preparing', 'stash export --to-ref refs/heads/outgoing'
            if case != 'create':
                r.git('branch outgoing')
        if case == 'replace' and not table:
            log = r.dot/'logs/refs/stash'
            original = log.read_bytes()
            for tail in (b'invalid entry\n', b'incomplete'):
                log.write_bytes(original + tail)
                try:
                    result = r.run(cmd, exe=FORI)
                    check(result.returncode == 128 and b'invalid reflog line' in result.stderr, result.stderr)
                    check(r.oid(target) == head and log.read_bytes() == original + tail, 'exported damaged log')
                finally:
                    log.write_bytes(original)
        action = 'symbolic-ref ' + target + ' refs/heads/peer'
        if case == 'symbolic':
            r.git(action)
        elif case in ('replace', 'create'):
            action = 'update-ref ' + target + ' refs/stash'
        elif case == 'advance':
            action = 'update-ref refs/stash HEAD'
        elif case == 'delete':
            action = 'update-ref -d refs/stash'
        hook = r.dot/'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text(f'''#!/bin/sh
if test "$1" = {phase} && grep ' {target}$' >>.git/observed && test ! -e .git/swapped; then
    git -c core.hooksPath=/dev/null {action} && echo yes >.git/swapped || exit 1
fi
''')
        hook.chmod(0o755)
        p = r.run(cmd, exe=FORI)
        check(p.returncode == 128 and (r.dot/'swapped').exists() == (case != 'symbolic'), (case, p.stderr))
        if case == 'symbolic':
            check(not (r.dot/'observed').exists(), case)
        else:
            old, new, name = (r.dot/'observed').read_text().split()
            check(old == '0' * len(head) and name == target, case)
            if importing:
                check(new == first and first.encode() in p.stderr and b'git stash list' in p.stderr, (case, p.stderr))
        if case in ('redirect', 'symbolic', 'alias'):
            check(r.git('symbolic-ref ' + target) == b'refs/heads/peer', case)
        elif case == 'delete':
            check(r.run('rev-parse --verify refs/stash').returncode != 0, case)
        else:
            check(r.oid(target) == (head if importing else last), case)
        check(r.oid('peer') == head and (r.root/'two').read_text() == 'pending\n', case)
        check(not list(r.dot.rglob('*.lock')), case)
        r.git('fsck --strict')


def stash_cleanup_peers(base):
    # Run the peer after refs/stash is committed, not during the initial scan.
    # The saved worktree and index parents cannot contain these later edits.
    cases = {
        'dirty': 'echo peer >two',
        'clean': 'echo peer >one',
        'scoped': 'echo peer >two',
        'missing': 'echo peer >one',
        'recreated': 'echo peer >one',
        'blocker': 'rmdir shape && echo peer >shape',
        'staged': 'echo peer >two',
        'staged-delete': 'echo peer >one',
        'extra': 'echo peer >extra',
        'index': 'git -c core.hooksPath=/dev/null add extra',
        'same-index': 'cp .git/index .git/replacement && mv .git/replacement .git/index',
        'head': 'git -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/other',
        'outside': 'echo peer >one',
    }
    for kind, action in cases.items():
        r = Repo(base/kind, FORI, {}, True)
        cmd, data = prepare(r, 'push-quiet')
        if kind in ('scoped', 'outside'):
            cmd += ' -- two extra'
        if kind in ('missing', 'recreated', 'staged-delete'):
            r.git('rm -q one')
        if kind == 'recreated':
            (r.root/'one').write_bytes(b'recreated\n')
        if kind == 'blocker':
            (r.root/'shape').mkdir()
            (r.root/'shape/nested').write_bytes(b'staged\n')
            r.git('add shape/nested')
            (r.root/'shape/nested').unlink()
        if kind in ('staged', 'staged-delete'):
            r.git('add two')
            cmd = 'stash push -q --staged'
        if kind == 'head':
            r.git('branch other')
        hook = r.dot/'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('''#!/bin/sh
set -e
if test "$1" = committed && grep -q ' refs/stash$'; then
    %s
    cp .git/index ../peer-index
fi
''' % action)
        hook.chmod(0o755)
        p = r.run(cmd, data, exe=FORI)
        tip = r.git('rev-parse refs/stash')
        check((r.base/'peer-index').is_file(), (kind, 'peer did not finish', p.stderr))
        check(r.git('show stash:two') == b'saved', (kind, 'saved payload'))
        if kind == 'outside':
            check(p.returncode == 0 and (r.root/'one').read_bytes() == b'peer\n'
                  and (r.root/'two').read_bytes() == b'two\n' and not (r.root/'extra').exists(), (kind, p.stderr))
        else:
            check(p.returncode == 128 and b'git stash apply ' + tip in p.stderr
                  and b"Check 'git status' before retrying" in p.stderr, (kind, p.returncode, p.stderr))
            check((r.dot/'index').read_bytes() == (r.base/'peer-index').read_bytes(), (kind, 'changed index'))
            for name, saved in [('one', b'one\n'), ('two', b'saved\n'), ('extra', b'untracked edit\n')]:
                expected = b'peer\n' if action == 'echo peer >' + name else saved
                check((r.root/name).read_bytes() == expected, (kind, name, 'cleanup lost input'))
        if kind.startswith('staged'):
            check(r.git('show stash^2:two') == b'saved', (kind, 'index parent'))
        else:
            check(r.git('show stash^3:extra') == b'untracked edit', (kind, 'third parent'))
        if kind == 'recreated':
            check(r.git('show stash:one') == r.git('show stash^3:one') == b'recreated', kind)
        if kind == 'blocker':
            check((r.root/'shape').read_bytes() == b'peer\n' and r.git('show :shape/nested') == b'staged', kind)
        if kind == 'index':
            check(r.git('show :extra') == b'untracked edit', 'lost newly staged input')
        if kind == 'head':
            check(r.git('symbolic-ref HEAD') == b'refs/heads/other', 'lost peer HEAD')
        check(not (r.dot/'index.lock').exists(), (kind, 'leaked index lock'))
        r.git('fsck --full --strict')
        print('PASS stash cleanup peer', kind, flush=True)
    print('PASS stash cleanup retained post-publication peers and respected path scope', flush=True)


def stash_reservation_closes(base):
    import errno
    import io_errors

    base.mkdir()
    trace = build_trace(base, io_errors=True)

    def run(name, site=None):
        r = Repo(base/name, FORI, {}, False)
        cmd, data = prepare(r, 'push-quiet')
        p, events = io_errors.run(trace, r.base, r.root, argv(FORI, cmd), r.env, data, site, 'push-quiet')
        check(not (r.dot/'index.lock').exists(), (name, 'leaked lock'))
        r.git('fsck --full --strict')
        return r, p, events

    clean, p, events = run('clean')
    check(p.returncode == 0, p.stderr)
    tip = clean.git('rev-parse refs/stash')
    publish = next(i for i, e in enumerate(events) if e[0] == 'rename' and e[2] == '.git/refs/stash')
    reset = next(i for i, e in enumerate(events) if e[0] == 'write' and e[2] == 'two')
    for name, window in [('before', events[:publish]), ('after', events[publish+1:reset])]:
        site, = [e for e in window if e[0] == 'close' and e[2] == '.git/index.lock']
        r, p, _ = run(name, (*site, errno.EIO))
        check(p.returncode == 128 and (r.root/'two').read_bytes() == b'saved\n', (site, p.stderr))
        if name == 'before':
            check(r.run('rev-parse --verify refs/stash').returncode != 0
                  and (r.root/'extra').read_bytes() == b'untracked edit\n', 'unexpected stash publication')
        else:
            check(r.git('rev-parse refs/stash') == tip and b'git stash apply ' + tip in p.stderr
                  and r.git('show stash^3:extra') == b'untracked edit', (site, p.stderr))
        print('PASS stash reservation close EIO', name, site, flush=True)


def edited_file_peers(base, batch=False):
    cases = ('lock', 'writer', 'failed', 'redirect', 'worktree', 'success', 'vacant', 'arrival')
    for case in cases + (('repeat', 'late', 'binary', 'unmerged') if batch else ()):
        r = Repo(base/case, FORI, {}, False)
        (r.root/'one').write_bytes(b'changed\n')
        (r.root/'two').write_bytes(b'peer contents\n')
        if case == 'unmerged':
            oid = r.git('rev-parse :two')
            r.git('update-index --force-remove two')
            r.git('update-index --index-info', b'100644 ' + oid + b' 2\ttwo\n100644 ' + oid + b' 3\ttwo\n')
        index = r.dot/'index'
        before = index.read_bytes()
        lock = r.dot/'index.lock'
        reserved = r.dot/'ADD_EDIT.patch'
        if case not in ('vacant', 'arrival'):
            reserved.write_bytes(b'peer draft')
        if case == 'binary':
            (r.root/'two').write_bytes(b'not\0text')
        editor = r.base/'editor'
        editor.write_text('''#!/bin/sh
set -e
test ! -e ../review
printf '%s' "$1" >../draft
cp "$1" ../review
case "$CASE" in
    lock) printf peer >.git/index.lock ;;
    writer) "$PEER" add two; cp .git/index ../published ;;
    failed) exit 1 ;;
    redirect) sed 's|a/one|a/two|g;s|b/one|b/two|g' ../review >"$1" ;;
    repeat) cat ../review >>"$1" ;;
    late) sed 's/^-two$/-wrong/' ../review >"$1" ;;
    worktree) printf later >one ;;
    arrival) ln -s ../two .git/ADD_EDIT.patch; printf '+bad  \\n' >>"$1" ;;
    vacant) printf '+bad  \\n' >>"$1" ;;
esac
''')
        editor.chmod(0o755)
        r.env.update(GIT_EDITOR='../editor', CASE=case, PEER=str(GIT))
        result = r.run('-c apply.whitespace=error stage -e' + ('' if batch else ' one'), exe=FORI)
        if case in ('binary', 'unmerged'):
            check(result.returncode == 128 and not (r.base/'review').exists(), case)
            check(index.read_bytes() == before and reserved.read_bytes() == b'peer draft', case)
            work = b'not\0text' if case == 'binary' else b'peer contents\n'
            check(not lock.exists() and (r.root/'two').read_bytes() == work, case)
            check((r.root/'one').read_bytes() == b'changed\n', case)
            r.git('fsck --strict')
            continue
        if batch:
            check((r.base/'review').read_bytes().count(b'diff --git ') == 2, case)
        draft = Path((r.base/'draft').read_text())
        check(reserved != draft, case)
        if case == 'arrival':
            check(reserved.is_symlink() and os.readlink(reserved) == '../two', case)
        elif case != 'vacant':
            check(reserved.read_bytes() == b'peer draft', case)
        if case in ('success', 'worktree'):
            check(result.returncode == 0 and r.git('show :one') == b'changed', (case, result.stderr))
            check(not draft.exists(), case)
            if batch:
                check(r.git('show :two') == b'peer contents', case)
        else:
            expected = (r.base/'published').read_bytes() if case == 'writer' else before
            check(result.returncode == 128 and index.read_bytes() == expected, (case, result.stderr))
            if batch:
                first = r.git('hash-object one').decode()
                check(r.run('cat-file -e ' + first).returncode != 0, ('published first blob', case))
            if case == 'vacant':
                check(not draft.exists() and b'could not apply' in result.stderr, case)
                draft = reserved
            else:
                check(os.fsencode(draft) in result.stderr, case)
            if case in ('vacant', 'arrival'):
                check(draft.read_bytes() == (r.base/'review').read_bytes() + b'+bad  \n', case)
            check(b'+changed' in draft.read_bytes() and draft.stat().st_mode & 0o077 == 0, case)
        check(lock.read_bytes() == b'peer' if case == 'lock' else not lock.exists(), case)
        check((r.root/'one').read_bytes() == (b'later' if case == 'worktree' else b'changed\n'), case)
        check((r.root/'two').read_bytes() == b'peer contents\n', case)
        r.git('fsck --strict')


def edit_path_selection(base):
    for case in ('selected', 'writer', 'lock', 'alternate', 'revision', 'missing'):
        r = Repo(base/case, FORI, {}, False)
        (r.root/'one').write_bytes(b'reviewed\n')
        (r.root/'two').write_bytes(b'unselected\n')
        rules = r.root/'.gitattributes'
        rules.write_bytes(b'one pick\ntwo filter=unexpected\n')
        r.git(['config', 'filter.unexpected.clean', 'touch ../filtered; cat'])
        editor = r.base/'editor'
        editor.write_text('''#!/bin/sh
set -e
cp "$1" ../review
printf 'two pick\\n' >.gitattributes
case "$CASE" in
    writer) "$PEER" add two; cp .git/index ../published ;;
    lock) printf peer >.git/index.lock ;;
esac
''')
        editor.chmod(0o755)
        r.env.update(GIT_EDITOR='../editor', CASE=case, PEER=str(GIT))
        index = r.dot/'index'
        before = index.read_bytes()
        if case == 'alternate':
            r.env['GIT_ATTR_SOURCE'] = 'HEAD'
        paths = {'revision': ['HEAD'], 'missing': ['one', 'absent']}.get(case, [':(attr:pick)'])
        result = r.run(['add', '-e', *paths], exe=FORI)
        check(not (r.base/'filtered').exists(), ('excluded filter ran', case))
        guide = r.base/'review'
        if case in ('alternate', 'revision', 'missing'):
            check(not guide.exists() and not (r.dot/'ADD_EDIT.patch').exists(), case)
        else:
            check(b'+reviewed' in guide.read_bytes() and b'unselected' not in guide.read_bytes(), case)
            check(rules.read_bytes() == b'two pick\n', case)
        if case == 'selected':
            check(result.returncode == 0 and r.git('show :one') == b'reviewed' and r.git('show :two') == b'two', case)
        else:
            expected = (r.base/'published').read_bytes() if case == 'writer' else before
            check(result.returncode == 128 and index.read_bytes() == expected, (case, result.stderr))
            if case in ('lock', 'writer'):
                check((r.dot/'ADD_EDIT.patch').read_bytes() == guide.read_bytes(), case)
        lock = r.dot/'index.lock'
        check(lock.read_bytes() == b'peer' if case == 'lock' else not lock.exists(), case)
        check((r.root/'two').read_bytes() == b'unselected\n', case)
        r.git('fsck --strict')


def menu_refresh(base):
    import select

    def wait(proc, prompt):
        text = b''
        while not text.endswith(prompt):
            check(select.select([proc.stdout], [], [], TIMEOUT)[0], ('missing menu prompt', prompt, text))
            block = os.read(proc.stdout.fileno(), 4096)
            check(block, ('menu exited early', prompt, text))
            text += block
        return text

    def run(case, exe):
        r = Repo(base/case/exe.name, exe, {}, False)
        index = r.dot/'index'
        lock = r.dot/'index.lock'
        (r.root/'one').write_bytes(b'changed\n')
        args = ['add', '-i']
        rules = r.root/'.gitattributes'
        if case in ('attr', 'lock', 'writer'):
            rules.write_bytes(b'one pick\n')
            args.append(':(attr:pick)')
        with subprocess.Popen([exe, *args], cwd=r.root, env=r.env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                out = wait(proc, b'What now> ')
                check(not lock.exists(), case)
                (r.root/'two').write_bytes(b'second\n')
                answer = b'u\n*\n'
                if case == 'status':
                    answer = b's\n'
                elif case == 'add':
                    (r.root/'fresh').write_bytes(b'fresh\n')
                    answer = b'a\n*\n'
                elif case == 'revert':
                    r.git('add two')
                    answer = b'r\n*\n'
                elif case == 'attr':
                    rules.write_bytes(b'two pick\n')
                elif case in ('writer', 'lock'):
                    proc.stdin.write(b'u\n')
                    proc.stdin.flush()
                    out += wait(proc, b'Update>> ')
                    check(not lock.exists(), case)
                    if case == 'writer':
                        r.git('add two')
                    else:
                        lock.write_bytes(b'peer')
                    answer = b'*\n'
                before = index.read_bytes()
                tail, err = proc.communicate(answer + b'q\n', timeout=TIMEOUT)
            finally:
                if proc.poll() is None:
                    proc.kill()
        if case in ('writer', 'lock'):
            check(proc.returncode == 128 and index.read_bytes() == before and b'updated' not in tail, (case, err))
        else:
            check(proc.returncode == 0 and not err, (case, err))
        check(lock.read_bytes() == b'peer' if case == 'lock' else not lock.exists(), case)
        check((r.root/'one').read_bytes() == b'changed\n' and (r.root/'two').read_bytes() == b'second\n', case)
        r.git('fsck --strict')
        return out + tail, r.git('ls-files -s')

    for case in ('update', 'status', 'revert', 'add', 'attr'):
        check(run(case, GIT) == run(case, FORI), ('stale menu selection', case))
    for case in ('writer', 'lock'):
        run(case, FORI)


def type_change_peers(base):
    for case in ('writer', 'lock', 'retarget', 'repeat', 'addition', 'reverse', 'binary'):
        r = Repo(base/case, FORI, {}, False)
        path = r.root/'one'
        path.unlink()
        path.symlink_to('two')
        (r.root/'two').write_bytes(b'peer target\n')
        if case == 'binary':
            (r.root/'.gitattributes').write_bytes(b'one -diff\n')
        editor = r.base/'editor'
        editor.write_text('''#!/bin/sh
set -e
cp "$1" ../review
case "$CASE" in
    writer) "$PEER" add two; cp .git/index ../published ;;
    lock) printf peer >.git/index.lock ;;
    retarget) rm one; ln -s later one ;;
    repeat) cat ../review >>"$1" ;;
    addition|reverse)
        awk '/^diff --git /{n++} {print > (n==1 ? "../first" : "../second")}' ../review
        cat ../second >"$1"
        if test "$CASE" = reverse; then cat ../first >>"$1"; fi ;;
esac
cp "$1" ../edited
''')
        editor.chmod(0o755)
        r.env.update(GIT_EDITOR='../editor', CASE=case, PEER=str(GIT))
        index = r.dot/'index'
        lock = r.dot/'index.lock'
        before = index.read_bytes()
        result = r.run(['add', '-e', 'one'], exe=FORI)
        guide = r.base/'review'
        recovery = r.dot/'ADD_EDIT.patch'
        if case == 'binary':
            check(not guide.exists() and not recovery.exists(), case)
        else:
            check(guide.read_bytes().count(b'diff --git a/one b/one') == 2, case)
        if case == 'retarget':
            check(result.returncode == 0 and not recovery.exists(), (case, result.stderr))
            check(r.git('show :one') == b'two' and r.git('ls-files -s one').startswith(b'120000 '), case)
        else:
            expected = (r.base/'published').read_bytes() if case == 'writer' else before
            check(result.returncode == 128 and index.read_bytes() == expected, (case, result.stderr))
            if case != 'binary':
                check(recovery.read_bytes() == (r.base/'edited').read_bytes(), case)
        check(os.readlink(path) == ('later' if case == 'retarget' else 'two'), case)
        check((r.root/'two').read_bytes() == b'peer target\n', case)
        check(lock.read_bytes() == b'peer' if case == 'lock' else not lock.exists(), case)
        r.git('fsck --strict')


def intent_patch_peers(base):
    for case in ('writer', 'lock', 'replace', 'decline', 'protected'):
        r = Repo(base/case, FORI, {}, False)
        if case == 'protected':
            r.git('config core.protectNTFS true')
        name = 'gitmod~1' if case == 'protected' else 'intent'
        path = r.root/name
        path.write_bytes(b'placeholder\n')
        r.git(['add', '-N', name])
        path.unlink()
        path.symlink_to('two')
        index = r.dot/'index'
        lock = r.dot/'index.lock'
        original = index.read_bytes()
        if case in ('decline', 'protected'):
            result = r.run(['add', '-p', name], exe=FORI, data=b'n\n')
            check(result.returncode == (128 if case == 'protected' else 0), (case, result.stderr))
            check(index.read_bytes() == original and not lock.exists(), case)
            check((b'Stage addition' in result.stdout) == (case == 'decline'), case)
        else:
            editor = r.base/'editor'
            editor.write_text('''#!/bin/sh
set -e
test ! -e .git/index.lock
cp "$1" ../guide
case "$CASE" in
    writer) "$PEER" add intent; cp .git/index ../published ;;
    lock) printf peer >.git/index.lock ;;
    replace) rm intent; printf replacement >intent ;;
esac
''')
            editor.chmod(0o755)
            r.env.update(GIT_EDITOR='../editor', CASE=case, PEER=str(GIT))
            result = r.run(['add', '-e', name], exe=FORI)
            guide = (r.base/'guide').read_bytes()
            check(b'deleted file mode 100644' in guide and b'new file mode 120000' in guide, case)
            if case == 'replace':
                check(result.returncode == 0 and r.git('show :intent') == b'two', (case, result.stderr))
                check(r.git('ls-files -s intent').startswith(b'120000 ') and path.read_bytes() == b'replacement', case)
            else:
                expected = (r.base/'published').read_bytes() if case == 'writer' else original
                check(result.returncode == 128 and index.read_bytes() == expected, (case, result.stderr))
                check((r.dot/'ADD_EDIT.patch').read_bytes() == guide, case)
            check(lock.read_bytes() == b'peer' if case == 'lock' else not lock.exists(), case)
        if case != 'replace':
            check(os.readlink(path) == 'two', case)
        check((r.root/'two').read_bytes() == b'two\n', case)
        r.git('fsck --strict')


def binary_edit_peers(base):
    for case in ('missing', 'writer', 'lock', 'removed', 'wrong', 'header', 'extra', 'repeat', 'replace'):
        r = Repo(base/case, FORI, {}, False)
        data = b'new\0binary\n'
        path = r.root/'two'
        path.write_bytes(data)
        (r.root/'one').write_bytes(b'changed\n')
        oid = r.git('hash-object two' if case == 'missing' else 'hash-object -w two').decode()
        obj = r.dot/'objects'/oid[:2]/oid[2:]
        other = r.git('rev-parse :two').decode()
        editor = r.base/'editor'
        editor.write_text('''#!/bin/sh
set -e
test ! -e .git/index.lock
cp "$1" ../review
case "$CASE" in
    writer) "$PEER" add one; cp .git/index ../published ;;
    lock) printf peer >.git/index.lock ;;
    removed|wrong)
        mv "$OBJ" ../saved
        if test "$CASE" = wrong; then cp "$OTHER" "$OBJ"; fi ;;
    header) sed 's/^Binary files /Other files /' ../review >"$1" ;;
    extra) printf '+extra\n' >>"$1" ;;
    repeat) cat ../review >>"$1" ;;
    replace) rm two; ln -s one two ;;
esac
cp "$1" ../edited
''')
        editor.chmod(0o755)
        r.env.update(GIT_EDITOR='../editor', CASE=case, PEER=str(GIT), OBJ=str(obj),
                     OTHER=str(r.dot/'objects'/other[:2]/other[2:]))
        index = r.dot/'index'
        lock = r.dot/'index.lock'
        before = index.read_bytes()
        result = r.run(['-c', 'core.abbrev=no', 'add', '-e'], exe=FORI)
        recovery = r.dot/'ADD_EDIT.patch'
        if case == 'missing':
            check(not (r.base/'review').exists() and not recovery.exists() and not obj.exists(), case)
        else:
            review = (r.base/'review').read_bytes()
            check(oid.encode() in review and b'Binary files a/two and b/two differ' in review, case)
        if case in ('removed', 'wrong'):
            check(obj.exists() == (case == 'wrong'), case)
            (r.base/'saved').replace(obj)
        if case == 'replace':
            check(result.returncode == 0 and not recovery.exists(), (case, result.stderr))
            check(os.readlink(path) == 'one' and r.git('rev-parse :two').decode() == oid, case)
            check(r.git('show :one') == b'changed' and r.git('diff-files --name-only') == b'one\ntwo', case)
            check(r.git('diff --name-only') == b'two', case)
        else:
            expected = (r.base/'published').read_bytes() if case == 'writer' else before
            check(result.returncode == 128 and index.read_bytes() == expected, (case, result.stderr))
            check(path.read_bytes() == data, case)
            if case != 'missing':
                check(recovery.read_bytes() == (r.base/'edited').read_bytes(), case)
        check(lock.read_bytes() == b'peer' if case == 'lock' else not lock.exists(), case)
        check((r.root/'one').read_bytes() == b'changed\n', case)
        r.git('fsck --strict')


def replaced_hunk(base):
    binary_edit_peers(base/'binary')
    intent_patch_peers(base/'intent')
    type_change_peers(base/'types')
    menu_refresh(base/'menu')
    edit_path_selection(base/'selection')
    edited_file_peers(base/'standalone')
    edited_file_peers(base/'batch', batch=True)
    for option, kind in ((opt, save) for opt in ('-p', '-e') for save in ('symlink', 'fifo', 'regular')):
        r = Repo(base/option/kind, FORI, {}, False)
        (r.root/'one').write_bytes(b'changed\n')
        index = (r.dot/'index').read_bytes()
        editor = r.base/'editor'
        editor.write_text('''#!/bin/sh
set -e
printf '%s' "$1" >../draft
mv "$1" ../original
case "$SAVE" in
    symlink) ln -s "$PWD/../original" "$1" ;;
    fifo) mkfifo "$1" ;;
    regular) cp ../original "$1" ;;
esac
''')
        editor.chmod(0o755)
        r.env.update(GIT_EDITOR='../editor', SAVE=kind)
        result = r.run(f'add {option} one', b'e\n', exe=FORI)
        draft = Path((r.base/'draft').read_text())
        if kind == 'regular':
            check(result.returncode == 0 and r.git('show :one') == b'changed', (kind, result.stderr))
            check(draft.read_bytes() == (r.base/'original').read_bytes(), ('lost replacement', kind))
        else:
            check(result.returncode == 128 and (r.dot/'index').read_bytes() == index, (kind, result.stderr))
            check(draft.is_symlink() if kind == 'symlink' else draft.is_fifo(), ('lost replacement', kind))
        check((r.root/'one').read_bytes() == b'changed\n' and not (r.dot/'index.lock').exists(), kind)
        check(b'+changed' in (r.base/'original').read_bytes(), ('lost editor copy', kind))
    print('PASS hunk reader accepted regular save and refused symlink and pipe', flush=True)


def difftool_inputs(base):
    import select
    r = Repo(base, FORI, {}, False)
    r.git(['config', 'difftool.probe.cmd', 'echo invoked >seen'])
    command = 'difftool --prompt --no-index -t probe left right'
    index = (r.dot/'index').read_bytes()
    for name in ('left', 'right'):
        path = r.root/name
        for kind in ('replace', 'edit', 'symlink', 'fifo'):
            (r.root/'left').write_bytes(b'left')
            (r.root/'right').write_bytes(b'pair')
            with subprocess.Popen(argv(FORI, command), cwd=r.root, env=r.env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
                try:
                    prompt = b''
                    while not prompt.endswith(b'[Y/n]? '):
                        check(select.select([proc.stdout], [], [], TIMEOUT)[0], 'missing difftool prompt')
                        chunk = os.read(proc.stdout.fileno(), 256)
                        check(chunk and len(prompt) < 256, ('unexpected prompt', prompt))
                        prompt += chunk
                    if kind == 'edit':
                        path.write_bytes(b'peer edit')
                    elif kind == 'replace':
                        draft = r.root/'draft'
                        draft.write_bytes(path.read_bytes())
                        draft.replace(path)
                    else:
                        path.unlink()
                        if kind == 'symlink':
                            path.symlink_to('one')
                        else:
                            os.mkfifo(path)
                    peer = path.lstat()
                    _, err = proc.communicate(b'y\n', timeout=TIMEOUT)
                finally:
                    if proc.poll() is None:
                        proc.kill()
            check(proc.returncode == 128 and b'input changed' in err, (name, kind, proc.returncode, err))
            check(not (r.root/'seen').exists() and path.lstat() == peer, ('launched or lost peer', name, kind))
            check((r.dot/'index').read_bytes() == index, 'difftool changed index')
            path.unlink()


def failed_difftool(base):
    r = Repo(base, FORI, {}, False)
    r.env['TMPDIR'] = str(base)
    files = {'one': b'first edit\n', 'two': b'second edit\n'}
    for name, data in files.items():
        (r.root/name).write_bytes(data)
    index = (r.dot/'index').read_bytes()
    for trust, expected in (('--no-trust-exit-code', 0), ('--trust-exit-code', 2)):
        command = f'difftool -d --no-symlinks {trust} -t probe'
        r.git(['config', 'difftool.probe.cmd', 'exit 2'])
        unchanged = r.run(command, exe=FORI)
        check(unchanged.returncode == expected and b'edits retained' not in unchanged.stderr, (trust, unchanged))
        r.git(['config', 'difftool.probe.cmd', 'echo draft >"$REMOTE/one"; : >"$REMOTE/two"; exit 2'])
        result = r.run(command, exe=FORI)
        check(result.returncode == 2, (trust, result.returncode, result.stderr))
        for name, data in files.items():
            check((r.root/name).read_bytes() == data, ('lost worktree edit', name))
        check((r.dot/'index').read_bytes() == index, 'changed index')
        _, sep, draft = result.stderr.partition(b'edits retained in ')
        right = Path(os.fsdecode(draft.rstrip(b'\n')))
        check(sep and right.is_relative_to(base) and (right/'one').read_bytes() == b'draft\n'
              and (right/'two').read_bytes() == b'', ('missing recovery files', result.stderr))
    difftool_inputs(base/'inputs')
    print('PASS failed directory tool preserved worktree and named edits', flush=True)


def descriptor_limit(base, table):
    source = Repo(base/'source', FORI, {}, table)
    dest = Repo(base/'dest', FORI, {}, table)
    tip = source.commit('incoming')
    names = sorted(f'd{i}/x' for i in range(1500))
    batch = ''.join(f'create refs/heads/{name} {tip}\n' for name in names)
    limited(source, 'update-ref --stdin', batch.encode())
    limited(dest, ['fetch', '-q', str(source.root), 'refs/heads/*:refs/remotes/test/*'])
    for repo, prefix in ((source, 'refs/heads'), (dest, 'refs/remotes/test')):
        actual = repo.git(['for-each-ref', '--format=%(refname) %(objectname)', prefix + '/d*/x'])
        expected = '\n'.join(f'{prefix}/{name} {tip}' for name in names)
        check(actual == expected.encode(), ('incomplete ref transaction', prefix))
        check(not list(repo.dot.rglob('*.lock')), ('leaked locks', prefix))
    print('PASS descriptor limit 256, 1500 refs, update-ref and fetch', 'reftable' if table else 'files', flush=True)


def prune_index(base, trace):
    for case in ('missing', 'replaced', 'backdated', 'reserved'):
        r = Repo(base/case, FORI, trace, False)
        r.git('worktree add -q --detach ../linked HEAD')
        moved = r.base/'moved'
        (r.base/'linked').rename(moved)
        admin = r.dot/'worktrees/linked'
        index = admin/'index'
        if case == 'missing':
            index.unlink()
        else:
            os.utime(index, (1000000000,) * 2)
        (moved/'peer').write_bytes(b'peer\n')
        reserved = case == 'reserved'
        point = 'rename retired' if reserved else 'after-create gitdir.lock'
        held = ['worktrees/linked/gitdir.lock']
        if reserved:
            held.append('worktrees/linked/index.lock')

        def receipt():
            if case == 'backdated':
                os.utime(index, (1000000000,) * 2)

        status = r.overlap('worktree prune --expire 2.days.ago', point, '-C ../moved add peer',
                           pause_candidate=True, held=held, receipt=receipt, success=(reserved, not reserved))
        check(not r.errors, (case, status, r.errors))
        if reserved:
            check(not admin.exists(), 'prune did not finish under its reservation')
        else:
            check(status == (128, 0), (case, status))
            check(r.git('-C ../moved show :peer') == b'peer', 'lost acknowledged index update')
            check(not list(admin.rglob('*.lock')), 'prune left a lock')
        check((moved/'peer').read_bytes() == b'peer\n', 'lost working file')
        r.git('fsck --full --strict')
    for name in ('index', 'index.lock', 'gitdir.lock'):
        r = Repo(base/name, FORI, trace, False)
        r.git('worktree add -q --detach ../linked HEAD')
        (r.base/'linked').rename(r.base/'moved')
        admin = r.dot/'worktrees/linked'
        os.utime(admin/'index', (1000000000,) * 2)
        peer = r.base/'peer'
        peer.write_bytes(b'peer update\n')
        inode = peer.stat().st_ino
        status = r.overlap('worktree prune --expire 2.days.ago', 'rename retired', 'rev-parse HEAD',
                           pause_candidate=True, held=['worktrees/linked/gitdir.lock', 'worktrees/linked/index.lock'],
                           receipt=lambda: peer.replace(admin/name), success=(False, True))
        check(not r.errors and status == (128, 0), (name, status, r.errors))
        kept, = r.dot.glob('.fori-stage-*/retired/' + name)
        check(kept.stat().st_ino == inode and kept.read_bytes() == b'peer update\n', name)
        r.git('fsck --full --strict')
    print('PASS prune preserved concurrent index updates and reserved retirement', flush=True)


def registered_pin(base, trace):
    for case in ('changed', 'unchanged'):
        r = Repo(base/case, FORI, trace, False)
        r.git('clone -q . ../origin')
        url = (r.base/'origin').as_uri()
        r.git('config -f .gitmodules submodule.sub.path sub')
        r.git('config -f .gitmodules submodule.sub.url ' + url)
        r.git('add .gitmodules')
        r.git('update-index --add --cacheinfo 160000,' + r.b + ',sub')
        r.git('commit -qm register')
        update = '-c protocol.file.allow=always submodule update --init'
        changed = case == 'changed'
        peer = 'update-index --cacheinfo 160000,' + r.a + ',sub' if changed else 'rev-parse :sub'
        result = r.overlap(update, 'rename /config', peer, pause_candidate=True, success=(not changed, True))
        check(result == (128 if changed else 0, 0) and not r.errors, (case, result, r.errors))
        check(r.git('config submodule.sub.url').decode() == url, 'missing registration')
        if changed:
            check(r.git('rev-parse :sub').decode() == r.a, 'lost staged pin')
            check(not (r.root/'sub/.git').exists() and not (r.dot/'modules/sub').exists(),
                  'published a clone from a stale pin')
        else:
            check(r.git('-C sub rev-parse HEAD').decode() == r.b, 'initial checkout incomplete')
    print('PASS submodule registration preserved concurrent pin change')


def deinit_peer(base, trace, table, case, force, seed):
    r = Repo(base, FORI, trace, table, seed=seed)
    first, second = r.root/'first', r.root/'second'
    admin = r.dot/'modules/second'
    draft = r.dot/('modules/first/index.lock' if case == 'draft-index' else 'modules/first/config.lock')
    check(r.git('-C second rev-parse --show-ref-format') == seed.env['GIT_DEFAULT_REF_FORMAT'].encode(), case)
    if force:
        (first/'one').write_bytes(b'local\n')
        (second/'extra').write_bytes(b'untracked\n')
    if case == 'empty':
        shutil.rmtree(first)
        first.mkdir()
    if case == 'missing':
        shutil.rmtree(first)
    saved = []
    command = 'submodule deinit ' + ('-f ' if force else '') + '--all'

    def image():
        paths = [r.dot/'config', r.dot/'index', r.root/'.gitmodules']
        for child in (first, second):
            paths.extend((r.dot/'modules'/child.name/name for name in ('config', 'index')))
            if child.is_dir():
                paths.extend(sorted(child.iterdir()))
        if case.startswith('draft'):
            paths.append(draft)
        return [(p, p.stat().st_ino, p.read_bytes()) for p in paths]

    def peer():
        check(not saved, 'duplicate deinit receipt')
        if case.startswith('late-'):
            check(not (first/'.git').exists() and (second/'.git').is_file(), 'not between siblings')
        if case in ('file', 'gitfile', 'late-file', 'config-replace', 'late-config'):
            path = {'gitfile': second/'.git', 'config-replace': admin/'config',
                    'late-config': admin/'config'}.get(case, second/'one')
            shutil.copy2(path, base/'copy')
            (base/'copy').replace(path)
        elif case in ('late-extra', 'during'):
            ((first if case == 'during' else second)/'peer').write_bytes(b'late edit\n')
        elif case in ('extra', 'empty', 'missing'):
            child = first if case != 'extra' else second
            child.mkdir(exist_ok=True)
            (child/'peer').write_bytes(b'new\n')
        elif case in ('head', 'late-head'):
            r.git('-C second update-ref HEAD HEAD^')
        elif case == 'attach':
            r.git('-C second symbolic-ref HEAD refs/heads/peer')
        elif case == 'parent':
            r.git('update-ref HEAD HEAD^')
        elif case == 'index':
            r.git('update-index --cacheinfo 160000,' + r.a + ',second')
        elif case == 'child-index':
            shutil.copy2(admin/'index', base/'copy')
            (base/'copy').replace(admin/'index')
        elif case == 'manifest':
            r.git('config -f .gitmodules submodule.second.path different')
        elif case == 'config':
            r.git('config test.peer saved')
        elif case == 'child-config':
            with (draft.parent/'config').open('ab') as out:
                out.write(b'# peer\n')
        elif case in ('draft', 'draft-index'):
            with draft.open('r+b') as out:
                out.write(b'# peer\n')
        elif case == 'draft-replace':
            shutil.copy2(draft, base/'copy')
            (base/'copy').replace(draft)
        elif case == 'permission':
            second.chmod(0o555)
        elif case == 'unrelated':
            r.git('update-ref refs/heads/unrelated HEAD^')
        else:
            raise AssertionError(case)
        saved.append(image())

    if case == 'attach':
        r.git('-C second branch peer HEAD')
    if case == 'permission':
        second.chmod(0o555)
        denied = not os.access(second, os.W_OK)
        second.chmod(0o755)
        if not denied:
            print('Cannot exercise deinit permission denial with writable mode 0555')
            return
    gate = 'modules/second/config.lock'
    point = 'after-unlink git' if case.startswith('late-') else 'after-create ' + gate
    if case == 'during':
        point = 'after-unlink one'
    try:
        result = r.overlap(command, point, 'rev-parse HEAD', pause_candidate=True,
                           held=[gate], receipt=peer, success=(case == 'unrelated', True))
        check(len(saved) == 1 and not result[1], ('missed deinit gate', case, result, r.errors))
        if case == 'unrelated':
            check(not result[0] and not list(first.iterdir()) and not list(second.iterdir()), ('deinit control', r.errors))
            check(r.oid('unrelated') == r.b, 'lost unrelated edit')
        else:
            if case == 'during':
                check(result[0] == 128 and (first/'.git').is_file() and (first/'peer').read_bytes() == b'late edit\n',
                      ('disconnected active checkout', result))
            else:
                check(result[0] == 128 and saved[0] == image(), ('partial deinit', case, result))
            if case.startswith('draft'):
                draft.unlink()
        check(not r.errors and not list(r.dot.rglob('*.lock')), ('deinit lock', case, r.errors))
    finally:
        if case == 'permission':
            second.chmod(0o755)
    r.git('fsck --full --strict')
    for name in ('first', 'second'):
        r.git('--git-dir=.git/modules/' + name + ' fsck --full --strict')


def deinit_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    seed.git('clone -q . ../origin')
    for name in ('first', 'second'):
        seed.git('-c protocol.file.allow=always submodule add -q ../origin ' + name)
    seed.git('commit -qm register')
    for force in (False, True):
        for case in ('file', 'gitfile', 'extra', 'empty', 'missing', 'head', 'attach', 'parent', 'index',
                     'child-index', 'manifest', 'config', 'child-config', 'draft', 'draft-replace',
                     'draft-index', 'config-replace', 'late-config', 'late-head', 'late-file', 'late-extra',
                     'during', 'permission', 'unrelated'):
            deinit_peer(base/str(force)/case, trace, table, case, force, seed)


def registration_peer(base, trace, table, case, tracked, seed):
    r = Repo(base, FORI, trace, table, seed=seed)
    r.git('clone -q . ../source')
    root = r.root
    manifest = root/'.gitmodules'
    config = r.dot/'config'
    index = r.dot/'index'
    child = root/'sub'
    draft = {'early-config': r.dot/'config.lock', 'early-index': r.dot/'index.lock',
             'config-draft': r.dot/'config.lock', 'manifest-draft': root/'.gitmodules.lock',
             'late-draft': root/'.gitmodules.lock', 'index-draft': r.dot/'index.lock',
             'late-index': r.dot/'index.lock'}.get(case)
    if tracked:
        manifest.write_bytes(b'# existing\n')
        r.git('add .gitmodules')
        r.git('commit -qm manifest')
    point = 'after-exclusive sub'
    if case.startswith('early-'):
        point = 'after-create /.gitmodules.lock'
    if case.startswith('existing-'):
        r.git('clone -q ../source sub')
        point = 'after-create /.gitmodules.lock'
    if case.startswith('late-'):
        point = 'after-rename /.git/config'
    if case.startswith('published-'):
        point = ('after-rename' if tracked else 'after-exclusive') + ' /.gitmodules'
    if case == 'exclusive':
        point = 'before-exclusive /.gitmodules'
    saved = []

    def image():
        paths = [config, index, manifest, child/'.git', child/'two']
        if draft:
            paths.append(draft)
        return [(p, p.stat().st_ino, p.read_bytes()) if p.is_file() else (p, None, None) for p in paths]

    def peer():
        if case.startswith('early-'):
            check(not child.exists(), 'checkout already visible')
        else:
            check((child/'two').is_file(), ('checkout not visible', case))
        if case.startswith('late-') or case == 'exclusive':
            check(b'[submodule "lib"]' in config.read_bytes() and (root/'.gitmodules.lock').is_file(),
                  ('not between publications', case))
        if case.startswith('published-'):
            check(b'[submodule "lib"]' in manifest.read_bytes(), ('manifest not published', case))
        if draft:
            with draft.open('r+b') as out:
                out.write(b'# peer\n')
        elif case in ('early-manifest', 'manifest', 'late-manifest', 'published-manifest', 'exclusive'):
            with manifest.open('ab') as out:
                out.write(b'# peer\n')
        elif case in ('config', 'late-config', 'published-config'):
            with config.open('ab') as out:
                out.write(b'# peer\n')
        elif case in ('index', 'replace', 'existing-replace'):
            path = index if case == 'index' else manifest
            shutil.copy2(path, base/'copy')
            (base/'copy').replace(path)
        elif case in ('head', 'existing-head', 'late-head'):
            r.git('-C sub update-ref HEAD HEAD^')
        elif case == 'existing-attach':
            r.git('-C sub branch peer HEAD')
            r.git('-C sub symbolic-ref HEAD refs/heads/peer')
        elif case in ('existing-config', 'late-child'):
            r.git('-C sub config test.peer kept')
        elif case in ('early-head', 'parent'):
            r.git('update-ref HEAD HEAD^')
        elif case == 'unrelated':
            r.git('update-ref refs/heads/unrelated HEAD^')
        else:
            raise AssertionError(case)
        saved.append(image())

    cmd = '-c protocol.file.allow=always submodule add --name lib ../source sub'
    result = r.overlap(cmd, point, 'rev-parse HEAD', pause_candidate=True, held=['index.lock'],
                       receipt=peer, success=(case == 'unrelated', True))
    check(len(saved) == 1 and not result[1], ('missed registration gate', case, result, r.errors))
    if case == 'unrelated':
        check(not result[0] and r.git('rev-parse :sub') == r.git('-C sub rev-parse HEAD'), 'wrong gitlink')
        check(r.git('show :.gitmodules') == manifest.read_bytes().strip(), 'wrong manifest')
    else:
        check(result[0] == 128 and saved[0] == image(), ('partial registration', case, result))
        if draft:
            draft.unlink()
    check(not r.errors and not list(root.rglob('*.lock')), ('registration lock', case, r.errors))
    r.git('fsck --full --strict')
    if case.startswith('early-'):
        check(not child.exists() and not (r.dot/'modules/lib').exists(), 'premature attachment')
    else:
        r.git('-C sub fsck --full --strict')


def registration_hook(base, trace, table, target, veto, seed):
    r = Repo(base, FORI, trace, table, seed=seed)
    r.git('clone -q . ../source')
    hook = base/'template/hooks/post-checkout'
    hook.parent.mkdir(parents=True)
    hook.write_text('#!/bin/sh\nset -e\necho seen > note\necho "# peer" >> "../$TARGET"\nexit "$VETO"\n')
    hook.chmod(0o755)
    r.env.update(GIT_TEMPLATE_DIR=str(base/'template'), TARGET=target, VETO=str(int(veto)))
    index = (r.dot/'index').read_bytes()
    config = (r.dot/'config').read_bytes()
    cmd = '-c protocol.file.allow=always submodule add --name lib ../source sub'
    result = r.run(cmd, exe=FORI)
    check((r.root/'sub/note').read_bytes() == b'seen\n', 'missing checkout hook')
    check(result.returncode == 128 and (r.dot/'index').read_bytes() == index, ('hook registration', target, veto))
    check((r.root/target).read_bytes().endswith(b'# peer\n'), ('lost hook edit', target, veto))
    check((r.dot/'config').read_bytes() == config, 'unexpected registration')
    if target.endswith('.lock'):
        (r.root/target).unlink()
        check(not (r.root/'.gitmodules').exists(), 'published disputed manifest')
    check(not list(r.root.rglob('*.lock')), 'unexpected registration lock')
    r.git('fsck --full --strict')
    r.git('-C sub fsck --full --strict')


def attached_peer(base, trace, table, seed, mode, case):
    r = Repo(base, FORI, trace, table, seed=seed)
    r.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    r.git('clone -q . ../source')
    r.git('-C ../source branch side HEAD^')
    root = r.root/'sub'
    admin = r.dot/'modules/lib'
    permit = '-c protocol.file.allow=always submodule add --name lib '
    if mode == 'reuse':
        r.git(permit + '../source sub')
        r.git('commit -qm register')
        shutil.rmtree(root)
        r.git('rm -qf sub')
        r.git('commit -qm remove')
        command = permit + '-f ../source sub'
        visible = 'after-rename modules/lib/config'
    else:
        # A checkout hook requires publication before the initial checkout.
        hook = base/'template/hooks/post-checkout'
        hook.parent.mkdir(parents=True)
        hook.write_text('#!/bin/sh\necho seen > note\n')
        hook.chmod(0o755)
        r.env['GIT_TEMPLATE_DIR'] = str(base/'template')
        command = permit + ('-b side ' if mode == 'branch' else '') + '../source sub'
        visible = 'after-exclusive sub'
    phase, change = case.split('-')
    point = visible if phase == 'visible' else 'after-create modules/lib/index.lock'
    locks = ['index.lock'] + (['modules/lib/index.lock'] if phase == 'locked' else [])
    saved = []

    def state():
        files = [r.dot/'config', r.dot/'index', r.root/'.gitmodules', admin/'index', admin/'config',
                 root/'.git', root/'one', root/'two', root/'note']
        return ([(p.stat().st_ino, p.read_bytes()) if p.is_file() else None for p in files],
                r.git('-C sub symbolic-ref HEAD'), r.git('-C sub for-each-ref --format=%(refname):%(objectname)'))

    def edit():
        check(r.git('-C sub rev-parse --show-ref-format') == r.env['GIT_DEFAULT_REF_FORMAT'].encode(), mode)
        check(not (root/'one').exists() and not (root/'note').exists(), 'already checked out')
        if change == 'file':
            (root/'one').write_bytes(b'peer\n')
        elif change == 'stage':
            r.git('-C sub update-index --add --cacheinfo 100644,' + r.git('rev-parse :one').decode() + ',peer')
        elif change == 'index':
            shutil.copyfile(base/'source/.git/index', admin/'index')
        elif change == 'pointer':
            shutil.copyfile(root/'.git', base/'copy')
            (base/'copy').replace(root/'.git')
        elif change == 'config':
            r.git('-C sub config test.owner peer')
        elif change == 'attach':
            r.git('-C sub branch peer HEAD')
            r.git('-C sub symbolic-ref HEAD refs/heads/peer')
        elif change == 'remote':
            r.git('-C sub update-ref refs/remotes/origin/side HEAD')
        elif change in ('local', 'unrelated'):
            r.git('-C sub branch ' + ('side' if change == 'local' else 'peer') + ' HEAD')
        elif change != 'unchanged':
            raise AssertionError(case)
        saved.append(state())

    ok = change in ('unchanged', 'unrelated')
    result = r.overlap(command, point, 'rev-parse HEAD', pause_candidate=True, held=locks, receipt=edit,
                       success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors))
    if ok:
        branch = 'side' if mode == 'branch' else 'main'
        tip = r.git('-C ../source rev-parse ' + branch)
        check(r.git('-C sub symbolic-ref --short HEAD') == branch.encode(), case)
        check(r.git('rev-parse :sub') == r.git('-C sub rev-parse HEAD') == tip, case)
        check((root/'one').read_bytes() == b'one\n' and not r.git('-C sub diff --cached --name-only'), case)
        if mode != 'reuse':
            check((root/'note').read_bytes() == b'seen\n', 'missing hook')
        if mode == 'branch':
            check(r.git('-C sub config branch.side.merge') == b'refs/heads/side', 'wrong upstream')
        if change == 'unrelated':
            check(r.git('-C sub rev-parse peer') == r.git('-C ../source rev-parse main'), 'lost unrelated branch')
    else:
        check(saved == [state()], ('changed attachment', mode, case))
    check(not list(r.root.rglob('*.lock')), ('attachment lock', mode, case))
    r.git('fsck --full --strict')
    r.git('-C sub fsck --full --strict')


def index_hook(case):
    # Keep a good copy for fsck after checking the command left the damaged file alone.
    actions = {
        'corrupt': 'printf peer >"$index"',
        'checksum': 'printf peer | dd of="$index" bs=1 seek=12 conv=notrunc 2>/dev/null',
        'split': 'git update-index --split-index',
        'delta': 'git update-index --split-index; cp "$index" original\n'
                 'for tag in peer edit; do\n'
                 '  printf %s "$tag" | dd of="$index" bs=1 seek=$(($(wc -c <original)-4)) conv=notrunc 2>/dev/null\n'
                 '  cmp -s "$index" original || break\n'
                 'done',
        'shared': 'git update-index --split-index; index=$(git rev-parse --shared-index-path)\n'
                  'cp "$index" original; printf peer | dd of="$index" bs=1 seek=12 conv=notrunc 2>/dev/null',
        'skip': 'echo staged >note; git -c index.skipHash=true add note',
    }
    return 'index=$(git rev-parse --git-path index)\ncp "$index" original\n' + actions[case] + '\ncp "$index" after'


def check_hook_index(root, admin, case):
    index = admin/'index'
    if case == 'shared':
        index, = admin.glob('sharedindex.*')
    check(index.read_bytes() == (root/'after').read_bytes(), (case, 'changed hook index'))
    if case in ('corrupt', 'checksum', 'shared', 'delta'):
        check(index.read_bytes() != (root/'original').read_bytes(), (case, 'missed index edit'))
        (root/'original').replace(index)


def attachment_result_peer(base, trace, table, seed, mode, change):
    r = Repo(base/mode/change, FORI, trace, table, seed=seed)
    r.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    r.git('clone -q . ../source')
    r.git('-C ../source branch side HEAD^')
    root = r.root/'sub'
    admin = r.dot/'modules/lib'
    command = '-c protocol.file.allow=always submodule add --name lib '
    branch = 'side' if mode in ('branch', 'staged') else 'main'
    if branch == 'side':
        command += '-b side '
    if mode == 'reuse':
        r.git(command + '../source sub')
        r.git('commit -qm register')
        shutil.rmtree(root)
        r.git('rm -qf sub')
        r.git('commit -qm remove')
        command += '-f '
    if mode == 'existing':
        admin.parent.mkdir()
        r.git('clone -q --separate-git-dir=.git/modules/lib ../source sub')
    hook = mode in ('branch', 'default', 'reuse')
    if hook and mode != 'reuse':
        # Make this a visible checkout. Install the actual peer action under the index lock.
        template = base/mode/change/'template/hooks/post-checkout'
        template.parent.mkdir(parents=True)
        template.write_text('#!/bin/sh\nexit 0\n')
        template.chmod(0o755)
        r.env['GIT_TEMPLATE_DIR'] = str(template.parent.parent)
    point = {'staged': 'after-exclusive sub', 'existing': 'after-create /.gitmodules.lock',
             'config': 'after-rename /.git/config', 'manifest': 'after-exclusive /.gitmodules'}
    gate = 'after-create modules/lib/index.lock' if hook else point[mode]
    held = ['index.lock'] + (['modules/lib/index.lock'] if hook else [])
    target = r.git('-C ../source rev-parse ' + branch)
    ok = change in ('clean', 'unrelated', 'staging', 'split', 'skip')
    saved = []

    def image():
        return [(p.stat().st_ino, p.read_bytes()) if p.is_file() else None
                for p in (r.dot/'config', r.root/'.gitmodules', r.dot/'index')]

    def peer():
        saved.append(image())
        if hook:
            scripts = {'attach': 'git branch peer HEAD && git symbolic-ref HEAD refs/heads/peer',
                       'detach': 'git update-ref --no-deref HEAD "$2"',
                       'pointer': 'cp .git replacement && mv replacement .git && ln .git saved',
                       'index': 'mv "$(git rev-parse --git-path index)" saved',
                       'unrelated': 'git branch peer HEAD && echo kept >note',
                       'staging': 'echo staged >note && git add note', 'clean': ':'}
            script = scripts[change] if change in scripts else index_hook(change)
            path = admin/'hooks/post-checkout'
            path.parent.mkdir(exist_ok=True)
            path.write_text('#!/bin/sh\nset -e\nunset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR\n'
                            + script + '\necho "$2" >called\n')
            path.chmod(0o755)
        elif change == 'attach':
            r.git('-C sub branch peer HEAD')
            r.git('-C sub symbolic-ref HEAD refs/heads/peer')
        elif change == 'pointer':
            shutil.copyfile(root/'.git', root/'saved')
            (root/'.git').unlink()
            os.link(root/'saved', root/'.git')
        elif change == 'index':
            (admin/'index').rename(root/'saved')
        elif change in ('corrupt', 'checksum'):
            index = admin/'index'
            original = index.read_bytes()
            (root/'original').write_bytes(original)
            index.write_bytes(b'peer' if change == 'corrupt' else original[:12] + b'peer' + original[16:])
            (root/'after').write_bytes(index.read_bytes())
        elif change in ('root', 'admin'):
            path = root if change == 'root' else admin
            old = path.with_name('previous')
            path.rename(old)
            path.mkdir()
            for entry in old.iterdir():
                entry.rename(path/entry.name)
        elif change == 'staging':
            (root/'note').write_bytes(b'staged\n')
            r.git('-C sub add note')
        else:
            check(change == 'clean', change)

    result = r.overlap(command + '../source sub', gate, 'rev-parse HEAD', pause_candidate=True,
                       receipt=peer, held=held, success=(ok, True))
    check(len(saved) == 1, (mode, change, result, r.gated_stderr))
    if hook:
        check((root/'called').read_bytes().strip() == target, (mode, change, r.gated_stderr))
    check(r.git('-C sub rev-parse HEAD') == target, (mode, change))
    if change == 'detach':
        check(r.run('-C sub symbolic-ref -q HEAD').returncode == 1, mode)
    else:
        expected = 'peer' if change == 'attach' else branch
        check(r.git('-C sub symbolic-ref HEAD') == ('refs/heads/' + expected).encode(), (mode, change))
    if change in ('corrupt', 'checksum', 'split', 'shared', 'skip'):
        check_hook_index(root, admin, change)
    if change == 'pointer':
        check((root/'.git').samefile(root/'saved'), mode)
    elif change == 'index':
        check(not (admin/'index').exists() and (root/'saved').read_bytes().startswith(b'DIRC'), mode)
    elif change == 'staging':
        check(r.git('-C sub show :note') == b'staged', mode)
    elif change == 'unrelated':
        check((root/'note').read_bytes() == b'kept\n' and r.git('-C sub rev-parse peer') == target, mode)
    if ok:
        check(r.git('rev-parse :sub') == target, mode)
        check(r.git('show :.gitmodules') == (r.root/'.gitmodules').read_bytes().strip(), mode)
    else:
        check(saved == [image()], ('published disputed attachment', mode, change, result, r.gated_stderr))
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, change, result, r.errors))
    check(b'not supported by fori yet' not in r.gated_stderr and not list(r.root.rglob('*.lock')), mode)
    r.git('fsck --strict')
    r.git('-C sub fsck --strict')


def attachment_result_peers(base, trace, table, seed):
    for mode in ('default', 'branch', 'reuse', 'staged', 'existing', 'config', 'manifest'):
        changes = ['attach', 'pointer', 'index', 'staging', 'clean', 'corrupt', 'checksum']
        if mode in ('default', 'branch', 'reuse'):
            changes += ['detach', 'unrelated', 'split', 'shared', 'skip']
        else:
            changes += ['root', 'admin']
        for change in changes:
            attachment_result_peer(base, trace, table, seed, mode, change)


def registration_result_peer(base, trace, table, seed, mode, change):
    r = Repo(base/mode/change, FORI, trace, table, seed=seed)
    r.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    r.git('clone -q . ../source')
    admin = r.dot/'modules/lib'
    root = r.root/'sub'
    if mode == 'existing':
        admin.parent.mkdir()
        r.git('clone -q --separate-git-dir=.git/modules/lib ../source sub')
    r.git('branch other')
    seen = []

    def edit():
        seen.append(r.oid(':sub'))
        if change == 'pin':
            r.git('update-index --cacheinfo 160000,' + r.a + ',sub')
        elif change == 'mapping':
            r.git('update-index --force-remove .gitmodules')
        elif change == 'parent-index':
            (r.dot/'index').rename(r.root/'saved')
            (r.dot/'index').write_bytes(b'peer')
        elif change == 'manifest':
            with (r.root/'.gitmodules').open('ab') as file:
                file.write(b'# peer\n')
        elif change == 'config':
            r.git('config submodule.lib.url changed')
        elif change == 'parent':
            r.git('symbolic-ref HEAD refs/heads/other')
        elif change == 'head':
            r.git('-C sub update-ref HEAD ' + r.a)
        elif change == 'attach':
            r.git('-C sub update-ref --no-deref HEAD HEAD')
        elif change == 'pointer':
            (root/'.git').rename(r.root/'saved')
            shutil.copyfile(r.root/'saved', root/'.git')
        elif change == 'index':
            (admin/'index').rename(r.root/'saved')
            (admin/'index').write_bytes(b'peer\n')
        elif change == 'staging':
            (r.root/'note').write_bytes(b'keep')
            r.git('add note')
            (root/'note').write_bytes(b'staged')
            r.git('-C sub add note')
        else:
            check(change == 'clean', change)

    ok = change in ('clean', 'staging')
    command = '-c protocol.file.allow=always submodule add --name lib ../source sub'
    result = r.overlap(command, 'after-rename /.git/index', 'rev-parse HEAD', receipt=edit, pause_candidate=True,
                       success=(ok, True), expected_stdout=None if ok else b'')
    check(seen == [r.b], (mode, change, r.errors, r.gated_stderr))
    if change == 'parent-index':
        check((r.dot/'index').read_bytes() == b'peer', change)
        (r.root/'saved').replace(r.dot/'index')
    check(r.oid(':sub') == (r.a if change == 'pin' else r.b), change)
    check(r.git('-C sub rev-parse HEAD').decode() == (r.a if change == 'head' else r.b), change)
    check(r.git('config submodule.lib.url') == (b'changed' if change == 'config' else os.fsencode(r.base/'source')),
          (mode, change, r.git('config submodule.lib.url')))
    check(bool(r.git('ls-files .gitmodules')) == (change != 'mapping'), change)
    if change == 'manifest':
        check((r.root/'.gitmodules').read_bytes().endswith(b'# peer\n'), change)
    elif change == 'index':
        check((admin/'index').read_bytes() == b'peer\n', change)
        (r.root/'saved').replace(admin/'index')
    elif change == 'parent':
        check(r.git('symbolic-ref HEAD') == b'refs/heads/other', change)
    elif change == 'attach':
        check(r.run('-C sub symbolic-ref -q HEAD').returncode == 1, change)
    elif change == 'pointer':
        check(not (root/'.git').samefile(r.root/'saved'), change)
    elif change == 'staging':
        check(r.git('show :note') == b'keep' and r.git('-C sub show :note') == b'staged', change)
    check(not list(r.dot.rglob('*.lock')), change)
    r.git('fsck --strict')
    r.git('-C sub fsck --strict')
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, change, result, r.errors))
    if not ok:
        check(b'published submodule registration' in r.gated_stderr and b'not supported by fori yet' not in r.gated_stderr,
              (mode, change, r.gated_stderr))


def registration_result_peers(base, trace, table, seed):
    for mode in ('new', 'existing'):
        for change in ('pin', 'mapping', 'manifest', 'config', 'parent', 'head', 'attach', 'pointer', 'index',
                       'parent-index', 'staging', 'clean'):
            registration_result_peer(base, trace, table, seed, mode, change)


def attached_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    registration_result_peers(base/'published', trace, table, seed)
    attachment_result_peers(base/'result', trace, table, seed)
    for mode in ('reuse', 'clone', 'branch'):
        for phase in ('visible', 'locked'):
            changes = ['file', 'stage' if phase == 'visible' else 'index', 'attach', 'config', 'unchanged']
            if mode == 'branch':
                changes += ['remote', 'local']
            if phase == 'locked':
                changes += ['pointer', 'unrelated']
            for change in changes:
                case = phase + '-' + change
                attached_peer(base/mode/case, trace, table, seed, mode, case)


def registration_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    for veto in (False, True):
        for target in ('.gitmodules', '.gitmodules.lock', '.git/config.lock', '.git/index.lock'):
            registration_hook(base/'hook'/str(veto)/target, trace, table, target, veto, seed)
    for tracked in (False, True):
        for case in ('early-config', 'early-index', 'early-manifest', 'early-head',
                     'manifest', 'config', 'index', 'manifest-draft', 'config-draft', 'index-draft',
                     'head', 'parent', 'late-config', 'late-manifest', 'late-draft', 'late-index',
                     'late-head', 'late-child', 'existing-head', 'existing-attach', 'existing-config',
                     'published-manifest', 'published-config', 'unrelated',
                     *(('replace', 'existing-replace') if tracked else ('exclusive',))):
            registration_peer(base/str(tracked)/case, trace, table, case, tracked, seed)


def sync_peer(base, trace, table, action, case, seed):
    r = Repo(base, FORI, trace, table, seed=seed)
    manifest = r.root/'.gitmodules'
    parent = r.dot/'config'
    child = r.dot/'modules/sub/config'
    draft = {'manifest-draft': r.root/'.gitmodules.lock', 'empty-manifest': r.root/'.gitmodules.lock',
             'parent-draft': r.dot/'config.lock', 'empty-config': child.with_name('config.lock'),
             'late-draft': child.with_name('config.lock')}.get(case)
    command = {'sync': 'sync --recursive', 'set-url': 'set-url sub ../changed',
               'set-branch': 'set-branch -b topic sub'}[action]
    check(r.git('-C sub rev-parse --show-ref-format') == seed.env['GIT_DEFAULT_REF_FORMAT'].encode(), case)
    gate = 'after-create modules/sub/config.lock'
    if case == 'populate':
        (r.root/'sub/.git').rename(base/'pointer')
        gate = 'after-create /.git/config.lock'
    if case.startswith('inactive-'):
        r.git('config submodule.sub.active false')
    if action == 'set-branch' or case == 'empty-manifest' or case.startswith('inactive-'):
        gate = 'after-create /.gitmodules.lock'
    nested = case.startswith('nested-')
    peer_index = child.with_name('index') if nested else r.dot/'index'
    if case in ('refresh', 'nested-refresh'):
        os.utime(r.root/('sub/one' if nested else 'one'), (1700000000, 1700000000))
    initial = peer_index.stat().st_ino
    if case == 'private':
        manifest.chmod(0o600)
    if case.startswith('late-'):
        gate = 'after-rename /.git/config'
    saved = []

    def image():
        paths = [manifest, parent, child, r.dot/'index', r.root/'sub/.git', child.with_name('index')]
        if draft:
            paths.append(draft)
        return [(path, path.stat().st_ino, path.read_bytes()) for path in paths]

    def peer():
        if case == 'private':
            check(not (r.root/'.gitmodules.lock').stat().st_mode & 0o077, 'public manifest draft')
        if case.startswith('late-'):
            check(b'changed' in parent.read_bytes() and b'changed' not in child.read_bytes(), 'not between configs')
        if draft:
            with draft.open('r+b') as out:
                out.write(b'# peer\n')
        elif case in ('manifest', 'parent', 'child', 'late-child'):
            with {'manifest': manifest, 'parent': parent}.get(case, child).open('ab') as out:
                out.write(b'# peer\n')
        elif case == 'replace':
            shutil.copy2(manifest, base/'copy')
            (base/'copy').replace(manifest)
        elif case in ('head', 'child-head'):
            prefix = '-C sub ' if case == 'child-head' else ''
            r.git(prefix + 'symbolic-ref HEAD refs/heads/peer')
        elif case in ('index', 'inactive-index'):
            r.git('update-index --cacheinfo 160000,' + r.a + ',sub')
        elif case == 'staged-manifest':
            r.git('update-index --force-remove .gitmodules')
        elif case == 'inactive-config':
            r.git('config submodule.sub.active true')
        elif case in ('refresh', 'nested-refresh'):
            r.git(('-C sub ' if nested else '') + 'checkout -- one')
            check(peer_index.stat().st_ino != initial, 'missing peer index refresh')
        elif case == 'nested-link':
            r.git('-C sub update-index --add --cacheinfo 160000,' + r.a + ',nested')
        elif case == 'stage-other':
            (r.root/'one').write_bytes(b'peer\n')
            r.git('add one')
        elif case == 'populate':
            (base/'pointer').rename(r.root/'sub/.git')
        elif case == 'gitfile':
            (r.root/'sub/.git').write_bytes(b'gitdir: ../.git/modules/other\n')
        elif case in ('unrelated', 'private'):
            r.git('update-ref refs/heads/unrelated HEAD^')
        else:
            raise AssertionError(case)
        saved.append(image())

    result = r.overlap('submodule ' + command, gate, 'rev-parse HEAD', pause_candidate=True,
                       receipt=peer, success=(case in ('unrelated', 'private', 'refresh', 'nested-refresh', 'stage-other'), True))
    check(len(saved) == 1 and not result[1], ('missed sync gate', case, result, r.errors))
    if case == 'private':
        check(not result[0] and not manifest.stat().st_mode & 0o077, 'public manifest')
        check(r.git('config -f .gitmodules submodule.sub.branch') == b'topic', 'missing branch edit')
    elif case in ('refresh', 'nested-refresh', 'stage-other'):
        check(not result[0] and all(b'changed' in p.read_bytes() for p in (manifest, parent, child)), (case, result))
        check(saved[0][3:] == image()[3:], 'overwrote peer index or pointer')
    elif case == 'unrelated':
        check(not result[0] and all(b'changed' in p.read_bytes() for p in (parent, child)), ('sync control', result))
        check(r.oid('unrelated') == r.b, 'lost unrelated ref')
    else:
        check(result[0] == 128 and saved[0] == image(), ('partial sync', action, case, result))
        if draft:
            draft.unlink()
    check(not r.errors and not list(r.dot.rglob('*.lock')) and not (r.root/'.gitmodules.lock').exists(),
          ('sync lock', case, r.errors))
    r.git('fsck --full --strict')
    r.git('--git-dir=.git/modules/sub fsck --full --strict')


def sync_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    seed.git('clone -q . ../origin')
    seed.git('-c protocol.file.allow=always submodule add -q ../origin sub')
    seed.git('commit -qm register')
    seed.git('branch peer HEAD')
    seed.git('-C sub branch peer HEAD')
    for case in ('empty-manifest', 'replace', 'private'):
        sync_peer(base/'branch'/case, trace, table, 'set-branch', case, seed)
    for action in ('set-url', 'sync'):
        if action == 'sync':
            seed.git('config -f .gitmodules submodule.sub.url ../changed')
            for case in ('nested-refresh', 'nested-link'):
                sync_peer(base/action/case, trace, table, action, case, seed)
        else:
            for case in ('manifest-draft', 'empty-manifest', 'inactive-index', 'inactive-config'):
                sync_peer(base/action/case, trace, table, action, case, seed)
        for case in ('parent-draft', 'empty-config', 'manifest', 'replace', 'parent', 'child', 'head',
                     'child-head', 'index', 'gitfile', 'populate', 'late-child', 'late-draft', 'unrelated',
                     'refresh', 'stage-other', 'staged-manifest'):
            sync_peer(base/action/case, trace, table, action, case, seed)


def initial_peer(base, trace, table, seed, staged, case):
    r = Repo(base, FORI, trace, table, seed=seed)
    root = r.root/'sub'
    admin = r.dot/'modules/sub'
    command = '-c protocol.file.allow=always submodule update --ref-format=' + seed.env['GIT_DEFAULT_REF_FORMAT'] + ' '
    if staged:
        command += '--single-branch '
    offline = '--git-dir=.git/modules/sub --work-tree=sub '
    phase, change = case.split('-')
    alternate = admin/'objects/info/alternates'
    pool = seed.base/'origin'
    if change in ('borrow', 'replace', 'rewrite'):
        command += '--reference ' + shlex.quote(str(pool)) + ' '
    saved = []

    def image(paths):
        return [(path.stat().st_ino, path.read_bytes()) if path.is_file() else None for path in paths]

    if phase == 'blocked':
        root.mkdir(exist_ok=True)
        (root/'one').write_bytes(b'peer\n')
        paths = [root/'one', r.dot/'config', r.dot/'index', r.root/'.gitmodules']
        before = image(paths)
        result = r.run(command + '--require-init sub', exe=FORI)
        check(result.returncode == 1 and b'not an empty directory' in result.stderr
              and image(paths) == before and not admin.exists()
              and list(root.iterdir()) == [root/'one'], (case, result.returncode))
        r.git('fsck --full --strict')
        return

    point = 'after-rename modules/sub/config' if staged else 'after-rename sub/.git'
    if phase == 'admin':
        point = 'after-exclusive modules/sub'
    if phase == 'locked':
        point = 'after-create modules/sub/index.lock'

    def state():
        paths = [r.dot/'config', r.dot/'index', root/'.git', root/'one', root/'two', root/'peer', admin/'index',
                 alternate]
        # The ordinary clone still owns config.lock while relativizing the gitfile.
        if staged or phase == 'locked':
            paths.append(admin/'config')
        return (image(paths), r.git(offline + 'symbolic-ref HEAD'), r.git(offline + 'rev-parse HEAD'))

    def edit():
        check(r.git(offline + 'rev-parse --show-ref-format') == seed.env['GIT_DEFAULT_REF_FORMAT'].encode(), case)
        check(not (root/'one').exists() and not (admin/'index').exists(), 'not before first checkout')
        if phase == 'admin':
            check(not (root/'.git').exists(), 'already connected staged checkout')
        if change == 'stage':
            r.git(offline + 'update-index --add --cacheinfo 100644,' + r.git('rev-parse :one').decode() + ',peer')
        elif change == 'index':
            shutil.copyfile(seed.base/'origin/.git/index', admin/'index')
        elif change == 'file':
            (root/'one').write_bytes(b'peer\n')
        elif change == 'extra':
            (root/'peer').write_bytes(b'peer\n')
        elif change == 'config':
            r.git(offline + 'config test.owner peer')
        elif change == 'pointer':
            shutil.copyfile(root/'.git', base/'copy')
            (base/'copy').replace(root/'.git')
        elif change == 'introduce':
            check(not alternate.exists(), 'unexpected alternate')
            alternate.parent.mkdir(exist_ok=True)
            alternate.write_text(str(pool/'.git/objects') + '\n')
        elif change in ('borrow', 'replace', 'rewrite'):
            check(alternate.read_text().splitlines() == [str(pool/'.git/objects')], 'missing borrowed store')
            if change == 'replace':
                shutil.copyfile(alternate, base/'replacement')
                (base/'replacement').replace(alternate)
            elif change == 'rewrite':
                alternate.write_bytes(alternate.read_bytes() + b'\n')
        elif change in ('attach', 'unrelated'):
            r.git(offline + 'branch peer HEAD')
            if change == 'attach':
                r.git(offline + 'symbolic-ref HEAD refs/heads/peer')
        elif change != 'unchanged':
            raise AssertionError(change)
        saved.append(state())

    ok = change in ('unchanged', 'unrelated', 'borrow')
    result = r.overlap(command + '--init sub', point, 'rev-parse :sub', pause_candidate=True, receipt=edit,
                       held=['modules/sub/index.lock'] if phase == 'locked' else [], success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
    if ok:
        check(r.git('-C sub rev-parse HEAD') == r.git('rev-parse :sub') and
              r.git('-C sub rev-parse --abbrev-ref HEAD') == b'HEAD' and
              (root/'one').read_bytes() == b'one\n' and (root/'two').read_bytes() == b'two\n', case)
        if change == 'unrelated':
            check(r.git('-C sub rev-parse peer') == r.git('rev-parse :sub'), 'lost unrelated branch')
    else:
        check(saved == [state()], ('changed initial checkout', case))
    check(not list(r.root.rglob('*.lock')), ('checkout lock', case))
    r.git('fsck --full --strict')
    r.git((offline if phase == 'admin' else '-C sub ') + 'fsck --full --strict')


def recursive_pool_peer(base, trace, table, seed, staged, locked, change):
    r = Repo(base, FORI, trace, table, seed=seed)
    r.git('clone -q ../repo ../pool')
    r.git('clone -q ../repo ../other')
    pool = base/'pool'
    link = base/'reference'
    link.symlink_to('pool')
    command = '-c protocol.file.allow=always submodule update --init --recursive --reference ../reference '
    if staged:
        command += '--single-branch '
    admin = r.dot/'modules/sub'
    point = 'after-create modules/sub/index.lock' if locked else 'after-rename /.git/config'
    saved = []

    def state():
        return (os.readlink(link), (pool/'.git/objects').stat().st_ino, (r.dot/'index').read_bytes())

    def edit():
        check(admin.exists() == locked and not (r.root/'sub/one').exists(), 'wrong recursive clone boundary')
        if change == 'redirect':
            link.unlink()
            link.symlink_to('other')
        elif change == 'replace':
            (pool/'.git/objects').rename(base/'saved')
            shutil.copytree(base/'saved', pool/'.git/objects')
        else:
            r.git('-C ../pool branch unrelated HEAD')
        saved.append(state())

    ok = change == 'unrelated'
    result = r.overlap(command + 'sub', point, 'rev-parse :sub', pause_candidate=True, receipt=edit,
                       held=['modules/sub/index.lock'] if locked else [], success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors and saved == [state()], (change, result, r.errors))
    check(not list(r.root.rglob('*.lock')), 'recursive reference lock')
    if ok:
        check(r.git('-C sub rev-parse HEAD') == r.git('rev-parse :sub'), 'missing pin')
        check(r.git('-C ../pool rev-parse unrelated') == r.git('rev-parse HEAD'), 'lost pool branch')
    else:
        check(admin.exists() == locked and not (admin/'index').exists() and not (r.root/'sub/one').exists(),
              'published after reference change')
    r.git('fsck --full --strict')
    r.git('-C ../pool fsck --full --strict')


def init_peer(base, trace, table, seed, mode, case):
    r = Repo(base/mode/case, FORI, trace, table, seed=seed)
    nested = mode == 'nested'
    admin = r.dot/'modules/parent' if nested else r.dot
    root = r.root/'middle' if nested else r.root
    config = admin/'config'
    manifest = root/'.gitmodules'
    args = '-C middle ' if nested else ''
    command = 'submodule init'
    if mode == 'helper':
        command = 'submodule--helper init -- sub'
    elif mode in ('update', 'nested'):
        command = '-c protocol.file.allow=always submodule update --init --recursive'
    lock = ('modules/parent/' if nested else '/.git/') + 'config.lock'
    gate = 'after-create ' + lock
    if case.startswith('published'):
        gate = 'after-rename ' + lock[:-5]
    saved = []

    def state():
        files = (config, manifest, admin/'index', r.dot/'index', r.root/'.gitmodules')
        return [(path.stat().st_ino, path.read_bytes()) for path in files]

    def edit():
        if case == 'clean':
            check(not (admin/'config.lock').stat().st_mode & 0o077, 'init draft is not private')
        if case in ('config', 'published'):
            with config.open('ab') as f:
                f.write(b'\n[peer]\n\tvalue = keep\n')
        elif case in ('replace', 'published-replace'):
            (admin/'copy').write_bytes(config.read_bytes())
            (admin/'copy').replace(config)
        elif case == 'manifest':
            r.git(args + 'config -f .gitmodules submodule.sub.url ../changed')
        elif case == 'pin':
            r.git(args + 'update-index --cacheinfo 160000,' + r.a + ',sub')
        elif case == 'branch':
            r.git(args + 'branch peer HEAD')
            r.git(args + 'symbolic-ref HEAD refs/heads/peer')
        elif case in ('outer-pin', 'published-outer-pin'):
            r.git('update-index --cacheinfo 160000,' + r.a + ',middle')
        elif case == 'outer-manifest':
            r.git('config -f .gitmodules submodule.parent.url ../changed')
        elif case in ('pointer', 'published-pointer'):
            (root/'copy').write_bytes((root/'.git').read_bytes())
            (root/'copy').replace(root/'.git')
        elif case == 'unrelated':
            r.git(args + 'branch peer HEAD')
        elif case == 'ordinary':
            (root/'extra').write_bytes(b'keep')
            r.git(args + 'add extra')
        saved.append(state())

    ok = case in ('clean', 'ordinary', 'unrelated')
    held = [] if case.startswith('published') else [lock if nested else 'config.lock']
    result = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=edit,
                       held=held, success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors, r.gated_stderr))
    if ok:
        check(r.git(args + 'config submodule.sub.active') == b'true', case)
        check(r.git(args + 'config submodule.sub.url') == r.git(args + 'config -f .gitmodules submodule.sub.url'), case)
        if case == 'ordinary':
            check(r.git(args + 'show :extra') == b'keep', case)
        if mode in ('update', 'nested'):
            check(r.git(args + '-C sub rev-parse HEAD').decode() == r.b, case)
    else:
        check(saved == [state()], (mode, case, 'disputed registration changed'))
        check(not (admin/'modules/sub').exists() and not (root/'sub/.git').exists(), case)
        check(b'registered for path' not in r.gated_stderr, case)
    check(not list(r.dot.rglob('*.lock')), case)
    r.git('fsck --strict')
    if nested:
        r.git('-C middle fsck --strict')


def checkout_parent_peer(base, trace, table, seed, mode, phase, change):
    r = Repo(base/mode/phase/change, FORI, trace, table, seed=seed)
    nested = mode in ('nested', 'recursive', 'moving')
    if mode == 'moving':
        r.git('-C middle checkout -q HEAD^')
    parent = r.root/'middle' if nested else r.root
    admin = r.dot/'modules/parent' if nested else r.dot
    child = parent/'sub'
    index = admin/'modules/sub/index'
    command = '-c protocol.file.allow=always submodule update --init --recursive --ref-format=' + ('reftable' if table else 'files')
    if mode == 'staged':
        command += ' --single-branch'
    gate = 'after-create modules/sub/index.lock'
    if phase == 'connect':
        gate = 'after-rename sub/.git' if mode == 'direct' else 'after-rename modules/sub/config'
    elif phase == 'admin':
        gate = 'after-exclusive modules/sub'
    elif phase == 'register':
        # The first config reservation belongs to reconnect, before checkout.
        gate = 'after-create modules/parent/index.lock'
    saved = []

    def state():
        paths = [r.dot/'index', r.dot/'config', r.root/'.gitmodules', admin/'index', admin/'config',
                 parent/'.gitmodules', parent/'.git', index, child/'one', child/'two']
        return [(p.stat().st_ino, p.read_bytes()) if p.is_file() else None for p in paths]

    def edit():
        check(not (child/'one').exists(), (mode, phase, 'checkout already ran'))
        if change == 'pin':
            r.git('update-index --cacheinfo 160000,' + r.a + (',middle' if nested else ',sub'))
        elif change == 'manifest':
            r.git('config -f .gitmodules submodule.peer.path other')
        elif change == 'config':
            r.git('config peer.kept yes')
        elif change == 'branch':
            r.git('branch other HEAD')
            r.git('symbolic-ref HEAD refs/heads/other')
        elif change == 'replace':
            shutil.copyfile(admin/'config', r.base/'copy')
            (r.base/'copy').replace(admin/'config')
        elif change == 'inner':
            r.git('-C middle update-index --cacheinfo 160000,' + r.a + ',sub')
        elif change == 'pointer':
            shutil.copyfile(parent/'.git', r.base/'copy')
            (r.base/'copy').replace(parent/'.git')
        elif change == 'unrelated':
            r.git('branch other HEAD')
        saved.append(state())

    ok = change == 'unrelated'
    next_gate = ('modules/parent/config.lock', edit) if phase == 'register' else None
    result = r.overlap(command, gate, 'rev-parse HEAD', pause_candidate=True, receipt=None if next_gate else edit,
                       next_gate=next_gate, success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, phase, change, result, r.errors, r.gated_stderr))
    if ok:
        path = 'middle/sub' if nested else 'sub'
        check(r.git('-C ' + path + ' rev-parse HEAD').decode() == r.b and (child/'one').exists(), mode)
        r.git('-C ' + path + ' fsck --strict')
    else:
        check(saved == [state()], (mode, phase, change, 'peer or checkout changed'))
        if change == 'branch':
            check(r.git('symbolic-ref HEAD') == b'refs/heads/other', mode)
        if phase == 'register':
            check(not (admin/'modules/sub').exists(), 'published descendant after parent changed')
        if phase == 'admin':
            check(not (child/'.git').exists(), 'connected disputed admin')
    check(not list(r.dot.rglob('*.lock')), (mode, phase, change))
    r.git('fsck --strict')
    if nested:
        r.git('-C middle fsck --strict')


def checkout_parent_peers(base, trace, table, seed, outer):
    retained = Repo(base/'offline', FORI, trace, table, seed=seed)
    retained.env['GIT_DEFAULT_REF_FORMAT'] = seed.env['GIT_DEFAULT_REF_FORMAT']
    retained.git('-c protocol.file.allow=always submodule update --init -q sub')
    retained.git('submodule deinit -q -f sub')
    recursive = Repo(base/'recursive-seed', FORI, trace, table, seed=outer)
    recursive.git('submodule deinit -q -f middle')
    shutil.rmtree(recursive.dot/'modules/parent')
    for mode, source in [('direct', seed), ('staged', seed), ('retained', retained),
                         ('nested', outer), ('recursive', recursive), ('moving', outer)]:
        phases = ['locked']
        if mode in ('direct', 'staged', 'retained'):
            phases.append('connect')
        if mode == 'staged':
            phases.append('admin')
        if mode in ('recursive', 'moving'):
            phases.append('register')
        for phase in phases:
            changes = ['pin', 'manifest', 'config', 'unrelated']
            if mode in ('nested', 'recursive', 'moving'):
                changes.extend(('inner', 'pointer'))
            if phase == 'locked':
                changes.extend(('replace', 'branch'))
            for change in changes:
                checkout_parent_peer(base, trace, table, source, mode, phase, change)


def init_peers(base, trace, table, seed):
    outer = Repo(base/'outer', FORI, trace, table)
    outer.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    outer.git('-c protocol.file.allow=always submodule add -q --name parent ' + shlex.quote(str(seed.root)) + ' middle')
    outer.git('commit -qm register')
    checkout_parent_peers(base/'checkout', trace, table, seed, outer)
    for mode in ('init', 'helper', 'update', 'nested'):
        cases = ['config', 'replace', 'manifest', 'pin', 'branch', 'unrelated', 'clean']
        if mode in ('init', 'helper'):
            cases.append('ordinary')
        else:
            cases.extend(('published', 'published-replace'))
        if mode == 'nested':
            cases.extend(('outer-pin', 'outer-manifest', 'pointer', 'published-outer-pin', 'published-pointer'))
        for case in cases:
            init_peer(base, trace, table, outer if mode == 'nested' else seed, mode, case)


def initial_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    seed.git('clone -q . ../origin')
    seed.git('config -f .gitmodules submodule.sub.path sub')
    seed.git('config -f .gitmodules submodule.sub.url ' + (seed.base/'origin').as_uri())
    seed.git('add .gitmodules')
    seed.git('update-index --add --cacheinfo 160000,' + seed.b + ',sub')
    seed.git('commit -qm register')
    init_peers(base/'init', trace, table, seed)
    for staged, locked in ((False, False), (True, False), (True, True)):
        for change in ('redirect', 'replace', 'unrelated'):
            recursive_pool_peer(base/'pools'/str(staged)/str(locked)/change, trace, table, seed, staged, locked, change)
    for change in ('introduce', 'replace', 'rewrite'):
        initial_peer(base/'admin'/change, trace, table, seed, True, 'admin-' + change)

    # A manifest depth recommendation must not bypass partial-history reference preflight.
    r = Repo(base/'recommended', FORI, trace, table, seed=seed)
    r.git('config -f .gitmodules submodule.sub.shallow true')
    paths = [r.root/'.gitmodules', r.dot/'config', r.dot/'index']
    original = [(p.stat().st_ino, p.read_bytes()) for p in paths]
    args = '-c protocol.file.allow=always submodule update --init --single-branch --reference ' + shlex.quote(str(seed.base/'origin'))
    result = r.run(args, exe=FORI)
    check(result.returncode == 128 and b'shallow' in result.stderr, 'accepted shallow reference')
    check(original == [(p.stat().st_ino, p.read_bytes()) for p in paths] and not (r.dot/'modules/sub').exists()
          and not (r.root/'sub/.git').exists() and not list(r.root.rglob('*.lock')), 'published shallow reference')
    result = r.run(args + ' --no-recommend-shallow', exe=FORI)
    check(result.returncode == 0 and r.git('-C sub rev-parse HEAD') == r.git('rev-parse :sub'), 'reference retry')
    r.git('-C sub fsck --full --strict')
    for staged in (False, True):
        for case in ('blocked-file', 'link-file', 'link-extra', 'link-stage', 'link-attach', 'link-unchanged',
                     'locked-file', 'locked-extra', 'locked-index', 'locked-attach', 'locked-pointer',
                     'locked-config', 'locked-unrelated', 'locked-unchanged'):
            initial_peer(base/str(staged)/case, trace, table, seed, staged, case)
        for phase in ('link', 'locked'):
            for change in ('introduce', 'borrow', 'replace', 'rewrite'):
                case = phase + '-' + change
                initial_peer(base/str(staged)/case, trace, table, seed, staged, case)


def retained_peer(base, trace, table, seed, case):
    r = Repo(base/case, FORI, trace, table, seed=seed)
    root = r.root/'sub'
    admin = r.dot/'modules/sub'
    index = admin/'index'
    offline = '--git-dir=.git/modules/sub --work-tree=sub '
    check(r.git(offline + 'rev-parse --show-ref-format') == seed.env['GIT_DEFAULT_REF_FORMAT'].encode(), case)
    command = '-c protocol.file.allow=always submodule update --init --force sub'

    def image(path):
        return (path.stat().st_ino, path.read_bytes()) if path.exists() else None

    def state():
        symbolic = r.run(offline + 'symbolic-ref -q HEAD')
        check(symbolic.returncode == (0 if symbolic.stdout else 1), (case, symbolic.stderr))
        return (image(index), image(admin/'config'), image(root/'.git'), image(root/'one'),
                image(root/'peer'), r.git(offline + 'rev-parse HEAD'), symbolic.stdout)

    if case in ('staged', 'deleted', 'special'):
        if case == 'staged':
            r.git(offline + 'update-index --add --cacheinfo 100644,' + r.git(offline + 'rev-parse HEAD:one').decode() + ',new')
        elif case == 'deleted':
            r.git(offline + 'update-index --force-remove one')
        else:
            r.git(offline + 'update-index --skip-worktree one')
        before = state(), image(r.dot/'config')
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and (state(), image(r.dot/'config')) == before, (case, result.returncode))
    else:
        clean = index.read_bytes()
        r.git(offline + 'update-index --force-remove one')
        staged = index.read_bytes()
        index.write_bytes(clean)
        saved = []
        phase, change = case.split('-')
        tracking = 'reftable/tables.list' if table else 'refs/remotes/origin/main'
        point = {'init': 'after-create /.git/config.lock', 'connect': 'after-rename modules/sub/config',
                 'fetch': 'rename modules/sub/' + tracking, 'checkout': 'after-create modules/sub/index.lock'}[phase]

        def edit():
            if change == 'stage':
                r.git(offline + 'update-index --force-remove one')
            elif change == 'index':
                index.write_bytes(staged)
            elif change == 'replace':
                draft = admin/'peer-index'
                draft.write_bytes(clean)
                draft.replace(index)
            elif change == 'file':
                (root/'one').write_bytes(b'peer bytes\n')
            elif change == 'extra':
                (root/'peer').write_bytes(b'untracked\n')
            elif change == 'config':
                r.git(offline + 'config test.owner peer')
            elif change == 'attach':
                r.git(offline + 'branch peer HEAD')
                r.git(offline + 'symbolic-ref HEAD refs/heads/peer')
            elif change == 'pointer':
                dot = root/'.git'
                tmp = root/'alternate'
                tmp.write_bytes(dot.read_bytes())
                tmp.replace(dot)
            saved.append(state())

        ok = change == 'unchanged'
        result = r.overlap(command, point, 'rev-parse :sub', pause_candidate=True, receipt=edit,
                           held=['modules/sub/index.lock'] if phase == 'checkout' else [], success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
        if ok:
            check(r.git('-C sub rev-parse HEAD') == r.git('rev-parse :sub') and
                  (root/'one').read_bytes() == r.git('show :one') + b'\n', case)
        else:
            check(saved == [state()] and not (root/'two').exists(), (case, 'changed retained checkout'))
    check(not list(r.dot.rglob('*.lock')) and not (root/'.git.lock').exists(), case)
    r.git('fsck --strict')
    r.git(offline + 'fsck --strict')
    print('PASS retained submodule peer', table, case, flush=True)


def retained_pool_peer(base, trace, table, seed, phase, change):
    case = 'pool-' + phase + '-' + change
    r = Repo(base/case, FORI, trace, table, seed=seed)
    admin = r.dot/'modules/sub'
    root = r.root/'sub'
    alternate = admin/'objects/info/alternates'
    r.git('init -q --bare ../pool')
    pool = r.base/'pool/objects'
    data = (str(pool) + '\n').encode()
    if change != 'introduce':
        alternate.write_bytes(data)
    command = '-c protocol.file.allow=always submodule update --init --force sub'

    def image(path):
        return (path.stat().st_ino, path.read_bytes()) if path.exists() else None

    def state():
        return (image(alternate), image(admin/'index'), image(admin/'config'), image(root/'.git'),
                pool.stat().st_ino, image(pool/'info/alternates'), image(r.dot/'config'))

    if phase == 'before':
        if change == 'missing':
            alternate.write_bytes(data.rstrip() + b'/absent\n')
        elif change == 'chain':
            (pool/'info/alternates').write_bytes((str(r.dot/'objects') + '\n').encode())
        elif change == 'count':
            alternate.write_bytes(data * 65)
        elif change == 'large':
            alternate.write_bytes(b'#' * 65537)
        elif change == 'quoted':
            alternate.write_bytes(b'"' + data.rstrip() + b'"\n')
        elif change == 'link':
            alternate.rename(admin/'original')
            alternate.symlink_to(admin/'original')
        elif change == 'stage':
            r.git('--git-dir=.git/modules/sub --work-tree=sub update-index --force-remove one')
        before = state()
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and before == state() and not (root/'one').exists(), case)
        check(not list(r.dot.rglob('*.lock')), case)
        return

    saved = []

    def edit():
        if change == 'introduce':
            alternate.write_bytes(data)
        elif change == 'rewrite':
            alternate.write_bytes(data + b'# peer\n')
        elif change == 'replace':
            draft = admin/'peer'
            draft.write_bytes(data)
            draft.replace(alternate)
        elif change == 'swap':
            pool.rename(r.base/'saved')
            pool.mkdir()
        elif change == 'chain':
            (pool/'info/alternates').write_bytes((str(r.dot/'objects') + '\n').encode())
        elif change == 'unrelated':
            (pool/'info/peer').write_bytes(b'kept')
        saved.append(state())

    tracking = 'reftable/tables.list' if table else 'refs/remotes/origin/main'
    point = {'init': 'after-create /.git/config.lock', 'connect': 'after-rename modules/sub/config',
             'fetch': 'rename modules/sub/' + tracking, 'checkout': 'after-create modules/sub/index.lock'}[phase]
    ok = change == 'unrelated'
    result = r.overlap(command, point, 'rev-parse :sub', pause_candidate=True, receipt=edit,
                       held=['modules/sub/index.lock'] if phase == 'checkout' else [], success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
    if ok:
        check(r.git('-C sub rev-parse HEAD') == r.git('rev-parse :sub') and (root/'one').is_file(), case)
        check((pool/'info/peer').read_bytes() == b'kept' and alternate.read_bytes() == data, case)
    else:
        check(saved[0][:-1] == state()[:-1] and not (root/'one').exists(), (case, 'changed checkout'))
    check(not list(r.dot.rglob('*.lock')) and not (root/'.git.lock').exists(), case)
    r.git('fsck --strict')
    r.git('--git-dir=.git/modules/sub --work-tree=sub fsck --strict')


def retained_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    seed.git('clone -q . ../origin')
    seed.git('-c protocol.file.allow=always submodule add -q ../origin sub')
    seed.git('commit -qm register')
    seed.git('submodule deinit -q sub')
    for case in ('staged', 'deleted', 'special', 'init-stage', 'init-attach', 'init-config', 'init-unchanged',
                 'connect-stage', 'connect-file', 'connect-extra', 'connect-attach', 'connect-unchanged',
                 'checkout-index', 'checkout-replace', 'checkout-file', 'checkout-extra', 'checkout-attach',
                 'checkout-config', 'checkout-pointer', 'checkout-unchanged'):
        retained_peer(base, trace, table, seed, case)
    for change in ('missing', 'chain', 'link', 'stage', 'count', 'large', 'quoted'):
        retained_pool_peer(base, trace, table, seed, 'before', change)
    changes = ('introduce', 'replace', 'rewrite', 'swap', 'chain', 'unrelated')
    for phase in ('init', 'connect', 'checkout'):
        for change in changes:
            retained_pool_peer(base, trace, table, seed, phase, change)
    seed.git('-C ../origin commit --allow-empty -qm incoming')
    incoming = seed.git('-C ../origin rev-parse HEAD').decode()
    seed.git('update-index --cacheinfo 160000,' + incoming + ',sub')
    for case in ('fetch-file', 'fetch-stage', 'fetch-unchanged'):
        retained_peer(base, trace, table, seed, case)
    for change in changes:
        retained_pool_peer(base, trace, table, seed, 'fetch', change)


def ancestor_peer(base, trace, table, seed, moving, case):
    r = Repo(base/case, FORI, trace, table, seed=seed)
    root = r.root/'middle'
    admin = r.dot/'modules/parent'
    leaf = root/'deep/sub'
    child = admin/'modules/child'
    old = r.git('-C middle/deep/sub rev-parse HEAD')
    pin = r.git('rev-parse :middle')
    target = r.git('-C middle rev-parse ' + pin.decode() + ':deep/sub')
    check(old != target and not (leaf/'two').exists(), case)
    command = 'submodule update --recursive middle'

    def image(path):
        return (path.stat().st_ino, path.read_bytes()) if path.exists() else None

    def checkout():
        return (image(child/'index'), image(leaf/'one'), image(leaf/'two'),
                r.git('-C middle/deep/sub rev-parse HEAD'))

    if case == 'parent-lock':
        before = checkout(), image(admin/'index'), r.git('-C middle rev-parse HEAD')
        result = r.overlap(command, 'after-create modules/parent/index.lock',
                           '-C middle config -f .gitmodules submodule.child.update none', pause_candidate=True,
                           held=['modules/parent/index.lock'], success=(False, True))
        check(result == (128, 0) and not r.errors, (case, result, r.errors))
        check(before == (checkout(), image(admin/'index'), r.git('-C middle rev-parse HEAD')), case)
        check(r.git('-C middle config -f .gitmodules submodule.child.update') == b'none', case)
    elif case.startswith('hook-'):
        # A hook can reassign the gitlink between checkout of the parent and the leaf.
        hook = admin/'hooks/post-checkout'
        hook.parent.mkdir(exist_ok=True)
        action = {'hook-pin': 'git update-index --cacheinfo 160000,' + old.decode() + ',deep/sub',
                  'hook-config': 'git config submodule.child.update none',
                  'hook-manifest': 'git config -f .gitmodules submodule.child.update none',
                  'hook-attach': 'git symbolic-ref HEAD refs/heads/peer',
                  'hook-unrelated': 'echo kept >local'}[case]
        r.git('-C middle branch peer ' + pin.decode())
        hook.write_text('#!/bin/sh\nset -e\n' + action + '\necho done >called\n')
        hook.chmod(0o755)
        before = checkout()
        result = r.run(command, exe=FORI)
        check((root/'called').read_bytes() == b'done\n' and r.git('-C middle rev-parse HEAD') == pin, case)
        if case == 'hook-unrelated':
            check(result.returncode == 0 and (root/'local').read_bytes() == b'kept\n' and checkout()[-1] == target, case)
        else:
            check(result.returncode == 128 and checkout() == before, (case, result.returncode, result.stderr))
            if case == 'hook-pin':
                check(r.git('-C middle rev-parse :deep/sub') == old, case)
            elif case == 'hook-attach':
                check(r.git('-C middle symbolic-ref HEAD') == b'refs/heads/peer', case)
            else:
                config = 'config -f .gitmodules' if case == 'hook-manifest' else 'config'
                check(r.git('-C middle ' + config + ' submodule.child.update') == b'none', case)
    else:
        saved = []

        def state():
            return (checkout(), image(root/'.git'), image(admin/'index'), image(admin/'config'),
                    image(root/'.gitmodules'), image(admin/'objects/info/alternates'), root.stat().st_ino,
                    r.git('-C middle rev-parse HEAD'), r.run('-C middle symbolic-ref -q HEAD').stdout)

        def edit():
            check(r.git('-C middle rev-parse HEAD') == pin, case)
            if case == 'pin':
                r.git('-C middle update-index --cacheinfo 160000,' + old.decode() + ',deep/sub')
            elif case == 'config':
                r.git('-C middle config submodule.child.update none')
            elif case == 'manifest':
                r.git('-C middle config -f .gitmodules submodule.child.update none')
            elif case == 'attach':
                r.git('-C middle branch peer HEAD')
                r.git('-C middle symbolic-ref HEAD refs/heads/peer')
            elif case == 'pointer':
                (root/'new').write_bytes((root/'.git').read_bytes())
                (root/'new').replace(root/'.git')
            elif case == 'alternate':
                (admin/'objects/info/alternates').write_bytes((str(r.dot/'objects') + '\n').encode())
            elif case == 'directory':
                prior = r.root/'prior'
                root.rename(prior)
                root.mkdir()
                for path in prior.iterdir():
                    path.rename(root/path.name)
            elif case == 'unrelated':
                r.git('-C middle branch peer HEAD')
            saved.append(state())

        ok = case in ('unrelated', 'unchanged')
        point = 'after-create modules/child/index.lock'
        result = r.overlap(command, point, '-C middle rev-parse HEAD', receipt=edit, pause_candidate=True,
                           held=['modules/parent/modules/child/index.lock'], success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (moving, case, result, r.errors))
        if ok:
            check(checkout()[-1] == target and (leaf/'two').is_file(), case)
            if case == 'unrelated':
                check(r.git('-C middle rev-parse peer') == pin, case)
        else:
            check(saved == [state()] and not (leaf/'two').exists(), (case, 'changed disputed subtree'))
    check(not list(r.dot.rglob('*.lock')), case)
    r.git('fsck --strict')
    r.git('-C middle fsck --strict')
    r.git('-C middle/deep/sub fsck --strict')


def recursive_group_peer(base, trace, table, seed, moving, case):
    r = Repo(base/case, FORI, trace, table, seed=seed)
    left, right = 'middle', 'other'
    command = 'submodule update --recursive --init'
    old = r.git('-C other/deep/sub rev-parse HEAD')
    target = r.git('rev-parse :other')
    pin = r.git('-C other rev-parse ' + target.decode() + ':deep/sub')
    check(old != pin, case)

    def state(path, name):
        root = r.root/path
        admin = r.dot/'modules'/name
        files = (root/'.gitmodules', admin/'config', admin/'index', admin/'modules/child/index', root/'deep/sub/one')
        return ([(p.stat().st_ino, p.read_bytes()) for p in files], r.git('-C ' + path + ' rev-parse HEAD'),
                r.git('-C ' + path + '/deep/sub rev-parse HEAD'), (root/'deep/sub/two').exists())

    if case == 'preflight':
        r.git('-C other config submodule.child.update none')
        before = state(left, 'parent'), state(right, 'second')
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and before == (state(left, 'parent'), state(right, 'second')), case)
    else:
        saved = []

        def edit():
            if case == 'later':
                r.git('-C other config submodule.child.update none')
            elif case == 'pin':
                r.git('-C other update-index --cacheinfo 160000,' + old.decode() + ',deep/sub')
            elif case == 'finished':
                r.git('-C middle config submodule.child.update none')
            saved.append(state(right, 'second'))

        name = 'parent' if case == 'later' else 'second'
        lock = 'modules/' + name + '/modules/child/index.lock'
        ok = case in ('unchanged', 'finished')
        result = r.overlap(command, 'after-create ' + lock, '-C other rev-parse HEAD', receipt=edit,
                           pause_candidate=True, held=[lock], success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (moving, case, result, r.errors))
        check(r.git('-C middle/deep/sub rev-parse HEAD') == pin, case)
        if ok:
            check(r.git('-C other/deep/sub rev-parse HEAD') == pin and (r.root/'other/deep/sub/two').exists(), case)
            if case == 'finished':
                check(r.git('-C middle config submodule.child.update') == b'none', case)
        else:
            check(saved == [state(right, 'second')], (case, 'changed later subtree'))
    check(not list(r.dot.rglob('*.lock')), case)
    for path in ('.', left, right, 'middle/deep/sub', 'other/deep/sub'):
        r.git('-C ' + path + ' fsck --strict')


def incoming_chain_peer(base, trace, table, seed, stable, case):
    r = Repo(base/str(stable)/case, FORI, trace, table, seed=seed)
    command = '-c protocol.file.allow=always submodule update --recursive --init'
    parent = r.root/'first/part'
    leaf = parent/'deep/sub'
    admin = r.dot/'modules/first/modules/part'
    target = r.git('-C first rev-parse :part')
    if stable:
        r.git('-C first/part switch -qc keep')
    else:
        r.git('-C first/part switch -q --detach HEAD^')
    before = r.git('-C first rev-parse HEAD')
    sibling = r.git('-C first/sibling rev-parse HEAD')
    lock = admin/'config.lock'

    def state():
        files = (r.dot/'index', r.dot/'modules/first/index', r.root/'first/.gitmodules', admin/'index',
                 admin/'config', parent/'.git', parent/'.gitmodules', admin/'modules/sub/index', leaf/'one')
        return (r.git('-C first/part rev-parse HEAD'),
                [(p.stat().st_ino, p.read_bytes()) if p.is_file() else None for p in files])

    if case == 'preflight':
        lock.write_bytes(b'held')
        saved = state()
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and saved == state() and r.git('-C first rev-parse HEAD') == before
              and lock.read_bytes() == b'held', (stable, case, result.stderr))
        lock.unlink()
    else:
        phase, change = case.split('-')
        held = {'early': 'modules/first/index.lock', 'register': 'modules/first/modules/part/config.lock',
                'child': 'modules/first/modules/part/modules/sub/index.lock',
                'later': 'modules/first/modules/sibling/index.lock'}[phase]
        saved = []

        def edit():
            if change == 'pin':
                r.git('-C first update-index --cacheinfo 160000,' + r.a + ',part')
            elif change == 'outer':
                r.git('update-index --cacheinfo 160000,' + r.a + ',first')
            elif change == 'attach':
                r.git('-C first/part branch other HEAD')
                r.git('-C first/part symbolic-ref HEAD refs/heads/other')
            elif change == 'manifest':
                r.git('-C first config -f .gitmodules submodule.part.url ../changed')
            elif change == 'pointer':
                shutil.copyfile(parent/'.git', r.base/'copy')
                (r.base/'copy').replace(parent/'.git')
            elif change == 'config':
                shutil.copyfile(admin/'config', r.base/'copy')
                (r.base/'copy').replace(admin/'config')
            elif change == 'finished':
                r.git('-C first/part config peer.finished yes')
            elif change == 'clean':
                r.git('-C first/part branch other HEAD')
            saved.append(state())

        ok = change in ('clean', 'finished')
        result = r.overlap(command, 'after-create ' + held, 'rev-parse HEAD', pause_candidate=True, held=[held],
                           receipt=edit, success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (stable, case, result, r.errors, r.gated_stderr))
        check(b'not supported by fori yet' not in r.gated_stderr, case)
        if ok:
            check(r.git('-C first/part rev-parse HEAD') == target and (leaf/'one').is_file(), case)
            check(r.git('-C first/sibling rev-parse HEAD') == r.git('-C first rev-parse :sibling'), case)
            if stable:
                check(r.git('-C first/part symbolic-ref HEAD') == b'refs/heads/keep', case)
            if change == 'finished':
                check(r.git('-C first/part config peer.finished') == b'yes', case)
            r.git('-C first/part/deep/sub fsck --strict')
        else:
            # The first checkout itself publishes its index after the early gate.
            actual = state()
            if phase == 'early':
                check(saved[0][0] == actual[0] and saved[0][1][3:] == actual[1][3:], case)
            else:
                check(saved == [actual], (stable, case, 'disputed inputs changed'))
            if change == 'attach':
                check(r.git('-C first/part symbolic-ref HEAD') == b'refs/heads/other', case)
            if phase in ('early', 'register'):
                check(not (admin/'modules/sub').exists(), case)
            check(r.git('-C first/sibling rev-parse HEAD') == sibling, case)
    check(not list(r.dot.rglob('*.lock')), case)
    for args in ('', '-C first ', '-C first/part ', '-C first/sibling '):
        r.git(args + 'fsck --strict')


def incoming_chain_peers(base, trace, table, original):
    seed = Repo(base/'seed', FORI, trace, table, seed=original)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = original.env['GIT_DEFAULT_REF_FORMAT']
    seed.git('-C first -c protocol.file.allow=always submodule update -q --init')
    seed.git('-C first/sibling switch -q --detach HEAD^')
    seed.git('-C first commit --allow-empty -qm previous')
    for stable in (False, True):
        for case in ('preflight', 'early-config', 'early-pointer', 'register-pin', 'register-outer',
                     'register-attach', 'register-manifest', 'child-pin', 'child-outer', 'child-attach',
                     'child-config', 'child-pointer', 'child-clean', 'later-finished', 'later-pin'):
            incoming_chain_peer(base, trace, table, seed, stable, case)


def chain_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    for name in ('leaf', 'middle', 'layer'):
        seed.git('clone -q . ../' + name)
    for parent, name, path in (('middle', 'leaf', 'deep/sub'), ('layer', 'middle', 'part'),
                               ('layer', 'leaf', 'sibling'), ('repo', 'layer', 'first')):
        args = '-C ../' + parent
        seed.git(args + ' -c protocol.file.allow=always submodule add -q --name ' + path.split('/')[-1] + ' ' +
                 shlex.quote(str(seed.base/name)) + ' ' + path)
        seed.git(args + ' commit -qm register')
    incoming_chain_peers(base/'incoming', trace, table, seed)
    seed.git('-c protocol.file.allow=always submodule update --init --recursive -q')
    paths = ('first', 'first/part', 'first/part/deep/sub', 'first/sibling')
    for path in paths[2:]:
        seed.git('-C ' + path + ' switch -q --detach HEAD^')
    for path in reversed(paths[:2]):
        seed.git('-C ' + path + ' commit -qam previous')
    admins = ('modules/first', 'modules/first/modules/part', 'modules/first/modules/part/modules/sub',
              'modules/first/modules/sibling')
    for case in ('preflight', 'parent', 'middle', 'parent-pin', 'middle-pin', 'leaf', 'finished', 'active', 'clean',
                 'stable-pin', 'stable-config', 'stable-attach', 'stable-staged', 'stable-manifest', 'stable-clean'):
        r = Repo(base/case, FORI, trace, table, seed=seed)
        command = 'submodule update --recursive'
        if case.startswith('stable-'):
            target = r.git('rev-parse :first').decode()
            pin = r.git('-C first rev-parse ' + target + ':part').decode()
            r.git('-C first/part switch -qc keep ' + pin)

        def state(i):
            files = [r.dot/admins[i]/name for name in ('index', 'config')]
            files.append(r.root/paths[i]/('.gitmodules' if i < 2 else 'one'))
            return (r.git('-C ' + paths[i] + ' rev-parse HEAD').decode(), (r.root/paths[i]/'two').exists(),
                    [(f.stat().st_ino, f.read_bytes()) for f in files])

        if case in ('preflight', 'stable-staged', 'stable-manifest'):
            if case == 'stable-staged':
                r.git('-C first/part update-index --cacheinfo 160000,' + r.a + ',deep/sub')
            elif case == 'stable-manifest':
                r.git('-C first/part config -f .gitmodules submodule.sub.update none')
            else:
                r.git('-C first/part config submodule.sub.update none')
            before = [state(i) for i in range(4)]
            result = r.run(command, exe=FORI)
            check(result.returncode == 128 and before == [state(i) for i in range(4)], case)
        else:
            at = 3 if case in ('finished', 'active') else 2
            lock = admins[at] + '/index.lock'
            saved = []

            def edit():
                if case in ('parent', 'active'):
                    r.git('-C first config submodule.part.update none')
                elif case in ('middle', 'finished'):
                    r.git('-C first/part config -f .gitmodules submodule.sub.update none')
                elif case == 'parent-pin':
                    r.git('-C first update-index --cacheinfo 160000,' + r.a + ',part')
                elif case in ('middle-pin', 'stable-pin'):
                    r.git('-C first/part update-index --cacheinfo 160000,' + r.a + ',deep/sub')
                elif case == 'stable-config':
                    r.git('-C first/part config submodule.sub.update none')
                elif case == 'stable-attach':
                    r.git('-C first/part branch peer HEAD')
                    r.git('-C first/part symbolic-ref HEAD refs/heads/peer')
                elif case == 'leaf':
                    r.git('-C first/part/deep/sub config peer.value kept')
                saved.extend(state(i) for i in range(4))

            ok = case in ('finished', 'clean', 'stable-clean')
            result = r.overlap(command, 'after-create ' + lock, 'rev-parse HEAD', receipt=edit,
                               pause_candidate=True, held=[lock], success=(ok, True))
            check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
            if ok:
                check(state(2)[0] == state(3)[0] == r.b and state(2)[1] and state(3)[1], case)
                if case == 'finished':
                    check(saved[1] == state(1), case)
            else:
                check(saved == [state(i) for i in range(4)], (case, 'changed disputed subtree'))
                check(state(at)[0] == r.a and not state(at)[1], case)
        if case.startswith('stable-'):
            expected = b'refs/heads/peer' if case == 'stable-attach' else b'refs/heads/keep'
            check(r.git('-C first/part symbolic-ref HEAD') == expected, case)
        check(not list(r.dot.rglob('*.lock')), case)
        for path in ('.', *paths):
            r.git('-C ' + path + ' fsck --strict')


def cached_peer(base, trace, table, seed, mode, case, force=False):
    r = Repo(base/(mode + '-' + case), FORI, trace, table, seed=seed)
    command = 'submodule update --remote --no-fetch'
    if mode != 'direct':
        command += ' --recursive'
    middle = '-C middle '
    leaf = '-C middle/deep/sub '
    tracking = 'refs/remotes/origin/HEAD'
    parent = r.git(middle + 'rev-parse ' + tracking)
    target = r.git(leaf + 'rev-parse ' + tracking)
    old = r.git(leaf + 'rev-parse HEAD')
    check(parent == r.git('rev-parse :middle') and target != old, case)
    if mode == 'stable':
        r.git(middle + 'switch -q --detach ' + parent.decode())
    if force:
        command += ' --force'
        r.git(middle + 'switch -qc main-peer')
        r.git(leaf + 'update-ref refs/remotes/origin/main-peer ' + target.decode())
        (r.root/'middle/deep/sub/one').write_bytes(b'inspected')
    admin = r.dot/'modules/parent'
    child = admin/'modules/child'

    def state():
        files = (admin/'index', child/'index', admin/'config', r.root/'middle/.gitmodules', r.root/'middle/deep/sub/one')
        return ([(p.stat().st_ino, p.read_bytes()) for p in files], (r.root/'middle/deep/sub/two').exists(),
                [(r.git(args + 'rev-parse HEAD'), r.git(args + 'symbolic-ref ' + tracking),
                  r.git(args + 'rev-parse ' + tracking)) for args in (middle, leaf)])

    if case in ('missing', 'inherit', 'changed-url', 'tree'):
        if case == 'tree':
            r.git(leaf + 'update-ref refs/remotes/origin/not-commit HEAD^{tree}')
            r.git(middle + 'config submodule.child.branch not-commit')
        elif case == 'changed-url':
            r.git(middle + 'config -f .gitmodules submodule.child.url ../other')
        else:
            r.git(middle + 'config submodule.child.branch ' + ('.' if case == 'inherit' else 'missing'))
        before = state()
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and state() == before, (case, result.stderr))
    else:
        saved = []

        def edit():
            args = middle if case.startswith('parent') else leaf
            if case.endswith('-tip'):
                r.git(args + 'update-ref ' + tracking + ' ' + old.decode())
            elif case.endswith('-redirect'):
                r.git(args + 'update-ref refs/remotes/origin/peer ' + tracking)
                r.git(args + 'symbolic-ref ' + tracking + ' refs/remotes/origin/peer')
            elif case == 'payload':
                (r.root/'middle/deep/sub/one').write_bytes(b'peer')
            elif case == 'unrelated':
                r.git(args + 'update-ref refs/remotes/origin/other HEAD')
            saved.append(state())

        lock = 'modules/parent/index.lock' if mode == 'direct' else 'modules/parent/modules/child/index.lock'
        ok = case in ('clean', 'unrelated')
        result = r.overlap(command, 'after-create ' + lock, 'rev-parse HEAD', receipt=edit, pause_candidate=True,
                           held=[lock], success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors))
        if ok:
            check(r.git(middle + 'rev-parse HEAD') == parent, case)
            check(r.git(leaf + 'rev-parse HEAD') == (old if mode == 'direct' else target), case)
            if force:
                check(r.run(middle + 'symbolic-ref -q HEAD').returncode == 1, case)
                check((r.root/'middle/deep/sub/one').read_bytes() == b'one\n', case)
        else:
            check(saved == [state()] and not state()[1], (case, 'checkout after tracking ref changed'))
    check(not list(r.dot.rglob('*.lock')), case)
    for args in ('', middle, leaf):
        r.git(args + 'fsck --strict')


def forced_peer(base, trace, table, seed, case):
    r = Repo(base/case, FORI, trace, table, seed=seed)
    root = r.root/'middle'
    leaf = root/'deep/sub'
    admin = r.dot/'modules/parent'
    child = admin/'modules/child'
    command = 'submodule update --force --recursive'
    parent = r.git('rev-parse :middle')
    target = r.git('-C middle rev-parse ' + parent.decode() + ':deep/sub')
    r.git('-C middle/deep/sub switch -qc attached')
    (root/'one').write_bytes(b'parent edit')
    (leaf/'one').write_bytes(b'previous edit')
    (leaf/'added').write_bytes(b'previous addition')
    r.git('-C middle/deep/sub add one added')
    check(not (leaf/'two').exists(), case)

    def image(path):
        if path.is_symlink():
            return os.readlink(path)
        if path.exists():
            return path.stat().st_ino, path.read_bytes()
        return None

    def state():
        files = (admin/'index', child/'index', root/'.gitmodules', root/'one', leaf/'one', leaf/'two', leaf/'added')
        return ([image(f) for f in files], r.git('-C middle rev-parse HEAD'),
                r.git('-C middle/deep/sub rev-parse HEAD'), r.run('-C middle/deep/sub symbolic-ref -q HEAD').stdout)

    if case in ('symlink', 'layout', 'policy'):
        if case == 'symlink':
            (leaf/'two').symlink_to('one')
        elif case == 'layout':
            r.git('-C middle/deep/sub update-index --add --cacheinfo 160000,' + r.a + ',nested')
        else:
            r.git('-C middle config -f .gitmodules submodule.child.update none')
        before = state()
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and state() == before, (case, result.stderr))
    else:
        saved = []

        def edit():
            if case == 'parent':
                (root/'one').write_bytes(b'new parent edit')
            elif case in ('early', 'leaf'):
                (leaf/'one').write_bytes(b'new leaf edit')
            elif case == 'replace':
                (leaf/'copy').write_bytes((leaf/'one').read_bytes())
                (leaf/'copy').replace(leaf/'one')
            elif case == 'incoming':
                (leaf/'two').write_bytes(b'new untracked file')
            elif case == 'addition':
                (leaf/'added').write_bytes(b'new addition')
            elif case == 'remove':
                (leaf/'one').unlink()
            elif case == 'pin':
                r.git('-C middle update-index --cacheinfo 160000,' + r.a + ',deep/sub')
            elif case == 'unrelated':
                (leaf/'other').write_bytes(b'keep')
            saved.append(state())

        lock = 'modules/parent/' + ('index.lock' if case in ('parent', 'early') else 'modules/child/index.lock')
        ok = case in ('clean', 'unrelated')
        result = r.overlap(command, 'after-create ' + lock, 'rev-parse HEAD', receipt=edit, pause_candidate=True,
                           held=[lock], success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
        if case == 'early':
            check(state()[0][4:] == saved[0][0][4:] and state()[0][1] == saved[0][0][1] and
                  state()[2:] == saved[0][2:], case)
        elif not ok:
            check(saved == [state()], (case, 'changed disputed checkout'))
        else:
            check(state()[1:] == (parent, target, b''), case)
            check((root/'one').read_bytes() == (leaf/'one').read_bytes() == b'one\n', case)
            check(not (leaf/'added').exists() and (leaf/'two').read_bytes() == b'two\n', case)
            if case == 'unrelated':
                check((leaf/'other').read_bytes() == b'keep', case)
    check(not list(r.dot.rglob('*.lock')), case)
    for args in ('', '-C middle ', '-C middle/deep/sub '):
        r.git(args + 'fsck --strict')


def incoming_group_peer(base, trace, table, seed, mode, change):
    r = Repo(base/mode/change, FORI, trace, table, seed=seed)
    command = '-c protocol.file.allow=always submodule update --init --recursive'
    if mode == 'staged':
        command += ' --single-branch'
    right = r.root/'other'
    admin = r.dot/'modules/second'
    lock = admin/'config.lock'
    leaf = right/'deep/sub'
    expected = r.git('rev-parse :other')
    old = r.git('-C other rev-parse HEAD')
    check(old != expected, change)

    def state():
        files = (admin/'index', admin/'config', right/'.git', right/'.gitmodules', leaf/'one', lock)
        return [(p.stat().st_ino, p.read_bytes()) if p.is_file() else None for p in files]

    if change in ('preflight', 'occupied'):
        if change == 'preflight':
            lock.write_bytes(b'held')
        else:
            leaf.mkdir(parents=True, exist_ok=True)
            (leaf/'one').write_bytes(b'kept')
        before = state(), r.git('-C middle rev-parse HEAD')
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and before == (state(), r.git('-C middle rev-parse HEAD'))
              and not (r.dot/'modules/parent/modules/child').exists(), (mode, change, result.stderr))
        if change == 'preflight':
            lock.unlink()
    else:
        ok = change in ('clean', 'finished')
        point = 'after-create modules/parent/index.lock'
        if change.startswith('locked-'):
            point = 'after-create modules/second/index.lock'
        if change.startswith('published'):
            point = 'after-rename modules/second/index'
        saved = []

        def edit():
            if change in ('replace', 'locked-replace', 'published'):
                shutil.copyfile(admin/'config', r.base/'copy')
                (r.base/'copy').replace(admin/'config')
            elif change in ('manifest', 'locked-manifest'):
                (right/'.gitmodules').write_bytes(b'# keep\n')
            elif change in ('file', 'locked-file', 'published-file'):
                leaf.mkdir(parents=True, exist_ok=True)
                (leaf/'one').write_bytes(b'kept')
            elif change == 'lock':
                lock.write_bytes(b'held')
            elif change in ('pointer', 'published-pointer'):
                shutil.copyfile(right/'.git', r.base/'copy')
                (r.base/'copy').replace(right/'.git')
            elif change == 'finished':
                r.git('-C middle config peer.finished yes')
            saved.append(state())

        if change == 'finished':
            point = 'after-create modules/second/index.lock'
        result = r.overlap(command, point, 'rev-parse HEAD', pause_candidate=True, receipt=edit, success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (mode, change, result, r.errors, r.gated_stderr))
        check(b'not supported by fori yet' not in r.gated_stderr, (mode, change, 'late unsupported'))
        check(b'done.' not in r.gated_stderr.splitlines(), 'file transport reported local copy')
        check(r.git('-C middle rev-parse HEAD') == expected and (r.root/'middle/deep/sub/one').is_file(), change)
        r.git('-C middle/deep/sub fsck --strict')
        if ok:
            check(r.git('-C other rev-parse HEAD') == expected and (leaf/'one').is_file(), change)
            if change == 'finished':
                check(r.git('-C middle config peer.finished') == b'yes', change)
            r.git('-C other/deep/sub fsck --strict')
        else:
            check(saved == [state()] and not (admin/'modules/child').exists(), (mode, change, 'changed peer'))
            if not change.startswith('published'):
                check(r.git('-C other rev-parse HEAD') == old, change)
            if change == 'lock':
                lock.unlink()
    check(not list(r.dot.rglob('*.lock')), change)
    r.git('fsck --strict')
    for path in ('middle', 'other'):
        r.git('-C ' + path + ' fsck --strict')


def incoming_group_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    for name in ('leaf', 'middle'):
        seed.git('clone -q . ../' + name)
    seed.git('-C ../middle -c protocol.file.allow=always submodule add -q --name child ' +
             shlex.quote((seed.base/'leaf').as_uri()) + ' deep/sub')
    seed.git('-C ../middle commit -qm register')
    for path, name in (('middle', 'parent'), ('other', 'second')):
        seed.git('-c protocol.file.allow=always submodule add -q --name ' + name + ' ../middle ' + path)
    seed.git('commit -qm parents')
    for path in ('middle', 'other'):
        seed.git('-C ' + path + ' switch -q --detach HEAD^')
    for mode in ('direct', 'staged'):
        for change in ('preflight', 'occupied', 'replace', 'manifest', 'file', 'lock', 'pointer', 'locked-file',
                       'locked-manifest', 'locked-replace', 'published', 'published-file', 'published-pointer',
                       'finished', 'clean'):
            incoming_group_peer(base, trace, table, seed, mode, change)


def ancestor_peers(base, trace, table):
    incoming_group_peers(base/'incoming', trace, table)
    seed = Repo(base/'seed', FORI, trace, table)
    backend = 'reftable' if table else 'files'
    seed.env['GIT_DEFAULT_REF_FORMAT'] = backend
    seed.git('clone -q . ../leaf')
    seed.git('clone -q . ../middle')
    seed.git('-C ../middle -c protocol.file.allow=always submodule add -q --name child ' +
             shlex.quote(str(seed.base/'leaf')) + ' deep/sub')
    seed.git('-C ../middle commit -qm register')
    seed.git('-c protocol.file.allow=always submodule add -q --name parent ../middle middle')
    seed.git('commit -qm register')
    seed.git('-c protocol.file.allow=always submodule update --init --recursive -q')
    for path in ('middle', 'middle/deep/sub'):
        check(seed.git('-C ' + path + ' rev-parse --show-ref-format') == backend.encode(), path)
    seed.git('-C middle switch -q --detach')
    seed.git('-C middle/deep/sub switch -q --detach HEAD^')
    for moving in (False, True):
        if moving:
            seed.git('-C middle commit -qam older')
            for case in ('appear', 'rewrite', 'replace', 'locked', 'unrelated', 'clean'):
                ignored_update_peer(base/'ignored', trace, table, seed, 'nested', case)
            for case in ('parent-lock', 'hook-pin', 'hook-config', 'hook-manifest', 'hook-attach', 'hook-unrelated'):
                ancestor_peer(base/'hooks', trace, table, seed, moving, case)
        for case in ('pin', 'config', 'manifest', 'attach', 'pointer', 'alternate', 'directory', 'unrelated', 'unchanged'):
            ancestor_peer(base/str(moving), trace, table, seed, moving, case)
        for case in ('parent', 'early', 'leaf', 'replace', 'incoming', 'addition', 'remove', 'pin',
                     'symlink', 'layout', 'policy', 'unrelated', 'clean'):
            forced_peer(base/'forced'/str(moving), trace, table, seed, case)
    for mode in ('direct', 'stable', 'moving'):
        cases = ['parent-tip', 'parent-redirect', 'clean', 'unrelated']
        if mode != 'direct':
            cases.extend(('leaf-tip', 'leaf-redirect', 'missing', 'inherit'))
        if mode == 'moving':
            cases.extend(('changed-url', 'tree'))
        for case in cases:
            cached_peer(base/'cached', trace, table, seed, mode, case)
        if mode != 'direct':
            for case in (*cases, 'payload'):
                cached_peer(base/'forced-cached', trace, table, seed, mode, case, True)
    seed.git('-c protocol.file.allow=always submodule add -q --name second ../middle other')
    seed.git('commit -qm second')
    seed.git('-c protocol.file.allow=always submodule update --init --recursive -q other')
    seed.git('-C other/deep/sub switch -q --detach HEAD^')
    seed.git('-C other commit -qam older')
    for moving in (True, False):
        if not moving:
            for path in ('middle', 'other'):
                seed.git('-C ' + path + ' switch -q --detach ' + seed.git('rev-parse :' + path).decode())
        for case in ('later', 'pin', 'finished', 'unchanged'):
            recursive_group_peer(base/'groups'/str(moving), trace, table, seed, moving, case)
    # A late unsupported sibling must stop the first group before it moves.
    for path in ('middle', 'other'):
        seed.git('-C ' + path + ' commit -qam previous')
    recursive_group_peer(base/'groups', trace, table, seed, True, 'preflight')


def populated_peer(base, trace, table, seed, mode, case):
    r = Repo(base/(mode + '-' + case), FORI, trace, table, seed=seed)
    root = r.root/'sub'
    admin = r.dot/'modules/sub'
    index = admin/'index'
    alternate = admin/'objects/info/alternates'
    old = r.git('-C sub rev-parse HEAD')
    target = r.git('rev-parse :sub')
    check(old != target and not (root/'two').exists(), case)
    if case in ('rewrite', 'replace', 'borrow'):
        alternate.write_bytes((str(r.dot/'objects') + '\n').encode())
    if case == 'staged':
        clean = index.read_bytes()
        r.git('-C sub update-index --force-remove one')
        staged = index.read_bytes()
        index.write_bytes(clean)
    before = []

    def image(path):
        return (path.stat().st_ino, path.read_bytes()) if path.exists() else None

    original_alternate = image(alternate)

    def state():
        files = (r.dot/'index', r.dot/'config', r.root/'.gitmodules', index, admin/'config',
                 root/'.git', alternate, root/'one', root/'two')
        return ([image(path) for path in files], root.stat().st_ino, admin.stat().st_ino,
                r.git('-C sub rev-parse HEAD'), r.run('-C sub symbolic-ref -q HEAD').stdout)

    def replace(path, data):
        draft = path.with_name('peer-file')
        draft.write_bytes(data)
        draft.replace(path)

    def edit():
        if case == 'parent':
            r.git('update-index --cacheinfo 160000,' + old.decode() + ',sub')
        elif case == 'manifest':
            r.git('config -f .gitmodules submodule.sub.update none')
        elif case == 'policy':
            r.git('config submodule.sub.update none')
        elif case == 'attach':
            r.git('-C sub branch peer HEAD')
            r.git('-C sub symbolic-ref HEAD refs/heads/peer')
        elif case == 'config':
            r.git('-C sub config test.peer kept')
        elif case == 'pointer':
            replace(root/'.git', (root/'.git').read_bytes())
        elif case == 'index':
            replace(index, index.read_bytes())
        elif case == 'staged':
            replace(index, staged)
        elif case == 'introduce':
            alternate.write_bytes((str(r.dot/'objects') + '\n').encode())
        elif case == 'rewrite':
            alternate.write_bytes(alternate.read_bytes() + b'# peer\n')
        elif case == 'replace':
            replace(alternate, alternate.read_bytes())
        elif case == 'directory':
            prior = r.root/'prior'
            root.rename(prior)
            root.mkdir()
            for path in prior.iterdir():
                path.rename(root/path.name)
        elif case == 'unrelated':
            r.git('-C sub branch peer HEAD')
        before.append(state())

    ok = case in ('unchanged', 'unrelated', 'borrow')
    force = ' --force' if mode == 'force' else ''
    command = '-c protocol.file.allow=always submodule update' + force + ' sub'
    gate = 'after-create modules/sub/index.lock'
    result = r.overlap(command, gate, '-C sub rev-parse HEAD', receipt=edit, pause_candidate=True,
                       held=['modules/sub/index.lock'], success=(ok, True))
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors))
    if mode == 'fetch':
        check(r.git('-C sub rev-parse origin/main') == target, (case, 'missing published fetch'))
    if ok:
        check(r.git('-C sub rev-parse HEAD') == target and (root/'two').is_file(), (mode, case))
        check(r.run('-C sub symbolic-ref -q HEAD').returncode == 1, case)
        if case == 'unrelated':
            check(r.git('-C sub rev-parse peer') == old, case)
        check(image(alternate) == original_alternate, case)
    else:
        check(before == [state()] and not (root/'two').exists(), (mode, case, 'changed disputed checkout'))
    check(not list(r.dot.rglob('*.lock')), (mode, case, 'left a lock'))
    r.git('fsck --strict')
    r.git('-C sub fsck --strict')


def checkout_result_peer(base, trace, table, seed, mode, case):
    r = Repo(base/mode/case, FORI, trace, table, seed=seed)
    nested = mode == 'nested'
    path = 'middle/sub' if nested else 'sub'
    root = r.root/path
    admin = r.dot/('modules/parent/modules/sub' if nested else 'modules/sub')
    target = r.git(('-C middle ' if nested else '') + 'rev-parse :sub').decode()
    command = '-c protocol.file.allow=always submodule update --init --ref-format=' + ('reftable' if table else 'files')
    if nested:
        command += ' --recursive'
    elif mode == 'staged':
        command += ' --single-branch'
    elif mode == 'force':
        command += ' --force'
    if case == 'quiet':
        command += ' -q'
    actions = {
        'head': 'git update-ref --no-deref HEAD ' + r.a,
        'quiet': 'git update-ref --no-deref HEAD ' + r.a,
        'attach': 'git branch peer HEAD && git symbolic-ref HEAD refs/heads/peer',
        'pointer': 'cp .git replacement && mv replacement .git && ln .git saved',
        'index': 'mv "$(git rev-parse --git-path index)" saved',
        'staging': 'echo staged >note && git add note',
        'pin': 'git -C .. update-index --cacheinfo 160000,' + r.a + ',sub',
        'outer': 'git -C ../.. update-index --cacheinfo 160000,' + r.a + ',middle',
        'unrelated': 'git branch peer HEAD && git config peer.extra yes && echo keep >extra',
        'clean': ':',
    }

    def install():
        # Introduce the hook only after the child exists, including on a first checkout.
        hook = admin/'hooks/post-checkout'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('#!/bin/sh\nset -e\nunset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR\n'
                        'echo "$2" >called\n' + (actions[case] if case in actions else index_hook(case))
                        + '\necho done >>called\n')
        hook.chmod(0o755)

    ok = case in ('unrelated', 'clean', 'staging', 'split', 'skip')
    lock = str(admin.relative_to(r.dot)/'index.lock')
    message = f"Submodule path '{path}': checked out '{target}'\n".encode()
    result = r.overlap(command, 'after-create ' + lock, 'rev-parse HEAD', pause_candidate=True, held=[lock],
                       receipt=install, success=(ok, True), expected_stdout=message if ok else b'')
    check((root/'called').read_text().splitlines() == [target, 'done'], (mode, case, r.gated_stderr))
    args = '-C ' + path + ' '
    expected = r.a if case in ('head', 'quiet') else target
    check(r.git(args + 'rev-parse HEAD').decode() == expected, (mode, case, 'lost HEAD'))
    if mode == 'fetch':
        check(r.git(args + 'rev-parse origin/main').decode() == target, mode)
    if case in ('corrupt', 'checksum', 'split', 'shared', 'skip'):
        check_hook_index(root, admin, case)
    if case == 'pointer':
        check((root/'.git').samefile(root/'saved'), mode)
    if case == 'index':
        check(not (admin/'index').exists() and (root/'saved').read_bytes().startswith(b'DIRC'), mode)
    if case == 'staging':
        check(r.git(args + 'show :note') == b'staged', mode)
    if case == 'attach':
        check(r.git(args + 'symbolic-ref HEAD') == b'refs/heads/peer', mode)
    else:
        check(r.run(args + 'symbolic-ref -q HEAD').returncode == 1, (mode, case))
    if case == 'pin':
        check(r.git(('-C middle ' if nested else '') + 'rev-parse :sub').decode() == r.a, mode)
    if case == 'outer':
        check(r.git('rev-parse :middle').decode() == r.a, mode)
    if case == 'unrelated':
        check(r.git(args + 'config peer.extra') == b'yes' and (root/'extra').read_bytes() == b'keep\n', mode)
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors, r.gated_stderr))
    check(b'not supported by fori yet' not in r.gated_stderr and not list(r.dot.rglob('*.lock')), case)
    r.git('fsck --strict')
    r.git(args + 'fsck --strict')
    if nested:
        r.git('-C middle fsck --strict')


def checkout_result_peers(base, trace, table, populated):
    retained = Repo(base/'retained-seed', FORI, trace, table, seed=populated)
    retained.git('remote add origin ' + shlex.quote(str(populated.root)))
    retained.git('submodule deinit -q -f sub')
    fresh = Repo(base/'fresh-seed', FORI, trace, table, seed=retained)
    shutil.rmtree(fresh.dot/'modules/sub')
    outer = Repo(base/'outer', FORI, trace, table)
    outer.env['GIT_DEFAULT_REF_FORMAT'] = populated.env['GIT_DEFAULT_REF_FORMAT']
    outer.git('-c protocol.file.allow=always submodule add -q --name parent '
              + shlex.quote(str(populated.root)) + ' middle')
    outer.git('commit -qm parent')
    outer.git('-C middle -c protocol.file.allow=always submodule update --init -q')
    outer.git('-C middle/sub switch -q --detach HEAD^')
    for mode, seed in (('local', populated), ('force', populated), ('nested', outer), ('retained', retained),
                       ('direct', fresh), ('staged', fresh)):
        cases = ['head', 'attach', 'pointer', 'index', 'staging', 'pin', 'unrelated', 'clean', 'corrupt', 'checksum']
        if mode in ('local', 'direct'):
            cases += ['split', 'shared', 'skip']
        if mode == 'nested':
            cases.append('outer')
        if mode in ('local', 'direct'):
            cases.append('quiet')
        for case in cases:
            checkout_result_peer(base, trace, table, seed, mode, case)


def populated_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    backend = 'reftable' if table else 'files'
    seed.env['GIT_DEFAULT_REF_FORMAT'] = backend
    seed.git('clone -q . ../origin')
    seed.git('-c protocol.file.allow=always submodule add -q ../origin sub')
    seed.git('commit -qm register')
    seed.git('-C sub switch -q --detach HEAD^')
    check(seed.git('-C sub rev-parse --show-ref-format') == backend.encode(), backend)
    checkout_result_peers(base/'result', trace, table, seed)
    for mode in ('local', 'force', 'fetch'):
        if mode == 'fetch':
            seed.git('-C ../origin commit --allow-empty -qm incoming')
            tip = seed.git('-C ../origin rev-parse HEAD').decode()
            seed.git('update-index --cacheinfo 160000,' + tip + ',sub')
            for case in ('head', 'index', 'staging', 'pin', 'unrelated', 'clean', 'corrupt', 'checksum'):
                checkout_result_peer(base/'result', trace, table, seed, mode, case)
        for case in ('parent', 'manifest', 'policy', 'attach', 'config', 'pointer', 'index', 'staged',
                     'introduce', 'rewrite', 'replace', 'directory', 'unrelated', 'borrow', 'unchanged'):
            populated_peer(base, trace, table, seed, mode, case)


def forced_local_peer(base, trace, table, seed, mode, case):
    r = Repo(base/mode/case, FORI, trace, table, seed=seed)
    root = r.root/'second'
    admin = r.dot/'modules/second'
    payload, incoming = root/'one', root/'two'
    added = root/'added'
    command = 'submodule update --force'
    if mode == 'current':
        r.git('-C second switch -q --detach origin/main')
    elif mode == 'cached':
        command += ' --remote --no-fetch'
    elif mode == 'helper':
        command = 'submodule--helper update --force'
    elif mode == 'single':
        command += ' second'
    old = r.git('-C second rev-parse HEAD')
    if case == 'gitlink':
        r.git('-C second update-index --add --cacheinfo 160000,' + r.b + ',two')
        r.git('-C second commit -qm nested')
        r.git('add second')
        r.git('-C second switch -q --detach HEAD^')
    target = r.git('rev-parse :second')
    payload.write_bytes(b'inspected')
    added.write_bytes(b'addition')
    r.git('-C second add added')
    if case == 'absent':
        payload.unlink()
    if case == 'existing':
        incoming.write_bytes(b'inspected obstruction')
    if case in ('directory', 'new-child'):
        incoming.mkdir()
        (incoming/'inside').write_bytes(b'inspected')
    if case == 'symlink':
        payload.unlink()
        payload.symlink_to('added')
    saved = []

    def state():
        paths = (admin/'index', payload, incoming, added)
        if incoming.is_dir():
            paths += (incoming/'inside', incoming/'new')
        return ([(p.lstat().st_ino, p.read_bytes()) if p.is_file() else None for p in paths],
                r.git('-C second rev-parse HEAD'))

    def change():
        if case == 'replace':
            shutil.copyfile(payload, base/'replacement')
            (base/'replacement').replace(payload)
        elif case in ('appeared', 'existing', 'gitlink'):
            incoming.write_bytes(b'peer destination')
        elif case in ('directory', 'new-child'):
            (incoming/('inside' if case == 'directory' else 'new')).write_bytes(b'peer')
        elif case == 'symlink':
            payload.unlink()
            payload.symlink_to('index-target')
        elif case == 'deleted':
            payload.unlink()
        elif case == 'added':
            added.write_bytes(b'peer addition')
        elif case == 'unrelated':
            (root/'other').write_bytes(b'keep')
        elif case != 'clean':
            payload.write_bytes(b'peer')
        saved.append(state())

    ok = case in ('clean', 'unrelated')
    lock = 'modules/' + ('second' if mode == 'single' or case == 'locked' else 'first') + '/index.lock'
    result = r.overlap(command, 'after-create ' + lock, '-C second rev-parse HEAD', receipt=change,
                       held=[lock], pause_candidate=True, success=(ok, True))
    check(len(saved) == 1, (mode, case, result, r.errors))
    if ok:
        check(state()[1] == target and payload.read_bytes() == b'one\n' and incoming.read_bytes() == b'two\n', mode)
        check(not added.exists(), (mode, case, 'staged addition survived force'))
        if case == 'unrelated':
            check((root/'other').read_bytes() == b'keep', mode)
    else:
        check(saved == [state()] and saved[0][1] == old, (mode, case, 'discarded peer', result))
        if case == 'symlink':
            check(str(payload.readlink()) == 'index-target', case)
    if mode != 'single':
        check(r.git('-C first rev-parse HEAD') == r.git('rev-parse :first'), (mode, case, 'first checkout incomplete'))
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors))
    check(not list(r.dot.rglob('*.lock')) and b'not supported by fori yet' not in r.gated_stderr, (mode, case))
    r.git('fsck --strict')
    r.git('-C second fsck --strict')


def ignored_update_peer(base, trace, table, seed, mode, case, tip=None):
    r = Repo(base/mode/case, FORI, trace, table, seed=seed)
    nested = mode == 'nested'
    path = 'middle/deep/sub' if nested else 'second'
    admin = r.dot/('modules/parent/modules/child' if nested else 'modules/second')
    root = r.root/path
    child = '-C ' + path + ' '
    command = '-c protocol.file.allow=always submodule update'
    if mode == 'helper':
        command = 'submodule--helper update --super-prefix=top//'
    elif mode in ('recursive', 'nested', 'recursive-fetch'):
        command += ' --recursive'
    elif mode == 'cached':
        command += ' --remote --no-fetch'
    if tip:
        r.git('update-index --cacheinfo 160000,' + tip + ',second')
        command += ' second'
        check(r.run(child + 'cat-file -e ' + tip).returncode != 0, mode)
    target = (tip or r.b).encode()
    incoming = root/('new' if tip else 'two')
    exclude = admin/'info/exclude'
    exclude.parent.mkdir(exist_ok=True)
    exclude.write_bytes(b'two\nnew\n')
    if case in ('rewrite', 'replace', 'existing'):
        incoming.write_bytes(b'inspected')
    if case in ('directory', 'inside'):
        incoming.mkdir()
        (incoming/'file').write_bytes(b'inspected')
    saved = []

    def state():
        paths = [admin/'index', root/'one', root/'two']
        if tip:
            paths.append(incoming)
        if incoming.is_dir():
            paths.extend((incoming/'file', incoming/'extra'))
        return ([(p.lstat().st_ino, p.read_bytes()) if p.is_file() else None for p in paths],
                r.git(child + 'rev-parse HEAD'))

    def edit():
        if case == 'replace':
            shutil.copyfile(incoming, root/'copy')
            (root/'copy').replace(incoming)
        elif case == 'unrelated':
            (root/'other').write_bytes(b'keep')
        elif case in ('directory', 'inside'):
            (incoming/('file' if case == 'inside' else 'extra')).write_bytes(b'peer')
        elif case == 'symlink':
            incoming.symlink_to('one')
        elif case not in ('clean', 'existing'):
            incoming.write_bytes(b'peer')
        saved.append(state())

    ok = case in ('unrelated', 'clean', 'existing')
    held = []
    if case == 'private':
        gate = 'after-link .pack'
    elif case == 'object':
        gate = 'after-link ' + tip[2:]
    elif case == 'published':
        gate = 'rename modules/second/' + ('reftable/tables.list' if table else 'refs/remotes/origin/main')
    else:
        lock = 'modules/' + ('parent' if nested else 'first') + '/index.lock'
        if case == 'locked' or tip:
            lock = str(admin.relative_to(r.dot)/'index.lock')
        held.append(lock)
        gate = 'after-create ' + lock
    result = r.overlap(command, gate, child + 'rev-parse HEAD', receipt=edit, held=held,
                       pause_candidate=True, success=(ok, True))
    check(len(saved) == 1, (mode, case, r.errors, r.gated_stderr))
    if ok:
        check(state()[1] == target and incoming.read_bytes() == (b'incoming' if tip else b'two\n'), (mode, case))
        if case == 'unrelated':
            check((root/'other').read_bytes() == b'keep', mode)
    else:
        check(saved == [state()], (mode, case, 'changed disputed checkout', result))
        if case == 'symlink':
            check(str(incoming.readlink()) == 'one', mode)
    if tip:
        if case == 'private':
            check(r.run(child + 'cat-file -e ' + tip).returncode != 0 and not (admin/'FETCH_HEAD').exists(), mode)
        else:
            check(r.git(child + 'rev-parse origin/main') == target, mode)
    else:
        first = 'middle' if nested else 'first'
        check(r.git('-C ' + first + ' rev-parse HEAD') == r.git('rev-parse :' + first), mode)
    check(result == (0 if ok else 128, 0) and not r.errors, (mode, case, result, r.errors))
    if case != 'private':
        check(b'not supported by fori yet' not in r.gated_stderr, (mode, case))
    check(not list(r.dot.rglob('*.lock')), (mode, case))
    r.git('fsck --strict')
    r.git(child + 'fsck --strict')


def ignored_update_peers(base, trace, table, seed):
    for mode in ('local', 'cached', 'recursive', 'helper'):
        cases = ['appear', 'rewrite', 'replace', 'locked', 'unrelated', 'existing', 'clean']
        if mode == 'local':
            cases += ['inside', 'directory', 'symlink']
        for case in cases:
            ignored_update_peer(base, trace, table, seed, mode, case)
    (seed.base/'origin/new').write_bytes(b'incoming')
    seed.git('-C ../origin add new')
    seed.git('-C ../origin commit -qm incoming')
    tip = seed.git('-C ../origin rev-parse HEAD').decode()
    for mode in ('fetch', 'recursive-fetch'):
        for case in ('private', 'object', 'published', 'locked', 'unrelated', 'clean'):
            ignored_update_peer(base, trace, table, seed, mode, case, tip)


def forced_local_peers(base, trace, table):
    seed = Repo(base/'seed', FORI, trace, table)
    seed.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    seed.git('clone -q . ../origin')
    for name in ('first', 'second'):
        seed.git('-c protocol.file.allow=always submodule add -q ../origin ' + name)
        seed.git('-C ' + name + ' switch -q --detach HEAD^')
    seed.git('commit -qm register')
    for mode in ('local', 'cached', 'helper', 'single', 'current'):
        cases = ['modified', 'locked', 'added', 'clean', 'unrelated']
        if mode == 'local':
            cases += ['deleted', 'absent', 'replace', 'existing', 'directory', 'new-child', 'symlink', 'gitlink']
        if mode != 'current':
            cases.append('appeared')
        for case in cases:
            forced_local_peer(base, trace, table, seed, mode, case)
    ignored_update_peers(base/'ignored', trace, table, seed)


def local_siblings(base, trace, table):
    forced_local_peers(base/'forced', trace, table)
    backend = 'reftable' if table else 'files'
    cases = ('stage', 'attach', 'config', 'index', 'manifest', 'policy', 'unchanged')
    for case in cases:
        r = Repo(base/case, FORI, trace, table)
        r.env['GIT_DEFAULT_REF_FORMAT'] = backend
        r.git('clone -q . ../origin')
        for name in ('first', 'second'):
            r.git('-c protocol.file.allow=always submodule add -q ../origin ' + name)
            r.git('-C ' + name + ' switch -q --detach HEAD^')
        r.git('commit -qm register')
        check(r.git('-C second rev-parse --show-ref-format') == backend.encode(), backend)
        old = r.git('-C second rev-parse HEAD')
        target = r.git('rev-parse :second')
        check(old != target, 'local sibling already at target')
        child = r.root/'second'
        admin = r.dot/'modules/second'
        saved = []

        def receipt():
            paths = (r.dot/'index', r.root/'.gitmodules', r.dot/'config', admin/'index',
                     admin/'config', child/'.git', child/'one')
            return ([(p.stat().st_ino, p.read_bytes()) for p in paths],
                    r.git('-C second rev-parse HEAD'), r.run('-C second symbolic-ref -q HEAD').stdout)

        def edit():
            if case == 'stage':
                (child/'one').write_bytes(b'peer edit\n')
                r.git('-C second add one')
                check(r.git('-C second show :one') == b'peer edit', case)
            elif case == 'attach':
                r.git('-C second switch -qc peer')
                check(r.git('-C second rev-parse HEAD') == old, case)
            elif case == 'config':
                r.git('-C second config test.value peer')
            elif case == 'index':
                r.git('update-index --cacheinfo 160000,' + old.decode() + ',second')
            elif case == 'manifest':
                r.git('config -f .gitmodules submodule.second.update none')
            elif case == 'policy':
                r.git('config submodule.second.update none')
            saved.append(receipt())

        ok = case == 'unchanged'
        result = r.overlap('submodule update --force', 'rename modules/first/index',
                           '-C second rev-parse HEAD', receipt=edit, pause_candidate=True,
                           success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
        check(r.git('-C first rev-parse HEAD') == target, (case, 'first checkout incomplete'))
        if ok:
            check(r.git('-C second rev-parse HEAD') == target, 'second checkout incomplete')
        else:
            check([receipt()] == saved, (case, 'changed peer or parent inputs'))
            check(not (child/'two').exists(), (case, 'unexpected second checkout'))
        r.git('-C second fsck --full --strict')
        print('PASS local sibling peer', backend, case, flush=True)
    print('PASS local submodule siblings preserved peer and parent changes', backend, len(cases))


def forced_fetch_peer(base, trace, table, seed, tip, case, *, recursive=True):
    r = Repo(base/case, FORI, trace, table, seed=seed)
    middle = '-C middle '
    leaf = '-C middle/deep/sub '
    r.git(middle + 'update-index --cacheinfo 160000,' + tip + ',deep/sub')
    r.git(middle + 'commit -qm pin')
    r.git('add middle')
    if recursive:
        r.git(middle + 'switch -q --detach HEAD^')
    admin = r.dot/'modules/parent'
    child = admin/'modules/child'
    root = r.root/'middle/deep/sub'
    payload, added, incoming = (root/name for name in ('one', 'added', 'new'))
    payload.write_bytes(b'inspected')
    added.write_bytes(b'addition')
    r.git(leaf + 'add one added')
    command = '-c protocol.file.allow=always submodule update --recursive --force'
    if not recursive:
        command = middle + '-c protocol.file.allow=always submodule update --force'

    def state():
        files = (child/'index', payload, added, incoming, admin/'index')
        return ([(p.stat().st_ino, p.read_bytes()) if p.exists() else None for p in files],
                r.git(leaf + 'rev-parse HEAD'), r.git(middle + 'rev-parse HEAD'))

    def unpublished():
        check(r.git(leaf + 'rev-parse origin/main').decode() == r.b, case)
        check(r.run(leaf + 'cat-file -e ' + tip).returncode != 0 and not (child/'FETCH_HEAD').exists(), case)

    saved = []

    def edit():
        if case in ('private', 'appeared'):
            unpublished()
        if case == 'unrelated':
            (root/'other').write_bytes(b'keep')
        elif case == 'added':
            added.write_bytes(b'peer addition')
        elif case == 'appeared':
            incoming.write_bytes(b'peer file')
        elif case != 'clean':
            payload.write_bytes(b'peer')
        saved.append(state())

    unpublished()
    ok = case in ('clean', 'unrelated')
    if case == 'collision':
        incoming.write_bytes(b'existing file')
        saved.append(state())
        check(r.run(command, exe=FORI).returncode == 128, case)
    else:
        held = []
        if case in ('private', 'appeared'):
            gate = 'after-link .pack'
        elif case == 'object':
            gate = 'after-link ' + tip[2:]
        elif case == 'published':
            gate = 'rename modules/child/' + ('reftable/tables.list' if table else 'refs/remotes/origin/main')
        else:
            lock = 'modules/parent/' + ('index.lock' if case == 'early' else 'modules/child/index.lock')
            held.append(lock)
            gate = 'after-create ' + lock
        result = r.overlap(command, gate, 'rev-parse HEAD', receipt=edit, pause_candidate=True,
                           held=held, success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors, r.gated_stderr))
    if case in ('collision', 'private', 'appeared', 'early'):
        unpublished()
    else:
        check(r.git(leaf + 'rev-parse origin/main').decode() == tip, case)
    if ok:
        check(state()[1].decode() == tip and payload.read_bytes() == b'incoming\n', case)
        check(incoming.read_bytes() == b'from source' and not added.exists(), case)
        if case == 'unrelated':
            check((root/'other').read_bytes() == b'keep', case)
    elif case == 'early':
        check(state()[0][:4] == saved[0][0][:4] and state()[1] == saved[0][1], case)
    else:
        check(saved == [state()], (case, 'disputed forced fetch changed'))
    check(not list(r.dot.rglob('*.lock')), case)
    for args in ('', middle, leaf):
        r.git(args + 'fsck --strict')


def recursive_fetch_peers(base, trace, table):
    forced_fetch_siblings(base/'siblings', trace, table)
    forced_fetch_siblings(base/'flat-siblings', trace, table, recursive=False)
    seed = Repo(base/'seed', FORI, trace, table)
    backend = 'reftable' if table else 'files'
    seed.env['GIT_DEFAULT_REF_FORMAT'] = backend
    for name in ('source', 'middle'):
        seed.git('clone -q . ../' + name)
    permit = '-c protocol.file.allow=always '
    seed.git('-C ../middle ' + permit + 'submodule add -q --name child ' +
             shlex.quote(str(seed.base/'source')) + ' deep/sub')
    seed.git('-C ../middle commit -qm register')
    seed.git(permit + 'submodule add -q --name parent ../middle middle')
    seed.git('commit -qm register')
    seed.git(permit + 'submodule update -q --init --recursive')
    middle = '-C middle '
    leaf = '-C middle/deep/sub '
    check(seed.git(leaf + 'rev-parse --show-ref-format') == backend.encode(), backend)
    (seed.base/'source/one').write_bytes(b'incoming\n')
    (seed.base/'source/new').write_bytes(b'from source')
    seed.git('-C ../source add new')
    seed.git('-C ../source commit -qam incoming')
    tip = seed.git('-C ../source rev-parse HEAD').decode()
    seed.git('-C ../source switch -qc nested')
    seed.git('-C ../source update-index --add --cacheinfo 160000,' + seed.a + ',nested')
    seed.git('-C ../source commit -qm nested')
    nested = seed.git('-C ../source rev-parse HEAD').decode()
    seed.git('-C ../source switch -q main')
    for case in ('collision', 'private', 'appeared', 'early', 'object', 'published', 'locked', 'added', 'clean', 'unrelated'):
        forced_fetch_peer(base/'forced', trace, table, seed, tip, case)
        if case != 'early':
            forced_fetch_peer(base/'flat', trace, table, seed, tip, case, recursive=False)
    refusals = ('no-fetch', 'staged-link', 'existing-link', 'incoming-link')
    for case in (*refusals, 'dirty', 'prepared', 'stage', 'pin', 'manifest', 'checkout', 'unrelated', 'clean'):
        r = Repo(base/case, FORI, trace, table, seed=seed)
        target = nested if case == 'incoming-link' else tip
        r.git(middle + 'update-index --cacheinfo 160000,' + target + ',deep/sub')
        r.git(middle + 'commit -qm pin')
        r.git('add middle')
        r.git(middle + 'switch -q --detach HEAD^')
        admin = r.dot/'modules/parent'
        child = admin/'modules/child'
        payload = r.root/'middle/deep/sub/one'
        command = permit + 'submodule update --recursive'
        if case in ('staged-link', 'existing-link'):
            r.git(leaf + 'update-index --add --cacheinfo 160000,' + r.a + ',extra')
            if case == 'existing-link':
                r.git(leaf + 'commit -qm extra')
                r.git(leaf + 'update-index --force-remove extra')
        elif case == 'dirty':
            payload.write_bytes(b'keep\n')
        elif case == 'no-fetch':
            command += ' --no-fetch'

        def state():
            files = (admin/'index', child/'index', child/'config', r.root/'middle/.gitmodules', payload)
            return ([(p.stat().st_ino, p.read_bytes()) for p in files], r.git(middle + 'rev-parse HEAD'),
                    r.git(leaf + 'rev-parse HEAD'))

        def unpublished():
            check(r.git(leaf + 'rev-parse origin/main').decode() == r.b, case)
            check(r.run(leaf + 'cat-file -e ' + target).returncode != 0, (case, 'leaked private target'))
            check(not (child/'FETCH_HEAD').exists(), case)

        unpublished()
        if case in refusals:
            before = state()
            result = r.run(command, exe=FORI)
            check(result.returncode == 128 and state() == before, (case, result.stderr))
            unpublished()
        elif case == 'dirty':
            # The fetch and the parent's checkout remain, the edited child stays where it was.
            result = r.run(command, exe=FORI)
            check(result.returncode == 1 and payload.read_bytes() == b'keep\n', (case, result.stderr))
            check(r.git(middle + 'rev-parse :deep/sub').decode() == tip, case)
            check(r.git(leaf + 'rev-parse HEAD').decode() == r.b and r.git(leaf + 'rev-parse origin/main').decode() == tip, case)
        else:
            saved = []

            def edit():
                if case == 'prepared':
                    r.git(leaf + 'config peer.value kept')
                elif case == 'stage':
                    payload.write_bytes(b'peer\n')
                    r.git(leaf + 'add one')
                elif case in ('pin', 'checkout'):
                    r.git(middle + 'update-index --cacheinfo 160000,' + r.b + ',deep/sub')
                elif case == 'manifest':
                    r.git(middle + 'config -f .gitmodules submodule.child.update none')
                elif case == 'unrelated':
                    r.git(middle + 'branch peer HEAD')
                saved.append(state())

            held = []
            if case in ('prepared', 'checkout'):
                lock = 'modules/parent/' + ('index.lock' if case == 'prepared' else 'modules/child/index.lock')
                held.append(lock)
                gate = 'after-create ' + lock
            else:
                gate = 'rename modules/child/' + ('reftable/tables.list' if table else 'refs/remotes/origin/main')
            ok = case in ('clean', 'unrelated')
            result = r.overlap(command, gate, 'rev-parse HEAD', receipt=edit, pause_candidate=True,
                               held=held, success=(ok, True))
            check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
            check(r.git(middle + 'rev-parse HEAD') == r.git('rev-parse :middle'), case)
            if case == 'prepared':
                unpublished()
                check(r.git(leaf + 'config peer.value') == b'kept' and state()[0][1:] == saved[0][0][1:], case)
            else:
                check(r.git(leaf + 'rev-parse origin/main').decode() == tip, case)
                if ok:
                    check(state()[-1].decode() == tip and payload.read_bytes() == b'incoming\n', case)
                else:
                    check(saved == [state()] and state()[-1].decode() == r.b, case)
        check(not list(r.dot.rglob('*.lock')), case)
        for args in ('', middle, leaf):
            r.git(args + 'fsck --strict')


def fetched_checkout(base, trace, table):
    backend = 'reftable' if table else 'files'
    point = 'rename modules/sub/' + ('reftable/tables.list' if table else 'refs/remotes/origin/main')
    peers = {'stage': 'rev-parse HEAD', 'pinned': 'rev-parse HEAD', 'config': 'config test.value peer',
             'parent': 'rev-parse HEAD',
             'directory': 'rev-parse HEAD', 'unchanged': 'rev-parse HEAD'}
    if not table:
        # A reftable writer already holds the entire list at this gate.
        peers.update(commit='commit --allow-empty -qm peer', attach='switch -qc peer',
                     current='switch -qc peer')
    for case, command in peers.items():
        r = Repo(base/case, FORI, trace, table)
        r.env['GIT_DEFAULT_REF_FORMAT'] = backend
        r.git('clone -q . ../origin')
        r.git('-c protocol.file.allow=always submodule add -q ../origin sub')
        r.git('commit -qm register')
        r.git('-C sub switch -q --detach')
        check(r.git('-C sub rev-parse --show-ref-format') == backend.encode(), backend)
        if case == 'current':
            r.git('-C ../origin switch -qc side')
            r.git('config submodule.sub.branch main')
        r.git('-C ../origin commit --allow-empty -qm remote')
        tip = r.git('-C ../origin rev-parse HEAD')
        if case in ('pinned', 'parent'):
            r.git('update-index --cacheinfo 160000,' + tip.decode() + ',sub')
        root = r.root/'sub'
        admin = r.dot/'modules/sub'
        index = admin/'index'
        saved = []

        def state():
            return (root.stat().st_ino, (root/'.git').read_bytes(), (admin/'config').read_bytes(),
                    r.git('-C sub rev-parse HEAD'), r.run('-C sub symbolic-ref -q HEAD').stdout,
                    index.stat().st_ino, index.read_bytes(), (root/'one').read_bytes())

        def receipt():
            if case in ('stage', 'pinned'):
                (root/'one').write_bytes(b'staged by peer\n')
                r.git('-C sub add one')
                check(r.git('-C sub show :one') == b'staged by peer', case)
            if case == 'parent':
                r.git('update-index --cacheinfo 160000,' + r.b + ',sub')
            if case == 'directory':
                old = r.root/'old'
                root.rename(old)
                root.mkdir()
                for path in old.iterdir():
                    path.rename(root/path.name)
            saved.append(state())

        force = '' if case in ('attach', 'current') else ' --force'
        remote = '' if case in ('pinned', 'parent') else ' --remote'
        update = '-c protocol.file.allow=always submodule update' + remote + force + ' sub'
        ok = case == 'unchanged'
        gate = point.replace('origin/main', 'origin/side') if case == 'current' else point
        result = r.overlap(update, gate, '-C sub ' + command, pause_candidate=True,
                           receipt=receipt, success=(ok, True))
        check(result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors))
        tracking = 'origin/side' if case == 'current' else 'origin/main'
        check(r.git('-C sub rev-parse ' + tracking) == tip, (case, 'fetch not published'))
        if case == 'parent':
            check(r.git('rev-parse :sub').decode() == r.b, 'lost updated parent pin')
        if ok:
            check(r.git('-C sub rev-parse HEAD') == tip, (case, 'checkout not advanced'))
        else:
            check([state()] == saved, (case, 'peer checkout changed'))
        r.git('-C sub fsck --full --strict')
        print('PASS fetched checkout peer', backend, case, flush=True)
    print('PASS fetched submodule preserved peer checkout', backend, len(peers))


def forced_fetch_siblings(base, trace, table, *, recursive=True):
    r = Repo(base, FORI, trace, table)
    r.env['GIT_DEFAULT_REF_FORMAT'] = 'reftable' if table else 'files'
    r.git('clone -q . ../origin')
    for name in ('first', 'second'):
        r.git('-c protocol.file.allow=always submodule add -q ../origin ' + name)
    r.git('commit -qm registered')
    (r.base/'origin/one').write_bytes(b'incoming')
    r.git('-C ../origin commit -qam remote')
    target = r.git('-C ../origin rev-parse HEAD').decode()
    for name in ('first', 'second'):
        (r.root/name/'one').write_bytes(b'inspected')

    def edit():
        (r.root/'second/one').write_bytes(b'peer')

    update = '-c protocol.file.allow=always submodule update --recursive --remote --force'
    if not recursive:
        update = '-c protocol.file.allow=always submodule update --remote --force'
    result = r.overlap(update, 'after-link .pack', '-C second rev-parse HEAD', receipt=edit,
                       pause_candidate=True, success=(False, True))
    check(result == (128, 0) and not r.errors, (result, r.errors))
    for name, expected in (('first', b'inspected'), ('second', b'peer')):
        args = '-C ' + name + ' '
        check((r.root/name/'one').read_bytes() == expected, name)
        check(r.git(args + 'rev-parse HEAD').decode() == r.b, name)
        check(r.git(args + 'rev-parse origin/main').decode() == r.b, name)
        check(r.run(args + 'cat-file -e ' + target).returncode != 0, name)
        check(not (r.dot/'modules'/name/'FETCH_HEAD').exists(), name)
        r.git(args + 'fsck --strict')
    check(not list(r.dot.rglob('*.lock')), 'forced siblings')


def fetched_sibling(base, trace):
    r = Repo(base, FORI, trace, False)
    r.env['GIT_DEFAULT_REF_FORMAT'] = 'files'
    r.git('clone -q . ../origin')
    for name in ('first', 'second'):
        r.git('-c protocol.file.allow=always submodule add -q ../origin ' + name)
    r.git('commit -qm registered')
    r.git('-C ../origin commit --allow-empty -qm remote')
    new = r.git('-C ../origin rev-parse HEAD')
    prior = r.git('-C second rev-parse HEAD')
    index = r.dot/'modules/second/index'
    saved = []

    def stage():
        (r.root/'second/one').write_bytes(b'sibling edit\n')
        r.git('-C second add one')
        saved.append((index.stat().st_ino, index.read_bytes()))

    update = '-c protocol.file.allow=always submodule update --remote --force'
    result = r.overlap(update, 'rename modules/first/refs/remotes/origin/main', '-C second rev-parse HEAD',
                       pause_candidate=True, receipt=stage, success=(False, True))
    check(result == (128, 0) and not r.errors, (result, r.errors))
    check(r.git('-C first rev-parse HEAD') == new, 'first checkout did not complete')
    check(r.git('-C second rev-parse HEAD') == prior, 'second checkout moved')
    check(r.git('-C second rev-parse origin/main') == prior, 'stale second fetch published')
    check([(index.stat().st_ino, index.read_bytes())] == saved, 'second index changed')
    check(r.git('-C second show :one') == b'sibling edit', 'lost staged sibling edit')
    check((r.root/'second/one').read_bytes() == b'sibling edit\n', 'lost sibling file')
    print('PASS fetched sibling rechecked before publication')


def destination_peer(base, trace, table, command, change):
    r = Repo(base, FORI, trace, table)
    parent = base/'parent'
    target = parent/'linked'
    offline = base/'offline'
    source = base/'from/linked'
    admin = r.dot/'worktrees/linked'
    stale = change != 'last-rename'
    if stale:
        r.git('worktree add -q --detach ../parent/linked HEAD')
        (target/'pending').write_bytes(b'private staging\n')
        r.git('-C ../parent/linked add pending')
        target.rename(offline)
        index = admin/'index'
        original = index.stat().st_ino, index.read_bytes()
    else:
        parent.mkdir()
    existing = change in ('replace', 'populate')
    if existing:
        target.mkdir()
    if command == 'move':
        r.git('worktree add -q --detach ../from/linked HEAD')
        (source/'one').write_bytes(b'local edit\n')
        argv = 'worktree move -f ../from/linked ../parent'
    else:
        argv = 'worktree add -f --detach ../parent/linked HEAD'
    saved = []

    def peer():
        if change == 'parent':
            parent.rename(base/'old-parent')
            parent.mkdir()
            path = parent
        elif change == 'lock':
            path = r.dot/'worktrees/linked1/locked'
        elif change == 'source-lock':
            path = source/'.git.lock'
            path.write_bytes(b'peer lock\n')
        else:
            if change == 'replace':
                target.rename(base/'original')
            if change != 'populate':
                target.mkdir()
            if change in ('populate', 'create-file'):
                (target/'keep').write_bytes(b'peer\n')
            path = target
        saved.append((path, path.stat().st_ino))

    held = ['worktrees/linked/gitdir.lock']
    if stale:
        held.append('worktrees/linked/index.lock')
        if command == 'move':
            held.append('worktrees/linked1/gitdir.lock')
    gate = 'after-create worktrees/linked/index.lock' if stale else 'before-exclusive parent/linked'
    other = 'worktree lock --reason peer ../from/linked' if change == 'lock' else 'rev-parse HEAD'
    result = r.overlap(argv, gate, other, pause_candidate=True, held=held,
                       receipt=peer, success=(False, True))
    check(result == (128, 0) and not r.errors, (command, change, result, r.errors))
    (path, inode), = saved
    check(path.stat().st_ino == inode, (change, 'replaced peer path'))
    if change == 'lock':
        check(path.read_bytes() == b'peer\n', 'lost worktree lock')
    elif change == 'source-lock':
        check(path.read_bytes() == b'peer lock\n', 'changed peer lock')
    elif change in ('populate', 'create-file'):
        check((target/'keep').read_bytes() == b'peer\n', 'lost peer file')
    else:
        check(not list(path.iterdir()), (change, 'wrote into peer directory'))
    if command == 'move':
        check((source/'one').read_bytes() == b'local edit\n', 'moved source')
        check(r.git('-C ../from/linked rev-parse HEAD').decode() == r.b, 'source link changed')
    if stale:
        check(index.is_file() and (index.stat().st_ino, index.read_bytes()) == original, 'retired staged index')
        check(r.git('-C ../offline show :pending') == b'private staging', 'lost private staging')
    check(not list(r.dot.rglob('*.lock')), 'leaked registration lock')
    r.git('fsck --full --strict')
    print('Verified destination peer', 'reftable' if table else 'files', command, change, flush=True)


def removal_peer(base, trace, table, change):
    r = Repo(base, FORI, trace, table)
    r.git('worktree add -q --detach ../parent/linked HEAD')
    root = base/'parent/linked'
    admin = r.dot/'worktrees/linked'
    nested = root/'local'
    nested.mkdir()
    (nested/'private').write_bytes(b'original\n')
    (root/'one').write_bytes(b'staged\n')
    r.git('-C ../parent/linked add one')
    (root/'one').write_bytes(b'not staged\n')
    dirs = {'parent': root.parent, 'registry': admin.parent, 'nested': nested}
    blocked = dirs.get(change)
    if blocked:
        mode = blocked.stat().st_mode
        try:
            blocked.chmod(0o555)
            if os.access(blocked, os.W_OK):
                return
        finally:
            blocked.chmod(mode)

    def snapshot():
        paths = [admin/'index', admin/'gitdir', root/'.git', root/'one', root/'two', nested/'private']
        if change == 'export':
            paths.append(root/'export/one')
        return [(p.stat().st_ino, p.read_bytes()) for p in paths]

    saved = []

    def peer():
        if blocked:
            blocked.chmod(0o555)
        elif change == 'edit':
            (nested/'private').write_bytes(b'new peer contents\n')
        elif change == 'replace':
            replacement = base/'replacement'
            replacement.write_bytes((root/'one').read_bytes())
            replacement.replace(root/'one')
        saved.append(snapshot())

    other = '-C ../parent/linked checkout-index --prefix=export/ -- one' if change == 'export' else 'rev-parse HEAD'
    try:
        result = r.overlap('worktree remove --force ../parent/linked', 'after-create worktrees/linked/index.lock',
                           other, pause_candidate=True, held=['worktrees/linked/gitdir.lock', 'worktrees/linked/index.lock'],
                           receipt=peer, success=(False, True))
        check(result == (128, 0) and not r.errors, (change, result, r.errors))
        check(saved == [snapshot()], ('changed checkout during refused removal', change))
    finally:
        if blocked and blocked.exists():
            blocked.chmod(mode)
    check(not list(admin.rglob('*.lock')), 'leaked worktree removal lock')
    check(r.git('-C ../parent/linked show :one') == b'staged', 'lost staged file')
    r.git('fsck --full --strict')
    retry = r.run('worktree remove --force ../parent/linked', exe=FORI)
    check(not retry.returncode and not root.exists() and not admin.exists(), ('remove retry', change, retry.stderr))


def clean_removal_peer(base, trace, table):
    # The edit follows the reservation. The status under it must still find it.
    r = Repo(base, FORI, trace, table)
    r.git('worktree add -q --detach ../linked HEAD')
    root, admin = r.base/'linked', r.dot/'worktrees/linked'
    result = r.overlap('worktree remove ../linked', 'after-create worktrees/linked/index.lock', 'rev-parse HEAD',
                       pause_candidate=True, held=['worktrees/linked/gitdir.lock', 'worktrees/linked/index.lock'],
                       receipt=lambda: (root/'two').write_bytes(b'TWO\n'), success=(False, True))
    check(result == (128, 0) and not r.errors, (result, r.errors))
    check((root/'one').is_file() and (root/'two').read_bytes() == b'TWO\n', 'removed a late edit')
    check(not list(admin.rglob('*.lock')), 'leaked worktree removal lock')
    r.git('fsck --full --strict')


def registration_access_peer(r, command, args):
    admin = r.dot/'worktrees'
    files = [r.dot/'config', admin/'held/index', admin/'held/gitdir']
    if command == 'move':
        files.append(r.base/'source/.git')

    def snapshot():
        return [(p.stat().st_ino, p.read_bytes()) for p in files]

    original = snapshot()
    tables = admin/'held/reftable'
    if command == 'add' and tables.is_dir():
        mode = tables.stat().st_mode
        try:
            tables.chmod(0o555)
            if not os.access(tables, os.W_OK):
                result = r.run('worktree add -f --relative-paths -b trial ../held HEAD', exe=FORI)
                check(result.returncode == 128 and snapshot() == original, result.stderr)
                check(not r.git('branch --list trial'), 'created branch before reserving private refs')
        finally:
            tables.chmod(mode)
    mode = admin.stat().st_mode
    try:
        admin.chmod(0o555)
        if os.access(admin, os.W_OK):
            return  # Privileged users can still rename entries.
        admin.chmod(mode)
        gate = r.base/'access'
        gate.mkdir()
        result = r.overlap(args, 'after-create worktrees/held/index.lock', 'rev-parse HEAD',
                           pause_candidate=True, held=['worktrees/held/gitdir.lock', 'worktrees/held/index.lock'],
                           receipt=lambda: admin.chmod(0o555), success=(False, True), gate_dir=gate)
        check(result == (128, 0) and not r.errors, (command, result, r.errors))
        check(snapshot() == original, 'changed config or registration after losing parent access')
        check(not (r.base/'held').exists(), 'published checkout after losing parent access')
    finally:
        admin.chmod(mode)
    check(not list(r.dot.rglob('*.lock')), 'leaked registration lock')
    check(r.git('-C ../offline show :pending') == b'private staging', 'lost private staging')
    r.git('fsck --full --strict')


def relative_format_peer(base, trace, table, command, enabled=False):
    r = Repo(base, FORI, trace, table)
    if enabled:
        r.git('config core.repositoryformatversion 1')
        r.git('config extensions.relativeWorktrees true')
    r.git('worktree add -q --detach ../held HEAD')
    (base/'held/pending').write_bytes(b'private staging\n')
    r.git('-C ../held add pending')
    (base/'held').rename(base/'offline')
    index = r.dot/'worktrees/held/index'
    config = r.dot/'config'
    saved = []

    def image(path):
        return path.stat().st_ino, path.read_bytes()

    original = image(index)
    if command == 'move':
        r.git('worktree add -q --detach ../source HEAD')
        argv = 'worktree move -f --relative-paths ../source ../held'
    else:
        argv = 'worktree add -f --relative-paths --detach ../held HEAD'
    if not enabled:
        registration_access_peer(r, command, argv)
    peer = 'config extensions.relativeWorktrees false' if enabled else 'config worktree.useRelativePaths false'
    result = r.overlap(argv, 'after-create worktrees/held/index.lock', peer,
                       pause_candidate=True, held=['worktrees/held/gitdir.lock', 'worktrees/held/index.lock'],
                       receipt=lambda: saved.append(image(config)), success=(False, True))
    check(result == (128, 0) and not r.errors, (command, result, r.errors))
    check(saved == [image(config)], 'changed peer config during format upgrade')
    check(image(index) == original and not (base/'held').exists(), 'retired offline checkout')
    check(r.git('-C ../offline show :pending') == b'private staging', 'lost staged file')
    if command == 'move':
        check(r.git('-C ../source rev-parse HEAD').decode() == r.b, 'moved source')
    check(not list(r.dot.rglob('*.lock')), 'leaked format or registration lock')
    if not table and not enabled:
        # On a clean retry, the first rename must publish both keys, and the
        # offline index must still exist until the format change succeeds.
        retry = base/'retry'
        retry.mkdir()

        def draft():
            for key, value in [('core.repositoryformatversion', b'1'), ('extensions.relativeWorktrees', b'true')]:
                check(r.git('config --file .git/config.lock --get-all ' + key) == value, ('incomplete draft', key))
            check(image(index) == original, 'retired before format publication')

        result = r.overlap(argv, 'rename repo/.git/config', 'rev-parse HEAD', pause_candidate=True,
                           held=['config.lock'], receipt=draft, gate_dir=retry)
        check(result == (0, 0) and not r.errors, (command, result, r.errors))
        check(r.git('-C ../held rev-parse HEAD').decode() == r.b, 'missing relative checkout')
        check(not list(r.dot.rglob('*.lock')), 'leaked retry lock')
    r.git('fsck --full --strict')


def worktree_branch_preflight(base, trace, table):
    r = Repo(base, FORI, trace, table)
    attrs = r.git('hash-object -w --stdin', b'one working-tree-encoding\n')
    entries = b'100644 blob ' + attrs + b'\t.gitattributes\n' + r.git('ls-tree HEAD') + b'\n'
    tree = r.git('mktree', entries).decode()
    bad = r.git('commit-tree ' + tree + ' -p HEAD -m attributes').decode()
    r.git('branch blocked ' + bad)
    r.git('tag blocked')
    r.git('branch clean')
    r.git('tag clean ' + bad)
    config = r.dot/'config'
    before = config.stat().st_ino, config.read_bytes(), r.git('for-each-ref')
    for args in ('../linked blocked', '--detach ../linked clean'):
        result = r.run('worktree add --relative-paths ' + args, exe=FORI)
        check(result.returncode == 128 and b'missing working-tree-encoding value' in result.stderr,
              (args, result.returncode, result.stderr))
        check(not (base/'linked').exists() and not (r.dot/'worktrees').exists(), 'published invalid checkout')
        check((config.stat().st_ino, config.read_bytes(), r.git('for-each-ref')) == before, 'published config or ref')
    r.git('branch existing')
    r.git('tag existing HEAD:one')
    result = r.run('worktree add -B existing ../linked HEAD~', exe=FORI)
    check(result.returncode == 128 and r.oid('refs/heads/existing') == r.b, 'reset before validating revision')
    check(not (base/'linked').exists() and not (r.dot/'worktrees').exists(), 'published non-commit checkout')
    result = r.run('worktree add ../linked clean', exe=FORI)
    check(result.returncode == 0 and (base/'linked/one').read_bytes() == b'one\n', result.stderr)
    check(r.git('-C ../linked symbolic-ref HEAD') == b'refs/heads/clean', 'detached local branch')
    r.git('fsck --full --strict')


def worktree_shadow_peer(base, trace, table):
    for name in ('topic', 'unrelated'):
        r = Repo(base/name, FORI, trace, table)
        r.git('tag topic HEAD~')
        receipt = r.base/'receipt'
        r.env.update(PEER_GIT=str(GIT), RECEIPT=str(receipt), TAG=name)
        hook = r.dot/'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('''#!/bin/sh
test "$1" = committed || exit 0
grep -q ' refs/heads/topic$' || exit 0
"$PEER_GIT" -c core.hooksPath=/dev/null update-ref "refs/tags/$TAG" HEAD && echo ok >"$RECEIPT"
''')
        hook.chmod(0o755)
        result = r.run('worktree add -q -b topic ../linked', exe=FORI)
        check(receipt.read_bytes() == b'ok\n' and r.oid('refs/tags/' + name) == r.b, 'lost peer tag')
        ok = name == 'unrelated'
        check(result.returncode == (0 if ok else 128), (name, result.returncode, result.stderr))
        check((r.base/'linked').exists() == ok and (r.dot/'worktrees/linked').exists() == ok, name)
        check(r.oid('refs/heads/topic') == r.b and not list(r.dot.rglob('*.lock')), name)
        r.git('fsck --full --strict')


def pending_branch_peer(base, trace, table, phase, change):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    orphan = phase.startswith('orphan')
    target = r.a
    if not orphan and phase != 'create':
        r.git('branch topic')
    elif orphan and phase != 'orphan':
        # The first commit can match the empty index exactly and still claim the branch.
        target = r.git('commit-tree ' + r.git('mktree').decode() + ' -m first').decode()
    r.git('branch other')
    if phase == 'refresh':
        root.mkdir()
    receipt, post = base/'receipt', base/'post'
    r.env.update(DEST=str(root), RECEIPT=str(receipt), POST=str(post), OLD=target, PEER_GIT=str(GIT),
                 PHASE=phase, CHANGE=change)
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    peer = '''
test ! -f "$RECEIPT" || exit 0
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
case "$CHANGE" in
move)
    peer update-ref -m peer HEAD "$OLD"
    test "$(peer reflog show -1 --format=%gs HEAD)" = peer ;;
delete) peer update-ref -d refs/heads/topic ;;
retarget) peer symbolic-ref refs/heads/topic refs/heads/other ;;
unrelated) peer update-ref refs/heads/other "$OLD" ;;
esac
echo done >"$RECEIPT"
'''
    (hooks/'reference-transaction').write_text('''#!/bin/sh
set -e
input=$(cat)
test "$1" = committed || exit 0
case "$PHASE:$input" in
initial:*' HEAD'|orphan:*' HEAD'|no-checkout:*' HEAD'|create:*' HEAD') ;;
reset:*' refs/heads/topic') ;;
orphan-cleanup:*' AUTO_MERGE'|cleanup:*' AUTO_MERGE') ;;
*) exit 0 ;;
esac
''' + peer)
    (hooks/'post-index-change').write_text('''#!/bin/sh
set -e
case "$PHASE" in
index|orphan-index|force) ;;
refresh)
    if ! test -f "$DEST/one"; then
        # Force a stat refresh after the staged files move, even on coarse clocks.
        touch -t 200001010000 one
        exit 0
    fi ;;
*) exit 0 ;;
esac
''' + peer)
    (hooks/'post-checkout').write_text('#!/bin/sh\necho "$2" >"$POST"\n')
    for hook in ('reference-transaction', 'post-index-change', 'post-checkout'):
        (hooks/hook).chmod(0o755)
    args = '--orphan -b topic ../linked' if orphan else '../linked topic'
    if phase == 'no-checkout':
        args = '--no-checkout ' + args
    elif phase == 'create':
        args = '-b topic ../linked'
    elif phase == 'force':
        # Force permits an occupied branch, not discarding a later peer's log.
        args = '--force --lock --reason reserved ' + args
    result = r.run('worktree add -q ' + args, exe=FORI)
    check(receipt.read_bytes() == b'done\n', ('missed branch peer', phase, change))
    if change == 'unrelated':
        check(not result.returncode and not (admin/'locked').exists(), ('refused unrelated update', result.stderr))
        check(post.read_bytes().strip().decode() == r.b and r.oid('other') == r.a, 'wrong post-checkout tip')
        check(r.git('status --porcelain', cwd=root) == b'', 'unexpected checkout changes')
    else:
        check(result.returncode == 128 and b'retained' in result.stderr and os.fsencode(admin) in result.stderr,
              (phase, change, result.returncode, result.stderr))
        reason = b'reserved\n' if phase == 'force' else b'initializing\n'
        check((admin/'locked').read_bytes() == reason and not post.exists(), 'announced stale checkout')
        check((root/'.git').is_file() and not list(base.glob('.fori-stage-*')), 'lost link or leaked stage')
        check(r.git('symbolic-ref --no-recurse HEAD', cwd=root) == b'refs/heads/topic', 'changed HEAD binding')
        if change == 'move':
            check(r.oid('topic') == target, 'lost peer tip')
            check(b'peer' in r.git('reflog show --format=%gs HEAD', cwd=root).splitlines(), 'lost peer HEAD log')
        elif change == 'delete':
            check(r.run('show-ref --verify --quiet refs/heads/topic').returncode == 1, 'resurrected deleted branch')
        else:
            check(r.git('symbolic-ref refs/heads/topic') == b'refs/heads/other' and r.oid('other') == r.b,
                  'lost same-tip symbolic change')
        for name in ('one', 'two'):
            if phase == 'refresh':
                check((root/name).read_bytes() == (name + '\n').encode(), ('lost published file', name))
            else:
                check(not (root/name).exists(), ('published stale checkout', phase, name))
        if phase in ('initial', 'orphan', 'no-checkout', 'create'):
            check(not (admin/'index').exists(), 'started reset after branch changed')
        elif not orphan:
            check(r.git('show :two', cwd=root) == b'two', 'lost the index written before the peer update')
    r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def pending_metadata(base, trace, table, change, phase='committed'):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    if change == 'config.worktree':
        r.git('config extensions.worktreeConfig true')
        r.git('config --worktree example.setting main')
    if change == 'info/sparse-checkout':
        r.git('sparse-checkout init --cone')
    peer_ref = change in ('ORIG_HEAD', 'AUTO_MERGE', 'refs/worktree/peer')
    expected = r.git('rev-parse HEAD^^{tree}') if change == 'AUTO_MERGE' else r.a.encode()
    receipt = base/'receipt'
    r.env.update(ADMIN=str(admin), DEST=str(root), PEER_GIT=str(GIT), RECEIPT=str(receipt),
                 STATE=change, VALUE=expected.decode(), PHASE=phase)
    hook = r.dot/'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('''#!/bin/sh
set -e
cat >/dev/null
test "$1" = "$PHASE" && test ! -e "$RECEIPT" || exit 0
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
case "$STATE" in
ORIG_HEAD|AUTO_MERGE|refs/worktree/peer)
    "$PEER_GIT" -C "$DEST" -c core.hooksPath=/dev/null update-ref "$STATE" "$VALUE" ;;
config.worktree)
    "$PEER_GIT" -C "$DEST" -c core.hooksPath=/dev/null config --worktree example.setting peer ;;
*)
    cd "$ADMIN"
    mkdir -p "$(dirname "$STATE")"
    echo "$VALUE" >"$STATE" ;;
esac
echo done >"$RECEIPT"
test "$PHASE" != prepared
''')
    hook.chmod(0o755)
    result = r.run('worktree add -q --detach ../linked HEAD', exe=FORI)
    check(receipt.read_bytes() == b'done\n', ('missed registration peer', change))
    check(result.returncode == 128 and os.fsencode(admin) in result.stderr and b'retained' in result.stderr,
          (phase, change, result.returncode, result.stderr))
    check((admin/'locked').read_bytes() == b'initializing\n', 'unlocked disputed registration')
    check(list(root.iterdir()) == [root/'.git'] and not (admin/'index').exists(), 'started disputed reset')
    check(not list(base.glob('.fori-stage-*')), 'leaked checkout stage')
    if peer_ref:
        check(r.git('rev-parse ' + change, cwd=root) == expected, 'replaced peer ref')
    elif change == 'config.worktree':
        check(r.git('config --worktree example.setting', cwd=root) == b'peer', 'lost peer config')
    else:
        check((admin/change).read_bytes() == expected + b'\n', ('lost peer state', change))
    if phase == 'committed':
        check(r.git('rev-parse HEAD', cwd=root).decode() == r.b, 'changed linked tip')
        r.git('fsck --full --strict', cwd=root)
        r.git('fsck --full --strict')


def pending_private_history(base, trace, table, change, late):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    receipt, veto = base/'receipt', base/'veto'
    if change in ('always', 'action', 'original'):
        r.git('config core.logAllRefUpdates always')
    if change == 'action':
        r.env['GIT_REFLOG_ACTION'] = 'custom   action'
    r.env.update(DEST=str(root), PEER_GIT=str(GIT), OLD=r.a, TIP=r.b, CHANGE=change,
                 RECEIPT=str(receipt), VETO=str(veto), LATE=str(int(late)))
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    (hooks/'post-index-change').write_text('''#!/bin/sh
set -e
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
case "$CHANGE" in
log|bisect|original|shared)
    case "$CHANGE" in
    log) name=refs/worktree/draft ;;
    bisect) name=refs/bisect/draft ;;
    original) name=ORIG_HEAD ;;
    shared) name=refs/heads/draft ;;
    esac
    peer reflog write "$name" "$OLD" "$TIP" saved
    peer reflog exists "$name"
    echo "$name" >"$RECEIPT" ;;
symbol|chain)
    peer symbolic-ref refs/worktree/draft refs/heads/missing
    if test "$CHANGE" = chain; then
        peer symbolic-ref refs/rewritten/next refs/worktree/draft
    fi
    peer symbolic-ref refs/worktree/draft >"$RECEIPT" ;;
*) echo clean >"$RECEIPT" ;;
esac
''')
    (hooks/'reference-transaction').write_text('''#!/bin/sh
input=$(cat)
test "$1" = prepared && test -f "$RECEIPT" || exit 0
if test "$LATE" = 1; then
    case "$input" in *' AUTO_MERGE') ;; *) exit 0 ;; esac
fi
echo rejected >"$VETO"
exit 1
''')
    for name in ('post-index-change', 'reference-transaction'):
        (hooks/name).chmod(0o755)
    result = r.run('worktree add -q --detach ../linked HEAD', exe=FORI)
    record = receipt.read_bytes().strip()
    check(veto.read_bytes() == b'rejected\n' and result.returncode == 128, ('missed veto', result.stderr))
    if change in ('always', 'action', 'shared'):
        check(not admin.exists() and not root.exists(), ('ordinary add retained', change, result.stderr))
        if change == 'shared':
            r.git('reflog exists refs/heads/draft')
    else:
        check(b'retained' in result.stderr and os.fsencode(admin) in result.stderr, ('lost history', result.stderr))
        check((admin/'locked').read_bytes() == b'initializing\n' and list(root.iterdir()) == [root/'.git'],
              'unlocked or published disputed checkout')
        if change in ('symbol', 'chain'):
            check(record == b'refs/heads/missing' == r.git('symbolic-ref refs/worktree/draft', cwd=root),
                  'lost unresolved target')
            if change == 'chain':
                check(r.git('symbolic-ref --no-recurse refs/rewritten/next', cwd=root) == b'refs/worktree/draft',
                      'lost symbolic chain')
            # Complete the peer's missing branch only after verifying the unresolved names.
            check(r.run('rev-parse --verify refs/worktree/draft', cwd=root).returncode != 0, 'resolved too early')
            r.git('-c core.hooksPath=/dev/null branch missing HEAD^')
            check(r.git('rev-parse refs/worktree/draft', cwd=root).decode() == r.a, 'wrong resolved draft')
        else:
            r.git('reflog exists ' + record.decode(), cwd=root)
            if change != 'original' or not late:
                check(r.run('rev-parse --verify ' + record.decode(), cwd=root).returncode != 0, 'log gained a ref')
                # Git can show the saved row once its missing ref exists.
                r.git('-c core.hooksPath=/dev/null update-ref ' + record.decode() + ' ' + r.b, cwd=root)
            history = r.git('reflog show --format=%H:%gs ' + record.decode(), cwd=root).splitlines()
            check(r.b.encode() + b':saved' in history, ('lost peer log entry', history))
        check(r.git('show :two', cwd=root) == b'two', 'lost reset index')
        r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def pending_stub(base, trace, layout, path, change, phase):
    r = Repo(base, FORI, trace, layout != 'alternate-table')
    root, admin = base/'linked', r.dot/'worktrees/linked'
    if layout != 'local':
        backend = 'files' if layout == 'alternate-files' else 'reftable'
        r.git('refs migrate --dry-run --ref-storage-format=' + backend)
        next(r.dot.glob('ref_migration.*')).rename(r.dot/'alternate')
        r.git('config core.repositoryformatversion 1')
        r.git('config extensions.refStorage ' + backend + '://alternate')
    target = (r.dot/'alternate/worktrees/linked' if path.startswith('payload/') else admin)/path.removeprefix('payload/')
    saved, receipt = base/'saved', base/'receipt'
    r.env.update(TARGET=str(target), SAVED=str(saved), RECEIPT=str(receipt), PHASE=phase, CHANGE=change)
    hook = r.dot/'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('''#!/bin/sh
set -e
cat >/dev/null
test "$1" = "$PHASE" && test ! -e "$RECEIPT" || exit 0
cp "$TARGET" "$SAVED"
case "$CHANGE" in
edit) echo draft >"$TARGET" ;;
replace) cp -p "$TARGET" "$SAVED.new"; mv "$SAVED.new" "$TARGET" ;;
esac
ls -di "$TARGET" >"$RECEIPT"
test "$PHASE" != prepared
''')
    hook.chmod(0o755)
    result = r.run('worktree add -q --detach ../linked HEAD', exe=FORI)
    inode = int(receipt.read_bytes().split()[0])
    if change == 'clean':
        if phase == 'prepared':
            check(result.returncode == 128 and not root.exists() and not admin.exists(), 'leaked vetoed checkout')
            return
        check(not result.returncode and not (admin/'locked').exists(), ('normal add blocked', result.stderr))
        check(r.git('status --porcelain', cwd=root) == b'', 'dirty ordinary checkout')
    else:
        check(result.returncode == 128 and b'retained' in result.stderr and os.fsencode(admin) in result.stderr,
              (layout, path, change, phase, result.returncode, result.stderr))
        check((admin/'locked').read_bytes() == b'initializing\n' and list(root.iterdir()) == [root/'.git'],
              'unlocked or published disputed registration')
        check(not (admin/'index').exists(), 'started checkout after stub replacement')
    expected = b'draft\n' if change == 'edit' else saved.read_bytes()
    check(target.stat().st_ino == inode and target.read_bytes() == expected, 'lost peer stub')
    if phase == 'committed':
        if change == 'edit':
            target.write_bytes(saved.read_bytes())
        check(r.git('rev-parse HEAD', cwd=root).decode() == r.b, 'wrong retained HEAD')
        r.git('fsck --full --strict', cwd=root)
        r.git('fsck --full --strict')


def private_history_peers(base, trace, table):
    for late in (False, True):
        for change in ('log', 'bisect', 'original', 'symbol', 'chain', 'shared', 'always', 'action'):
            pending_private_history(base/'history'/str(late)/change, trace, table, change, late)
    for layout in (('local', 'alternate-files') if table else ('alternate-table',)):
        paths = ['HEAD', 'refs/heads']
        if layout == 'alternate-table':
            paths += ['payload/HEAD', 'payload/refs/heads']
        for phase in ('prepared', 'committed'):
            for path in paths:
                for change in ('edit', 'replace', 'clean'):
                    pending_stub(base/layout/phase/path/change, trace, layout, path, change, phase)


def pending_cleanup_peer(base, trace, table, phase, change, mode):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    receipt, post, calls = base/'receipt', base/'post', base/'calls'
    r.git('branch topic')
    r.git('branch side HEAD^')
    if mode == 'orphan':
        empty = r.git('mktree')
    if mode == 'reuse':
        root.mkdir()
    r.env.update(DEST=str(root), ADMIN=str(admin), PEER_GIT=str(GIT), OLD=r.a, TIP=r.b,
                 PHASE=phase, CHANGE=change, RECEIPT=str(receipt), CALLS=str(calls), POST=str(post))
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    peer = '''test ! -f "$RECEIPT" || exit 0
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
case "$CHANGE" in
redirect) peer symbolic-ref ORIG_HEAD refs/heads/side ;;
original) peer update-ref ORIG_HEAD "$OLD" ;;
same) peer update-ref ORIG_HEAD "$TIP" ;;
auto) peer update-ref AUTO_MERGE "$OLD^{tree}" ;;
private) peer update-ref refs/worktree/side "$OLD" ;;
index) cp "$ADMIN/index" "$RECEIPT.index"; echo draft >"$ADMIN/index" ;;
MERGE_HEAD) echo "$OLD" >"$ADMIN/$CHANGE" ;;
*) echo saved >"$ADMIN/$CHANGE" ;;
esac
echo done >"$RECEIPT"
'''
    (hooks/'post-index-change').write_text('''#!/bin/sh
set -e
test "$PHASE" = index || exit 0
''' + peer)
    (hooks/'reference-transaction').write_text('''#!/bin/sh
set -e
input=$(cat)
test "$1" = committed || exit 0
case "$input" in
*' AUTO_MERGE') echo cleanup >>"$CALLS"; test "$PHASE" = cleanup || exit 0 ;;
*' ORIG_HEAD') echo orig >>"$CALLS"; test "$PHASE" = orig || exit 0 ;;
*' refs/heads/topic') echo reset >>"$CALLS"; test "$PHASE" = reset || exit 0 ;;
*) exit 0 ;;
esac
''' + peer)
    (hooks/'post-checkout').write_text('#!/bin/sh\necho "$2" >"$POST"\n')
    for hook in ('reference-transaction', 'post-index-change', 'post-checkout'):
        (hooks/hook).chmod(0o755)
    args = {'attached': '../linked topic', 'detached': '--detach ../linked HEAD',
            'reuse': '../linked topic', 'orphan': '--orphan -b blank ../linked'}[mode]
    result = r.run('worktree add -q ' + args, exe=FORI)
    check(receipt.read_bytes() == b'done\n', ('missed cleanup peer', phase, change, mode))
    observed = calls.read_bytes().splitlines() if calls.exists() else []
    check(r.oid('side') == r.a and r.oid('topic') == r.b, 'updated a peer branch through ORIG_HEAD')
    if change == 'private':
        check(not result.returncode and not (admin/'locked').exists(), ('ordinary add blocked', result.stderr))
        check(post.read_bytes().strip().decode() == r.b and observed.count(b'cleanup') == 2, 'incomplete add')
        check(r.git('rev-parse refs/worktree/side', cwd=root).decode() == r.a, 'lost unrelated private ref')
        check(r.git('status --porcelain', cwd=root) == b'', 'unexpected checkout changes')
    else:
        check(result.returncode == 128 and b'retained' in result.stderr and os.fsencode(admin) in result.stderr,
              ('lost cleanup peer', phase, change, mode, result.returncode, result.stderr))
        check((admin/'locked').read_bytes() == b'initializing\n' and not post.exists(), 'announced checkout')
        check(list(root.iterdir()) == [root/'.git'] and not list(base.glob('.fori-stage-*')), 'published files')
        if change == 'index':
            check((admin/'index').read_bytes() == b'draft\n', 'removed disputed index')
            # Restore the deliberately interrupted file only after checking the surviving bytes.
            (base/'receipt.index').replace(admin/'index')
        else:
            check(observed.count(b'cleanup') == int(phase == 'cleanup'), ('continued cleanup', observed))
            if phase == 'index':
                check(not observed, ('published refs after index conflict', observed))
            if change == 'redirect':
                check(r.git('symbolic-ref ORIG_HEAD', cwd=root) == b'refs/heads/side', 'lost symbolic original')
            elif change in ('original', 'same'):
                expected = r.a if change == 'original' else r.b
                check(r.git('rev-parse ORIG_HEAD', cwd=root).decode() == expected, 'lost original')
            elif change == 'auto':
                check(r.git('rev-parse AUTO_MERGE', cwd=root) == r.git('rev-parse HEAD^^{tree}'), 'lost auto merge')
            else:
                expected = r.a.encode() if change == 'MERGE_HEAD' else b'saved'
                check((admin/change).read_bytes() == expected + b'\n', ('lost merge data', change))
        if mode != 'orphan':
            check(r.git('show :two', cwd=root) == b'two', 'lost checkout index')
        else:
            check(r.git('symbolic-ref HEAD', cwd=root) == b'refs/heads/blank', 'lost orphan binding')
            r.git('diff-index --cached --quiet ' + empty.decode(), cwd=root)
    r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def cleanup_peers(base, trace, table):
    for phase, mode in [('index', 'attached'), ('index', 'detached'), ('orig', 'attached'),
                        ('reset', 'attached'), ('cleanup', 'attached'), ('cleanup', 'orphan')]:
        changes = ['MERGE_MSG', 'auto']
        if phase == 'index':
            changes += ['original', 'same', 'redirect']
        if phase == 'cleanup':
            changes += ['MERGE_HEAD', 'MERGE_RR', 'MERGE_MODE', 'MERGE_LABELS', 'SQUASH_MSG']
        if mode != 'orphan':
            changes.append('private')
        for change in changes:
            pending_cleanup_peer(base/phase/mode/change, trace, table, phase, change, mode)
    pending_cleanup_peer(base/'reuse', trace, table, 'index', 'index', 'reuse')


def pending_log_peer(base, trace, table, branch, change, late):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    receipt, veto = base/'receipt', base/'veto'
    if branch:
        r.git('branch topic')
    if change == 'disabled':
        r.git('config core.logAllRefUpdates false')
    if change == 'action':
        r.env['GIT_REFLOG_ACTION'] = 'custom   action'
    r.env.update(DEST=str(root), ADMIN=str(admin), PEER_GIT=str(GIT), OLD=r.a, NEW=r.b, CHANGE=change,
                 LATE=str(int(late)), RECEIPT=str(receipt), VETO=str(veto))
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    # Both the immediate HEAD and its resolved name and tip will match the original.
    (hooks/'post-index-change').write_text('''#!/bin/sh
set -e
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
case "$CHANGE" in
roundtrip)
    peer update-ref -m away HEAD "$OLD" "$NEW"
    peer update-ref -m back HEAD "$NEW" "$OLD" ;;
message) peer reflog write HEAD "$NEW" "$NEW" saved ;;
partial) echo abc >>"$ADMIN/logs/HEAD" ;;
esac
peer rev-parse HEAD >"$RECEIPT"
if test "$CHANGE" = message || test "$CHANGE" = roundtrip; then
    peer reflog show --format=%gs HEAD >>"$RECEIPT"
fi
''')
    (hooks/'reference-transaction').write_text('''#!/bin/sh
input=$(cat)
test "$1" = prepared && test -f "$RECEIPT" || exit 0
if test "$LATE" = 1; then
    case "$input" in *' AUTO_MERGE') ;; *) exit 0 ;; esac
fi
echo rejected >"$VETO"
exit 1
''')
    for name in ('post-index-change', 'reference-transaction'):
        (hooks/name).chmod(0o755)
    args = 'topic' if branch else '--detach HEAD'
    result = r.run('worktree add -q ../linked ' + args, exe=FORI)
    before = receipt.read_bytes().splitlines()
    check(before[0].decode() == r.b and veto.read_bytes() == b'rejected\n', 'missed reset refusal')
    check(result.returncode == 128 and not list(base.glob('.fori-stage-*')), ('wrong reset result', result.stderr))
    if change in ('roundtrip', 'message', 'partial'):
        wanted = {'roundtrip': [b'back', b'away'], 'message': [b'saved'], 'partial': []}[change]
        check(before[1:1+len(wanted)] == wanted, ('missing peer history before veto', before))
        check(b'retained' in result.stderr and os.fsencode(admin) in result.stderr, ('discarded log', result.stderr))
        check((admin/'locked').read_bytes() == b'initializing\n' and list(root.iterdir()) == [root/'.git'],
              'lost interrupted registration or published files')
        check(r.git('rev-parse HEAD', cwd=root).decode() == r.b, 'wrong retained tip')
        if change == 'partial':
            # Check the interrupted append before removing only the test fragment for fsck.
            path = admin/'logs/HEAD'
            data = path.read_bytes()
            check(data.endswith(b'\nabc\n'), 'lost unfinished log entry')
            path.write_bytes(data[:-4])
        else:
            history = r.git('reflog show --format=%gs HEAD', cwd=root).splitlines()
            check(history[-len(wanted):] == wanted, ('lost peer history', history))
        check(r.git('show :two', cwd=root) == b'two', 'lost reset index')
        r.git('fsck --full --strict', cwd=root)
    else:
        check(not admin.exists() and not root.exists(), ('ordinary failure retained', change, result.stderr))
    r.git('fsck --full --strict')


def pending_orphan_peer(base, trace, table, change, during_cleanup):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    receipt = base/'receipt'
    empty = r.git('mktree')
    r.env.update(DEST=str(root), ADMIN=str(admin), RECEIPT=str(receipt), PEER_GIT=str(GIT), TIP=r.a)
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    actions = {'nothing': ':', 'index': 'echo saved >draft; peer add draft; rm draft',
               'intent': 'echo saved >draft; peer add -N draft; rm draft',
               'ref': 'peer update-ref refs/worktree/peer "$TIP"', 'orig': 'peer update-ref ORIG_HEAD "$TIP"',
               'message': 'echo merge >"$ADMIN/MERGE_MSG"',
               'todo': 'mkdir "$ADMIN/sequencer"; echo pick >"$ADMIN/sequencer/todo"',
               'lock': 'echo draft >"$ADMIN/config.worktree.lock"'}
    peer = '''set -e
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
''' + actions[change] + '\necho done >"$RECEIPT"\n'
    veto = '''#!/bin/sh
input=$(cat)
case "$input" in *' AUTO_MERGE') ;; *) exit 0 ;; esac
'''
    if during_cleanup and change in ('ref', 'orig'):
        # The private stack is locked at prepared. Write after the first cleanup and veto the second.
        veto += '''if test -f "$RECEIPT"; then
    test "$1" != prepared
    exit $?
fi
test "$1" = committed || exit 0
''' + peer
    else:
        veto += 'test "$1" = prepared || exit 0\n'
        if during_cleanup:
            veto += peer
        else:
            (hooks/'post-index-change').write_text('#!/bin/sh\n' + peer)
            (hooks/'post-index-change').chmod(0o755)
        veto += 'exit 1\n'
    (hooks/'reference-transaction').write_text(veto)
    (hooks/'reference-transaction').chmod(0o755)
    result = r.run('worktree add -q --orphan -b blank ../linked', exe=FORI)
    check(receipt.read_bytes() == b'done\n' and result.returncode == 128, ('missed orphan peer', result.stderr))
    if change == 'nothing':
        check(not admin.exists() and not root.exists(), ('leaked orphan registration', result.stderr))
    else:
        check(b'retained' in result.stderr and os.fsencode(admin) in result.stderr, ('lost orphan', result.stderr))
        check((admin/'locked').read_bytes() == b'initializing\n' and list(root.iterdir()) == [root/'.git'],
              'orphan checkout unlocked or populated')
        check(r.git('symbolic-ref HEAD', cwd=root) == b'refs/heads/blank', 'wrong orphan HEAD')
        check(r.run('rev-parse --verify HEAD', cwd=root).returncode != 0, 'orphan unexpectedly born')
        if change == 'index':
            check(r.git('show :draft', cwd=root) == b'saved', 'lost orphan staging')
        elif change == 'intent':
            check(r.git('ls-files', cwd=root) == b'draft', 'lost intent entry')
        else:
            r.git('diff-index --cached --quiet ' + empty.decode(), cwd=root)
            if change in ('ref', 'orig'):
                name = 'ORIG_HEAD' if change == 'orig' else 'refs/worktree/peer'
                check(r.git('rev-parse ' + name, cwd=root).decode() == r.a, 'lost orphan ref')
            else:
                files = {'lock': ('config.worktree.lock', b'draft\n'), 'message': ('MERGE_MSG', b'merge\n'),
                         'todo': ('sequencer/todo', b'pick\n')}
                name, data = files[change]
                check((admin/name).read_bytes() == data, ('lost orphan state', change))
        r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def pending_reset_rejected(base, trace, table, change):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    hooks = r.dot/'hooks'
    hooks.mkdir(exist_ok=True)
    receipt = base/'receipt'
    r.env.update(DEST=str(root), ADMIN=str(admin), RECEIPT=str(receipt), PEER_GIT=str(GIT))
    if change in ('inherit', 'config', 'patterns'):
        r.git('sparse-checkout init --cone')
        r.git('config --worktree example.setting inherited')
    actions = {'nothing': ':', 'index': 'echo saved >pending; peer add pending; rm pending',
               'inherit': 'test -f "$ADMIN/info/sparse-checkout" && test -f "$ADMIN/config.worktree" || exit 1',
               'config': 'peer config --worktree example.setting peer',
               'patterns': 'echo /peer/ >"$ADMIN/info/sparse-checkout"',
               'ref': 'peer update-ref refs/worktree/peer HEAD^',
               'orig': 'peer update-ref ORIG_HEAD HEAD^',
               'lock': 'echo draft >"$ADMIN/config.worktree.lock"',
               'todo': 'mkdir "$ADMIN/sequencer"; echo pick >"$ADMIN/sequencer/todo"',
               'message': 'echo merge >"$ADMIN/MERGE_MSG"'}
    # Leave the destination empty: only the peer's private metadata proves ownership.
    (hooks/'post-index-change').write_text('''#!/bin/sh
set -e
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
''' + actions[change] + '\necho done >"$RECEIPT"\n')
    (hooks/'reference-transaction').write_text('''#!/bin/sh
cat >/dev/null
if test "$1" = prepared && test -f "$RECEIPT"; then exit 1; fi
''')
    for name in ('post-index-change', 'reference-transaction'):
        (hooks/name).chmod(0o755)
    result = r.run('worktree add -q --detach ../linked HEAD', exe=FORI)
    check(receipt.read_bytes() == b'done\n' and result.returncode == 128, ('missed reset veto', result.stderr))
    if change in ('nothing', 'inherit'):
        check(not root.exists() and not admin.exists(), 'ordinary veto left registration')
    else:
        check(os.fsencode(admin) in result.stderr and (admin/'locked').is_file(), ('lost peer', result.stderr))
        check(list(root.iterdir()) == [root/'.git'], 'published vetoed checkout')
        if change == 'index':
            check(r.git('show :pending', cwd=root) == b'saved', 'lost staged peer bytes')
        elif change in ('ref', 'orig'):
            name = 'ORIG_HEAD' if change == 'orig' else 'refs/worktree/peer'
            check(r.git('rev-parse ' + name, cwd=root).decode() == r.a, ('lost private peer tip', name))
        elif change == 'config':
            check(r.git('config --worktree example.setting', cwd=root) == b'peer', 'lost peer config')
        else:
            files = {'patterns': ('info/sparse-checkout', b'/peer/\n'),
                     'lock': ('config.worktree.lock', b'draft\n'), 'todo': ('sequencer/todo', b'pick\n'),
                     'message': ('MERGE_MSG', b'merge\n')}
            path, data = files[change]
            check((admin/path).read_bytes() == data, ('lost peer draft', change))
        r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def pending_rejected(base, trace, table):
    r = Repo(base, FORI, trace, table)
    admin = r.dot/'worktrees/linked'
    hook = r.dot/'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    r.env['ADMIN'] = str(admin)
    hook.write_text('''#!/bin/sh
cat >/dev/null
test "$1" = prepared || exit 0
if test "$DRAFT" = yes; then echo peer >"$ADMIN/index.lock"; fi
exit 1
''')
    hook.chmod(0o755)
    command = 'worktree add -q --detach ../linked HEAD'
    root = base/'linked'
    r.env['DRAFT'] = 'no'
    rejected = r.run(command, exe=FORI)
    check(rejected.returncode != 0 and not root.exists() and not admin.exists(), 'leaked rejected checkout')
    r.git('fsck --full --strict')
    r.env['DRAFT'] = 'yes'
    blocked = r.run(command, exe=FORI)
    check(blocked.returncode == 128 and os.fsencode(admin) in blocked.stderr, ('missing recovery path', blocked.stderr))
    check((admin/'index.lock').read_bytes() == b'peer\n' and (admin/'locked').is_file(), 'lost rejected draft')
    check((root/'.git').is_file() and not (root/'one').exists(), 'incorrect rejected checkout state')


def worktree_result_peer(base, trace, table, mode, change):
    r = Repo(base/mode/change, FORI, trace, table)
    root, admin = r.base/'linked', r.dot/'worktrees/linked'
    saved, receipt = r.base/'saved', r.base/'receipt'
    locked = mode == 'locked'
    attached = mode in ('branch', 'locked')
    if mode == 'reuse':
        root.mkdir()
    r.git('branch other')
    r.env.update(PEER_GIT=str(GIT), DEST=str(root), ADMIN=str(admin), SAVED=str(saved), RECEIPT=str(receipt))
    actions = {
        'head': 'peer update-ref HEAD HEAD^',
        'attach': 'peer symbolic-ref HEAD refs/heads/other',
        'detach': 'peer update-ref --no-deref HEAD HEAD',
        'index': 'mv "$ADMIN/index" "$SAVED"',
        'corrupt': 'mv "$ADMIN/index" "$SAVED"; echo peer >"$ADMIN/index"',
        'gitfile': 'mv .git "$SAVED"; cp "$SAVED" .git',
        'common': 'mv "$ADMIN/commondir" "$SAVED"; cp "$SAVED" "$ADMIN/commondir"',
        'stub': 'mv "$ADMIN/HEAD" "$SAVED"; cp "$SAVED" "$ADMIN/HEAD"',
        'heads': 'mv "$ADMIN/refs/heads" "$SAVED"; cp "$SAVED" "$ADMIN/refs/heads"',
        'backlink': 'echo peer >"$ADMIN/gitdir"',
        'marker': 'echo peer >"$ADMIN/locked"',
        'unlock': 'rm "$ADMIN/locked"',
        'admin': 'mv "$ADMIN" "$SAVED"; cp -R "$SAVED" "$ADMIN"',
        'root': 'cd ..; mv "$DEST" "$SAVED"; cp -R "$SAVED" "$DEST"',
        'staged': 'echo saved >pending; peer add pending; echo local >pending',
        'unrelated': 'peer branch unrelated HEAD^; echo local >pending',
        'veto': 'peer update-ref HEAD HEAD^; exit 7',
        'clean': ':',
    }
    if change in ('split', 'shared', 'delta'):
        actions[change] = index_hook(change)
    hook = r.dot/'hooks/post-checkout'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('''#!/bin/sh
set -e
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
test "$PWD" = "$DEST" || test "$(pwd -P)" = "$(cd "$DEST" && pwd -P)"
echo "$1 $2 $3" >>"$RECEIPT"
''' + actions[change] + '\n')
    hook.chmod(0o755)
    flags = '-b topic' if attached else '--detach'
    if locked:
        flags += ' --relative-paths --lock --reason keep'
    if mode != 'branch':
        flags += ' -q'
    result = r.run('worktree add ' + flags + ' ../linked HEAD', exe=FORI)
    check(receipt.read_text().split() == ['0' * len(r.b), r.b, '1'], (mode, change, result.stderr))
    check((root/'one').read_bytes() == b'one\n' and (root/'two').read_bytes() == b'two\n', (mode, change))
    check((admin/'locked').exists() == (locked and change != 'unlock'), (mode, change))
    if locked and change != 'unlock':
        check((admin/'locked').read_bytes() == (b'peer\n' if change == 'marker' else b'keep\n'), change)
    if change in ('split', 'shared', 'delta'):
        check_hook_index(root, admin, change)
    if change in ('index', 'corrupt'):
        index = admin/'index'
        check(index.read_bytes() == b'peer\n' if change == 'corrupt' else not index.exists(), change)
        saved.replace(index)
    if change in ('root', 'admin', 'gitfile', 'common', 'stub', 'heads'):
        current = {'root': root, 'admin': admin, 'gitfile': root/'.git', 'common': admin/'commondir',
                   'stub': admin/'HEAD', 'heads': admin/'refs/heads'}[change]
        check(saved.stat().st_ino != current.stat().st_ino, change)
    if change == 'backlink':
        check((admin/'gitdir').read_bytes() == b'peer\n', change)
        (admin/'gitdir').write_bytes(os.fsencode(root/'.git') + b'\n')
    if change in ('staged', 'unrelated'):
        check((root/'pending').read_bytes() == b'local\n', change)
        if change == 'staged':
            check(r.git('show :pending', cwd=root) == b'saved', change)
        else:
            check(r.oid('unrelated') == r.a, change)
    branch = b'refs/heads/topic' if attached and change != 'detach' else b''
    if change == 'attach':
        branch = b'refs/heads/other'
    check(r.run('symbolic-ref -q HEAD', cwd=root).stdout.strip() == branch, (mode, change))
    check(r.git('rev-parse HEAD', cwd=root).decode() == (r.a if change in ('head', 'veto') else r.b), change)
    check(not list(r.dot.rglob('*.lock')), change)
    r.git('fsck --strict', cwd=root)
    r.git('fsck --strict')
    expected = 7 if change == 'veto' else 0 if change in ('clean', 'staged', 'unrelated', 'split') else 128
    check(result.returncode == expected and b'not supported by fori yet' not in result.stderr,
          (mode, change, result.returncode, result.stderr))


def worktree_index_result(base, trace, table, reuse, change):
    r = Repo(base/str(reuse)/change, FORI, trace, table)
    admin, root = r.dot/'worktrees/linked', r.base/'linked'
    if reuse:
        root.mkdir()
    saved, receipt = r.base/'saved', r.base/'receipt'
    r.env.update(ADMIN=str(admin), SAVED=str(saved), RECEIPT=str(receipt))
    hook = r.dot/'hooks/post-index-change'
    hook.parent.mkdir(exist_ok=True)
    action = {'missing': ':', 'corrupt': 'echo peer >"$ADMIN/index"', 'copy': 'cp "$SAVED" "$ADMIN/index"'}
    hook.write_text('''#!/bin/sh
set -e
test ! -e "$SAVED" || exit 0
mv "$ADMIN/index" "$SAVED"
''' + action[change] + '\n')
    hook.chmod(0o755)
    post = r.dot/'hooks/post-checkout'
    post.write_text('#!/bin/sh\necho done >"$RECEIPT"\n')
    post.chmod(0o755)
    result = r.run('worktree add -q --detach ../linked HEAD', exe=FORI)
    check(saved.is_file() and (root/'.git').is_file(), (reuse, change, result.stderr))
    if change == 'copy':
        check(result.returncode == 0 and receipt.read_bytes() == b'done\n', (reuse, change, result.stderr))
        check((root/'two').read_bytes() == b'two\n' and not (admin/'locked').exists(), change)
    else:
        index = admin/'index'
        check(index.read_bytes() == b'peer\n' if change == 'corrupt' else not index.exists(), change)
        check(result.returncode == 128 and b'retained' in result.stderr and not receipt.exists(),
              (reuse, change, result.returncode, result.stderr))
        check((admin/'locked').read_bytes() == b'initializing\n' and not (root/'one').exists()
              and not (root/'two').exists(), change)
        saved.replace(index)
    check(not list(r.base.glob('.fori-stage-*')) and not list(r.dot.rglob('*.lock')), change)
    r.git('fsck --strict', cwd=root)
    r.git('fsck --strict')


def worktree_result_peers(base, trace, table):
    for reuse in (False, True):
        for change in ('missing', 'corrupt', 'copy'):
            worktree_index_result(base/'index-hook', trace, table, reuse, change)
    for mode in ('new', 'reuse', 'branch', 'locked'):
        cases = ['head', 'attach', 'gitfile', 'index', 'staged', 'clean']
        if mode in ('new', 'locked'):
            cases += ['admin', 'root', 'backlink', 'common', 'corrupt', 'unrelated', 'veto', 'split', 'shared', 'delta']
        if mode in ('branch', 'locked'):
            cases.append('detach')
        if mode == 'locked':
            cases += ['marker', 'unlock']
            if table:
                cases += ['stub', 'heads']
        for case in cases:
            worktree_result_peer(base, trace, table, mode, case)


def pending_checkout_peer(base, trace, table, event, change, reuse=False):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    if reuse:
        root.mkdir()
    receipt = base/'receipt'
    r.env.update(PEER_GIT=str(GIT), DEST=str(root), ADMIN=str(admin), RECEIPT=str(receipt))
    hook = r.dot/'hooks'/event
    hook.parent.mkdir(exist_ok=True)
    actions = {
        'staged': 'echo saved >pending; peer add pending; echo local >pending',
        'index': 'echo saved >pending; peer add pending; rm pending',
        'busy': 'echo draft >"$ADMIN/index.lock"',
        'marker': 'echo travel >"$ADMIN/locked"',
        'backlink': 'echo moved >"$ADMIN/gitdir"',
        'gitfile': 'echo moved >.git',
        'common': 'echo moved >"$ADMIN/commondir"',
        'head': 'peer update-ref HEAD HEAD^',
        'private': 'peer update-ref refs/worktree/peer HEAD^; echo local >pending',
    }
    guard = 'cat >/dev/null\ntest "$1" = committed || exit 0\n' if event == 'reference-transaction' else ''
    hook.write_text('#!/bin/sh\nset -e\n' + guard + '''test ! -e "$RECEIPT" || exit 0
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE
cd "$DEST"
peer () { "$PEER_GIT" -c core.hooksPath=/dev/null "$@"; }
''' + actions[change] + '\necho done >"$RECEIPT"\n')
    hook.chmod(0o755)
    result = r.run('worktree add -q --detach ../linked HEAD', exe=FORI)
    check(receipt.read_bytes() == b'done\n', ('missed checkout peer', event, change))
    check(result.returncode == 128 and b'retained' in result.stderr, (event, change, result.returncode, result.stderr))
    check(not (root/'one').exists() and not (root/'two').exists(), 'published disputed checkout')
    check(not list(base.glob('.fori-stage-*')), 'leaked private checkout')
    reason = b'travel\n' if change == 'marker' else b'initializing\n'
    check((admin/'locked').read_bytes() == reason, 'lost worktree protection')
    if change in ('staged', 'private'):
        check((root/'pending').read_bytes() == b'local\n', 'lost local edit')
    if change in ('staged', 'index'):
        check(r.git('show :pending', cwd=root) == b'saved', 'lost peer index')
    if change == 'private':
        check(r.git('rev-parse refs/worktree/peer', cwd=root).decode() == r.a, 'lost peer ref')
    if change == 'busy':
        check((admin/'index.lock').read_bytes() == b'draft\n', 'lost peer lock')
        (admin/'index.lock').unlink()
    # Restore only the deliberately changed pointer in this disposable repository.
    pointers = {'gitfile': (root/'.git', b'gitdir: ' + os.fsencode(admin)),
                'backlink': (admin/'gitdir', os.fsencode(root/'.git')), 'common': (admin/'commondir', b'../..')}
    if change in pointers:
        path, original = pointers[change]
        check(path.read_bytes() == b'moved\n', 'overwrote changed worktree pointer')
        path.write_bytes(original + b'\n')
    check(r.git('rev-parse HEAD', cwd=root).decode() == (r.a if change == 'head' else r.b), 'wrong recovered HEAD')
    r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def add_branch_retirement(base, trace, table, change):
    r = Repo(base, FORI, trace, table)
    root, offline = base/'held', base/'offline'
    admin = r.dot/'worktrees/held'
    r.git('worktree add -q --detach ../held HEAD')
    (root/'pending').write_bytes(b'saved\n')
    r.git('-C ../held add pending')
    r.git('-C ../held update-ref refs/worktree/private HEAD^')
    (root/'pending').write_bytes(b'local\n')
    root.rename(offline)
    args = 'worktree add -q -f --relative-paths '
    if change == 'orphan':
        args += '--orphan -b topic ../held'
        peer = 'branch topic HEAD^'
    elif change == 'delete':
        args += '-b topic ../held HEAD'
        peer = 'update-ref -d refs/heads/topic'
    else:
        r.git('branch topic HEAD')
        args += '../held topic'
        peer = ('symbolic-ref refs/heads/topic refs/heads/main' if change == 'alias' else
                'update-ref refs/heads/topic HEAD^')

    def image():
        return {p: (p.stat().st_ino, p.read_bytes()) for p in admin.rglob('*') if p.is_file()}

    before = image()
    config = (r.dot/'config').read_bytes()
    late = change == 'late'
    gate = 'after-rename retired' if late else 'after-create worktrees/held/index.lock'
    held = [] if late else ['worktrees/held/gitdir.lock', 'worktrees/held/index.lock']
    status = r.overlap(args, gate, peer, pause_candidate=True, held=held, success=(False, True))
    check(status == (128, 0) and not r.errors, (change, status, r.errors))
    check(not root.exists() and image() == before, ('lost offline registration', change))
    check(not list(r.dot.glob('.fori-stage-*')), 'leaked retirement stage')
    check(r.git('show :pending', cwd=offline) == b'saved' and (offline/'pending').read_bytes() == b'local\n',
          'lost offline edits')
    check(r.git('rev-parse refs/worktree/private', cwd=offline).decode() == r.a, 'lost private ref')
    if not late:
        check((r.dot/'config').read_bytes() == config, 'changed format after losing branch')
    if change == 'delete':
        check(r.run('rev-parse --verify refs/heads/topic').returncode != 0, 'recreated deleted branch')
    elif change == 'alias':
        check(r.git('symbolic-ref refs/heads/topic') == b'refs/heads/main', 'lost peer symbolic target')
    else:
        check(r.oid('refs/heads/topic') == r.a, 'lost peer branch tip')
    r.git('fsck --full --strict')


def add_offline_peer(base, trace, table, force):
    r = Repo(base, FORI, trace, table)
    root, offline = base/'linked', base/'offline'
    admin = r.dot/'worktrees/linked'
    hook = r.dot/'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    r.env['PEER_GIT'] = str(GIT)
    r.env['RECEIPT'] = str(r.root/'receipt')
    hook.write_text('''#!/bin/sh
set -e
cat >/dev/null
test "$1" = committed && test ! -f "$RECEIPT" || exit 0
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE
"$PEER_GIT" -c core.hooksPath=/dev/null worktree add -q --detach ../linked HEAD^
echo staged >../linked/pending
"$PEER_GIT" -c core.hooksPath=/dev/null -C ../linked add pending
mv ../linked ../offline
echo done >"$RECEIPT"
''')
    hook.chmod(0o755)
    config = (r.dot/'config').read_bytes()
    option = '-f ' if force else ''
    result = r.run('worktree add -q ' + option + '--relative-paths -b topic ../linked HEAD', exe=FORI)
    check((r.root/'receipt').read_bytes() == b'done\n', 'missed branch hook')
    check(result.returncode == 128 and not root.exists(), ('registered peer destination twice', result.stderr))
    check(list(admin.parent.iterdir()) == [admin], 'changed peer registration')
    check((r.dot/'config').read_bytes() == config, 'enabled relative links after peer registration')
    check(r.git('show :pending', cwd=offline) == b'staged', 'lost peer staging')
    check(r.git('rev-parse HEAD', cwd=offline).decode() == r.a, 'lost offline HEAD')
    check(r.oid('refs/heads/topic') == r.b, 'rolled back published branch')
    r.git('fsck --full --strict')


def retirement_access(base, trace, table, action):
    r = Repo(base, FORI, trace, table)
    root = base/'linked'
    admin = r.dot/'worktrees/linked'
    r.git('worktree add -q --detach ../linked HEAD')
    (root/'pending').write_bytes(b'staged\n')
    r.git('-C ../linked add pending')
    r.git('-C ../linked update-ref refs/worktree/private HEAD^')
    (root/'pending').write_bytes(b'local\n')
    if action not in ('live', 'late'):
        root.rename(base/'offline')
        root = base/'offline'
    if action == 'move':
        r.git('worktree add -q --detach ../source HEAD')
    if action == 'batch':
        r.git('worktree add -q --detach ../other HEAD')
        (base/'other').rename(base/'offline-other')
        _, admin = admin.parent.iterdir()
    private = admin/'rebase-merge'
    private.mkdir()
    (private/'message').write_bytes(b'draft\n')
    mode = private.stat().st_mode
    commands = {'live': 'remove -f ../linked', 'missing': 'remove ../linked',
                'prune': 'prune --expire now', 'batch': 'prune --expire now',
                'add': 'add -f --relative-paths -b new ../linked HEAD',
                'move': 'move -f --relative-paths ../source ../linked'}

    def snapshot():
        return {p: (p.stat().st_ino, p.read_bytes()) for d in (admin.parent, root, base/'source')
                for p in d.rglob('*') if p.is_file()}

    before = snapshot()
    config = (r.dot/'config').read_bytes()
    try:
        private.chmod(0o555)
        if os.access(private, os.W_OK):
            return
        if action == 'late':
            private.chmod(mode)
            status = r.overlap('worktree remove -f ../linked', 'after-create worktrees/linked/gitdir.lock',
                               'rev-parse HEAD', pause_candidate=True, held=['worktrees/linked/gitdir.lock'],
                               receipt=lambda: private.chmod(0o555), success=(False, True))
            check(status == (128, 0) and not r.errors, (status, r.errors))
        else:
            result = r.run('worktree ' + commands[action], exe=FORI)
            check(result.returncode == 128, (action, result.stderr))
        check(snapshot() == before and not list(r.dot.glob('.fori-stage-*')), ('partial retirement', action))
        check((r.dot/'config').read_bytes() == config, 'changed link format before access check')
        check(r.run('rev-parse --verify refs/heads/new').returncode != 0, 'created branch before access check')
    finally:
        for directory in r.dot.rglob('rebase-merge'):
            directory.chmod(mode)
    check(r.git('show :pending', cwd=root) == b'staged', 'lost pending index')
    check(r.git('rev-parse refs/worktree/private', cwd=root).decode() == r.a, 'lost private tip')
    r.git('fsck --full --strict')


def prune_descriptors(base, trace, table):
    r = Repo(base, FORI, trace, table)
    r.git('worktree add -q --no-checkout --detach ../linked HEAD')
    (base/'linked').rename(base/'offline')
    admin = r.dot/'worktrees/linked'
    # Each candidate has its own registration but none needs an open pin while waiting.
    for i in range(64):
        copy = admin.parent/str(i)
        shutil.copytree(admin, copy)
        (copy/'gitdir').write_bytes(os.fsencode(base/str(i)/'.git') + b'\n')
    limited(r, 'worktree prune --expire now', cap=48)
    check(not admin.parent.exists(), 'incomplete prune under descriptor limit')
    r.git('fsck --full --strict')


def prune_batch(base, trace, table, change):
    r = Repo(base, FORI, trace, table)
    for name in ('first', 'second'):
        root = base/name
        r.git('worktree add -q --detach ../' + name + ' HEAD')
        (root/'pending').write_bytes(name.encode())
        r.git('add pending', cwd=root)
        root.rename(base/('offline-' + name))
    # Prune uses directory order, not the lexicographic order of checkout paths.
    first, last = (r.dot/'worktrees').iterdir()
    offline = base/('offline-' + last.name)
    command = 'worktree prune --expire now'
    if change in ('index', 'ref'):
        (offline/'pending').write_bytes(b'peer')
        peer = 'add pending' if change == 'index' else 'update-ref refs/worktree/peer HEAD^'
        lock = 'worktrees/' + first.name + '/gitdir.lock'
        result = r.overlap(command, 'after-create ' + lock, '-C ../' + offline.name + ' ' + peer,
                           pause_candidate=True, held=[lock], success=(False, True))
        check(result == (128, 0) and not r.errors, (change, result, r.errors))
        check(not first.exists() and last.exists(), 'lost or skipped wrong registration')
        if change == 'ref':
            check(r.git('rev-parse refs/worktree/peer', cwd=offline).decode() == r.a, 'lost peer ref')
        expected = b'peer' if change == 'index' else last.name.encode()
        check(r.git('show :pending', cwd=offline) == expected, 'lost later index')
        check(not list(last.rglob('*.lock')), 'leaked reservation')
    else:
        broken = last/change
        if change == 'HEAD':
            broken.rename(base/'saved')
        else:
            broken.write_bytes(b'peer draft\n')

        def image():
            return {p: (p.stat().st_ino, p.read_bytes()) for p in first.parent.rglob('*') if p.is_file()}

        before = image()
        result = r.run(command, exe=FORI)
        check(result.returncode == 128 and image() == before, ('partial prune', change, result.stderr))
        if change == 'HEAD':
            (base/'saved').rename(broken)
        else:
            broken.unlink()
        for directory in (first, last):
            cwd = base/('offline-' + directory.name)
            check(r.git('show :pending', cwd=cwd) == directory.name.encode(), 'lost staged content')
        retry = r.run(command, exe=FORI)
        check(not retry.returncode and not first.exists() and not last.exists(), ('prune retry', retry.stderr))
    r.git('fsck --full --strict')


def link_boundary(r, trace, command, stop, peer):
    gates = r.base/'gates'
    gates.mkdir()
    env = dict(r.env, **trace, OV_MOVE_DIR=str(gates))
    with subprocess.Popen(argv(FORI, command), cwd=r.root, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, 'link publication timeout')
                for marker in gates.iterdir():
                    if marker.name.startswith(stop[0]) and Path(os.readlink(marker)).name == stop[1]:
                        peer()
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            _, err = proc.communicate(timeout=TIMEOUT)
    return proc.returncode, err


def move_link_peer(base, trace, table, phase, change, relative):
    r = Repo(base, FORI, trace, table)
    root, moved = base/'linked', base/'moved'
    admin = r.dot/'worktrees/linked'
    r.git('worktree add -q --detach ../linked HEAD')
    (root/'pending').write_bytes(b'staged\n')
    r.git('add pending', cwd=root)
    (root/'pending').write_bytes(b'local\n')
    r.git('update-ref refs/worktree/keep HEAD^', cwd=root)
    before_move = phase in ('take', 'stale', 'format')
    current = root if before_move else moved
    front, back = current/'.git', admin/'gitdir'
    paths = {'front': front, 'back': back, 'draft': admin/'gitdir.lock',
             'reservation': current/'.git.lock', 'marker': admin/'locked', 'other': current/'pending',
             'reconnect': root/'.git'}
    victim = paths[change.split('-')[0]]
    command = 'worktree move ' + ('--relative-paths ' if relative else '') + '../linked ../moved'
    receipt = []

    def image(path):
        return path.stat().st_ino, path.read_bytes()

    saved = image(admin/'index')
    if phase == 'stale':
        r.git('worktree add -q --detach ../moved HEAD')
        (moved/'offline').write_bytes(b'private\n')
        r.git('add offline', cwd=moved)
        moved.rename(base/'offline')
        stale = r.dot/'worktrees/moved/index'
        original = image(stale)
        command = command.replace('move ', 'move -f ')

    def peer():
        check(not receipt and (admin/'gitdir.lock').is_file(), 'missing move reservation')
        if change.endswith('-edit'):
            data = victim.read_bytes()
            check(len(data) > 2, 'expected a populated move link')
            (base/'saved').write_bytes(data)
            with victim.open('r+b') as out:
                out.seek(-2, os.SEEK_END)
                out.write(b'X' if data[-2:] != b'X\n' else b'Y')
        elif change == 'reconnect':
            root.mkdir()
            victim.write_bytes(b'gitdir: ' + os.fsencode(admin) + b'\n')
        elif change.endswith('-replace'):
            shutil.copy2(victim, base/'new')
            (base/'new').replace(victim)
        elif change.endswith('-space'):
            with victim.open('ab') as out:
                out.write(b' \t\n')
        else:
            victim.write_bytes(b'peer edit\n')
        receipt.append((image(victim), image(front), image(back)))

    if phase in ('take', 'stale', 'rewrite'):
        lock = 'worktrees/linked/gitdir.lock'
        gate = {'take': lock, 'stale': 'worktrees/moved/index.lock', 'rewrite': 'moved/.git.lock'}[phase]
        status, other = r.overlap(command, 'after-create ' + gate, 'rev-parse HEAD', pause_candidate=True,
                                  held=[lock], receipt=peer, success=(change == 'other', True))
        if phase == 'stale' and change != 'other':
            check(stale.is_file() and image(stale) == original, ('retired offline index', change, status))
        check(not other and not r.errors, ('move gate', r.errors))
        err = r.gated_stderr
    else:
        name = {'format': 'config', 'moved': 'moved', 'published': '.git'}[phase]
        status, err = link_boundary(r, trace, command, ('rename-after-', name), peer)
    check(len(receipt) == 1 and image(admin/'index') == saved, ('missed move or changed index', phase, change))
    if change == 'other':
        check(not status and image(moved/'pending') == receipt[0][0], ('lost local edit', err))
        current = moved
    else:
        check(status == 128 and current.is_dir() and ((moved if before_move else root).exists() == (change == 'reconnect')),
              ('unexpected move publication', phase, change, status, err))
        check((image(victim), image(front), image(back)) == receipt[0], ('lost move peer', phase, change))
        if not before_move:
            check(b'could not finish worktree move' in err and os.fsencode(moved) in err, ('missing recovery path', err))
        if phase == 'published':
            check(b'gitfile published' in err and os.fsencode(back) in err, ('missing partial move diagnostic', err))
        if change in ('draft', 'reservation', 'marker', 'reconnect') or change.startswith('draft-'):
            victim.unlink()
        elif change.endswith('-edit'):
            victim.write_bytes((base/'saved').read_bytes())
        elif change.endswith('-space'):
            victim.write_bytes(receipt[0][0][1][:-3])
        check((current/'pending').read_bytes() == b'local\n', 'lost local content')
    check(not (admin/'gitdir.lock').exists() and not (current/'.git.lock').exists(), 'leaked move lock')
    if phase == 'stale' and status:
        check(image(stale) == original and r.git('show :offline', cwd=base/'offline') == b'private',
              'lost offline staging on disputed move')
    if current == moved and status:
        r.git('worktree repair ../moved')
    check(r.git('show :pending', cwd=current) == b'staged', 'lost staged content')
    check(r.git('rev-parse refs/worktree/keep', cwd=current).decode() == r.a, 'lost private reference')
    r.git('fsck --full --strict', cwd=current)
    r.git('fsck --full --strict')


def move_link_peers(base, trace, table):
    for relative in (False, True):
        phases = ('take', 'format', 'moved', 'rewrite', 'published') if relative else ('take', 'stale', 'moved')
        for phase in phases:
            changes = ['front-space', 'back-space', 'back-replace', 'draft', 'other']
            if phase in ('moved', 'published'):
                changes.extend(['front-replace', 'marker', 'reservation', 'draft-replace', 'reconnect',
                                'front-edit', 'back-edit', 'draft-edit'])
            if phase == 'rewrite':
                changes.append('reservation')
            for change in changes:
                move_link_peer(base/str(relative)/phase/change, trace, table, phase, change, relative)


def repair_peer(base, trace, table, phase, side, change):
    r = Repo(base, FORI, trace, table)
    root, admin = base/'linked', r.dot/'worktrees/linked'
    r.git('worktree add -q --detach ../linked HEAD')
    (root/'draft').write_bytes(b'saved\n')
    r.git('-C ../linked add draft')
    r.git('-C ../linked update-ref refs/worktree/peer HEAD^')
    file, pointer = root/'.git', admin/'gitdir'
    links = [file, pointer]
    locks = [root/'.git.lock', admin/'gitdir.lock']
    victim = (locks if change == 'draft' else links)[side]
    if change == 'create':
        victim.unlink()
    index = admin/'index'

    def image(path):
        return (path.stat().st_ino, path.read_bytes()) if path.exists() else None

    before = [image(p) for p in links]
    saved = image(index)
    receipt = []

    def peer():
        check(not receipt and locks[1].is_file(), 'missed backlink reservation')
        if change == 'replace':
            shutil.copy2(victim, base/'new')
            (base/'new').replace(victim)
        elif change == 'space':
            with victim.open('ab') as out:
                out.write(b' \t\n')
        elif change in ('draft', 'create'):
            victim.write_bytes(b'peer draft\n')
        elif change == 'other':
            r.git('update-ref refs/heads/side HEAD^')
        receipt.append((image(victim), [image(p) for p in links]))

    command = 'worktree repair --relative-paths'
    if change == 'create' and side:
        command += ' ../linked'
    if phase == 'take':
        status, other = r.overlap(command, 'after-create worktrees/linked/gitdir.lock', 'rev-parse HEAD',
                                  pause_candidate=True, held=['worktrees/linked/gitdir.lock'], receipt=peer,
                                  success=(change == 'other', True))
        check(not other and not r.errors, ('repair gate', r.errors))
        err = r.gated_stderr
    else:
        stop = {'format': ('rename-after-', 'config'), 'between': ('rename-after-', '.git'),
                'install': ('rename-before-', victim.name)}[phase]
        status, err = link_boundary(r, trace, command, stop, peer)
    check(len(receipt) == 1 and image(index) == saved, ('missed repair or changed index', phase, side, change))
    if change == 'other':
        check(not status and r.oid('side') == r.a, ('unrelated edit refused', err))
    else:
        check(status == 128 and image(victim) == receipt[0][0], ('overwrote repair peer', phase, side, change, status, err))
        check([image(p) for p in links] == receipt[0][1], 'published another link after conflict')
        if phase == 'between' or (phase == 'install' and side):
            check(b'gitfile published' in err and os.fsencode(pointer) in err, ('unreported partial repair', err))
        else:
            check(receipt[0][1][1-side] == before[1-side], 'changed second link before publication')
        if change == 'draft':
            victim.unlink()
        elif change == 'create':
            victim.unlink()
        elif change == 'space':
            victim.write_bytes(receipt[0][0][1][:-3])
    check(not any(p.exists() for p in locks), 'repair lock leaked')
    # Retry only after verifying the peer and removing deliberate obstructions.
    r.git('worktree repair --relative-paths ../linked' if file.exists() else 'worktree repair --relative-paths')
    check(r.git('show :draft', cwd=root) == b'saved', 'lost staged work during repair')
    check(r.git('rev-parse refs/worktree/peer', cwd=root).decode() == r.a, 'lost private ref during repair')
    r.git('fsck --full --strict', cwd=root)
    r.git('fsck --full --strict')


def repair_batch(base, trace, table, side, blocked):
    r = Repo(base, FORI, trace, table)
    for name in ('first', 'last'):
        r.git('worktree add -q --detach ../' + name + ' HEAD')
    paths = []
    # Repair plans are ordered by checkout path, not directory enumeration order.
    for admin in sorted((r.dot/'worktrees').iterdir()):
        paths.extend([base/admin.name/'.git', admin/'gitdir'])
    target = paths[-2 + side]
    lock = target.with_name(target.name + '.lock')
    if blocked == 'later':
        changed = []

        def peer():
            shutil.copy2(target, base/'new')
            (base/'new').replace(target)
            changed.append([(p.stat().st_ino, p.read_bytes()) for p in paths[-2:]])

        held = 'worktrees/first/gitdir.lock'
        status = r.overlap('worktree repair --relative-paths', 'after-create ' + held, 'rev-parse HEAD',
                           pause_candidate=True, held=[held], receipt=peer, success=(False, True))
        check(status == (128, 0) and not r.errors, ('later repair gate', status, r.errors))
        check(changed == [[(p.stat().st_ino, p.read_bytes()) for p in paths[-2:]]], 'replaced later peer')
        check(paths[0].read_bytes().startswith(b'gitdir: ../'), 'missed earlier repair')
        r.git('fsck --full --strict')
        return
    if blocked == 'permission':
        target.parent.chmod(0o555)
        if os.access(target.parent, os.W_OK):
            target.parent.chmod(0o755)
            print('Cannot exercise repair permission denial with writable mode 0555')
            return
    elif blocked == 'dangling':
        lock.symlink_to('absent')
    else:
        lock.write_bytes(b'peer\n')
    paths.append(r.dot/'config')
    def image():
        return [(p.stat().st_ino, p.read_bytes()) for p in paths]
    before = image()
    try:
        result = r.run('worktree repair --relative-paths', exe=FORI)
        check(result.returncode == 128 and image() == before, ('partial repair batch', blocked, side, result.stderr))
        if blocked == 'dangling':
            check(os.readlink(lock) == 'absent', 'removed foreign symlink')
        elif blocked == 'lock':
            check(lock.read_bytes() == b'peer\n', 'lost foreign lock')
    finally:
        if blocked == 'permission':
            target.parent.chmod(0o755)
        else:
            lock.unlink()
    result = r.run('worktree repair --relative-paths', exe=FORI)
    check(not result.returncode and all(not p.read_bytes().startswith((b'gitdir: /', b'/')) for p in paths[:-1]),
          ('repair retry failed', result.stderr))
    r.git('fsck --full --strict')


def repair_duplicate(base, trace, table):
    r = Repo(base, FORI, trace, table)
    r.git('worktree add -q --detach ../linked HEAD')
    admin = r.dot/'worktrees/linked'
    duplicate = admin.parent/'duplicate'
    shutil.copytree(admin, duplicate)
    link = base/'linked/.git'
    link.unlink()
    paths = [r.dot/'config', admin/'gitdir', duplicate/'gitdir']
    before = [(p.stat().st_ino, p.read_bytes()) for p in paths]
    result = r.run('worktree repair --relative-paths', exe=FORI)
    check(result.returncode == 128 and not link.exists(), ('ambiguous repair', result.stderr))
    check(before == [(p.stat().st_ino, p.read_bytes()) for p in paths], 'changed ambiguous registration')
    shutil.rmtree(duplicate)
    result = r.run('worktree repair --relative-paths', exe=FORI)
    check(not result.returncode and link.is_file(), ('unambiguous repair failed', result.stderr))
    r.git('fsck --full --strict')


def repair_descriptors(base, trace, table):
    r = Repo(base, FORI, trace, table)
    r.git('worktree add -q --no-checkout --detach ../linked HEAD')
    admin = r.dot/'worktrees/linked'
    for i in range(48):
        copy = admin.parent/str(i)
        shutil.copytree(admin, copy)
        root = base/str(i)
        root.mkdir()
        (copy/'gitdir').write_bytes(os.fsencode(root/'.git') + b'\n')
        (root/'.git').write_bytes(b'gitdir: ' + os.fsencode(copy) + b'\n')
    limited(r, 'worktree repair --relative-paths', cap=48)
    for directory in admin.parent.iterdir():
        check(not os.path.isabs((directory/'gitdir').read_bytes().strip()), 'missed repair under descriptor limit')
        check((base/directory.name/'.git').read_bytes().startswith(b'gitdir: ../'), 'missed gitfile')
    r.git('fsck --full --strict')


def repair_peers(base, trace, table):
    repair_descriptors(base/'descriptors', trace, table)
    repair_duplicate(base/'duplicate', trace, table)
    for side in (0, 1):
        for phase in ('take', 'format', 'between'):
            for change in ('replace', 'space', 'draft', 'other'):
                if phase == 'between' and change == 'draft' and not side:
                    continue
                repair_peer(base/phase/str(side)/change, trace, table, phase, side, change)
        repair_peer(base/'install'/str(side), trace, table, 'install', side, 'create')
        for blocked in ('lock', 'permission', 'dangling', 'later'):
            repair_batch(base/'batch'/str(side)/blocked, trace, table, side, blocked)


def retirement_collision(base, trace, table):
    r = Repo(base, FORI, trace, table)
    root, offline = base/'linked', base/'offline'
    r.git('worktree add -q --detach ../linked HEAD')
    (root/'pending').write_bytes(b'saved\n')
    r.git('-C ../linked add pending')
    root.rename(offline)
    admin = r.dot/'worktrees/linked'
    original = admin.stat().st_ino, (admin/'index').read_bytes()
    gates = base/'gates'
    gates.mkdir()
    env = dict(r.env, **trace, OV_MOVE_DIR=str(gates))
    peer = None
    with subprocess.Popen(argv(FORI, 'worktree prune --expire now'), cwd=r.root, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + TIMEOUT
            while proc.poll() is None:
                check(time.monotonic() < deadline, 'timed out at retirement restore')
                for marker in gates.iterdir():
                    name = Path(os.readlink(marker)).name
                    if marker.name.startswith('rename-after-') and name == 'retired':
                        offline.rename(root)
                    elif marker.name.startswith('rename-before-') and name == 'linked':
                        # An ordinary rename would replace even this late empty directory.
                        admin.mkdir()
                        peer = admin.stat().st_ino
                    marker.unlink()
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
            _, err = proc.communicate(timeout=TIMEOUT)
    check(peer is not None and proc.returncode == 128, ('missed restore collision', err))
    check(admin.stat().st_ino == peer and not list(admin.iterdir()), 'replaced peer registration')
    retired, = r.dot.glob('.fori-stage-*/retired')
    check(os.fsencode(retired) in err and (retired.stat().st_ino, (retired/'index').read_bytes()) == original,
          'lost private recovery image')
    # Reconnect the retained registration in this disposable fixture to prove it is usable.
    admin.rmdir()
    retired.rename(admin)
    check(r.git('-C ../linked show :pending') == b'saved', 'lost recovered staging')
    r.git('fsck --full --strict')


def retirement_reconnect(base, trace, table, action, change):
    r = Repo(base, FORI, trace, table)
    root, offline = base/'linked', base/'offline'
    admin = r.dot/'worktrees/linked'
    source = base/'source'
    links = '--relative-paths ' if action in ('add', 'move') else ''
    r.git('worktree add -q --detach ' + links + '../linked HEAD')
    (root/'pending').write_bytes(b'private staging\n')
    r.git('-C ../linked add pending')
    r.git('-C ../linked update-ref refs/worktree/private HEAD^')
    (root/'pending').write_bytes(b'unstaged edit\n')
    if action == 'live':
        shutil.copytree(root, offline)
    else:
        root.rename(offline)
    if action == 'move':
        r.git('worktree add -q --detach ../source HEAD')
        (source/'local').write_bytes(b'source edit\n')
    commands = {'prune': 'worktree prune --expire now', 'remove': 'worktree remove ../linked',
                'live': 'worktree remove -f ../linked', 'add': 'worktree add -f --detach ../linked HEAD',
                'move': 'worktree move -f ../source ../linked'}

    def image(directory):
        return {p.relative_to(directory): (p.stat().st_ino, p.read_bytes()) for p in directory.rglob('*')
                if p.is_file() and not p.name.endswith('.lock')}

    original = image(admin)
    checkout = image(offline)
    peer = []

    def receipt():
        if change == 'collision':
            peer.append((image(root), image(admin)))
        elif change == 'parent':
            admin.parent.rename(r.dot/'old-worktrees')
            admin.parent.mkdir()
            peer.append(admin.parent.stat().st_ino)
            offline.rename(root)
        elif change == 'metadata':
            retired, = r.dot.glob('.fori-stage-*/retired')
            replacement = base/'replacement'
            replacement.write_bytes(b'late index draft\n')
            replacement.replace(retired/'index.lock')
            peer.append((retired/'index.lock').stat().st_ino)
            offline.rename(root)
        elif change == 'destination':
            root.mkdir()
            (root/'keep').write_bytes(b'peer\n')
            peer.append(image(root))
        elif change == 'source':
            (source/'.git.lock').write_bytes(b'foreign lock\n')
        else:
            offline.rename(root)

    retained = change in ('collision', 'parent', 'metadata')
    after = change == 'after' or retained
    held = [] if after else ['worktrees/linked/' + name for name in
                             ('gitdir.lock', 'index.lock', 'reftable/tables.list.lock' if table else 'HEAD.lock')]
    other = 'worktree add -q --detach ../linked HEAD^' if change == 'collision' else 'rev-parse HEAD'
    gate = 'after-rename retired' if after else 'rename retired'
    result = r.overlap(commands[action], gate, other, pause_candidate=True, held=held,
                       receipt=receipt, success=(False, True))
    check(result == (128, 0) and not r.errors, (action, change, result, r.errors))
    if retained:
        retired, = r.dot.glob('.fori-stage-*/retired')
        check(image(retired) == original and os.fsencode(retired) in r.gated_stderr, 'missing recovery image or path')
        if change == 'collision':
            check(peer == [(image(root), image(admin))], 'overwrote a new registration')
            check(r.git('-C ../linked rev-parse HEAD').decode() == r.a, 'lost peer tip')
            check(image(offline) == checkout, 'changed offline checkout')
        else:
            check(not admin.exists() and image(root) == checkout, 'restored uncertain metadata')
            if change == 'parent':
                check(peer == [admin.parent.stat().st_ino] and not list(admin.parent.iterdir()), 'changed peer parent')
                check(not list((r.dot/'old-worktrees').iterdir()), 'restored into a moved parent')
            else:
                lock = retired/'index.lock'
                check(peer == [lock.stat().st_ino] and lock.read_bytes() == b'late index draft\n', 'lost peer draft')
    else:
        check(b'registration restored' in r.gated_stderr, ('missing restoration diagnostic', action, change))
        check(image(admin) == original, ('lost registration', action, change))
        check(not list(r.dot.glob('.fori-stage-*')), 'leaked retirement stage')
        if change == 'destination':
            check(peer == [image(root)], 'changed peer destination')
            (root/'keep').unlink()
            root.rmdir()
            offline.rename(root)
        elif change == 'source':
            check((source/'.git.lock').read_bytes() == b'foreign lock\n', 'changed source lock')
            (source/'.git.lock').unlink()
            offline.rename(root)
        check(image(root) == checkout, 'changed returned checkout')
        check(r.git('-C ../linked show :pending') == b'private staging', 'lost staged content')
        check(r.git('-C ../linked rev-parse refs/worktree/private').decode() == r.a, 'lost private ref')
    if action == 'move':
        check((source/'local').read_bytes() == b'source edit\n', 'changed move source')
    check(not list((r.dot/'worktrees').rglob('*.lock')), 'leaked public reservation')
    r.git('fsck --full --strict')


def retire_refs(base, trace, table):
    prune = 'worktree prune --expire 2.days.ago'
    private = 'update-ref refs/worktree/peer HEAD^'
    head = 'update-ref HEAD HEAD^'
    early = 'after-create worktrees/linked/gitdir.lock'
    late = 'rename retired'
    cases = [
        (prune, early, 'commit --allow-empty -qm peer'),
        (prune, early, private),
        ('worktree remove ../linked', early, head),
        ('worktree add --force --detach ../linked HEAD', early, head),
        ('worktree move --force ../source ../linked', early, head),
        ('worktree remove --force ../linked', early, private),
        (prune, late, head),
        (prune, late, private),
    ]
    backend = 'reftable' if table else 'files'
    for i, (command, point, edit) in enumerate(cases):
        r = Repo(base/str(i), FORI, trace, table)
        r.git('worktree add -q --detach ../linked HEAD')
        if command.startswith('worktree move'):
            r.git('worktree add -q --detach ../source HEAD')
        live = command == 'worktree remove --force ../linked'
        if not live:
            (r.base/'linked').rename(r.base/'moved')
        root = r.base/('linked' if live else 'moved')
        admin = r.dot/'worktrees/linked'
        os.utime(admin/'index', (1000000000,) * 2)
        held = ['gitdir.lock']
        if point == late:
            held += ['index.lock', 'reftable/tables.list.lock' if table else 'HEAD.lock']

        def image(directory):
            return {str(p.relative_to(directory)): p.read_bytes() for p in directory.rglob('*')
                    if p.is_file() and str(p.relative_to(directory)) not in held}

        saved = []
        # A loose private ref does not take HEAD.lock. At the last boundary
        # require its complete registration to survive at the recovery path.
        retained = point == late and not table and edit == private
        blocked = point == late and not retained
        status = r.overlap(command, point, '-C ../' + root.name + ' ' + edit,
                           pause_candidate=True, held=['worktrees/linked/' + p for p in held],
                           receipt=lambda: saved.append(image(admin)), success=(blocked, not blocked))
        check(not r.errors, (command, point, edit, status, r.errors))
        if blocked:
            check(not admin.exists(), 'reserved retirement did not complete')
        else:
            check(status == (128, 0), (command, point, edit, status))
            if retained:
                retired, = r.dot.glob('.fori-stage-*/retired')
                check(not admin.exists(), 'unexpected public registration')
                check(saved == [image(retired)], 'lost retired ref or log')
                # Recover in the disposable fixture to check the acknowledged ref.
                retired.rename(admin)
            else:
                check(not list(admin.rglob('*.lock')), 'worktree lock leaked')
                check(saved == [image(admin)], 'changed peer ref, log or registration')
            if edit.startswith('commit'):
                check(r.git('log -1 --format=%s', cwd=root) == b'peer', 'lost detached commit')
                check(r.git('rev-parse HEAD^', cwd=root).decode() == r.b, 'wrong detached parent')
            else:
                ref = 'refs/worktree/peer' if edit == private else 'HEAD'
                check(r.git('rev-parse --verify ' + ref, cwd=root).decode() == r.a, 'lost private ref')
            check((root/'two').read_bytes() == b'two\n', 'removed a changed checkout')
        r.git('fsck --full --strict')
        outcome = 'blocked' if blocked else 'retained' if retained else 'live'
        print('PASS retirement peer', backend, command, point, edit, outcome, flush=True)
    # A clean status refresh can run a writer before gitdir.lock is taken.
    r = Repo(base/'refresh', FORI, trace, table)
    r.git('worktree add -q --detach ../linked HEAD')
    root = r.base/'linked'
    os.utime(root/'one', (1000000000,) * 2)
    hook = r.dot/'hooks/post-index-change'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\n"$PEER_GIT" update-ref refs/worktree/peer HEAD^\n')
    hook.chmod(0o755)
    r.env['PEER_GIT'] = str(GIT)
    result = r.run('worktree remove ../linked', exe=FORI)
    check(result.returncode == 128 and b'registration changed' in result.stderr, result.stderr)
    check(r.git('rev-parse refs/worktree/peer', cwd=root).decode() == r.a, 'lost hook ref')
    check((root/'two').read_bytes() == b'two\n', 'removed refreshed worktree')
    check(not list((r.dot/'worktrees/linked').rglob('*.lock')), 'leaked refresh lock')
    r.git('fsck --full --strict')
    for command in ('add', 'move'):
        relative_format_peer(base/command/'format', trace, table, command)
        relative_format_peer(base/command/'enabled', trace, table, command, enabled=True)
        for change in ('create', 'create-file', 'replace', 'populate', 'parent'):
            destination_peer(base/command/change, trace, table, command, change)
    for change in ('lock', 'source-lock', 'last-rename'):
        destination_peer(base/'move'/change, trace, table, 'move', change)
    for change in ('edit', 'replace', 'export', 'parent', 'registry', 'nested'):
        removal_peer(base/'remove'/change, trace, table, change)
    clean_removal_peer(base/'remove-clean', trace, table)
    for phase in ('initial', 'index', 'reset', 'refresh'):
        for change in ('move', 'delete', 'retarget', 'unrelated'):
            pending_branch_peer(base/'target'/phase/change, trace, table, phase, change)
    for phase in ('orphan', 'orphan-index', 'orphan-cleanup', 'cleanup', 'no-checkout', 'create', 'force'):
        pending_branch_peer(base/'target'/phase, trace, table, phase, 'move')
    for change in ('MERGE_MSG', 'MERGE_HEAD', 'AUTO_MERGE', 'ORIG_HEAD', 'refs/worktree/peer',
                   'config.worktree', 'info/sparse-checkout', 'HEAD.lock', 'logs/HEAD.lock', 'refs/worktree/peer.lock'):
        pending_metadata(base/'state'/change, trace, table, change)
    if table:
        pending_metadata(base/'table-lock', trace, table, 'reftable/tables.list.lock')
        pending_metadata(base/'table-draft', trace, table, 'reftable/peer.ref', 'prepared')
    for change in ('config.worktree.lock', 'sequencer/todo'):
        pending_metadata(base/'veto'/change, trace, table, change, 'prepared')
    move_link_peers(base/'move-links', trace, table)
    repair_peers(base/'repair', trace, table)
    private_history_peers(base/'history', trace, table)
    cleanup_peers(base/'cleanup', trace, table)
    if not table:
        pending_metadata(base/'log-veto', trace, table, 'logs/HEAD', 'prepared')
        pending_log_peer(base/'log-fragment', trace, table, False, 'partial', False)
    for late in (False, True):
        for branch in (False, True):
            for change in ('roundtrip', 'message', 'nothing', 'disabled', 'action'):
                pending_log_peer(base/'log'/str(late)/str(branch)/change, trace, table, branch, change, late)
        for change in ('nothing', 'index', 'intent', 'ref', 'orig', 'message', 'todo', 'lock'):
            pending_orphan_peer(base/'unborn'/str(late)/change, trace, table, change, late)
    for change in ('nothing', 'index', 'ref', 'orig', 'lock', 'todo', 'message', 'inherit', 'config', 'patterns'):
        pending_reset_rejected(base/'reset-veto'/change, trace, table, change)
    worktree_result_peers(base/'completed', trace, table)
    pending_rejected(base/'pending'/'rejected', trace, table)
    for event in ('reference-transaction', 'post-index-change'):
        for change in ('staged', 'busy', 'marker', 'backlink', 'gitfile', 'common', 'head', 'private'):
            pending_checkout_peer(base/'pending'/event/change, trace, table, event, change)
        pending_checkout_peer(base/'pending'/event/'reuse', trace, table, event, 'staged', reuse=True)
    pending_checkout_peer(base/'pending'/'index', trace, table, 'reference-transaction', 'index')
    for change in ('orphan', 'delete', 'move', 'alias', 'late'):
        add_branch_retirement(base/'branch'/change, trace, table, change)
    for force in (False, True):
        add_offline_peer(base/'offline-peer'/str(force), trace, table, force)
    prune_descriptors(base/'prune-descriptors', trace, table)
    for action in ('live', 'missing', 'prune', 'add', 'move', 'late', 'batch'):
        retirement_access(base/'access'/action, trace, table, action)
    for change in ('HEAD', 'index.lock', 'ref', 'index'):
        prune_batch(base/'batch'/change, trace, table, change)
    retirement_collision(base/'exclusive-restore', trace, table)
    for action in ('prune', 'remove', 'live', 'add', 'move'):
        retirement_reconnect(base/'return'/action, trace, table, action, 'return')
    for action, change in [('prune', 'after'), ('prune', 'collision'), ('prune', 'parent'), ('prune', 'metadata'),
                           ('add', 'destination'), ('move', 'destination'), ('move', 'source')]:
        retirement_reconnect(base/change/action, trace, table, action, change)
    print('PASS worktree retirement preserved private refs and logs', backend, flush=True)


def replay_stops(label, run):
    events = run(None)
    print('Planned stops', label, len(events), flush=True)
    for n, point in enumerate(events, 1):
        print(label, n, point, flush=True)
        actual = run(n)
        # Cleanup uses fresh temporary names, but rename destinations are fixed in these fixtures.
        check(actual[0] == point[0] and (not point[0].startswith('rename-') or actual == point),
              ('different stop', point, actual))
    print('PASS', label, flush=True)


def main():
    with TemporaryDirectory() as td:
        base = Path(td).resolve()
        for backend in ('files', 'reftable'):
            descriptor_limit(base/backend, backend == 'reftable')
        nested_move(base/'nested')
        trace = build_trace(base)
        if FORI != GIT:
            move_preimages(base/'move-preimages', trace)
            skipped_move(base/'skipped', trace)
            dirty_move_advice(base/'advice')
            tracking_peers(base/'tracking', trace)
            sparse_status_peer(base/'sparse-status')
            archive_list_peer(base/'archive-list', trace)
            special_rule_sources(base/'rule-sources')
            saved_stash_cleanup(base/'stash-cleanup')
            stash_slot_peers(base/'stash-slots', trace)
            stash_cleanup_peers(base/'stash-peers')
            stash_reservation_closes(base/'stash-closes')
            replaced_hunk(base/'hunk')
            failed_difftool(base/'tool')
            edited_gitfile(base/'edited', trace)
            prune_index(base/'prune', trace)
            registered_pin(base/'registered-pin', trace)
            fetched_sibling(base/'fetched-sibling', trace)
            for backend in ('files', 'reftable'):
                worktree_branch_preflight(base/('branch-preflight-' + backend), trace, backend == 'reftable')
                worktree_shadow_peer(base/('shadow-' + backend), trace, backend == 'reftable')
                retire_refs(base/('retire-' + backend), trace, backend == 'reftable')
                recursive_fetch_peers(base/('recursive-fetch-' + backend), trace, backend == 'reftable')
                fetched_checkout(base/('fetched-' + backend), trace, backend == 'reftable')
                deinit_peers(base/('deinit-' + backend), trace, backend == 'reftable')
                sync_peers(base/('sync-' + backend), trace, backend == 'reftable')
                registration_peers(base/('registration-' + backend), trace, backend == 'reftable')
                attached_peers(base/('attached-' + backend), trace, backend == 'reftable')
                initial_peers(base/('initial-' + backend), trace, backend == 'reftable')
                retained_peers(base/('retained-' + backend), trace, backend == 'reftable')
                ancestor_peers(base/('ancestors-' + backend), trace, backend == 'reftable')
                chain_peers(base/('chains-' + backend), trace, backend == 'reftable')
                populated_peers(base/('populated-' + backend), trace, backend == 'reftable')
                local_siblings(base/('local-' + backend), trace, backend == 'reftable')
        seed = Repo(base/'seed', GIT, {}, False)
        for left in (FORI, GIT):
            require_dynamic(left, trace, base)
            for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
                orders = [(False, False), (True, False)]
                if writer.startswith('module-rm'):
                    orders.append((True, True))
                for reverse, dirty in orders:
                    def run(stop):
                        with TemporaryDirectory(dir=base) as work:
                            return trial(Path(work), trace, seed, writer, left, reverse, stop, dirty)
                    order = 'dirty commit first' if dirty else 'peer first' if reverse else 'path first'
                    if dirty and left == FORI and writer == 'module-rm-embedded':
                        order = 'external admin move'
                    label = ('fori' if left == FORI else 'git', writer, order)
                    replay_stops(label, run)
    print('PASS path overlap cleanup', flush=True)


if __name__ == '__main__':
    main()
