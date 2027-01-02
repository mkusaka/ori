"""Check revision writer safety and compatibility-format refusals before stdin."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile


def snapshot(root):
    def entry(path):
        stat = path.lstat()
        data = os.readlink(path) if path.is_symlink() else path.read_bytes() if path.is_file() else None
        return stat.st_mode, stat.st_ino, stat.st_mtime_ns, data
    return {path.relative_to(root): entry(path) for path in [root, *root.rglob('*')]}


def check(git, fori, algo, refs, bare):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        repo = root / 'repo'
        env = {'HOME': directory, 'PATH': os.environ['PATH'], 'LC_ALL': 'C', 'GIT_CONFIG_NOSYSTEM': '1'}
        init = ['init', '-q'] + (['--bare'] if bare else [])
        subprocess.run([git, *init, '--object-format=' + algo, '--ref-format=' + refs, repo], env=env, check=True)
        for key, value in [('core.repositoryformatversion', '1'), ('extensions.compatObjectFormat',
                                                                   'sha256' if algo == 'sha1' else 'sha1')]:
            subprocess.run([git, 'config', key, value], cwd=repo, env=env, check=True)
        if not bare:
            (repo / 'file').write_bytes(b'initial\n')
            subprocess.run([git, 'add', 'file'], cwd=repo, env=env, check=True)
            subprocess.run([git, '-c', 'user.name=Test', '-c', 'user.email=test@example.org',
                            'commit', '-qm', 'initial'], cwd=repo, env=env, check=True)
            (repo / 'file').write_bytes(b'worktree\n')
            assert (repo / '.git/objects/loose-object-idx').is_file()
        template = root / 'template'
        template.mkdir()
        (template / 'marker').write_bytes(b'must not be installed\n')
        source = root / 'source'
        subprocess.run([git, 'init', '-q', '--bare', source], env=env, check=True)
        bad_template = root / 'bad-template'
        bad_template.mkdir()
        admin = '.' if bare else '.git'
        (bad_template / 'config').write_bytes((repo / admin / 'config').read_bytes())
        commands = []
        for name in ('init', 'init-db'):
            commands.extend([[name, *init[1:]], [name, *init[1:], '--template=../template', '../repo'],
                             [name, '--separate-git-dir=' + admin, '../new'],
                             [name, '--template=../bad-template', '../new'],
                             [name, '--bare'] if not bare else [name]])
            if not bare:
                commands.append([name, '--separate-git-dir=../moved', '.'])
        commands.extend([['clone', '../source', '../repo'],
                         ['clone', '--separate-git-dir=' + admin, '../source', '../new'],
                         ['clone', '--template=../bad-template', '../source', '../new']])
        if not bare:
            linked = root / 'linked'
            linked.mkdir()
            (linked / '.git').write_bytes(b'gitdir: ../repo/.git\n')
            commands.extend([['init', '--bare', '../linked'], ['init-db', '--bare', '../linked'],
                             ['init', '--separate-git-dir=.', '../new'],
                             ['init-db', '--separate-git-dir=.', '../new'],
                             ['clone', '--separate-git-dir=.', '../source', '../new']])
            registry = (Path(__file__).resolve().parents[2] / 'commands/src/lib.rs').read_text()
            drivers = re.findall(r'^    \(b"([\w-]+)", (.*)\),$', registry, re.M)
            assert len(drivers) > 100
            commands.extend([name] for name, driver in drivers if not driver.endswith(', Nothing')
                            and name not in ('rev-parse', 'cat-file'))
            commands.extend([['hash-object', '-w', '--stdin'], ['update-ref', '--stdin'],
                             ['update-index', '--add', '--stdin'], ['index-pack', '--stdin'],
                             ['config', 'test.write', 'true'], ['add', 'file'], ['commit', '-F', '-'],
                             ['fast-import'], ['apply', '-'], ['repack', '-ad'],
                             ['log', '--output=../out'], ['cat-file', '--filters', 'HEAD:file'],
                             ['-c', 'alias.write=update-ref --stdin', 'write'],
                             ['replace', '-d', 'HEAD'], ['reset', '--hard', 'HEAD']])
        before = snapshot(root)
        failures = []
        with tempfile.TemporaryFile() as stream:
            stream.write(b'file\n')
            for args in commands:
                stream.seek(0)
                p = subprocess.run([fori, *args], cwd=repo, stdin=stream, capture_output=True, env=env, timeout=10)
                after = snapshot(root)
                reason = b'not an empty directory' if args == ['clone', '../source', '../repo'] else b'extension'
                if p.returncode != 128 or reason not in p.stderr or stream.tell() or after != before:
                    failures.append((args, p.returncode, p.stderr[:120], stream.tell(), before != after))
                    if after != before:
                        break
        print(algo, refs, 'bare' if bare else 'worktree', len(commands), 'probes; failures:', failures)
        return not failures


def promisor_preflight(git, fori, kind):
    from run import Repo
    from scenarios import seed

    with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryFile() as stream:
        r = Repo(Path(directory), git, kind)
        seed(r)
        stream.write(r.setup('rev-parse', 'HEAD'))
        r.write('.git/objects/pack/orphan.promisor', b'')
        args = ['rev-list', '--objects', '--stdin', '--not', '--all', '--quiet', '--exclude-promisor-objects']
        for configured in ('false', 'true'):
            r.setup('config', 'remote.offline.promisor', configured)
            before = snapshot(r.root)
            for extra in (['--connectivity-check=full'], ['--connectivity-check=incremental'], [], ['--date-order']):
                stream.seek(0)
                cmd = [fori, *args, *extra]
                p = subprocess.run(cmd, cwd=r.root, env=r.env, stdin=stream, capture_output=True, timeout=10)
                assert p.returncode == 128 and b'promisor' in p.stderr and not p.stdout, p
                assert stream.tell() == 0 and snapshot(r.root) == before
        print(kind, 'orphan promisor refused before stdin; repository unchanged')
        (r.root / '.git/objects/pack/orphan.promisor').unlink()
        before = snapshot(r.root)
        for option in ('--use-bitmap-index', '--missing=print', '--boundary', '--stdin', '--ignore-missing'):
            stream.seek(0)
            p = subprocess.run([fori, *args, option], cwd=r.root, env=r.env, stdin=stream, capture_output=True, timeout=10)
            assert p.returncode == 128 and not p.stdout and stream.tell() == 0, p
            assert snapshot(r.root) == before
        print(kind, 'incompatible promisor modes refused before stdin; repository unchanged')


def decoration_preflight(git, fori, kind):
    from run import Repo
    from scenarios import seed

    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        r.write('a', b'change\n')
        r.setup('commit', '-qam', 'change')
        r.setup('tag', '-am', 'release', 'release')
        r.setup('pack-refs', '--all')
        oid = r.setup('rev-parse', 'refs/tags/release').strip().decode()
        obj = r.root / '.git/objects' / oid[:2] / oid[2:]
        cmd = ['format-patch', '--output=series', '-1', '--commit-list-format=%D']
        status, out, err = r.call(fori, cmd)
        assert status == 0 and b'tag: release' in (r.root / 'series').read_bytes(), (status, out, err)
        # A cached peeled ID must not hide a broken tag and publish a replacement series.
        obj.unlink()
        obj.write_bytes(b'broken')
        before = snapshot(r.root)
        for args in (cmd, ['log', '-1', '--format=%D']):
            status, out, err = r.call(fori, args)
            assert status == 128 and not out and err, (args, status, out, err)
            assert snapshot(r.root) == before, args
        print(kind, 'unreadable tag refused before decoration output; existing series unchanged')


def output_peers(git, fori, kind):
    from run import Repo
    from scenarios import seed
    from scenarios._patch_am import consumed

    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        output = '--output=out/dest'
        folder = r.root / 'out'
        folder.mkdir()
        dest = folder / 'dest'
        cases = [(['log', output, '-L1,1:a', '--stdin'], b'HEAD\n'),
                 (['log', '--stdin', '-L1,1:a', output], b'HEAD\n'),
                 (['shortlog', output], b'Author: Test <a@example.org>\n\n    body\n\n')]
        for args, data in cases:
            for change in ('edit', 'replace', 'create', 'parent'):
                dest.unlink(missing_ok=True)
                if change not in ('create', 'parent'):
                    dest.write_bytes(b'original\n')
                before = snapshot(folder)
                read, write = os.pipe()
                with os.fdopen(read, 'rb') as reader, os.fdopen(write, 'wb') as writer:
                    # Preload the pipe: zero pending bytes then proves a read, not a slow start.
                    writer.write(data)
                    writer.flush()
                    with subprocess.Popen([fori, *args], cwd=r.root, env=r.env, stdin=reader,
                                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                        try:
                            consumed(reader, child)
                            assert child.poll() is None and snapshot(folder) == before, (args, change)
                            if change == 'replace':
                                r.write('replacement', b'original\n')
                                (r.root / 'replacement').replace(dest)
                            elif change == 'parent':
                                moved = r.root / 'moved'
                                folder.rename(moved)
                                folder.mkdir()
                                (folder / 'peer').write_bytes(b'peer\n')
                            else:
                                dest.write_bytes(b'peer edit\n')
                            peer = snapshot(folder)
                            writer.close()
                            out, err = child.communicate(timeout=10)
                            assert child.returncode == 128 and not out and b'output' in err, (args, change, err)
                            # A draft is staged and removed again before the refusal,
                            # so only the time of the directory may differ.
                            after = snapshot(folder)
                            after[Path('.')], peer[Path('.')] = after[Path('.')][:2], peer[Path('.')][:2]
                            assert after == peer, (args, change)
                            if change == 'parent':
                                assert snapshot(moved) == before
                                moved.rmdir()
                                (folder / 'peer').unlink()
                        finally:
                            if child.poll() is None:
                                child.kill()
            dest.symlink_to('../a')
            with tempfile.TemporaryFile() as stream:
                stream.write(data)
                stream.seek(0)
                p = subprocess.run([fori, *args], cwd=r.root, env=r.env, stdin=stream,
                                   capture_output=True, timeout=10)
                assert p.returncode == 128 and not p.stdout and stream.tell() == 0, p
                assert dest.is_symlink() and dest.read_bytes() == b'first\n'
            print(kind, args, 'preserved edit, replacement, creation and parent; refused symlink before stdin')


def stale_bisect(git, fori, kind):
    from run import Repo
    from scenarios import seed

    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        admin = r.root / '.git'
        name = 'refs/bisect/bad-1'
        r.setup('update-ref', name, 'HEAD')
        r.setup('update-ref', 'refs/bisect/go', 'HEAD')
        old = r.setup('for-each-ref', 'refs/bisect/')
        args = ['bisect', 'start', '--term-old=known', '--term-new=curious']

        def refused(*extra):
            code, out, err = r.call(fori, [*args, *extra])
            assert code == 128 and not out, (code, out, err)
            assert not (admin / 'BISECT_START').exists()

        for key in ('BISECT_RUN', 'BISECT_LOG', 'BISECT_TERMS', 'BISECT_NAMES.lock', 'BISECT_START.lock'):
            path = admin / key
            if key == 'BISECT_LOG':
                path.symlink_to('absent')
            else:
                path.write_bytes(b'peer\n')
            before = snapshot(path)
            refused()
            assert snapshot(path) == before and r.setup('for-each-ref', 'refs/bisect/') == old
            path.unlink()
        for key in ('BISECT_HEAD', 'BISECT_EXPECTED_REV'):
            r.setup('update-ref', key, 'HEAD')
            refused()
            assert r.setup('rev-parse', key) == r.setup('rev-parse', 'HEAD')
            assert r.setup('for-each-ref', 'refs/bisect/') == old
            r.setup('update-ref', '-d', key)
        refused('--no-checkout')
        refused('HEAD')
        assert r.setup('for-each-ref', 'refs/bisect/') == old

        hook = admin / 'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('#!/bin/sh\ncat >/dev/null\ntest "$1" != prepared\n')
        hook.chmod(0o755)
        refused()
        assert r.setup('for-each-ref', 'refs/bisect/') == old
        assert not list(admin.glob('BISECT_*'))
        # Change only the slot type between enumeration and the locked check.
        r.env['CLIENT'] = str(fori)
        hook.write_text('#!/bin/sh\ncat >/dev/null\nif test "$1" = preparing; then\n'
                        f'  "$CLIENT" -c core.hooksPath="$HOME/no-hooks" symbolic-ref {name} refs/heads/main\nfi\n')
        refused()
        assert r.setup('symbolic-ref', name).strip() == b'refs/heads/main'
        assert r.setup('for-each-ref', 'refs/bisect/') == old
        hook.unlink()
        refused()
        r.setup('update-ref', '--no-deref', name, 'HEAD')
        # A new mark created by a committed hook belongs to the peer, not this session.
        hook.write_text('#!/bin/sh\ncat >/dev/null\nif test "$1" = committed; then\n'
                        '  "$CLIENT" -c core.hooksPath="$HOME/no-hooks" update-ref refs/bisect/peer HEAD\nfi\n')
        hook.chmod(0o755)
        refused()
        assert r.setup('for-each-ref', '--format=%(refname)', 'refs/bisect/').strip() == b'refs/bisect/peer'
        assert not list(admin.glob('BISECT_*'))
        hook.unlink()
        r.setup('update-ref', '-d', 'refs/bisect/peer')
        # A prediction is a root ref, outside the refs/bisect/ enumeration.
        r.setup('update-ref', name, 'HEAD')
        hook.write_text('#!/bin/sh\ncat >/dev/null\nif test "$1" = committed; then\n'
                        '  "$CLIENT" -c core.hooksPath="$HOME/no-hooks" update-ref BISECT_EXPECTED_REV HEAD\nfi\n')
        hook.chmod(0o755)
        refused()
        assert r.setup('rev-parse', 'BISECT_EXPECTED_REV') == r.setup('rev-parse', 'HEAD')
        assert not r.setup('for-each-ref', 'refs/bisect/')
        hook.unlink()
        r.setup('update-ref', '-d', 'BISECT_EXPECTED_REV')
        r.setup('update-ref', name, 'HEAD')
        # A committed hook runs after the ref transaction. Never reset or overwrite its file.
        hook.write_text('#!/bin/sh\ncat >/dev/null\nif test "$1" = committed; then\n'
                        '  echo peer >.git/BISECT_LOG\nfi\n')
        hook.chmod(0o755)
        refused()
        assert not r.setup('for-each-ref', 'refs/bisect/')
        assert (admin / 'BISECT_LOG').read_bytes() == b'peer\n'
        assert not list(admin.glob('BISECT_*.lock'))
        hook.unlink()
        r.setup('fsck', '--strict')
        print(kind, 'stale bisect preserved peer files, locks, refs, veto and committed hook state')


def filter_peers(git, fori, kind):
    from run import Repo
    from scenarios import seed

    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
        r.env['CLIENT'] = str(fori)
        old = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip()
        r.setup('branch', 'peer', old.decode())
        r.setup('branch', 'topic', old.decode())
        backup = 'refs/original/refs/heads/topic'
        # The resolved ID stays the same, but the peer owns a different slot.
        for name in ('refs/heads/topic', backup):
            if name == backup:
                r.setup('update-ref', backup, old.decode())
            script = f'"$FORI" symbolic-ref {name} refs/heads/peer && cat'
            code, _, err = r.call(fori, ['filter-branch', '-f', '--msg-filter', script,
                                         '--prune-empty', '--', 'topic'])
            assert code != 0, (name, err)
            assert r.setup('symbolic-ref', name).strip() == b'refs/heads/peer', err
            assert r.setup('rev-parse', 'topic').strip() == old, err
            assert r.setup('rev-parse', 'peer').strip() == old, err
            if name == backup:
                # A pre-existing alias must be refused before starting a filter.
                code, _, err = r.call(fori, ['filter-branch', '-f', '--msg-filter',
                                             'echo ran >"$HOME/ran"; cat', 'topic'])
                assert code != 0 and not (r.base / 'ran').exists(), err
                assert r.setup('symbolic-ref', backup).strip() == b'refs/heads/peer'
            r.setup('update-ref', '--no-deref', name, old.decode())
        r.setup('update-ref', '-d', backup)

        # A filter may claim an initially absent rename destination or move an
        # existing tag before the final edit. Neither value is ours to replace.
        r.setup('tag', 'source')
        for dest in ('new', 'source'):
            script = f'"$CLIENT" update-ref refs/tags/{dest} peer && echo {dest}'
            code, _, err = r.call(fori, ['filter-branch', '--tag-name-filter', script, 'HEAD'])
            assert code != 0, (dest, err)
            assert r.setup('rev-parse', 'refs/tags/' + dest).strip() == old, err
            r.setup('update-ref', '-d', 'refs/tags/' + dest)
        blob = r.setup('hash-object', '-w', '--stdin', data=b'').strip()
        tree = r.setup('mktree', data=b'100644 blob ' + blob + b'\tfilter.map\n').strip()
        state = r.setup('commit-tree', tree.decode(), '-m', 'state').strip()
        r.setup('update-ref', 'refs/state', state.decode())
        r.setup('update-ref', 'refs/peer-state', state.decode())
        script = '"$FORI" symbolic-ref refs/state refs/peer-state && cat'
        code, _, err = r.call(fori, ['filter-branch', '--state-branch', 'refs/state',
                                     '--msg-filter', script, 'HEAD'])
        assert code != 0, err
        assert r.setup('symbolic-ref', 'refs/state').strip() == b'refs/peer-state', err
        assert r.setup('rev-parse', 'refs/state').strip() == state, err
        r.setup('fsck', '--strict')
        print(kind, 'filter preserved peer branch, backup, state and both tag destinations')


def filter_checkout(git, fori, kind):
    from run import Repo
    from scenarios import seed

    # The filters have their own index. Simulate a concurrent writer using the
    # original checkout, both before ref publication and inside a committed hook.
    for phase in ('filter', 'committed'):
        for change in ('stage', 'head'):
            with tempfile.TemporaryDirectory() as directory:
                r = Repo(Path(directory), git, kind)
                seed(r)
                r.env.update(FILTER_BRANCH_SQUELCH_WARNING='1', CLIENT=str(fori), ROOT=str(r.root))
                name = r.setup('symbolic-ref', 'HEAD').strip().decode()
                old = r.setup('rev-parse', 'HEAD').strip()
                r.setup('branch', 'peer')
                backup = 'refs/original/' + name
                admin = r.root / '.git'
                peer = ('unset GIT_INDEX_FILE GIT_WORK_TREE GIT_DIR; cd "$ROOT" || exit 1; '
                        'export GIT_DIR="$ROOT/.git"; ')
                if change == 'stage':
                    peer += ('echo staged >a && "$CLIENT" add a && '
                             'cp .git/index "$HOME/staged" || exit 1')
                else:
                    peer += ('"$CLIENT" -c core.hooksPath=disabled symbolic-ref HEAD refs/heads/peer '
                             '|| exit 1')
                script = 'echo rewritten'
                if phase == 'filter':
                    script = peer + '; ' + script
                else:
                    hook = admin / 'hooks/reference-transaction'
                    hook.parent.mkdir(exist_ok=True)
                    hook.write_text('#!/bin/sh\n[ "$1" = committed ] || exit 0\n'
                                    'test ! -f "$HOME/ran" || exit 0\n'
                                    'echo ran >"$HOME/ran"\n' + peer + '\n')
                    hook.chmod(0o755)
                code, _, err = r.call(fori, ['filter-branch', '--msg-filter', script, 'HEAD'])
                assert code == 128 and b'changed during filter-branch' in err, (phase, change, code, err)
                if change == 'stage':
                    assert (admin / 'index').read_bytes() == (r.base / 'staged').read_bytes()
                    assert r.setup('show', ':a') == (r.root / 'a').read_bytes() == b'staged\n'
                else:
                    assert r.setup('symbolic-ref', 'HEAD').strip() == b'refs/heads/peer'
                assert r.setup('rev-parse', 'peer').strip() == old
                if phase == 'filter':
                    assert r.setup('rev-parse', name).strip() == old and not r.setup('for-each-ref', backup)
                else:
                    assert r.setup('rev-parse', name).strip() != old
                    assert r.setup('rev-parse', backup).strip() == old
                assert not (admin / 'index.lock').exists() and not list(admin.glob('.fori-stage-*'))
                r.setup('fsck', '--strict')
    print(kind, 'filter and committed hook preserved peer HEAD and staged checkout')


def filter_plan(git, fori, kind):
    from run import Repo
    from scenarios import seed

    # A late conflict must not consume an unrelated forced backup or rewrite
    # an earlier branch before checking the remaining targets.
    for slot in ('branch', 'backup', 'obsolete', 'tag', 'state'):
        with tempfile.TemporaryDirectory() as directory:
            r = Repo(Path(directory), git, kind)
            seed(r)
            r.env.update(FILTER_BRANCH_SQUELCH_WARNING='1', CLIENT=str(fori))
            old = r.setup('rev-parse', 'HEAD').strip()
            for name in ('one', 'two', 'peer'):
                r.setup('branch', name)
            kept = 'refs/original/first'
            r.setup('update-ref', kept, old.decode())
            victim = dict(branch='refs/heads/two', backup='refs/original/refs/heads/two',
                          obsolete='refs/original/last', tag='refs/tags/moved', state='refs/state')[slot]
            if slot == 'obsolete':
                r.setup('update-ref', victim, old.decode())
            peer = f'"$CLIENT" symbolic-ref {victim} refs/heads/peer || exit 1; '
            args = ['filter-branch', '-f', '--msg-filter', peer + 'echo rewritten']
            if slot == 'state':
                args.extend(['--state-branch', victim])
            if slot == 'tag':
                r.setup('tag', 'source')
                args[-1] = 'echo rewritten'
                args.extend(['--tag-name-filter', peer + 'echo moved'])
            code, _, err = r.call(fori, [*args, '--', 'one', 'two'])
            assert code == 128 and victim.encode() in err, (slot, code, err)
            assert r.setup('symbolic-ref', victim).strip() == b'refs/heads/peer'
            for name in (kept, 'one', 'two', 'peer'):
                assert r.setup('rev-parse', name).strip() == old, (slot, name)
            assert not r.setup('for-each-ref', 'refs/original/refs/heads/one')
            r.setup('fsck', '--strict')
    print(kind, 'filter preflight preserved earlier targets and forced backups on five late conflicts')


def filter_namespace(git, fori, kind):
    from run import Repo
    from scenarios import seed

    # An exact lookup misses a blocking ancestor or child. The conflict must
    # stop the whole plan before even an unrelated forced deletion or hook.
    for case in ('backup-parent', 'backup-child', 'backup-dangling', 'hook-child',
                 'tag-parent', 'tag-child', 'tag-pending', 'state-parent', 'state-child', 'state-backup'):
        with tempfile.TemporaryDirectory() as directory:
            r = Repo(Path(directory), git, kind)
            seed(r)
            r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
            old = r.setup('rev-parse', 'HEAD').strip()
            for name in ('one', 'area/two'):
                r.setup('branch', name)
            kept = 'refs/original/first'
            r.setup('update-ref', kept, old.decode())
            dest = 'refs/original/refs/heads/area/two'
            args = ['filter-branch', '-f']
            if case.startswith('tag'):
                dest = 'refs/tags/area/two'
                r.setup('tag', 'label')
                rename = 'echo area/two'
                if case == 'tag-pending':
                    r.setup('tag', 'other')
                    rename = 'read name; if test "$name" = label; then echo area; else echo area/two; fi'
                args.extend(['--tag-name-filter', rename])
            if case.startswith('state'):
                dest = 'refs/original' if case == 'state-backup' else 'refs/notes/area/two'
                args.extend(['--state-branch', dest])
            if case == 'hook-child':
                hook = r.root / '.git/hooks/reference-transaction'
                hook.parent.mkdir(exist_ok=True)
                hook.write_text('#!/bin/sh\necho "$1" >>"$HOME/events"\n')
                hook.chmod(0o755)
            peer = dest + '/sub' if case.endswith(('child', 'dangling')) else dest.rsplit('/', 1)[0]
            script = 'echo rewritten'
            if case not in ('tag-pending', 'state-backup'):
                op = (f'symbolic-ref {peer} refs/heads/gone' if case == 'backup-dangling'
                      else f'update-ref {peer} HEAD')
                script = f'"$FORI" -c core.hooksPath=disabled {op} || exit 1; ' + script
            code, _, err = r.call(fori, [*args, '--msg-filter', script, '--', 'one', 'area/two'])
            assert code == 128 and b'conflict' in err, (case, code, err)
            assert not (r.base / 'events').exists(), case
            for name in (kept, 'one', 'area/two'):
                assert r.setup('rev-parse', name).strip() == old, (case, name)
            assert not r.setup('for-each-ref', 'refs/original/refs/heads/one')
            if case == 'backup-dangling':
                assert r.setup('symbolic-ref', peer).strip() == b'refs/heads/gone'
                r.setup('branch', 'gone')
            elif case not in ('tag-pending', 'state-backup'):
                assert r.setup('rev-parse', peer).strip() == old, case
            assert not list((r.root / '.git').glob('.fori-stage-*'))
            r.setup('fsck', '--strict')
    # A single hooked rewrite also uses two transactions, even without filters.
    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
        old = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip()
        r.setup('branch', 'topic', old.decode())
        r.setup('update-ref', 'refs/original', 'HEAD')
        hook = r.root / '.git/hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('#!/bin/sh\necho "$1" >>"$HOME/events"\n')
        hook.chmod(0o755)
        code, _, err = r.call(fori, ['filter-branch', '--prune-empty', '--', 'topic'])
        assert code == 128 and b'refs/original' in err, err
        assert not (r.base / 'events').exists() and not list((r.root / '.git').glob('.fori-stage-*'))
        assert r.setup('rev-parse', 'topic').strip() == old
        assert r.setup('rev-parse', 'refs/original') == r.setup('rev-parse', 'HEAD')
        r.setup('fsck', '--strict')
    print(kind, 'filter namespace conflicts preserved both branches, old backup and peer before hooks')


def filter_layout(git, fori, kind):
    from run import Repo
    from scenarios import seed

    if not kind.endswith('-reftable'):
        return

    def stack(r):
        directory = r.root / '.git/reftable'
        names = (directory / 'tables.list').read_text().splitlines()
        assert sorted(p.name for p in directory.iterdir()) == sorted([*names, 'tables.list'])
        return [(name.rsplit('-', 1)[0], (directory / name).read_bytes()) for name in names]

    for target, policy, compact in (('main', 'true', '1'), ('topic', 'always', '0'), ('gone', 'false', '1')):
        images = []
        for client in (git, fori):
            with tempfile.TemporaryDirectory() as directory:
                r = Repo(Path(directory), git, kind)
                seed(r)
                r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
                r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = compact
                r.setup('config', 'core.logAllRefUpdates', policy)
                if target == 'gone':
                    tree = r.setup('mktree', data=b'').strip().decode()
                    old = r.setup('commit-tree', tree, '-m', 'empty root').strip().decode()
                else:
                    old = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip().decode()
                ref = 'refs/heads/' + target
                r.setup('update-ref', ref, old)
                if client == git:
                    # Keep the two sequential Git update indices and exact table bytes.
                    if target == 'gone':
                        r.setup('update-ref', '--no-deref', '-m', 'filter-branch: delete', '-d', ref, old)
                    else:
                        r.setup('update-ref', '--no-deref', '-m', 'filter-branch: rewrite', ref, old + '^', old)
                    r.setup('update-ref', '--no-deref', '-m', 'filter-branch: backup', 'refs/original/' + ref, old)
                else:
                    code, _, err = r.call(client, ['filter-branch', '--prune-empty', '--', target])
                    assert code == 0, err
                images.append(stack(r))
                r.setup('fsck', '--strict')
        assert images[0] == images[1], (target, policy, compact)
    print(kind, 'filter rewrite, HEAD logs and deletion match sequential Git table bytes')


def filter_tables(git, fori, kind):
    from run import Repo
    from scenarios import seed

    if not kind.endswith('-reftable'):
        return
    branch = 'refs/heads/topic'
    backup = 'refs/original/' + branch
    cmd = ['filter-branch', '--prune-empty', '--', 'topic']
    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
        old = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip()
        r.setup('branch', 'topic', old.decode())
        admin = r.root / '.git'
        tables = admin / 'reftable'
        # The exact backup name is absent. Its parent or child can still block
        # publication, so checking only that name before moving topic is unsafe.
        for peer in (backup + '/peer', 'refs/original/refs/heads'):
            script = (f'if test "$GIT_COMMIT" = {old.decode()}; then '
                      f'"$FORI" update-ref {peer} HEAD && '
                      'cp -R "$GIT_DIR/reftable" "$HOME/before" || exit 1; fi; cat')
            code, _, err = r.call(fori, [cmd[0], '--msg-filter', script, *cmd[1:]])
            assert code == 128 and peer.encode() in err, (peer, code, err)
            assert r.setup('rev-parse', branch).strip() == old, err
            assert r.setup('rev-parse', peer) == r.setup('rev-parse', 'HEAD')
            before = r.base / 'before'
            assert {p.name: p.read_bytes() for p in tables.iterdir()} == {
                p.name: p.read_bytes() for p in before.iterdir()}
            assert not list(admin.glob('.fori-stage-*'))
            for path in before.iterdir():
                path.unlink()
            before.rmdir()
            r.setup('update-ref', '-d', peer)

        # The old tip is also a proposed value. Losing its object in the filter
        # must fail before a rewrite, not just when creating the backup.
        obj = admin / 'objects' / old[:2].decode() / old[2:].decode()
        saved = r.base / 'saved'
        r.env['OLD_OBJECT'] = str(obj)
        script = (f'if test "$GIT_COMMIT" = {old.decode()}; then '
                  'mv "$OLD_OBJECT" "$HOME/saved" || exit 1; fi; cat')
        before = snapshot(tables)
        code, _, err = r.call(fori, [cmd[0], '--msg-filter', script, *cmd[1:]])
        assert code == 128 and saved.is_file(), (code, err)
        saved.rename(obj)
        assert snapshot(tables) == before, err
        assert r.setup('rev-parse', branch).strip() == old
        assert not r.setup('for-each-ref', backup)
        # A configured transaction hook also needs two visible transactions.
        hook = r.write('observe', b'#!/bin/sh\nwhile read old new ref; do echo "$1 $ref" >>"$HOME/events"; done\n')
        hook.chmod(0o755)
        code, _, err = r.call(fori, ['-c', 'hook.observe.event=reference-transaction',
                                     '-c', 'hook.observe.command=./observe', *cmd])
        events = (r.base / 'events').read_text().splitlines()
        assert [line for line in events if line.startswith('committed ')] == [
            'committed ' + branch, 'committed ' + backup], events
        assert events.index('committed ' + branch) < events.index('prepared ' + backup)
        assert code == 0 and r.setup('rev-parse', backup).strip() == old, err
        assert r.setup('rev-parse', branch) == r.setup('rev-parse', 'HEAD')
        r.setup('fsck', '--strict')
        print(kind, 'backup conflicts and missing original preserved the stack; configured hook order passed')


def backup_race(git, fori, kind):
    from run import Repo
    from scenarios import seed

    with tempfile.TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        seed(r)
        r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
        old = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip()
        r.setup('branch', 'topic', old.decode())
        backup = 'refs/original/refs/heads/topic'
        # A peer claims the backup between discovery and publication.
        script = f'"$FORI" update-ref {backup} HEAD && cat'
        cmd = ['filter-branch', '--prune-empty', '--', 'topic']
        code, _, err = r.call(fori, [cmd[0], '--msg-filter', script, *cmd[1:]])
        assert code != 0, err
        assert r.setup('rev-parse', backup) == r.setup('rev-parse', 'HEAD'), err
        assert r.setup('rev-parse', 'topic').strip() == old, err
        r.setup('update-ref', '-d', backup)
        code, _, err = r.call(fori, cmd)
        assert code == 0, err
        assert r.setup('rev-parse', backup).strip() == old
        assert r.setup('rev-parse', 'topic') == r.setup('rev-parse', 'HEAD')
        r.setup('fsck', '--strict')
        print(kind, 'backup collision preserved both tips; retry and strict fsck passed')

        r.setup('update-ref', '-d', backup)
        r.setup('update-ref', 'refs/heads/topic', old.decode())
        hook = r.root / '.git/hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('#!/bin/sh\nwhile read old new ref; do\n'
                        '  echo "$1 $ref" >>"$HOME/events"\n'
                        f'  if test "$1 $ref" = "prepared {backup}"; then exit 1; fi\n'
                        'done\n')
        hook.chmod(0o755)
        code, _, err = r.call(fori, cmd)
        assert code != 0 and old in err, err
        events = (r.base / 'events').read_text().splitlines()
        assert events.index('committed refs/heads/topic') < events.index('prepared ' + backup)
        assert events.count('prepared ' + backup) == 1
        assert not r.setup('for-each-ref', backup)
        assert r.setup('rev-parse', 'topic') == r.setup('rev-parse', 'HEAD')
        saved, = (r.root / '.git').glob('.fori-stage-*/filter-branch-original')
        assert saved.read_bytes() == old + b' refs/heads/topic\n'
        assert os.fsencode(saved) in err
        print(kind, 'backup veto respected; original tip recorded')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    kinds = [f'{algo}-{refs}' for algo in ('sha1', 'sha256') for refs in ('files', 'reftable')]
    parser.add_argument('--kind', choices=kinds)
    args = parser.parse_args()
    selected = [args.kind] if args.kind else kinds
    for kind in selected:
        stale_bisect(args.upstream.resolve(), args.fori.resolve(), kind)
        output_peers(args.upstream.resolve(), args.fori.resolve(), kind)
        decoration_preflight(args.upstream.resolve(), args.fori.resolve(), kind)
        promisor_preflight(args.upstream.resolve(), args.fori.resolve(), kind)
        filter_peers(args.upstream.resolve(), args.fori.resolve(), kind)
        filter_checkout(args.upstream.resolve(), args.fori.resolve(), kind)
        filter_plan(args.upstream.resolve(), args.fori.resolve(), kind)
        filter_namespace(args.upstream.resolve(), args.fori.resolve(), kind)
        filter_layout(args.upstream.resolve(), args.fori.resolve(), kind)
        filter_tables(args.upstream.resolve(), args.fori.resolve(), kind)
        backup_race(args.upstream.resolve(), args.fori.resolve(), kind)
    results = [check(args.upstream.resolve(), args.fori.resolve(), *kind.split('-'), bare)
               for kind in selected for bare in (False, True)]
    raise SystemExit(not all(results))
