"""Stop native fetch before publication and check the receipt with upstream Git."""
import errno
from pathlib import Path
import sys
import tempfile

import io_errors
import overlap
import writers


def competing_head(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table)
    r.git('branch side')
    r.git('remote add origin .')
    r.git('fetch -q origin')
    r.git('config remote.origin.followRemoteHEAD always')
    name = 'refs/remotes/origin/HEAD'
    peer = base/'retarget'
    peer.write_text('''#!/bin/sh
set -e
git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/side
git symbolic-ref refs/remotes/origin/HEAD >../accepted
exec git-upload-pack "$@"
''')
    peer.chmod(0o755)
    for staged in (False, True):
        if staged:
            (r.dot/'modules').mkdir(exist_ok=True)
        for previous in ('symbolic', 'direct', 'missing'):
            if previous == 'direct':
                r.git('update-ref --no-deref '+name+' HEAD')
            elif previous == 'missing':
                r.git('symbolic-ref --delete '+name)
            # The peer and both previous targets resolve to the same commit.
            result = r.run('fetch --upload-pack=../retarget origin', exe=cli)
            assert (base/'accepted').read_bytes() == b'refs/remotes/origin/side\n'
            (base/'accepted').unlink()
            assert result.returncode == 128 and b'remote HEAD changed during fetch' in result.stderr, result
            assert r.git('symbolic-ref '+name) == b'refs/remotes/origin/side'
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            assert r.run('fetch origin', exe=cli).returncode == 0
            assert r.git('symbolic-ref '+name) == b'refs/remotes/origin/main'
        r.git('fsck --full --strict')
        print('reftable' if table else 'files', 'staged' if staged else 'ordinary',
              'same-ID HEAD peer retained from symbolic/direct/missing; fresh fetch PASS', flush=True)


def locked_submodule_head(base, cli, trace):
    permit = '-c protocol.file.allow=always submodule '
    cmd = permit+'update --remote child'
    held = 'modules/child/refs/remotes/origin/HEAD.lock'

    def setup(case):
        r = overlap.Repo(base/case, cli, trace, False)
        r.env['GIT_DEFAULT_REF_FORMAT'] = 'files'
        r.git('clone -q . ../source')
        r.git(permit+'add -q ../source child')
        r.git('commit -qm child')
        r.git('-C child config remote.origin.followRemoteHEAD always')
        r.git('-C ../source switch -qc next')
        (r.base/'source/one').write_bytes(b'incoming\n')
        r.git('-C ../source commit -qam next')
        before = r.git('-C child rev-parse HEAD')
        after = r.git('-C ../source rev-parse next')
        assert before != after
        if case == 'missing':
            r.git('-C child symbolic-ref --delete refs/remotes/origin/HEAD')
        lock = r.dot/held
        lock.parent.mkdir(parents=True, exist_ok=True)
        lock.write_bytes(b'peer\n')
        return r, before, after, lock.stat().st_ino

    def checkout(r):
        admin = r.dot/'modules/child'
        root = r.root/'child'
        files = (root/'.git', root/'one', admin/'HEAD', admin/'logs/HEAD', admin/'index')
        # Git can replace an identical core.worktree config during update.
        return (root.stat().st_ino, admin.stat().st_ino, r.git('-C child rev-parse HEAD'), (admin/'config').read_bytes(),
                [(p.stat().st_ino, p.read_bytes()) for p in files])

    def published(r, before, after, ino):
        lock = r.dot/held
        assert lock.stat().st_ino == ino and lock.read_bytes() == b'peer\n'
        assert r.git('-C child rev-parse origin/next') == after
        if before is None:
            assert r.run('-C child rev-parse --verify origin/HEAD').returncode == 128
        else:
            assert r.git('-C child rev-parse origin/HEAD') == before
            assert r.git('-C child symbolic-ref refs/remotes/origin/HEAD') == b'refs/remotes/origin/main'
        assert after in (r.dot/'modules/child/FETCH_HEAD').read_bytes()

    # Git fetch can publish next without replacing the peer-locked symref.
    # The unchanged target needs no checkout, including when HEAD is detached.
    for case, exe in [('git', overlap.GIT), ('unchanged', cli), ('detached', cli)]:
        r, before, after, ino = setup(case)
        if case == 'detached':
            r.git('-C child switch -q --detach')
        original = checkout(r)
        result = r.run(cmd, exe=exe)
        assert result.returncode == 0 and b'checked out' not in result.stdout, result
        published(r, before, after, ino)
        assert checkout(r) == original
        print('locked submodule HEAD', case, '0 peer and checkout retained', flush=True)

    for case in ('force', 'third', 'predicted', 'missing'):
        r, before, after, ino = setup(case)
        if case == 'predicted':
            # A matching prediction is not evidence that the published tip still matches.
            r.git('-C child fetch -q origin refs/heads/next')
            r.git('-C child switch -q --detach ' + after.decode())
            assert r.git('-C child rev-parse HEAD') == after
        if case == 'third':
            r.git('-C child switch -q --detach HEAD^')
            assert r.git('-C child rev-parse HEAD') not in (before, after)
        original = checkout(r)
        result = r.run(permit+'update --remote --force child' if case == 'force' else cmd, exe=cli)
        assert result.returncode == 128 and b'remote HEAD did not resolve' in result.stderr, result
        published(r, None if case == 'missing' else before, after, ino)
        assert checkout(r) == original
        print('locked submodule HEAD', case, '128 peer and checkout retained', flush=True)
        (r.dot/held).unlink()
        assert r.run(cmd, exe=cli).returncode == 0
        assert r.git('-C child rev-parse HEAD') == r.git('-C child rev-parse origin/HEAD') == after
        assert (r.root/'child/one').read_bytes() == b'incoming\n'
        r.git('-C child fsck --strict --full')
    print('locked submodule remote HEAD: peer and checkout retained, fresh update PASS', flush=True)

    # Skipping one checkout must not abandon a prepared sibling. A named branch
    # on that sibling is independent of the locked default branch.
    r, before, after, ino = setup('siblings')
    r.git(permit+'add -q ../source sibling')
    r.git('-C sibling switch -q --detach ' + before.decode())
    r.git('config submodule.sibling.branch next')
    r.git('commit -qm sibling')
    original = checkout(r)
    result = r.run(permit+'update --remote child sibling', exe=cli)
    assert result.returncode == 0 and b"'sibling': checked out" in result.stdout, result
    assert b"'child': checked out" not in result.stdout
    published(r, before, after, ino)
    assert checkout(r) == original
    assert r.git('-C sibling rev-parse HEAD') == after
    assert (r.root/'sibling/one').read_bytes() == b'incoming\n'
    r.git('-C sibling fsck --strict --full')
    print('locked submodule HEAD: prepared sibling advanced PASS', flush=True)

    # Pause before publishing the new tracking branch. Even a would-be no-op
    # must reject a stale checkout snapshot or a changed parent pin.
    for case, peer in [('attach', '-C child switch -qc peer'), ('commit', '-C child commit -qm peer --allow-empty'),
                       ('stage', '-C child rev-parse HEAD'), ('directory', '-C child rev-parse HEAD'),
                       ('parent', 'rev-parse HEAD'), ('control', '-C child rev-parse HEAD')]:
        r, before, after, ino = setup(case)
        saved = []

        def receipt():
            root = r.root/'child'
            if case == 'stage':
                (root/'one').write_bytes(b'peer staged\n')
                r.git('-C child add one')
            if case == 'directory':
                old = r.root/'old'
                root.rename(old)
                root.mkdir()
                for path in old.iterdir():
                    path.rename(root/path.name)
            if case == 'parent':
                r.git('update-index --cacheinfo 160000,' + r.a + ',child')
            saved.append(checkout(r))

        ok = case == 'control'
        result = r.overlap(cmd, 'rename modules/child/refs/remotes/origin/next', peer,
                           pause_candidate=True, held=(held,), receipt=receipt, success=(ok, True))
        assert result == (0 if ok else 128, 0) and not r.errors, (case, result, r.errors)
        published(r, before, after, ino)
        assert [checkout(r)] == saved, case
        if case == 'parent':
            assert r.git('rev-parse :child').decode() == r.a
            assert b'superproject changed' in r.gated_stderr
        elif case == 'directory':
            assert b'submodule directory changed' in r.gated_stderr
        elif not ok:
            assert b'submodule HEAD or index changed' in r.gated_stderr
        if case == 'stage':
            assert r.git('-C child show :one') == b'peer staged'
        r.git('-C child fsck --full --strict')
        print('locked submodule HEAD gate', case, result, 'peer retained', flush=True)


def protected_registration(base, cli, table):
    from run import Repo
    from scenarios.transfer import fetch_filter_rounds, legacy_walk, register_filter, register_with_child, staged_interior
    kind = 'sha256-reftable' if table else 'sha1-files'
    client = ('-C', '../client', '--no-lazy-fetch')
    # Locally generated protection packs can use different compression. Check
    # each pack's membership and read every object back after pruning loose copies.
    for mode in ('child', 'direct', 'staged', 'ready', 'deepen', 'tree', 'recursive', 'include', 'restrict', 'skip',
                 'legacy', 'legacy-skip', 'serial-same', 'serial-tags', 'serial-limit', 'serial-both', 'serial-cut'):
        results = []
        for label, exe in (('git', overlap.GIT), ('candidate', cli)):
            r = Repo(base/mode/label, overlap.GIT, kind)
            if mode == 'child':
                steps = register_with_child(r)
            elif mode.startswith('serial-'):
                steps = staged_interior(r, mode.removeprefix('serial-'), partial=True, loose=True,
                                        shallow=mode == 'serial-cut')
            elif mode in ('direct', 'staged'):
                steps = register_filter(r, 'refetch', staged=mode == 'staged')
            elif mode in ('legacy', 'legacy-skip'):
                steps = (legacy_walk(r, 'filter', partial=False) if mode == 'legacy' else
                         legacy_walk(r, 'skip-filter', '1', partial=False))
            else:
                phase = 'staged' if mode == 'recursive' else mode
                steps = fetch_filter_rounds(r, phase, initial_filter=False)
            args, data = next(steps)
            code, out, err = r.call(exe, args, data)
            assert code == 0 and next(steps, None) is None, (args, code, err)
            dot = r.base/'client/.git'
            r.setup(*client, 'prune-packed')
            groups = []
            for idx in (dot/'objects/pack').glob('*.idx'):
                r.setup(*client, 'verify-pack', str(idx))
                members = [row.split()[1].decode() for row in r.setup(*client, 'show-index', data=idx.read_bytes()).splitlines()]
                groups.append((idx.with_suffix('.promisor').read_bytes(),
                               [(oid, r.setup(*client, 'cat-file', '-p', oid)) for oid in members]))
            assert len(groups) == 2
            r.setup(*client, 'fsck', '--full', '--strict')
            results.append(r.normalize((out, err, sorted(groups), (dot/'config').read_bytes(),
                                        (dot/'FETCH_HEAD').read_bytes(), r.setup(*client, 'for-each-ref'),
                                        r.setup(*client, 'reflog', 'show', '--all', '--format=%H %gs'))))
        assert results[0] == results[1], (kind, mode, [i for i, pair in enumerate(zip(*results)) if pair[0] != pair[1]])
        print(kind, mode, 'registered fetch protection packs PASS', flush=True)


def competing_registration(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    r.git('config uploadpack.allowFilter true')
    peer = base/'update'
    target = r.git('rev-parse HEAD')
    for staged in (False, True):
        name = 'staged' if staged else 'direct'
        client = ['-C', '../'+name]
        dot = base/name/'.git'
        r.git(['init', '-qb', 'local', client[1]])
        r.git([*client, 'remote', 'add', 'origin', '../repo'])
        if staged:
            (dot/'modules').mkdir()
        opts = [*client, 'fetch', '--no-auto-maintenance', '--filter=blob:none',
                '--recurse-submodules' if staged else '--no-recurse-submodules']
        args = [*opts, '--upload-pack=../update', 'origin', 'main']
        receipt = dot/'FETCH_HEAD'
        config = dot/'config'
        original = config.read_bytes()
        receipt.write_bytes(b'prior\n')
        for edit in ('remote.origin.url ../replacement', 'remote.origin.promisor false',
                     'remote.origin.partialclonefilter blob:limit=77', 'extensions.partialclone other'):
            peer.write_text('#!/bin/sh\nset -e\ngit config '+edit+'\ncp .git/config ../accepted\n'
                            'exec git upload-pack "$@"\n')
            peer.chmod(0o755)
            result = r.run(args, exe=cli)
            assert result.returncode == 128 and b'config changed before updating' in result.stderr, result
            assert config.read_bytes() == (base/'accepted').read_bytes()
            assert not list(dot.rglob('*.lock')) and not list((dot/'objects/pack').iterdir())
            config.write_bytes(original)
            assert not r.git([*client, 'for-each-ref']) and receipt.read_bytes() == b'prior\n'
            assert r.run([*client, 'cat-file', '-e', target.decode()]).returncode != 0
        lock = dot/'config.lock'
        lock.write_bytes(b'peer\n')
        inode = lock.stat().st_ino
        result = r.run([*client, '-c', 'core.configLockTimeout=0', *opts[2:], 'origin', 'main'], exe=cli)
        assert result.returncode and lock.stat().st_ino == inode and lock.read_bytes() == b'peer\n', result
        assert config.read_bytes() == original and not list((dot/'objects/pack').iterdir())
        assert not r.git([*client, 'for-each-ref']) and receipt.read_bytes() == b'prior\n'
        lock.unlink()
        peer.write_text('#!/bin/sh\nset -e\ngit config unrelated.key preserved\nexec git upload-pack "$@"\n')
        retry = r.run(args, exe=cli)
        assert retry.returncode == 0 and r.git([*client, 'rev-parse', 'origin/main']) == target, retry
        assert r.git([*client, 'config', 'unrelated.key']) == b'preserved'
        assert r.git([*client, 'config', '--get-all', 'remote.origin.promisor']) == b'true'
        assert r.git([*client, 'config', '--get-all', 'remote.origin.partialclonefilter']) == b'blob:none'
        assert receipt.read_bytes().startswith(target+b'\t\t') and len(list(dot.rglob('*.promisor'))) == 1
        assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
        r.git([*client, '--no-lazy-fetch', 'fsck', '--full', '--strict'])
        print(algo, name, 'promisor registration preserved peer edits and lock; retry PASS', flush=True)


def competing_upstream(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table)
    r.git('branch side')
    r.git('remote add origin .')
    r.git('config branch.autoSetupRebase always')
    peer = base/'update'
    peer.write_text('#!/bin/sh\ntouch ../called\nexit 1\n')
    peer.chmod(0o755)
    original = (r.dot/'config').read_bytes()
    (r.dot/'FETCH_HEAD').write_bytes(b'original\n')
    for address in ('https://example.invalid/repo?view', 'ssh://user@example.invalid/repo', 'ext::example'):
        result = r.run('-c url...insteadOf='+address+' fetch --set-upstream --upload-pack=../update '+address+' main', exe=cli)
        assert result.returncode == 128 and b'sensitive remote address' in result.stderr, result
        assert address.encode() not in result.stderr and not (base/'called').exists()
        assert (r.dot/'config').read_bytes() == original and (r.dot/'FETCH_HEAD').read_bytes() == b'original\n'
    for command in ('config branch.main.merge refs/heads/side', 'config branch.main.remote peer',
                    'config branch.main.rebase false', 'config branch.autoSetupRebase never',
                    'symbolic-ref HEAD refs/heads/side', 'config unrelated.key retained'):
        peer.write_text('#!/bin/sh\nset -e\ngit '+command+'\ncp .git/config ../accepted\nexec git-upload-pack "$@"\n')
        result = r.run('fetch --set-upstream --upload-pack=../update origin main', exe=cli)
        assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
        assert r.git('rev-parse origin/main') == r.git('rev-parse FETCH_HEAD') == r.b.encode()
        if command.startswith('config unrelated'):
            assert result.returncode == 0 and r.git('config unrelated.key') == b'retained', result
        else:
            assert result.returncode == 128 and b'changed before' in result.stderr, result
            assert (r.dot/'config').read_bytes() == (base/'accepted').read_bytes()
            if command.startswith('symbolic-ref'):
                assert r.git('symbolic-ref HEAD') == b'refs/heads/side'
                r.git('symbolic-ref HEAD refs/heads/main')
            assert r.run('fetch --set-upstream origin main', exe=cli).returncode == 0
        assert r.git('config branch.main.remote') == b'origin'
        assert r.git('config --get-all branch.main.merge') == b'refs/heads/main'
        if not command.endswith('never'):
            assert r.git('config branch.main.rebase') == b'true'
        r.git('fsck --full --strict')
        (r.dot/'config').write_bytes(original)
        print('reftable' if table else 'files', command, result.returncode, 'peer retained, upstream PASS', flush=True)


def redirected_upstream(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table)
    r.git('remote add origin .')
    r.git('clone -q . ../other')
    r.git('-C ../other commit -qm other --allow-empty')
    original = (r.dot/'config').read_bytes()
    peer = base/'redirect'
    for staged in (False, True):
        if staged:
            (r.dot/'modules').mkdir()
        for field, value in [('url', '../other'), ('fetch', '+refs/heads/main:refs/remotes/peer/main'),
                             ('vcs', 'example')]:
            peer.write_text('#!/bin/sh\nset -e\ngit config remote.origin.'+field+' '+value+
                            '\ncp .git/config ../accepted\nexec git-upload-pack "$@"\n')
            peer.chmod(0o755)
            result = r.run('fetch --set-upstream --upload-pack=../redirect origin main', exe=cli)
            assert result.returncode == 128 and b'config changed before updating' in result.stderr, result
            assert (r.dot/'config').read_bytes() == (base/'accepted').read_bytes()
            assert r.git('config remote.origin.'+field) == value.encode()
            assert r.git('rev-parse FETCH_HEAD') == r.git('rev-parse origin/main') == r.b.encode()
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            (r.dot/'config').write_bytes(original)
        if staged:
            # A failed preparation must not install an upstream or replace the receipt.
            r.git('branch incoming')
            receipt = r.dot/'FETCH_HEAD'
            receipt.write_bytes(b'unchanged\n')
            lock = r.dot/('reftable/tables.list.lock' if table else 'refs/remotes/origin/incoming.lock')
            lock.write_bytes(b'peer')
            result = r.run('fetch --set-upstream origin incoming', exe=cli)
            assert result.returncode == 128 and b'locked submodule fetch reference' in result.stderr, result
            assert lock.read_bytes() == b'peer' and receipt.read_bytes() == b'unchanged\n'
            assert (r.dot/'config').read_bytes() == original
            lock.unlink()
            assert r.run('rev-parse --verify origin/incoming').returncode != 0
        assert r.run('fetch --set-upstream origin main', exe=cli).returncode == 0
        assert r.git('rev-parse @{upstream}') == r.b.encode()
        r.git('fsck --full --strict')
        (r.dot/'config').write_bytes(original)
        print('reftable' if table else 'files', 'staged' if staged else 'ordinary',
              'upstream redirects retained; clean retry PASS', flush=True)


def competing_tags(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    cases = {
        'explicit': 'origin +refs/tags/release:refs/tags/release',
        'create': '--force --tags origin',
        'delete': '--force origin tag release',
        'all': '--force --tags origin',
        'configured': 'origin',
        'tagopt': '--force origin',
        'auto': 'origin',
        'backfill': 'origin',
        'prune': '--prune --prune-tags --force origin',
        'tracking': 'origin',
    }
    for path in ('ordinary', 'atomic', 'staged'):
        for mode, args in cases.items():
            root = base/path/mode
            r = overlap.Repo(root, cli, trace, table, algorithm=algo)
            r.git('commit -qm third --allow-empty')
            r.git('clone -q . ../source')
            r.git('remote add origin ../source')
            if mode == 'backfill':
                r.git('-C ../source commit --allow-empty -qm inner')
            r.git('-C ../source tag release')
            if mode == 'backfill':
                r.git('-C ../source commit --allow-empty -qm outer')
            if mode == 'configured':
                r.git('config --add remote.origin.fetch +refs/tags/*:refs/tags/*')
            if mode == 'tagopt':
                r.git('config remote.origin.tagOpt --tags')
            dest = 'refs/remotes/origin/main' if mode == 'tracking' else 'refs/tags/release'
            if mode != 'create':
                r.git('update-ref '+dest+' HEAD~2')
            if mode == 'all':
                r.git('pack-refs --all')
            if path == 'staged':
                (r.dot/'modules').mkdir()
            incoming = r.git('-C ../source rev-parse '+('main' if mode == 'tracking' else 'release'))
            peer = r.git('rev-parse HEAD^')
            remove = mode in ('delete', 'auto', 'backfill')
            change = '-d '+dest if remove else dest+' HEAD^'
            # The writer finishes after remote selection but before ls-refs.
            service = root/'move'
            service.write_text(f'''#!/bin/sh
set -e
git update-ref {change}
git rev-parse HEAD^ >.git/FETCH_HEAD
exec git-upload-pack "$@"
''')
            service.chmod(0o755)
            flags = 'fetch -q '+('--atomic ' if path == 'atomic' else '')
            result = r.run(flags+'--upload-pack=../move '+args, exe=cli)
            assert result.returncode == 128 and b'changed during fetch' in result.stderr, result
            assert dest.encode() in result.stderr and (r.dot/'FETCH_HEAD').read_bytes() == peer+b'\n'
            if remove:
                assert not r.git('for-each-ref '+dest)
            else:
                assert r.git('rev-parse '+dest) == peer
            if mode != 'tracking':
                assert not r.git('for-each-ref refs/remotes/origin')
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            # A new invocation observes the peer edit and may intentionally replace it.
            retry = r.run(flags+args, exe=cli)
            assert not retry.returncode and r.git('rev-parse '+dest) == incoming, retry
            r.git('--no-lazy-fetch fsck --full --strict')
            print(algo, path, mode, 'pre-contact observation and retry PASS', flush=True)


def competing_wanted_ref(base, cli, trace, table, head=False, tag=False):
    source = ' HEAD:refs/remotes/origin/main' if head else ''
    dest = 'refs/remotes/origin/main'
    remote = 'refs/heads/main'
    if tag:
        dest = remote = 'refs/tags/release'
        source = ' +'+remote+':'+dest
    for staged in (False, True):
        r = overlap.Repo(base/str(staged), cli, trace, table)
        r.git('clone -q . ../source')
        r.git('remote add origin ../source')
        r.git('update-ref '+dest+' HEAD^')
        if tag:
            r.git('-C ../source tag release')
        r.git('-C ../source config uploadpack.allowRefInWant true')
        r.git('-C ../source commit --allow-empty -qm next')
        next_tip = r.git('-C ../source rev-parse HEAD')
        r.git('-C ../source reset --hard HEAD^')
        if staged:
            (r.dot/'modules').mkdir()
        # The peer advances to the advertised value. A second advance on
        # the server during want-ref must not replace that local receipt.
        peer = r.base/'move'
        peer.write_text(f'''#!/bin/sh
set -e
git update-ref {dest} HEAD
git rev-parse {dest} >../accepted
cp ../accepted .git/FETCH_HEAD
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git -C "$1" update-ref {remote} {next_tip.decode()}
exec git upload-pack --stateless-rpc "$@"
''')
        peer.chmod(0o755)
        result = r.run('fetch --refetch --upload-pack=../move origin'+source, exe=cli)
        assert result.returncode == 128 and b'changed during fetch' in result.stderr, result
        assert (r.dot/'FETCH_HEAD').read_bytes() == (r.base/'accepted').read_bytes()
        assert (r.base/'accepted').read_bytes().strip() == r.git('rev-parse '+dest) == r.b.encode()
        assert r.git('-C ../source rev-parse '+remote) == next_tip
        assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
        r.git('fsck --full --strict')
        assert r.run('fetch --refetch origin'+source, exe=cli).returncode == 0
        assert r.git('rev-parse '+dest) == r.git('rev-parse FETCH_HEAD') == next_tip
        r.git('fsck --full --strict')
        print('reftable' if table else 'files', 'staged' if staged else 'ordinary',
              'wanted', 'HEAD' if head else 'tag' if tag else 'ref', 'retained peer; clean retry PASS',
              flush=True)


def competing_tracking(base, cli, trace, table, peer):
    r = overlap.Repo(base, cli, trace, table)
    r.env['GIT_CONFIG_VALUE_0'] = 'true'  # maintenance.auto
    r.git('config maintenance.autoDetach false')
    r.git('clone -q . ../source')
    r.git('remote add origin ../source')
    r.git('update-ref refs/remotes/origin/main HEAD')
    r.git('commit -qm incoming --allow-empty', cwd=base/'source')
    if peer == 'fetch':
        r.git('branch side HEAD~2', cwd=base/'source')
        cmd = 'fetch -q origin +side:refs/remotes/origin/main'
    else:
        r.git('remote add other ../source')
        r.git('config remote.other.fetch +refs/heads/sent:refs/remotes/origin/main')
        r.git('branch send HEAD^')
        cmd = 'push -q other send:sent'

    def accepted():
        assert r.oid('origin/main') == r.a

    r.overlap('fetch -q --keep origin', 'append FETCH_HEAD', cmd,
              pause_candidate=True, receipt=accepted, success=(False, True))
    assert not r.errors, r.errors
    accepted()
    r.git('fsck --full --strict')
    print('reftable' if table else 'files', peer, 'tracking update retained', flush=True)


def preparing_redirect(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    for path in ('ordinary', 'atomic', 'staged'):
        for mode in ('remote', 'packed', 'branch', 'tag', 'tag-move', 'create'):
            root = base/path/mode
            r = overlap.Repo(root, cli, trace, table, algorithm=algo)
            old = r.git('rev-parse HEAD')
            r.git('branch free')
            r.git('switch -qc incoming')
            r.git('commit --allow-empty -qm incoming')
            new = r.git('rev-parse HEAD')
            r.git('switch -q main')
            dest = 'refs/remotes/mirror/topic'
            if mode.startswith('tag'):
                dest = 'refs/tags/release'
            elif mode == 'branch':
                dest = 'refs/heads/topic'
            if mode != 'create':
                r.git('update-ref '+dest+' HEAD')
            if mode == 'packed':
                r.git('pack-refs --all')
            if path == 'staged':
                (r.dot/'modules').mkdir()
            flags = '--atomic ' if path == 'atomic' else ''
            cmd = 'fetch -q --no-tags '+flags+'. +incoming:refs/heads/free +incoming:'+dest
            action = 'symbolic-ref '+dest+' refs/heads/main'
            if mode == 'tag-move':
                action = 'update-ref '+dest+' HEAD^ HEAD'
            hook = r.dot/'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            # Replace the destination after the last pre-lock check. The new
            # symref resolves to the exact ID that the fetch observed.
            hook.write_text(f'''#!/bin/sh
set -e
grep ' {dest}$' >../row-"$1" || exit 0
echo "$1" >>../phases
if test "$1" = preparing; then
    git -c core.hooksPath=/dev/null {action}
    touch ../changed
fi
''')
            hook.chmod(0o755)
            result = r.run(cmd, exe=cli)
            assert (root/'changed').exists() and result.returncode, result
            assert (root/'phases').read_bytes() == b'preparing\n'
            expected = b'0'*len(old) if mode.startswith('tag') or mode == 'create' else old
            assert (root/'row-preparing').read_bytes() == expected+b' '+new+b' '+dest.encode()+b'\n'
            assert r.git('rev-parse main') == r.git('rev-parse free') == old
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            hook.unlink()
            if mode == 'tag-move':
                assert r.git('rev-parse '+dest) == r.git('rev-parse HEAD^')
            else:
                assert r.git('symbolic-ref '+dest) == b'refs/heads/main'
                if mode != 'create':
                    assert b'expected a direct reference' in result.stderr, result
                r.git('symbolic-ref --delete '+dest)
                if mode != 'create':
                    r.git('update-ref '+dest+' HEAD')
            retry = r.run(cmd, exe=cli)
            assert not retry.returncode, retry
            assert r.git('rev-parse '+dest) == r.git('rev-parse free') == new
            assert r.git('rev-parse main') == old and r.run('symbolic-ref -q '+dest).returncode == 1
            r.git('--no-lazy-fetch fsck --full --strict')
            print(algo, path, mode, 'fetch preparing peer and retry PASS', flush=True)


def protected_updates(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    for path in ('ordinary', 'atomic', 'staged'):
        modes = ['checkout', 'create', 'reserve', 'allow']
        if path == 'ordinary':
            modes.extend(['redirect', 'tag'])
        elif path == 'atomic':
            modes.append('prune')
        for mode in modes:
            root = base/path/mode
            r = overlap.Repo(root, cli, trace, table, algorithm=algo)
            r.git('clone -q . ../source')
            r.git('remote add origin ../source')
            r.git('-C ../source commit -qm incoming --allow-empty')
            incoming = r.git('-C ../source rev-parse HEAD')
            old = r.git('rev-parse HEAD')
            r.git('worktree add -q --detach ../linked HEAD')
            dest = 'refs/heads/topic'
            args = ['fetch', '-q', '--no-tags']
            if mode == 'prune':
                dest = 'refs/heads/copied/topic'
                r.git('branch copied/stale')
                r.git('-C ../source branch sent/topic')
                (r.dot/'FETCH_HEAD').write_bytes(b'previous\n')
                args.append('--prune')
            if path == 'staged':
                (r.dot/'modules').mkdir()
            if path == 'atomic':
                args.append('--atomic')
            if mode == 'allow':
                args.append('--update-head-ok')
            if mode in ('redirect', 'tag'):
                dest = 'refs/tags/topic' if mode == 'tag' else 'refs/remotes/origin/main'
                action = 'git -c core.hooksPath=/dev/null symbolic-ref '+dest+' refs/heads/main'
            elif mode == 'reserve':
                action = 'touch .git/BISECT_LOG; echo topic >.git/BISECT_START'
            else:
                action = 'git -c core.hooksPath=/dev/null -C ../linked symbolic-ref HEAD '+dest
            if mode != 'create':
                r.git('update-ref '+dest+' HEAD')
            r.git('branch free')
            # Change ownership after mapping, while servicing the pack request.
            # Atomic and staged transactions must also recheck after prepare.
            if path == 'ordinary':
                hook = root/'serve'
                args.append('--upload-pack=../serve')
                hook.write_text(f'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git upload-pack --stateless-rpc "$@" >../reply
{action}
touch ../changed
exec cat ../reply
''')
            else:
                hook = r.dot/'hooks/reference-transaction'
                hook.parent.mkdir(exist_ok=True)
                hook.write_text(f'''#!/bin/sh
set -e
if grep -q '{dest}$'; then
    echo "$1" >>../phases
    if test "$1" = prepared; then
        {action}
        touch ../changed
    fi
fi
''')
            if mode == 'prune':
                args.extend(['../source', '+refs/heads/sent/*:refs/heads/copied/*'])
            else:
                args.extend(['origin', '+main:refs/heads/free', '+main:'+dest])
            cmd = ' '.join(args)
            hook.chmod(0o755)
            result = r.run(cmd, exe=cli)
            assert (root/'changed').exists(), result
            assert r.git('rev-parse main') == old
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            if path != 'ordinary':
                end = 'committed' if mode == 'allow' else 'aborted'
                assert (root/'phases').read_text().splitlines() == ['preparing', 'prepared', end]
            if mode == 'allow':
                assert not result.returncode and r.git('rev-parse '+dest) == incoming, result
                assert r.git('rev-parse free') == incoming
            else:
                assert r.git('rev-parse free') == old
                if mode == 'prune':
                    assert r.git('rev-parse copied/stale') == old
                    assert (r.dot/'FETCH_HEAD').read_bytes() == b'previous\n'
                message = b'changed during fetch' if mode in ('redirect', 'tag') else b'refusing to fetch into branch'
                assert result.returncode and message in result.stderr, result
                if mode == 'create':
                    assert not r.git('for-each-ref '+dest)
                else:
                    assert r.git('rev-parse '+dest) == old
            hook.unlink()
            if mode in ('redirect', 'tag'):
                assert r.git('symbolic-ref '+dest) == b'refs/heads/main'
                r.git('symbolic-ref --delete '+dest)
                r.git('update-ref '+dest+' HEAD')
            elif mode == 'reserve':
                assert (r.dot/'BISECT_START').read_bytes() == b'topic\n'
                (r.dot/'BISECT_START').unlink()
                (r.dot/'BISECT_LOG').unlink()
            else:
                assert r.git('-C ../linked symbolic-ref HEAD') == dest.encode()
                r.git('-C ../linked update-ref --no-deref HEAD '+old.decode())
            retry = r.run(cmd.replace(' --upload-pack=../serve', ''), exe=cli)
            assert not retry.returncode and r.git('rev-parse '+dest) == incoming, retry
            if mode == 'prune':
                assert not r.git('for-each-ref refs/heads/copied/stale')
                assert r.git('rev-parse FETCH_HEAD') == incoming
            else:
                assert r.git('rev-parse free') == incoming
            assert r.git('rev-parse main') == old and r.git('-C ../linked rev-parse HEAD') == old
            r.git('--no-lazy-fetch fsck --full --strict')
            print(algo, path, mode, 'fetch update and retry PASS', flush=True)


def protected_prune(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table)
    r.git('branch copied/stale')
    r.git('branch src/live')
    r.git('branch copied/live')
    tip = r.oid('copied/stale')
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    spec = 'refs/heads/src/*:refs/heads/copied/*'
    folding = not table and (r.dot/'refs/heads/copied/STALE').exists()
    if folding:
        r.git('symbolic-ref HEAD refs/heads/copied/STALE')
        assert r.oid() == tip
        p = r.run('fetch --prune . '+spec, exe=cli)
        assert p.returncode and b'refusing to' in p.stderr, p.stderr
        assert r.git('symbolic-ref HEAD') == b'refs/heads/copied/STALE'
        assert r.oid() == r.oid('refs/heads/copied/stale') == tip
        assert receipt.read_bytes() == b'previous\n'
        print('main HEAD alias, tip and FETCH_HEAD retained PASS', flush=True)
        r.git('symbolic-ref HEAD refs/heads/main')
    r.git('worktree add -q ../linked copied/stale')
    for opts in ('', '--atomic --update-head-ok'):
        p = r.run(f'fetch --prune {opts} . {spec}', exe=cli)
        assert p.returncode and b'refusing to prune branch' in p.stderr, p.stderr
        assert r.oid('copied/stale') == tip and receipt.read_bytes() == b'previous\n'
    if folding:
        r.git('-C ../linked symbolic-ref HEAD refs/heads/copied/STALE')
        assert r.git('-C ../linked rev-parse HEAD').decode() == tip
        for args in ('--prune . '+spec, '--atomic --prune . '+spec, '. +main:refs/heads/copied/stale'):
            p = r.run('fetch '+args, exe=cli)
            assert p.returncode and b'refusing to' in p.stderr, p.stderr
            assert r.git('-C ../linked rev-parse HEAD').decode() == tip
            if '--prune' in args:
                assert receipt.read_bytes() == b'previous\n'
        # Acquire the alias only after prune planning, inside the prepared hook.
        hook = r.dot/'hooks/reference-transaction'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text('''#!/bin/sh
if test "$1" = prepared && grep -q refs/heads/copied/stale; then
    git -c core.hooksPath=/dev/null -C ../linked symbolic-ref HEAD refs/heads/copied/STALE || exit 1
fi
''')
        hook.chmod(0o755)
        for opts in ('', '--atomic', '--recurse-submodules', '--atomic --recurse-submodules'):
            if '--recurse-submodules' in opts:
                (r.dot/'modules').mkdir(exist_ok=True)
            r.git('-c core.hooksPath=/dev/null -C ../linked update-ref --no-deref HEAD '+tip)
            receipt.write_bytes(b'previous\n')
            p = r.run(f'fetch --prune {opts} . {spec}', exe=cli)
            assert p.returncode and b'refusing to' in p.stderr, p.stderr
            assert r.git('-C ../linked symbolic-ref HEAD') == b'refs/heads/copied/STALE'
            assert r.git('-C ../linked rev-parse HEAD').decode() == r.oid('copied/stale') == tip
            assert receipt.read_bytes() == b'previous\n', (opts, receipt.read_bytes())
            assert not list(r.dot.rglob('*.lock'))
        hook.unlink()
        print('ordinary, atomic and staged alias, tip and FETCH_HEAD retained after prepare PASS', flush=True)
        r.git('-C ../linked symbolic-ref HEAD refs/heads/copied/stale')
        receipt.write_bytes(b'previous\n')
    r.git('worktree remove ../linked')
    r.git('config remote.self.url .')
    r.git('config remote.self.fetch '+spec)
    for args in ('self', '. refs/heads/src/*:refs/heads/*'):
        p = r.run('fetch --prune '+args, exe=cli)
        assert p.returncode and b'prune outside' in p.stderr, p.stderr
        assert r.oid('copied/stale') == tip and receipt.read_bytes() == b'previous\n'
    r.git('fsck --full --strict')
    print('reftable' if table else 'files', 'protected branch prune PASS', flush=True)


def filtered_pack_retry(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    r.git('config uploadpack.allowFilter true')
    r.git('tag -am direct direct HEAD:one')
    r.git('tag tree HEAD:')
    r.git('branch old HEAD^')
    r.git('init -q -b main ../client')
    client = ['-C', '../client']
    git = base/'client/.git'
    receipt = git/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (git/'config').read_bytes()
    gate = base/'gate'
    gate.write_text('#!/bin/sh\ntouch ../called\nexit 1\n')
    gate.chmod(0o755)
    # Separate options encode a literal caret. In a pre-combined argument it must already be escaped.
    for filters in (['object:type=unknown'], ['sparse:path=local'], ['combine:sparse:oid=main:x^+tree:1'],
                    ['tree:1', 'combine:blob:none+tree:bad'], ['tree:1', 'combine:sparse:oid=main:x%00+tree:1'],
                    ['blob:none', 'combine:tree:2+combine:tree:1%2bobject:type=unknown'],
                    ['tree:1', 'combine:sparse:oid=main:x%250a+tree:1', 'sparse:oid='+'x'*100]):
        flags = ['--filter='+spec for spec in filters]
        result = r.run([*client, 'fetch-pack', '--upload-pack=../gate', *flags, '../repo', 'HEAD'], exe=cli)
        assert result.returncode == 128 and not (base/'called').exists(), result
        assert receipt.read_bytes() == b'previous\n' and not list((git/'objects/pack').iterdir())
    hook = r.dot/'send'
    hook.write_text('#!/bin/sh\ncat >/dev/null\ncat response.pack\n')
    hook.chmod(0o755)
    upload = '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack'
    # Send a valid pack missing a required edge. No object may escape verification.
    for spec, wants, included in [
        ('object:type=commit', ['HEAD'], ['HEAD']),
        ('object:type=tree', ['HEAD'], ['HEAD']),
        ('object:type=blob', ['refs/tags/tree'], ['HEAD:']),
        ('object:type=tag', ['refs/tags/direct'], ['refs/tags/direct']),
        ('object:type=tree', ['HEAD', 'refs/heads/old'], ['HEAD', 'HEAD:', 'HEAD^:']),
        ('sparse:oid=main:one', ['HEAD'], ['HEAD', 'HEAD^', 'HEAD^:']),
    ]:
        ids = r.git(['rev-parse', *included])+b'\n'
        pack = r.run('pack-objects --stdout', ids)
        assert pack.returncode == 0, pack
        (r.dot/'response.pack').write_bytes(pack.stdout)
        for flags in ([], ['--from-promisor']):
            result = r.run([*client, 'fetch-pack', '--no-progress', upload, '--filter='+spec,
                            *flags, '../repo', *wants], exe=cli)
            assert result.returncode == 128 and not result.stdout, (spec, result)
            assert b'expected object' in result.stderr or b'is missing' in result.stderr, (spec, result)
            assert not list((git/'objects/pack').iterdir())
            assert not r.git([*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)'])
            assert (git/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    # A rejected filter cannot grant permission to omit the parent or tree.
    tip = r.run('pack-objects --stdout', r.b.encode()+b'\n')
    assert tip.returncode == 0, tip
    (r.dot/'response.pack').write_bytes(tip.stdout)
    r.git('config uploadpack.allowFilter false')
    ignored = r.run([*client, 'fetch-pack', '--no-progress', '--from-promisor', upload,
                     '--filter=object:type=tag', '../repo', 'HEAD'], exe=cli)
    assert ignored.returncode == 128 and b'filtering not recognized' in ignored.stderr, ignored
    assert not list((git/'objects/pack').iterdir())
    r.git('config uploadpack.allowFilter true')
    retry = r.run([*client, 'fetch-pack', '--no-progress', '--from-promisor', '--filter=object:type=tree',
                   '../repo', 'HEAD'], exe=cli)
    assert retry.returncode == 0 and retry.stdout.endswith(r.b.encode()+b' HEAD\n'), retry
    assert len(list((git/'objects/pack').glob('*.promisor'))) == 1
    assert not list(git.rglob('*.keep')) and not list(git.rglob('*.lock'))
    assert (git/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert not r.git([*client, 'for-each-ref'])
    r.git([*client, 'fsck', '--full', '--strict'])
    print(algo, 'filtered pack required links and explicit wants; retry PASS', flush=True)
    filtered_round_retry(r, cli, upload)


def filtered_round_retry(r, cli, upload):
    # Exercise verification both when the server is ready after the first
    # have and when the receiver must issue a separate final request.
    r.git('tag explicit HEAD:two')
    for common in (True, False):
        client = ['-C', '../round-'+str(common)]
        r.git(['init', '-qb', 'main', client[1]])
        if common:
            r.git([*client, 'fetch', '-q', '../repo', 'old:refs/heads/base'])
        else:
            r.git([*client, 'commit', '--allow-empty', '-qm', 'unrelated'])
        dot = r.base/('round-'+str(common))/'.git'
        receipt = dot/'FETCH_HEAD'
        receipt.write_bytes(b'previous\n')
        config = (dot/'config').read_bytes()
        refs = r.git([*client, 'for-each-ref'])
        inventory = [*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)']
        before = r.git(inventory)
        args = [*client, '-c', 'protocol.version=2', 'fetch-pack', '--no-progress',
                '--filter=tree:2', '--filter=combine:blob:none+tree:1']
        # The nested tree limit allows subtrees to be absent, never the root
        # tree, a requested commit, or an explicitly wanted blob.
        for names, omitted in [(['HEAD'], 'HEAD:'), (['HEAD'], 'HEAD'), (['HEAD', 'refs/tags/explicit'], 'HEAD:two')]:
            ids = r.git('rev-list --objects --no-object-names HEAD').splitlines()
            missing = r.git('rev-parse '+omitted).strip()
            assert missing in ids and missing not in before.splitlines()
            pack = r.run('pack-objects --stdout', b''.join(oid+b'\n' for oid in ids if oid != missing))
            assert pack.returncode == 0, pack
            (r.dot/'response.pack').write_bytes(pack.stdout)
            for flags in ([], ['--from-promisor', '-k', '--lock-pack']):
                result = r.run([*args, upload, *flags, '../repo', *names], exe=cli)
                assert result.returncode == 128 and not result.stdout, (common, omitted, result)
                assert b'expected object' in result.stderr or b'is missing' in result.stderr, result
                assert r.git(inventory) == before and not list((dot/'objects/pack').iterdir())
                assert r.git([*client, 'for-each-ref']) == refs and receipt.read_bytes() == b'previous\n'
                assert (dot/'config').read_bytes() == config and not list(dot.rglob('*.lock'))
        retry = r.run([*args, '../repo', 'HEAD'], exe=cli)
        assert retry.returncode == 0 and retry.stdout == r.b.encode()+b' HEAD\n', retry
        assert r.git('rev-parse HEAD:').strip() in r.git(inventory).splitlines()
        assert r.git([*client, 'for-each-ref']) == refs and receipt.read_bytes() == b'previous\n'
        r.git([*client, 'fsck', '--full', '--strict'])
    print('nested filters: ready and final pack validation, no publication, clean retries PASS', flush=True)


def direct_promisor_gates(base, cli, table):
    from run import Repo
    from scenarios.transfer import fetch_only_service, promisor_without_default
    kind = 'sha256-reftable' if table else 'sha1-files'
    r = Repo(base, overlap.GIT, kind)
    client, ids, dot = promisor_without_default(r)
    r.setup(*client, 'config', 'remote.origin.uploadpack', '../fetch-only')
    fetch_only_service(r, r.algo)
    config = (dot/'config').read_bytes()
    receipt = (dot/'FETCH_HEAD').read_bytes()
    packs = set((dot/'objects/pack').iterdir())
    contacts = base/'contacts'
    args = ['cat-file', '-p', ids[0]]

    def refused(message, *options, contacted=False):
        status, _, err = r.call(cli, [*client, *options, *args])
        assert status and message in err, (status, err)
        assert contacts.exists() == contacted
        if contacted:
            assert contacts.read_bytes() == b'contact\n'
            contacts.unlink()
        assert (dot/'config').read_bytes() == config and (dot/'FETCH_HEAD').read_bytes() == receipt
        assert set((dot/'objects/pack').iterdir()) == packs
        assert r.call(r.git, [*client, '--no-lazy-fetch', 'cat-file', '-e', ids[0]])[0] == 1

    refused(b"transport 'file' not allowed", '-c', 'protocol.file.allow=never')
    r.env['GIT_INTERNAL_LAZY_FETCH_DEPTH'] = '5'
    refused(b'too many nested lazy fetches')
    del r.env['GIT_INTERNAL_LAZY_FETCH_DEPTH']
    r.env['GIT_QUARANTINE_PATH'] = str(dot/'objects')
    refused(b'is missing')
    del r.env['GIT_QUARANTINE_PATH']
    # A mismatched greeting must fail before registering a default filter.
    fetch_only_service(r, 'sha1' if table else 'sha256')
    refused(b'different object format', contacted=True)
    fetch_only_service(r, r.algo)
    lock = dot/'config.lock'
    lock.write_bytes(b'peer\n')
    refused(b'config.lock', contacted=True)
    assert lock.read_bytes() == b'peer\n'
    lock.unlink()
    status, out, err = r.call(cli, [*client, *args])
    assert not status and out == b'first\n', err
    assert contacts.read_bytes() == b'contact\n'
    assert r.setup(*client, 'config', '--get-all', 'remote.origin.partialclonefilter') == b'blob:none\n'
    assert (dot/'FETCH_HEAD').read_bytes() == receipt and not list(dot.rglob('*.lock'))
    assert not list((dot/'objects/pack').glob('*.keep'))
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')
    print(kind, 'direct promisor policy, depth, quarantine, format, lock and retry PASS', flush=True)


def promisor_receipts(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    r.git('config uploadpack.allowFilter true')
    r.git('branch alias')
    tip = r.git('rev-parse HEAD')
    zero = b'0'*len(tip)
    head = zero+b' HEAD\n'
    branch = b' refs/heads/main\n'
    alias = b' refs/heads/alias\n'
    # Keeps include the writer PID. Check ownership and contents directly.
    for mode in ('keep', 'names', 'literal', 'all', 'strict', 'threshold'):
        client = '../'+mode
        r.git(['init', '-q', '-b', 'main', client])
        git = base/mode/'.git'
        packs = git/'objects/pack'
        flags = ['-k'] if mode == 'keep' else ['-k', '--lock-pack']
        names = ['HEAD']
        marker = head
        output = tip+b' HEAD\n'
        if mode == 'keep':
            marker = b''
        elif mode == 'names':
            names = ['refs/heads/main', tip.decode()+' refs/heads/alias', 'HEAD', 'refs/heads/alias']
            marker += tip+alias+zero+branch
            output += tip+alias+tip+branch
        elif mode == 'literal':
            names = [tip.decode()]
            output = marker = tip+b' '+tip+b'\n'
        elif mode == 'all':
            flags.append('--all')
            names = []
            marker = b''
            output += tip+alias+tip+branch
        elif mode == 'strict':
            r.git(['-C', client, 'config', 'fetch.fsckObjects', 'true'])
        else:
            r.git(['-C', client, 'config', 'fetch.unpackLimit', '1'])
            flags = ['--lock-pack']
        args = ['-C', client, 'fetch-pack', '--no-progress', '--from-promisor', '--filter=blob:none',
                '--refetch', *flags, '../repo', *names]
        result = r.run(args, exe=cli)
        assert result.returncode == 0, result
        keep, = packs.glob('*.keep')
        assert keep.read_bytes().startswith(b'fetch-pack ')
        path = keep.with_suffix('.promisor')
        assert path.read_bytes() == marker, (mode, path.read_bytes())
        prefix = b'lock '+str(keep.relative_to(base/mode)).encode()+b'\n'
        if mode == 'keep':
            prefix = b'keep\t'+keep.stem.removeprefix('pack-').encode()+b'\n'
        assert result.stdout == prefix+output, result
        if mode == 'names':
            for pin in (path, keep):
                pin.write_bytes(b'accepted by peer\n')
            stamps = [(pin.stat().st_ino, pin.read_bytes()) for pin in (path, keep)]
            again = r.run(args, exe=cli)
            assert again.returncode == 0 and again.stdout == output, again
            assert stamps == [(pin.stat().st_ino, pin.read_bytes()) for pin in (path, keep)]
        assert not (git/'FETCH_HEAD').exists() and not list(git.rglob('*.lock'))
        assert not r.git(['-C', client, 'for-each-ref'])
        r.git(['-C', client, 'fsck', '--full', '--strict'])
    # Unreferenced loose objects must not suppress the incoming marked pack.
    r.git('init -qb main ../loose')
    r.git('-C ../loose fetch-pack --no-progress ../repo HEAD')
    packs = base/'loose/.git/objects/pack'
    assert not list(packs.iterdir()) and not r.git('-C ../loose for-each-ref')
    result = r.run('-C ../loose fetch-pack --no-progress --from-promisor ../repo HEAD refs/heads/main', exe=cli)
    assert result.returncode == 0, result
    expected = set(r.git('rev-list --objects --no-object-names HEAD').splitlines())
    incoming = None
    for pack in packs.glob('*.pack'):
        assert pack.with_suffix('.promisor').read_bytes() == b''
        rows = r.git(['-C', '../loose', 'verify-pack', '-v', str(pack.with_suffix('.idx'))])
        ids = {row.split()[0] for row in rows.splitlines() if len(row.split()[0]) == len(tip)}
        assert ids <= expected
        if tip in ids:
            assert incoming is None and ids == expected
            incoming = pack.stem.removeprefix('pack-').encode()
    assert incoming and result.stdout == b'pack\t'+incoming+b'\n'+tip+b' HEAD\n'+tip+branch, result
    assert not list(packs.glob('*.keep')) and not list(packs.glob('*.lock'))
    assert not (base/'loose/.git/FETCH_HEAD').exists() and not r.git('-C ../loose for-each-ref')
    r.git('-C ../loose fsck --full --strict')
    # A locally compressed protection pack has its own checksum. Verify each
    # pack independently and require the exact object partition, not just a tip.
    r.git('clone -q --local . ../local')
    local = set(r.git('rev-list --objects --no-object-names HEAD').splitlines())
    r.git('commit --allow-empty -qm child')
    child = r.git('rev-parse HEAD')
    result = r.run('-C ../local fetch-pack --no-progress --from-promisor --filter=blob:none ../repo HEAD', exe=cli)
    assert result.returncode == 0, result
    packs = base/'local/.git/objects/pack'
    markers = list(packs.glob('*.promisor'))
    assert len(markers) == 2 and len(list(packs.glob('*.pack'))) == 2
    assert not list(packs.glob('*.keep')) and not list(packs.glob('*.lock'))
    contents = []
    for marker in markers:
        assert marker.read_bytes() == b''
        data = r.git(['-C', '../local', 'verify-pack', '-v', str(marker.with_suffix('.idx'))])
        ids = {line.split()[0] for line in data.splitlines() if len(line.split()[0]) == len(tip)}
        if child in ids:
            assert result.stdout == b'pack\t'+marker.stem.removeprefix('pack-').encode()+b'\n'+child+b' HEAD\n'
        contents.append(ids)
    assert {child} in contents and local in contents, contents
    assert r.git('-C ../local rev-parse HEAD') == tip
    r.git('-C ../local fsck --full --strict')
    print('reftable' if table else 'files', 'six promisor receipts, adopted pins and local closure PASS', flush=True)
    r.git('commit --allow-empty -qm fourth')
    protected_parents(r, cli)
    return r


def protected_parents(r, cli):
    # Protection packs are compressed locally. Compare their exact membership,
    # not a checksum that depends on the local compressor or a keep's writer PID.
    tip, *parents = r.git('rev-list HEAD').splitlines()
    assert len(parents) == 3
    objects = set(r.git('rev-list --objects --no-object-names HEAD').splitlines())
    blobs = set(r.git('ls-tree -r --format=%(objectname) HEAD').splitlines())
    for mode in ('loose', 'new-tip', 'new-blob', 'filtered', 'tree', 'strict', 'pin', 'plain', 'fresh'):
        client = ['-C', '../parents-'+mode]
        r.git(['init', '-qb', 'main', client[1]])
        dot = r.base/('parents-'+mode)/'.git'
        packs = dot/'objects/pack'
        if mode != 'fresh':
            r.git([*client, 'fetch-pack', '--no-progress', '../repo', 'HEAD'])
        assert not list(packs.iterdir()) and not r.git([*client, 'for-each-ref'])
        if mode in ('new-tip', 'new-blob'):
            remove = [tip] if mode == 'new-tip' else blobs
            for oid in remove:
                (dot/'objects'/oid[:2].decode()/oid[2:].decode()).unlink()
        flags = ['--from-promisor']
        incoming = objects
        protected = set(parents)
        if mode == 'filtered':
            flags.append('--filter=blob:none')
            incoming = objects - blobs
        elif mode == 'tree':
            flags.append('--filter=tree:0')
            incoming = {tip, *parents}
            protected = objects - {tip}
        elif mode == 'strict':
            flags.append('--check-self-contained-and-connected')
        elif mode == 'pin':
            flags.extend(['-k', '--lock-pack'])
        elif mode == 'plain':
            flags = ['-k']
        config = (dot/'config').read_bytes()
        pins = []
        for repeat in range(2):
            result = r.run([*client, 'fetch-pack', '--no-progress', *flags, '../repo', 'HEAD'], exe=cli)
            assert result.returncode == 0, result
            groups = {}
            for idx in packs.glob('*.idx'):
                r.git([*client, 'verify-pack', str(idx)])
                rows = r.git([*client, 'show-index'], data=idx.read_bytes()).splitlines()
                ids = {row.split()[1] for row in rows}
                assert len(ids) == len(rows)
                key = 'incoming' if tip in ids else 'protected'
                assert key not in groups and ids == (incoming if tip in ids else protected), (mode, key, ids)
                groups[key] = idx
            assert len(groups) == (1 if mode in ('plain', 'fresh') else 2), (mode, groups)
            main = groups['incoming']
            assert set(packs.glob('*.pack')) == {idx.with_suffix('.pack') for idx in groups.values()}
            markers = set() if mode == 'plain' else {idx.with_suffix('.promisor') for idx in groups.values()}
            assert set(packs.glob('*.promisor')) == markers
            keep = main.with_suffix('.keep')
            assert set(packs.glob('*.keep')) == ({keep} if mode in ('pin', 'plain') else set())
            receipt = tip+b' HEAD\n'
            if mode == 'strict':
                receipt = b'connectivity-ok\n'+receipt
            if mode == 'pin':
                if not repeat:
                    receipt = b'lock '+str(keep.relative_to(dot.parent)).encode()+b'\n'+receipt
            else:
                label = b'keep' if mode == 'plain' and not repeat else b'pack'
                receipt = label+b'\t'+main.stem.removeprefix('pack-').encode()+b'\n'+receipt
            if not repeat:
                for marker in markers:
                    expected = b'0'*len(tip)+b' HEAD\n' if mode == 'pin' and marker.stem == main.stem else b''
                    assert marker.read_bytes() == expected
                if mode == 'pin':
                    for path in (keep, *markers):
                        path.write_bytes(b'accepted by peer\n')
                        pins.append((path, path.stat().st_ino))
            assert result.stdout == receipt, (mode, repeat, result.stdout, receipt)
            assert all(path.stat().st_ino == ino and path.read_bytes() == b'accepted by peer\n' for path, ino in pins)
            assert (dot/'config').read_bytes() == config and not (dot/'FETCH_HEAD').exists()
            assert not r.git([*client, 'for-each-ref']) and not list(dot.rglob('*.lock'))
            r.git([*client, 'fsck', '--full', '--strict'])
    print('three protected parents, filtered closure, peer pins and retries PASS', flush=True)


def blocked_parent_marker(r, cli):
    # Reuse the locally generated protection name, independent of compression.
    parents = set(r.git('rev-list HEAD^').splitlines())
    source = r.base/'parents-loose/.git/objects/pack'
    protection, = [idx for idx in source.glob('*.idx')
                   if {row.split()[1] for row in r.git('show-index', idx.read_bytes()).splitlines()} == parents]
    blocked = [protection.with_suffix('.promisor').name]
    for name in ('alternate', 'blocked'):
        client = ['-C', '../'+name]
        r.git(['init', '-qb', 'main', client[1]])
        r.git([*client, 'fetch-pack', '--no-progress', '../repo', 'HEAD'])
        dot = r.base/name/'.git'
        packs = dot/'objects/pack'
        receipt = dot/'FETCH_HEAD'
        receipt.write_bytes(b'previous\n')
        pins = {}
        for leaf in blocked:
            path = packs/leaf
            path.symlink_to(receipt)
            pins[path] = path.lstat().st_ino
        args = [*client, 'fetch-pack', '--no-progress', '--from-promisor', '-k', '--lock-pack', '../repo', 'HEAD']
        result = r.run(args, exe=cli)
        # The first conflict permits re-encoding. With both names taken the
        # receiver must stop before publishing either pack or reporting a keep.
        if name == 'blocked':
            assert result.returncode == 128 and not result.stdout and b'destination already exists' in result.stderr, result
            assert set(packs.iterdir()) == set(pins) and not list(dot.rglob('*.lock'))
            assert all(p.is_symlink() and p.lstat().st_ino == ino for p, ino in pins.items())
            assert receipt.read_bytes() == b'previous\n' and not r.git([*client, 'for-each-ref'])
            alternate = packs/blocked[-1]
            alternate.unlink()
            del pins[alternate]
            result = r.run(args, exe=cli)
        keep, = packs.glob('*.keep')
        assert result.returncode == 0 and result.stdout == (
            b'lock '+str(keep.relative_to(dot.parent)).encode()+b'\n'+r.git('rev-parse HEAD')+b' HEAD\n'), result
        idx, = [p for p in packs.glob('*.idx') if p.stem != keep.stem]
        marker = idx.with_suffix('.promisor')
        assert marker.read_bytes() == b'' and not marker.is_symlink()
        assert {row.split()[1] for row in r.git('show-index', idx.read_bytes()).splitlines()} == parents
        assert all(p.is_symlink() and p.lstat().st_ino == ino for p, ino in pins.items())
        assert receipt.read_bytes() == b'previous\n' and not list(dot.rglob('*.lock'))
        if name == 'alternate':
            blocked.append(marker.name)
        else:
            assert marker.name == blocked[-1]
        r.git([*client, 'fsck', '--full', '--strict'])
    print('blocked parent marker refused before keep handoff; retry PASS', flush=True)


def pack_receipts(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table)
    r.git('clone -q . ../source')
    r.git('-C ../source commit --allow-empty -qm next')
    tip = r.git('-C ../source rev-parse HEAD')
    r.git('config fetch.unpackLimit 0')
    (r.root/'nested').mkdir()
    command = '-C nested fetch-pack --no-progress --refetch --check-self-contained-and-connected '
    names = ' ../source HEAD'
    receipt = b'connectivity-ok\n'+tip+b' HEAD\n'
    first = r.run(command+'-k --lock-pack'+names, exe=cli)
    assert first.returncode == 0, first
    keep, = r.packs.glob('*.keep')
    lock = b'lock '+str(keep.relative_to(r.root)).encode()+b'\n'
    assert first.stdout == lock+receipt, first
    assert keep.read_bytes().startswith(b'fetch-pack ')
    # A peer adopts the pin. A second receiver cannot hand it to its caller.
    keep.write_bytes(b'accepted by peer\n')
    adopted = keep.stat()
    second = r.run(command+'-k --lock-pack'+names, exe=cli)
    assert second.returncode == 0 and second.stdout == receipt, second
    assert keep.stat().st_ino == adopted.st_ino and keep.read_bytes() == b'accepted by peer\n'
    keep.unlink()
    repeated = r.run(command+'-k --keep'+names, exe=cli)
    checksum = keep.stem.removeprefix('pack-').encode()
    assert repeated.returncode == 0 and repeated.stdout == b'keep\t'+checksum+b'\n'+receipt, repeated
    assert keep.read_bytes().startswith(b'fetch-pack ')
    assert not (r.dot/'FETCH_HEAD').exists() and not list(r.dot.rglob('*.lock'))
    assert r.oid() == r.b
    r.git('fsck --full --strict')
    print('reftable' if table else 'files', 'fetch-pack lock and adopted keep receipts PASS', flush=True)


def protected_shallow_parents(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    for n in range(3):
        r.git('commit --allow-empty -qm old'+str(n))
    r.git('branch old')
    protected = set(r.git('rev-list --objects --no-object-names --max-count=3 old').splitlines())
    hidden = r.git('rev-parse old~3')
    assert hidden not in protected
    tip = r.commit('tip').encode()
    incoming = set(r.git('rev-list --objects --no-object-names old..HEAD').splitlines())
    for stored in (False, True):
        name = 'stored' if stored else 'missing'
        client = ['-C', '../'+name]
        r.git(['init', '-qb', 'local', client[1]])
        r.git([*client, 'fetch', '-q', '--depth=3', '--no-write-fetch-head', '../repo', 'old:refs/heads/base'])
        dot = base/name/'.git'
        cut = dot/'shallow'
        before = cut.read_bytes(), cut.stat().st_ino
        assert cut.read_bytes() == r.git('rev-parse old~2')+b'\n'
        if stored:
            # Populate hidden history without authorizing the receiver to copy it.
            data = r.git('rev-list --objects --no-object-names old~3')+b'\n'
            pack = r.run('pack-objects --stdout', data=data)
            assert pack.returncode == 0
            r.git([*client, 'unpack-objects', '-q'], data=pack.stdout)
        assert (r.run([*client, 'cat-file', '-e', hidden.decode()]).returncode == 0) == stored
        packs = dot/'objects/pack'
        assert not list(packs.iterdir())
        args = [*client, 'fetch-pack', '--no-progress', '--from-promisor', '../repo', 'refs/heads/main']
        result = r.run(args, exe=cli)
        assert result.returncode == 0 and result.stdout.endswith(tip+b' refs/heads/main\n'), result
        groups = {}
        for idx in packs.glob('*.idx'):
            assert idx.with_suffix('.promisor').is_file()
            r.git([*client, 'verify-pack', str(idx)])
            members = r.git([*client, 'show-index'], data=idx.read_bytes()).splitlines()
            primary = idx.stem[5:].encode() in result.stdout
            assert primary not in groups
            groups[primary] = {row.split()[1] for row in members}
        assert groups == {True: incoming, False: protected}, (stored, groups, incoming, protected)
        assert (cut.read_bytes(), cut.stat().st_ino) == before and not (dot/'FETCH_HEAD').exists()
        assert not list(dot.rglob('*.lock')) and not list(packs.glob('*.keep'))
        r.git([*client, 'fsck', '--full', '--strict'])
    print(algo, 'protected local history stops at missing and stored parents PASS', flush=True)


def interrupted_legacy_depth(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    c = ['-C', '../client']
    r.git('init -qb local ../client')
    r.git([*c, 'fetch', '-q', '--depth=1', '--no-write-fetch-head', '../repo', 'main:refs/heads/base'])
    stream = b''.join((f'commit refs/heads/local\ncommitter A <a@example.org> {1750000001+i} +0000\n'
                       'data 1\nx\n'+('from refs/heads/base\n' if not i else '')+'\n').encode() for i in range(17))
    r.git([*c, 'fast-import', '--quiet'], data=stream)
    r.git([*c, 'branch', '-D', 'base'])
    tip = r.commit('three').encode()
    dot = base/'client/.git'
    cut = dot/'shallow'
    before = cut.read_bytes(), cut.stat().st_ino
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    refs = r.git([*c, 'for-each-ref'])
    config = (dot/'config').read_bytes()
    inventory = [*c, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)']
    objects = r.git(inventory)
    packs = set((dot/'objects/pack').iterdir())
    # Offer to remove the original cut, acknowledge the first flush with a
    # NAK, then disconnect immediately after the short tail and done.
    gate = base/'gate'
    gate.write_text(r'''#!/usr/bin/env python3
import subprocess, sys
from pathlib import Path
subprocess.run(['git', 'upload-pack', '--stateless-rpc', '--advertise-refs', *sys.argv[1:]], check=True)
reader, writer = sys.stdin.buffer, sys.stdout.buffer

def batch():
    lines = []
    while True:
        size = int(reader.read(4), 16)
        if not size:
            return lines, 'flush'
        line = reader.read(size-4).rstrip(b'\n')
        if line == b'done':
            return lines, 'done'
        lines.append(line)

request, end = batch()
assert end == 'flush' and b'deepen 3' in request
root, = [line.split()[1] for line in request if line.startswith(b'shallow ')]
reply = b'unshallow '+root+b'\n'
writer.write(b'%04x' % (len(reply)+4)+reply+b'0000')
writer.flush()
first, end = batch()
assert end == 'flush' and len(first) == 16
writer.write(b'0008NAK\n')
writer.flush()
tail, end = batch()
assert end == 'done' and len(tail) == 2 and tail[-1] == b'have '+root
Path('../tail').write_bytes(b'\n'.join(first+tail))
''')
    gate.chmod(0o755)
    args = [*c, '-c', 'protocol.version=0', 'fetch-pack', '--no-progress', '--depth=3']
    target = ['../repo', 'refs/heads/main']
    result = r.run([*args, '--upload-pack=../gate', *target], exe=cli)
    assert result.returncode == 128 and not result.stdout and (base/'tail').exists(), result
    assert (base/'tail').read_bytes().splitlines() == [b'have '+oid for oid in r.git([*c, 'rev-list', 'local']).splitlines()]
    assert (cut.read_bytes(), cut.stat().st_ino) == before and r.git(inventory) == objects
    assert set((dot/'objects/pack').iterdir()) == packs and not list(dot.rglob('*.lock'))
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert r.git([*c, 'for-each-ref']) == refs
    retry = r.run([*args, *target], exe=cli)
    assert retry.returncode == 0 and retry.stdout == tip+b' refs/heads/main\n', retry
    assert cut.read_bytes() == r.a.encode()+b'\n' and not list(dot.rglob('*.lock'))
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert r.git([*c, 'for-each-ref']) == refs
    r.git([*c, 'fsck', '--full', '--strict'])
    print(algo, 'legacy depth proposal, disconnected tail and verified retry PASS', flush=True)


def interrupted_shallow_round(base, cli, trace, table, deepen=False):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    client = ['-C', '../client']
    r.git('init -qb local ../client')
    r.git([*client, 'fetch', '-q', '--depth=1', '--no-write-fetch-head', '../repo', 'HEAD:refs/heads/base'])
    tip = r.commit('three').encode()
    r.git('clone -q --depth=1 --no-local . ../source')
    r.git('-C ../source config uploadpack.allowFilter true')
    if deepen:
        r.git([*client, 'config', 'remote.origin.promisor', 'true'])
    dot = base/'client/.git'
    cut = dot/'shallow'
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (dot/'config').read_bytes()
    before = cut.read_bytes(), cut.stat().st_ino
    refs = r.git([*client, 'for-each-ref'])
    inventory = [*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)']
    objects = r.git(inventory)
    # The shallow source lacks the offered commit. Deliver its NAK, then
    # consume the final request but withhold the entire pack response.
    gate = base/'gate'
    gate.write_bytes(b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git upload-pack --stateless-rpc "$@"
git upload-pack --stateless-rpc "$@" >/dev/null
touch ../final-request
exit 1
''')
    gate.chmod(0o755)
    args = [*client, '-c', 'protocol.version=2', 'fetch-pack', '--no-progress', '--filter=blob:none',
            '--from-promisor', '--depth=2' if deepen else '--update-shallow', '-k', '--lock-pack']
    target = ['../source', tip.decode()+' refs/heads/main']
    result = r.run([*args, '--upload-pack=../gate', *target], exe=cli)
    assert (base/'final-request').exists() and result.returncode == 128 and not result.stdout, result
    assert (cut.read_bytes(), cut.stat().st_ino) == before and not list((dot/'objects/pack').iterdir())
    assert r.git(inventory) == objects and not list(dot.rglob('*.lock'))
    assert r.git([*client, 'for-each-ref']) == refs and receipt.read_bytes() == b'previous\n'
    retry = r.run([*args, *target], exe=cli)
    keep, = dot.rglob('*.keep')
    assert retry.returncode == 0 and retry.stdout == (
        b'lock '+str(keep.relative_to(dot.parent)).encode()+b'\n'+tip+b' refs/heads/main\n'), retry
    assert keep.with_suffix('.promisor').read_bytes() == tip+b' refs/heads/main\n'
    roots = [before[0].strip(), tip]
    assert cut.read_bytes() == b'\n'.join(sorted(roots) if deepen else roots)+b'\n'
    assert not list(dot.rglob('*.lock'))
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert r.git([*client, 'for-each-ref']) == refs
    r.git([*client, 'fsck', '--full', '--strict'])
    print(algo, 'depth' if deepen else 'shallow', 'NAK, interrupted final response and verified retry PASS', flush=True)


def filtered_cut_retry(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    r.git('config uploadpack.allowFilter true')
    r.git('branch old')
    tip = r.commit('three').encode()
    client = ['-C', '../client']
    r.git('init -qb local ../client')
    r.git([*client, 'fetch', '-q', '--depth=1', '--no-write-fetch-head', '../repo', 'old:refs/heads/old'])
    dot = base/'client/.git'
    shallow = dot/'shallow'
    lock = dot/'shallow.lock'
    packs = dot/'objects/pack'
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (dot/'config').read_bytes()
    refs = r.git([*client, 'for-each-ref'])
    args = [*client, 'fetch-pack', '--no-progress', '--from-promisor', '--filter=blob:none', '-k', '--lock-pack']
    target = ['../repo', 'HEAD']
    lock.write_bytes(b'peer\n')
    blocked = r.run([*args, *target], exe=cli)
    assert blocked.returncode == 128 and not blocked.stdout and lock.read_bytes() == b'peer\n', blocked
    assert shallow.read_bytes() == r.b.encode()+b'\n' and not list(packs.iterdir())
    lock.unlink()
    # Remove the offered boundary between advertisement and receipt. Do not
    # install using the obsolete cut, re-create it, or claim the peer's work.
    gate = base/'gate'
    gate.write_bytes(b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git fetch -q --unshallow --no-write-fetch-head ../repo old
exec git upload-pack --stateless-rpc "$@"
''')
    gate.chmod(0o755)
    result = r.run([*args, '--upload-pack=../gate', *target], exe=cli)
    assert result.returncode == 128 and not result.stdout and b'shallow file changed' in result.stderr, result
    assert not shallow.exists() and not lock.exists() and not list(packs.iterdir())
    assert r.git([*client, 'rev-list', '--count', 'old']) == b'2'
    assert r.run([*client, 'cat-file', '-e', tip.decode()]).returncode != 0
    assert r.git([*client, 'for-each-ref']) == refs and receipt.read_bytes() == b'previous\n'
    r.git([*client, 'fsck', '--full', '--strict'])
    retry = r.run([*args, *target], exe=cli)
    keep, = packs.glob('*.keep')
    assert retry.returncode == 0 and retry.stdout == (
        b'lock '+str(keep.relative_to(dot.parent)).encode()+b'\n'+tip+b' HEAD\n'), retry
    assert keep.with_suffix('.promisor').read_bytes() == b'0'*len(tip)+b' HEAD\n'
    assert not shallow.exists() and not list(dot.rglob('*.lock'))
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert r.git([*client, 'for-each-ref']) == refs
    r.git([*client, 'fsck', '--full', '--strict'])
    print(algo, 'filtered fetch-pack preserved competing unshallow and retried PASS', flush=True)


def partial_depth_retry(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.env.update(GIT_DEFAULT_HASH=algo, GIT_DEFAULT_REF_FORMAT='reftable' if table else 'files')
    r.git('config uploadpack.allowFilter true')
    r.git('init -qb local ../client')
    client = ['-C', '../client']
    dot = base/'client/.git'
    packs = dot/'objects/pack'
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (dot/'config').read_bytes()
    shallow = dot/'shallow'
    lock = dot/'shallow.lock'
    args = [*client, 'fetch-pack', '--no-progress', '--depth=1', '--filter=blob:none',
            '--from-promisor', '-k', '--lock-pack']
    target = ['../repo', 'HEAD']
    lock.write_bytes(b'peer\n')
    result = r.run([*args, *target], exe=cli)
    assert result.returncode == 128 and not result.stdout and lock.read_bytes() == b'peer\n', result
    assert not shallow.exists() and not list(packs.iterdir())
    lock.unlink()
    # A cut only exempts parents. Even a cloning request needs the root tree.
    hook = r.dot/'send'
    hook.write_text('#!/bin/sh\ncat >/dev/null\ncat response.pack\n')
    hook.chmod(0o755)
    upload = '--upload-pack=git -c uploadpack.packObjectsHook=./send upload-pack'
    raw = r.run('pack-objects --stdout', r.b.encode()+b'\n')
    assert raw.returncode == 0, raw
    (r.dot/'response.pack').write_bytes(raw.stdout)
    for extra in ([], ['--cloning']):
        result = r.run([*args, upload, *extra, *target], exe=cli)
        assert result.returncode == 128 and not result.stdout and b'expected object' in result.stderr, result
        assert not list(packs.iterdir()) and not shallow.exists() and not lock.exists()
    result = r.run([*args, '--cloning', '--filter=object:type=tree', *target], exe=cli)
    assert result.returncode == 128 and b'promised shallow commits' in result.stderr, result
    assert not list(packs.iterdir()) and not shallow.exists() and not lock.exists()
    # A complete filtered pack can still fail the independent connectivity check.
    result = r.run([*args, *target], exe=cli)
    keep, = packs.glob('*.keep')
    marker = keep.with_suffix('.promisor')
    assert result.returncode == 1 and b'remote did not send all necessary objects' in result.stderr, result
    assert result.stdout == b'lock '+str(keep.relative_to(dot.parent)).encode()+b'\n', result
    assert marker.read_bytes() == b'0'*len(r.b)+b' HEAD\n'
    assert not shallow.exists() and not lock.exists() and not r.git([*client, 'for-each-ref'])
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    for path in (keep, marker):
        path.write_bytes(b'accepted by peer\n')
    stamps = {p: p.stat().st_ino for p in (keep, marker)}
    # Repeat with a legitimate promise. The previous keep belongs to the caller.
    retry = r.run([*client, '-c', 'remote.origin.promisor=true', *args[2:], *target], exe=cli)
    assert retry.returncode == 0 and retry.stdout == r.b.encode()+b' HEAD\n', retry
    assert shallow.read_bytes() == r.b.encode()+b'\n' and not lock.exists()
    assert all(p.stat().st_ino == ino and p.read_bytes() == b'accepted by peer\n' for p, ino in stamps.items())
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert not r.git([*client, 'for-each-ref']) and not list(dot.rglob('*.lock'))
    r.git([*client, 'fsck', '--full', '--strict'])
    print(algo, 'partial depth: private refusal, retained lock receipt, peer-safe retry PASS', flush=True)


def staged_alias_retry(base, cli, trace, table, *, peer_cut=False, tagged=False, interior=False):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm next')
    middle = r.git('-C ../source rev-parse HEAD')
    if interior:
        r.git('-C ../source branch middle')
        r.git('-C ../source commit --allow-empty -qm tip')
        r.env['EXPECTED_MIDDLE'] = middle.decode()
    tip = r.git('-C ../source rev-parse HEAD')
    if tagged:
        r.git('-C ../source tag -a -m release release')
        tag = r.git('-C ../source rev-parse refs/tags/release')
        r.env['EXPECTED_TAG'] = tag.decode()
    (r.dot/'modules').mkdir()
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    for name in ('one', 'two', 'last'):
        r.git('remote add '+name+' '+name+':src')
        if interior:
            source = 'main' if name == 'one' else 'middle'
            r.git('config remote.'+name+'.fetch +refs/heads/'+source+':refs/remotes/'+name+'/main')
    ssh = base/'ssh'
    ssh.write_text('''#!/bin/sh
set -eu
echo "$1" >>../calls
if git --no-lazy-fetch cat-file -e "$EXPECTED" 2>/dev/null ||
   (test -n "${EXPECTED_TAG:-}" && git --no-lazy-fetch cat-file -e "$EXPECTED_TAG" 2>/dev/null) ||
   (test -n "${EXPECTED_MIDDLE:-}" && git --no-lazy-fetch cat-file -e "$EXPECTED_MIDDLE" 2>/dev/null) ||
   test "$(cat .git/FETCH_HEAD)" != previous ||
   test -n "$(git for-each-ref refs/remotes refs/tags)"; then
    echo premature >>../calls
    exit 1
fi
if test "$1" = last; then
    if test -f ../stop; then exit 1; fi
    if test -f ../cut; then
        if test -n "${EXPECTED_MIDDLE:-}"; then cp ../packets ../before-cut; fi
        mv ../cut .git/shallow
    fi
fi
exec git-upload-pack ../source
''')
    ssh.chmod(0o755)
    packets = base/'packets'
    r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple', EXPECTED=tip.decode(),
                 GIT_TRACE_PACKET=str(packets.resolve()))
    before = r.git('for-each-ref')
    stop = base/'stop'
    if peer_cut:
        # The last peer changes the boundary after the first two plans. The
        # second receipt must not rely on the now-retired first scratch pack.
        cut = base/'cut'
        cut.write_bytes(r.b.encode()+b'\n')
        inode = cut.stat().st_ino
        result = r.run('fetch -q --jobs=1 --multiple one two last', exe=cli)
        assert result.returncode == 128 and b'shallow boundary changed during grouped fetch' in result.stderr, result
        assert (base/'calls').read_text().splitlines() == ['one', 'two', 'last']
        assert (r.dot/'shallow').stat().st_ino == inode and (r.dot/'shallow').read_bytes() == r.b.encode()+b'\n'
        assert r.git('rev-parse one/main') == tip and not r.git('for-each-ref refs/remotes/two refs/remotes/last')
        assert receipt.read_bytes().count(tip+b'\t') == 1 and b'one:src' in receipt.read_bytes()
        assert not list(r.dot.rglob('*.lock')) and not list(r.dot.rglob('*.keep'))
        r.git('--no-lazy-fetch fsck --full --strict')
        if interior:
            # Only the last peer, contacted after the first two plans, sees
            # the new cut during verification and needs an independent pack.
            assert middle not in receipt.read_bytes()
            # The client trace can still be buffered during the last contact.
            early = (base/'before-cut').read_bytes()
            assert early.count(b'upload-pack< want '+tip) == 1 and b'upload-pack< want '+middle not in early
            assert b'fetch> want '+middle not in early
            assert packets.read_bytes().count(b'fetch> want '+middle) == 1
            print(algo, 'staged interior retained peer cut and only the first receipt PASS', flush=True)
        else:
            print(algo, 'staged alias retained peer cut and only the first receipt PASS', flush=True)
        return
    stop.touch()
    for fail in (True, False):
        packets.write_bytes(b'')
        (base/'calls').write_bytes(b'')
        result = r.run('fetch -q --jobs=1 --multiple one two last', exe=cli)
        assert (base/'calls').read_text().splitlines() == ['one', 'two', 'last'], result
        assert packets.read_bytes().count(b'fetch> want '+tip) == 1, result
        if interior:
            assert b'fetch> want '+middle not in packets.read_bytes(), result
        if tagged:
            assert packets.read_bytes().count(b'fetch> want '+tag) == 1, result
        assert not list(r.dot.rglob('*.lock')) and not list(r.dot.rglob('*.keep'))
        if fail:
            assert result.returncode and r.git('for-each-ref') == before, result
            assert receipt.read_bytes() == b'previous\n'
            assert r.run('cat-file -e '+tip.decode()).returncode
            if interior:
                assert r.run('cat-file -e '+middle.decode()).returncode
            if tagged:
                assert r.run('cat-file -e '+tag.decode()).returncode
            stop.unlink()
        else:
            assert result.returncode == 0, result
            if interior:
                assert [line.split(b'\t')[0] for line in receipt.read_bytes().splitlines()] == [tip, middle, middle]
            else:
                assert receipt.read_bytes().count(tip+b'\t') == 3
            if tagged:
                assert r.git('rev-parse refs/tags/release') == tag
                assert receipt.read_bytes().count(tag+b'\t') == 1
                assert b"tag 'release' of one:src" in receipt.read_bytes()
            for name in ('one', 'two', 'last'):
                assert r.git('rev-parse '+name+'/main') == (middle if interior and name != 'one' else tip)
            r.git('--no-lazy-fetch fsck --full --strict')
    if interior:
        print(algo, 'staged interior stayed private and retried without a second download PASS', flush=True)
    elif tagged:
        print(algo, 'staged tag stayed private and retried with one tag receipt PASS', flush=True)
    else:
        print(algo, 'staged aliases stayed private through failure and retried with one transfer PASS', flush=True)


def staged_alias_boundary(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm middle')
    r.git('-C ../source branch middle')
    middle = r.git('-C ../source rev-parse HEAD')
    r.git('-C ../source commit --allow-empty -qm tip')
    tip = r.git('-C ../source rev-parse HEAD')
    (r.dot/'modules').mkdir()
    for name in ('one', 'two', 'last'):
        source = 'main' if name == 'one' else 'middle'
        r.git('remote add '+name+' '+name+':src')
        r.git('config remote.'+name+'.fetch +refs/heads/'+source+':refs/remotes/'+name+'/main')
    before = r.git('for-each-ref')
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    cut = r.dot/'shallow'
    lock = r.dot/'shallow.lock'
    roots = sorted([r.a.encode(), r.b.encode()])
    original = b'\n'.join(reversed(roots))+b'\n'
    cut.write_bytes(original)
    packets = base/'packets'
    calls = base/'calls'
    ssh = base/'ssh'
    ssh.write_text('''#!/bin/sh
set -eu
echo "$1" >>../calls
if git --no-lazy-fetch cat-file -e "$TIP" 2>/dev/null ||
   git --no-lazy-fetch cat-file -e "$MIDDLE" 2>/dev/null ||
   test "$(cat .git/FETCH_HEAD)" != previous ||
   test -n "$(git for-each-ref refs/remotes)"; then
    echo premature >>../calls
    exit 1
fi
if test "$1" = last; then
    cp ../packets ../planned
    case "$CHANGE" in
        disconnect) exit 1 ;;
        reorder|replace) mv ../peer .git/shallow ;;
        remove) mv .git/shallow ../saved ;;
        lock) mv ../peer .git/shallow.lock ;;
    esac
fi
exec git-upload-pack ../source
''')
    ssh.chmod(0o755)
    r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple', TIP=tip.decode(), MIDDLE=middle.decode(),
                 GIT_TRACE_PACKET=str(packets.resolve()))
    for change in ('disconnect', 'reorder', 'replace', 'remove', 'lock', 'retry'):
        inode = cut.stat().st_ino
        r.env['CHANGE'] = change
        packets.write_bytes(b'')
        calls.write_bytes(b'')
        peer = base/'peer'
        if change in ('reorder', 'replace', 'lock'):
            data = {'reorder': b'\n'.join(roots)+b'\n', 'replace': r.b.encode()+b'\n', 'lock': b'peer\n'}[change]
            peer.write_bytes(data)
            peer_inode = peer.stat().st_ino
        result = r.run('fetch -q --jobs=1 --multiple one two last', exe=cli)
        assert calls.read_text().splitlines() == ['one', 'two', 'last'], result
        planned = (base/'planned').read_bytes()
        assert planned.count(b'upload-pack< want '+tip) == 1 and b'upload-pack< want '+middle not in planned
        assert all(planned.count(b'upload-pack< shallow '+oid) == 1 for oid in roots)
        assert not list(r.dot.rglob('*.keep'))
        if change in ('reorder', 'replace', 'remove'):
            assert result.returncode == 128 and b'shallow file changed during fetch' in result.stderr, result
            if change == 'remove':
                saved = base/'saved'
                assert not cut.exists() and saved.stat().st_ino == inode and saved.read_bytes() == original
                saved.rename(cut)
            else:
                assert cut.stat().st_ino == peer_inode and cut.read_bytes() == data
                cut.write_bytes(original)
        else:
            assert cut.stat().st_ino == inode and cut.read_bytes() == original
        if change == 'lock':
            assert result.returncode and lock.stat().st_ino == peer_inode and lock.read_bytes() == data, result
            lock.unlink()
        assert not list(r.dot.rglob('*.lock'))
        if change == 'retry':
            assert not result.returncode and packets.read_bytes().count(b'fetch> want ') == 1, result
            assert [line.split(b'\t')[0] for line in receipt.read_bytes().splitlines()] == [tip, middle, middle]
            assert r.git('rev-parse one/main') == tip
            assert r.git('rev-parse two/main') == r.git('rev-parse last/main') == middle
        else:
            assert result.returncode and r.git('for-each-ref') == before, result
            assert receipt.read_bytes() == b'previous\n'
            assert r.run('cat-file -e '+tip.decode()).returncode and r.run('cat-file -e '+middle.decode()).returncode
        r.git('--no-lazy-fetch fsck --full --strict')
        print(algo, 'serial shallow alias', change, 'PASS', flush=True)


def family_preflight(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('remote add first fixture:src')
    r.git('remote add second testhelper::src')
    ssh = base/'ssh'
    ssh.write_text('#!/bin/sh\necho "$*" >>../calls\nexec git-upload-pack .\n')
    ssh.chmod(0o755)
    r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple')
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    refs = r.git('for-each-ref')
    for args, reason in [('first', b"variant 'simple'"), ('--multiple first second', b'remote helper')]:
        result = r.run('fetch -4 '+args, exe=cli)
        assert result.returncode == 128 and reason in result.stderr, result
        assert not (base/'calls').exists() and receipt.read_bytes() == b'previous\n'
        assert r.git('for-each-ref') == refs and not list(r.dot.rglob('*.lock'))
        r.env['GIT_SSH_VARIANT'] = 'ssh'
    # An alias-selected helper cannot bypass the same group preflight by
    # advertising an ordinary SSH address as its URL.
    r.git('remote set-url second fixture:src')
    for command in ('-c remote.second.vcs=testhelper fetch --all',
                    '-c remote.second.vcs=testhelper fetch -4 --multiple first second'):
        result = r.run(command, exe=cli)
        assert result.returncode == 128 and b'remote helper' in result.stderr, result
        assert not (base/'calls').exists() and receipt.read_bytes() == b'previous\n'
        assert r.git('for-each-ref') == refs and not list(r.dot.rglob('*.lock'))
    r.git('remote set-url second http://127.0.0.1:1/source')
    for command in ('fetch --all', 'fetch -4 --multiple first second'):
        result = r.run('-c remote.second.uploadpack=custom '+command, exe=cli)
        assert result.returncode == 128 and b'custom HTTP upload service' in result.stderr, result
        assert not (base/'calls').exists() and receipt.read_bytes() == b'previous\n'
        assert r.git('for-each-ref') == refs and not list(r.dot.rglob('*.lock'))
    retry = r.run('fetch -4 first', exe=cli)
    assert retry.returncode == 0 and r.git('rev-parse first/main') == r.b.encode(), retry
    assert b' -4 fixture ' in (base/'calls').read_bytes() and receipt.read_bytes().startswith(r.b.encode())
    print(algo, 'family preflight preserved receipt and avoided earlier contact; retry PASS', flush=True)


def staged_mixed_tags(base, cli, trace, table, *, successor=False):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source commit --allow-empty -qm middle')
    r.git('-C ../source branch middle')
    r.git('-C ../source tag -a -m release release')
    middle = r.git('-C ../source rev-parse HEAD')
    tag = r.git('-C ../source rev-parse release')
    r.git('-C ../source commit --allow-empty -qm tip')
    tip = r.git('-C ../source rev-parse HEAD')
    (r.dot/'modules').mkdir()
    r.git('remote add -t main one ../source')
    r.git('config remote.one.tagOpt --no-tags')
    r.git('remote add -t middle two ../source')
    r.git('remote add -t middle other ../source/.')
    r.git('remote add -t main last last:src')
    first = [tip]
    extra = []
    if successor:
        # The second listing includes main via HEAD but not the sibling.
        # Do not leak that independent private tip with the shared one.
        r.git('-C ../source checkout -qb sibling main~2')
        r.git('-C ../source commit --allow-empty -qm sibling')
        sibling = r.git('-C ../source rev-parse HEAD')
        first.append(sibling)
        r.git('remote set-branches --add one sibling')
        r.git('-C ../source checkout -qb next main')
        (base/'source'/'fresh').write_bytes(b'new content\n')
        r.git('-C ../source add fresh')
        r.git('-C ../source commit -qm successor')
        extra.append(r.git('-C ../source rev-parse HEAD'))
        fresh = r.git('-C ../source rev-parse HEAD:fresh')
        r.git('-C ../source checkout -q main')
        for name in ('two', 'other'):
            r.git('remote set-branches --add '+name+' next')
    private = first+[middle, tag]+extra+([fresh] if successor else [])
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    before = r.git('for-each-ref')
    config = (r.dot/'config').read_bytes()
    ssh = base/'ssh'
    ssh.write_text('''#!/bin/sh
set -eu
test "$1" = last
cp ../packets ../planned
for oid in $PRIVATE_IDS; do
    if git --no-lazy-fetch cat-file -e "$oid" 2>/dev/null; then exit 2; fi
done
test "$(cat .git/FETCH_HEAD)" = previous
test -z "$(git for-each-ref refs/remotes refs/tags)"
touch ../private
if test -f ../stop; then exit 1; fi
exec git-upload-pack ../source
''')
    ssh.chmod(0o755)
    packets = base/'packets'
    r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple', PRIVATE_IDS=b' '.join(private).decode(),
                 GIT_TRACE_PACKET=str(packets.resolve()))
    stop = base/'stop'
    stop.touch()
    for mode, setting in [('other', None), ('service', 'remote.two.uploadpack=git-upload-pack'),
                          ('producer', 'remote.one.uploadpack=git-upload-pack'), ('include', 'remote.two.negotiationInclude=HEAD'),
                          ('hidden', 'fetch.hideRefs=refs/remotes/one'), ('restrict', 'remote.two.negotiationRestrict=main'),
                          ('unadvertised', None), ('disconnect', None), ('retry', None)]:
        if mode == 'unadvertised':
            r.git('-C ../source config uploadpack.hideRefs HEAD')
        if mode == 'retry':
            stop.unlink()
        packets.write_bytes(b'')
        args = ['-c', setting] if setting else []
        peer = 'other' if mode == 'other' else 'two'
        result = r.run([*args, '-c', 'protocol.version=2', 'fetch', '-q', '--jobs=1', '--multiple', 'one', peer, 'last'], exe=cli)
        if mode == 'unadvertised':
            r.git('-C ../source config --unset uploadpack.hideRefs')
        assert (base/'private').exists(), (mode, result)
        (base/'private').unlink()
        planned = (base/'planned').read_bytes()
        wants = [line.split(b'upload-pack< want ')[1].split()[0] for line in planned.splitlines() if b'upload-pack< want ' in line]
        if mode in ('disconnect', 'retry'):
            assert wants == first+extra+[tag] and b'upload-pack< have '+tip in planned, (mode, wants)
        else:
            assert wants == first+[middle]+extra+[tag] and b'upload-pack< have '+tip not in planned, (mode, wants)
        if successor:
            assert b'upload-pack< have '+sibling not in planned, mode
        assert (r.dot/'config').read_bytes() == config
        assert not list(r.dot.rglob('*.lock')) and not list(r.dot.rglob('*.keep'))
        if mode == 'retry':
            assert not result.returncode, result
            assert r.git('rev-parse one/main') == r.git('rev-parse last/main') == tip
            assert r.git('rev-parse two/middle') == middle and r.git('rev-parse release') == tag
            if successor:
                assert r.git('rev-parse one/sibling') == sibling and r.git('rev-parse two/next') == extra[0]
                assert r.git('--no-lazy-fetch cat-file blob two/next:fresh') == b'new content'
            expected = first+[middle]+extra+[tag, tip]
            assert [line.split(b'\t')[0] for line in receipt.read_bytes().splitlines()] == expected
        else:
            assert result.returncode and r.git('for-each-ref') == before, result
            assert receipt.read_bytes() == b'previous\n' and not list(r.packs.iterdir())
            for oid in private:
                assert r.run('--no-lazy-fetch cat-file -e '+oid.decode()).returncode
        r.git('--no-lazy-fetch fsck --full --strict')
        print(algo, 'staged successor' if successor else 'staged mixed tags', mode, 'PASS', flush=True)


def staged_ref_prune(base, cli, trace, table, *, tracking=False):
    algo = 'sha256' if table else 'sha1'
    ref = 'refs/remotes/shared/release' if tracking else 'refs/tags/release'
    label = 'staged tracking prune' if tracking else 'staged tag prune'
    modes = ['disconnect', 'identical', 'different', 'replace', 'symbolic', 'locked']
    if tracking:
        modes.extend(['overwrite', 'redirect', 'dangling'])
    for mode in modes:
        root = base/mode
        r = overlap.Repo(root, cli, trace, table, algorithm=algo)
        r.git('clone -q --no-local . ../source')
        r.git('clone -q --no-local . ../empty')
        tip = r.git('rev-parse HEAD')
        other = r.git('rev-parse HEAD^')
        r.git('remote add -t main one ../source')
        r.git('remote add -t main two two:src')
        if tracking:
            r.git('-C ../source branch feature/release')
            if mode in ('overwrite', 'redirect'):
                r.git('-C ../empty checkout -qb feature/release')
                r.git('-C ../empty commit --allow-empty -qm next')
            for peer in ('one', 'two'):
                r.git('config --add remote.'+peer+'.fetch +refs/heads/feature/*:refs/remotes/shared/*')
        else:
            r.git('-C ../source tag release')
        (r.dot/'modules').mkdir()
        receipt = r.dot/'FETCH_HEAD'
        receipt.write_bytes(b'previous\n')
        config = (r.dot/'config').read_bytes()
        before = r.git('for-each-ref')
        ssh = root/'ssh'
        ssh.write_text('''#!/bin/sh
set -eu
test "$1" = two
test "$(cat .git/FETCH_HEAD)" = previous
test -z "$(git for-each-ref refs/tags refs/remotes)"
touch ../private
case "$CHANGE" in
    disconnect) exit 1 ;;
    identical) git update-ref "$DESTINATION" HEAD ;;
    different) git update-ref "$DESTINATION" HEAD^ ;;
    dangling) git symbolic-ref "$DESTINATION" refs/heads/unborn ;;
esac
exec git-upload-pack ../empty
''')
        ssh.chmod(0o755)
        r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple', CHANGE=mode, DESTINATION=ref)
        if mode in ('replace', 'symbolic', 'overwrite', 'redirect'):
            # Change the ref after creation, before the next child's prune or update.
            hook = r.dot/'hooks/reference-transaction'
            hook.parent.mkdir(exist_ok=True)
            hook.write_text('''#!/bin/sh
set -eu
if test "$1" = committed && grep -q 'refs/remotes/one/main$'; then
    if test "$CHANGE" = replace || test "$CHANGE" = overwrite; then
        git -c core.hooksPath=/dev/null update-ref "$DESTINATION" HEAD^ HEAD
    else
        git -c core.hooksPath=/dev/null symbolic-ref "$DESTINATION" refs/heads/main
    fi
    touch ../changed
fi
''')
            hook.chmod(0o755)
        flags = '' if tracking else ' --prune-tags'
        cmd = 'fetch -q --jobs=1 --prune'+flags+' --multiple one two'
        if mode == 'locked':
            # No incoming branch edit: the stale deletion alone needs the lock.
            stale = ref.removesuffix('release')+'stale'
            r.git('update-ref '+stale+' HEAD')
            r.git('update-ref refs/remotes/one/main HEAD')
            r.git('remote set-url one ../empty')
            lock = r.dot/('reftable/tables.list.lock' if table else stale+'.lock')
            lock.write_bytes(b'peer\n')
            inode = lock.stat().st_ino
            result = r.run(cmd.removesuffix(' two'), exe=cli)
            assert result.returncode and b'locked submodule fetch reference' in result.stderr, result
            assert receipt.read_bytes() == b'previous\n' and r.git('rev-parse '+stale) == tip
            assert lock.stat().st_ino == inode and lock.read_bytes() == b'peer\n'
            lock.unlink()
            assert not r.run(cmd.removesuffix(' two'), exe=cli).returncode and not r.git('for-each-ref '+stale)
            assert not r.git('tag -l')
            r.git('--no-lazy-fetch fsck --full --strict')
            print(algo, label, 'locked retry PASS', flush=True)
            continue
        result = r.run(cmd, exe=cli)
        assert (root/'private').exists(), result
        assert (r.dot/'config').read_bytes() == config
        assert not list(r.dot.rglob('*.lock')) and not list(r.dot.rglob('*.keep'))
        assert r.git('rev-parse main') == tip
        assert result.returncode and not r.git('for-each-ref refs/remotes/two'), result
        if mode == 'disconnect':
            assert receipt.read_bytes() == b'previous\n' and r.git('for-each-ref') == before
            r.env['CHANGE'] = 'retry'
            result = r.run(cmd, exe=cli)
            assert not result.returncode and not r.git('tag -l') and not r.git('for-each-ref '+ref), result
            assert r.git('rev-parse one/main') == r.git('rev-parse two/main') == tip
            assert [line.split(b'\t')[0] for line in receipt.read_bytes().splitlines()] == [tip]*3
        else:
            if mode == 'dangling':
                assert r.git('symbolic-ref '+ref) == b'refs/heads/unborn'
                r.git('symbolic-ref --delete '+ref)
            else:
                assert r.git('rev-parse '+ref) == (other if mode in ('different', 'replace', 'overwrite') else tip)
            if mode in ('replace', 'symbolic', 'overwrite', 'redirect'):
                assert (root/'changed').exists() and r.git('rev-parse one/main') == tip
            if mode in ('symbolic', 'redirect'):
                assert r.git('symbolic-ref '+ref) == b'refs/heads/main'
        r.git('--no-lazy-fetch fsck --full --strict')
        print(algo, label, mode, 'PASS', flush=True)


def staged_pair_retry(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source checkout -qb side')
    r.git('-C ../source commit --allow-empty -qm side')
    side = r.git('-C ../source rev-parse HEAD')
    r.git('-C ../source checkout -q main')
    r.git('-C ../source commit --allow-empty -qm tip')
    tip = r.git('-C ../source rev-parse HEAD')
    r.git('-C ../source checkout -qb next')
    r.git('-C ../source commit --allow-empty -qm next')
    new = r.git('-C ../source rev-parse HEAD')
    r.git('-C ../source checkout -q main')
    r.git('remote add -t side first ../source/.')
    r.git('remote add -t main second ../source')
    r.git('remote add -t main -t side covered ../source')
    r.git('remote add -t main -t side -t next mixed ../source')
    r.git('remote add -t main last last:src')
    (r.dot/'modules').mkdir()
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    refs = r.git('for-each-ref')
    config = (r.dot/'config').read_bytes()
    ssh = base/'ssh'
    ssh.write_text('''#!/bin/sh
set -eu
test "$1" = last
cp ../packets ../planned
for id in $STAGED_IDS; do
    if git --no-lazy-fetch cat-file -e "$id" 2>/dev/null; then exit 2; fi
done
test -z "$(git for-each-ref refs/remotes)"
test "$(cat .git/FETCH_HEAD)" = previous
touch ../private
if test -f ../stop; then exit 1; fi
exec git-upload-pack ../source
''')
    ssh.chmod(0o755)
    packets = base/'packets'
    r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple', STAGED_IDS=b' '.join([side, tip, new]).decode(),
                 GIT_TRACE_PACKET=str(packets.resolve()))
    stop = base/'stop'
    stop.touch()
    for mode in ('mixed', 'covered', 'retry'):
        if mode == 'retry':
            stop.unlink()
        packets.write_bytes(b'')
        peer = 'mixed' if mode == 'mixed' else 'covered'
        result = r.run('-c protocol.version=2 fetch -q --jobs=1 --multiple first second '+peer+' last', exe=cli)
        assert (base/'private').exists(), result
        (base/'private').unlink()
        planned = (base/'planned').read_bytes()
        wants = [line.split(b'upload-pack< want ')[1].split()[0] for line in planned.splitlines() if b'upload-pack< want ' in line]
        # The older side pack is local-only. A partial request must not
        # offer side, even when the new peer advertises that exact ID.
        assert b'upload-pack< have '+side not in planned, mode
        if mode == 'mixed':
            assert wants == [side, tip, new, side] and b'upload-pack< have '+tip in planned, wants
        else:
            assert wants == [side, tip], wants
        assert (r.dot/'config').read_bytes() == config
        assert not list(r.dot.rglob('*.lock')) and not list(r.dot.rglob('*.keep'))
        if mode == 'retry':
            assert not result.returncode, result
            assert r.git('rev-parse first/side') == r.git('rev-parse covered/side') == side
            assert r.git('rev-parse second/main') == r.git('rev-parse covered/main') == r.git('rev-parse last/main') == tip
            assert [line.split(b'\t')[0] for line in receipt.read_bytes().splitlines()] == [side, tip, tip, side, tip]
        else:
            assert result.returncode and r.git('for-each-ref') == refs, result
            assert receipt.read_bytes() == b'previous\n' and not list(r.packs.iterdir())
            for oid in (side, tip, new):
                assert r.run('--no-lazy-fetch cat-file -e '+oid.decode()).returncode
        r.git('--no-lazy-fetch fsck --full --strict')
        print(algo, 'staged pair', mode, 'PASS', flush=True)


def staged_alias_promises(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('clone -q --no-local . ../source')
    r.git('-C ../source config uploadpack.allowFilter true')
    r.git('-C ../source checkout -qb side')
    (base/'source/side').write_bytes(b'side only\n')
    r.git('-C ../source add side')
    r.git('-C ../source commit -qm side')
    side = r.git('-C ../source rev-parse HEAD')
    blob = r.git('-C ../source rev-parse HEAD:side')
    r.git('-C ../source checkout -q main')
    r.git('remote add seed ../source')
    r.git('fetch -q --filter=blob:none seed side:refs/heads/local-side')
    assert r.run('--no-lazy-fetch cat-file -e '+blob.decode()).returncode
    side_markers = [idx.with_suffix('.promisor') for idx in r.packs.glob('*.idx')
                    if side in r.git('show-index', idx.read_bytes())]
    assert len(side_markers) == 1
    marker, = side_markers
    inode, contents = marker.stat().st_ino, marker.read_bytes()
    r.git('--no-lazy-fetch fsck --full --strict')
    (base/'source/main').write_bytes(b'main only\n')
    r.git('-C ../source add main')
    r.git('-C ../source commit -qm tip')
    tip = r.git('-C ../source rev-parse HEAD')
    promised = r.git('-C ../source rev-parse HEAD:main')
    for name in ('one', 'two', 'last'):
        r.git('remote add -t main '+name+' '+name+':src')
    r.git('config remote.one.promisor true')
    r.git('config remote.one.partialclonefilter blob:none')
    r.git('config --add remote.two.fetch +refs/heads/side:refs/remotes/two/side')
    (r.dot/'modules').mkdir()
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (r.dot/'config').read_bytes()
    refs = r.git('for-each-ref')
    packs = sorted(r.packs.iterdir())
    ssh = base/'ssh'
    ssh.write_text('''#!/bin/sh
set -eu
echo "$1" >>../calls
if test "$1" = last; then
    cp ../packets ../planned
    if test -f ../stop; then exit 1; fi
    if test -f ../withdraw; then mv "$MARKER" ../saved; fi
fi
exec git-upload-pack ../source
''')
    ssh.chmod(0o755)
    calls = base/'calls'
    packets = base/'packets'
    r.env.update(GIT_SSH=str(ssh.resolve()), GIT_SSH_VARIANT='simple', MARKER=str(marker.resolve()),
                 GIT_TRACE_PACKET=str(packets.resolve()))
    cmd = 'fetch -q --jobs=1 --multiple one two last'
    for change in ('stop', 'withdraw', 'retry'):
        calls.write_bytes(b'')
        packets.write_bytes(b'')
        if change != 'retry':
            (base/change).touch()
        result = r.run(cmd, exe=cli)
        assert calls.read_text().splitlines() == ['one', 'two', 'last'], result
        assert not list(r.dot.rglob('*.lock')) and not list(r.dot.rglob('*.keep'))
        assert (r.dot/'config').read_bytes() == config
        assert r.run('--no-lazy-fetch cat-file -e '+promised.decode()).returncode
        if change != 'retry':
            (base/change).unlink()
            planned = (base/'planned').read_bytes()
            assert planned.count(b'upload-pack< want ') == planned.count(b'upload-pack< want '+tip) == 1
            assert planned.count(b'upload-pack< filter blob:none') == 1
        if change == 'stop':
            assert result.returncode and r.git('for-each-ref') == refs, result
            assert sorted(r.packs.iterdir()) == packs and receipt.read_bytes() == b'previous\n'
            assert r.run('--no-lazy-fetch cat-file -e '+tip.decode()).returncode
        elif change == 'withdraw':
            # The side ref is local, but its missing blob is no longer
            # promised. Rechecking just the new producer pack is insufficient.
            assert result.returncode == 128 and blob in result.stderr, result
            assert r.git('rev-parse one/main') == tip
            assert not r.git('for-each-ref refs/remotes/two refs/remotes/last')
            assert len(receipt.read_bytes().splitlines()) == 1 and b'one:src' in receipt.read_bytes()
            saved = base/'saved'
            assert not marker.exists() and saved.stat().st_ino == inode and saved.read_bytes() == contents
            saved.rename(marker)
        else:
            assert not result.returncode and b'fetch> want ' not in packets.read_bytes(), result
            assert r.git('rev-parse two/side') == side
            assert r.git('rev-parse two/main') == r.git('rev-parse last/main') == tip
            assert [line.split(b'\t')[0] for line in receipt.read_bytes().splitlines()] == [tip, tip, side, tip]
        assert marker.stat().st_ino == inode and marker.read_bytes() == contents
        r.git('--no-lazy-fetch fsck --full --strict')
        print(algo, 'serial promise', change, 'PASS', flush=True)


def staged_filter_retry(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    r = overlap.Repo(base, cli, trace, table, algorithm=algo)
    r.git('clone -q . ../source')
    r.git('-C ../source config uploadpack.allowFilter true')
    r.git('remote add origin ../source')
    r.git('fetch -q --depth=1 origin main')
    (r.dot/'modules').mkdir()
    shallow = r.dot/'shallow'
    receipt = r.dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (r.dot/'config').read_bytes()
    refs = r.git('for-each-ref')
    cut = shallow.read_bytes(), shallow.stat().st_ino
    assert cut[0] == r.b.encode()+b'\n'
    cmd = '-c core.configLockTimeout=0 fetch --atomic --filter=blob:none --recurse-submodules --deepen=1 origin main'

    def unchanged():
        assert (r.dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
        assert (shallow.read_bytes(), shallow.stat().st_ino) == cut
        assert r.git('for-each-ref') == refs and not list(r.packs.iterdir())

    # The exposed commit's tree is loose, not a source of promises. The
    # requested filter must not excuse a missing blob beneath that tree.
    blob = r.git('rev-parse HEAD:two').decode()
    path = r.dot/'objects'/blob[:2]/blob[2:]
    body = path.read_bytes()
    path.unlink()
    rejected = r.run(cmd, exe=cli)
    assert rejected.returncode == 128 and blob.encode() in rejected.stderr, rejected
    unchanged()
    assert not list(r.dot.rglob('*.lock'))
    path.write_bytes(body)
    for name in ('shallow.lock', 'config.lock'):
        lock = r.dot/name
        lock.write_bytes(b'peer\n')
        inode = lock.stat().st_ino
        blocked = r.run(cmd, exe=cli)
        assert blocked.returncode and name.encode() in blocked.stderr, blocked
        unchanged()
        assert list(r.dot.rglob('*.lock')) == [lock]
        assert lock.stat().st_ino == inode and lock.read_bytes() == b'peer\n'
        lock.unlink()
    retry = r.run(cmd, exe=cli)
    assert retry.returncode == 0 and shallow.read_bytes() == r.git('rev-parse HEAD^')+b'\n', retry
    assert r.git('config --get-all remote.origin.partialclonefilter') == b'blob:none'
    assert r.git('config --get-all remote.origin.promisor') == b'true'
    assert receipt.read_bytes().startswith(r.b.encode()+b'\t\t') and r.git('for-each-ref') == refs
    assert list(r.packs.glob('*.promisor')) and not list(r.packs.glob('*.keep'))
    assert not list(r.dot.rglob('*.lock'))
    r.git('--no-lazy-fetch fsck --full --strict')
    print(algo, 'staged filter rejected unpromised blob, preserved both locks and retried PASS', flush=True)


def competing_pack_depth(base, cli, trace, table, staged=False, partial=False):
    r = overlap.Repo(base, cli, trace, table)
    r.git('clone -q . ../source')
    r.git('-C ../source branch old')
    r.git('-C ../source commit --allow-empty -qm next')
    next_tip = r.git('-C ../source rev-parse HEAD')
    gate = r.base/'gate'
    gate.write_bytes(b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git fetch -q --depth=1 --no-write-fetch-head ../source old
cp .git/shallow ../accepted
exec git upload-pack --stateless-rpc "$@"
''')
    gate.chmod(0o755)
    if staged:
        (r.dot/'modules').mkdir()
        (r.dot/'FETCH_HEAD').write_bytes(b'previous\n')
        r.git('remote add origin ../source')
        command = 'fetch --recurse-submodules=on-demand --atomic'
        args = '--shallow-exclude=old origin main'
    else:
        command, args = 'fetch-pack', '--shallow-exclude=old ../source HEAD'
    if partial:
        r.git('-C ../source config uploadpack.allowFilter true')
        args = '--filter=blob:none '+args
    config = (r.dot/'config').read_bytes()
    result = r.run(f'{command} --upload-pack=../gate {args}', exe=cli)
    assert result.returncode == 128 and b'shallow file changed' in result.stderr, result
    if partial:
        assert (r.dot/'config').read_bytes() == config and not list(r.packs.glob('*.promisor'))
        assert not result.stdout and r.run('cat-file -e '+next_tip.decode()).returncode != 0
    shallow = r.dot/'shallow'
    assert shallow.read_bytes() == (base/'accepted').read_bytes() == r.b.encode()+b'\n'
    if staged:
        assert (r.dot/'FETCH_HEAD').read_bytes() == b'previous\n'
        assert not r.git('for-each-ref refs/remotes/origin')
        assert r.run('cat-file -e '+next_tip.decode()).returncode != 0
    else:
        assert not (r.dot/'FETCH_HEAD').exists()
    assert not (r.dot/'shallow.lock').exists() and not list(r.packs.glob('*.keep'))
    r.git('fsck --full --strict')
    retry = r.run(f'{command} {args}', exe=cli)
    assert retry.returncode == 0, retry
    if staged:
        if partial:
            assert r.git('config --get-all remote.origin.partialclonefilter') == b'blob:none'
            assert list(r.packs.glob('*.promisor'))
        assert r.git('rev-parse origin/main') == next_tip
        assert (r.dot/'FETCH_HEAD').read_bytes().startswith(next_tip+b'\t\t')
        assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
    else:
        assert retry.stdout == next_tip+b' HEAD\n', retry
    assert next_tip in shallow.read_bytes().splitlines()
    assert r.git('rev-list --count '+next_tip.decode()) == b'1'
    r.git('fsck --full --strict')
    print('reftable' if table else 'files', command, 'retained peer boundary; clean retry PASS', flush=True)


def competing_pull(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    for staged in (False, True):
        for mode in ('replace', 'description', 'append', 'extra', 'group', 'branch', 'detach', 'advance', 'rebase'):
            root = base/str(staged)/mode
            r = overlap.Repo(root, cli, trace, table, algorithm=algo)
            r.git('clone -q . ../source')
            r.git('remote add origin ../source')
            r.git('config remote.origin.followRemoteHEAD never')
            r.git('branch side')
            old = r.git('rev-parse HEAD')
            rival = r.commit('rival').encode()
            r.git('branch rival-tip')
            r.git('reset -q --hard HEAD^')
            (root/'source/incoming').write_bytes(b'incoming\n')
            r.git('-C ../source add incoming')
            r.git('-C ../source commit -qm incoming')
            incoming = r.git('-C ../source rev-parse HEAD')
            if staged:
                (r.dot/'modules').mkdir()
            before = r.git('write-tree')
            receipt = r.dot/'FETCH_HEAD'
            cmd = 'pull -q --ff-only origin main'
            if mode == 'append':
                receipt.write_bytes(old+b'\tnot-for-merge\tprevious\n')
                cmd = 'pull -q --ff-only --append origin main'
            if mode == 'group':
                r.git('remote add other ../source')
                r.git('config branch.main.remote origin')
                r.git('config branch.main.merge refs/heads/main')
                cmd = 'pull -q --ff-only --all'
            if mode in ('branch', 'rebase'):
                change = 'git -c core.hooksPath=/dev/null symbolic-ref HEAD refs/heads/side'
            elif mode == 'detach':
                change = 'git -c core.hooksPath=/dev/null update-ref --no-deref HEAD HEAD'
            elif mode == 'advance':
                change = 'git -c core.hooksPath=/dev/null update-ref refs/heads/main rival-tip'
            else:
                oid = incoming if mode == 'description' else rival
                peer = oid+b'\t\tpeer description\n'
                (root/'peer').write_bytes(peer)
                change = 'cat ../peer '+('>>' if mode == 'extra' else '>')+'.git/FETCH_HEAD'
            if mode == 'rebase':
                # Rebase preflight rejects reference hooks. Switch at contact instead.
                hook = root/'serve'
                cmd = 'pull -q --rebase --upload-pack=../serve origin main'
                hook.write_text(f'''#!/bin/sh
set -e
{change}
touch ../changed
exec git-upload-pack "$@"
''')
            else:
                hook = r.dot/'hooks/reference-transaction'
                hook.parent.mkdir(exist_ok=True)
                hook.write_text(f'''#!/bin/sh
set -e
if test "$1" = committed && grep -q 'refs/remotes/origin/main$'; then
    {change}
    touch ../changed
fi
''')
            hook.chmod(0o755)
            result = r.run(cmd, exe=cli)
            assert (root/'changed').exists() and result.returncode, result
            assert b'changed during pull' in result.stderr, result
            assert r.git('rev-parse origin/main') == incoming
            assert r.git('rev-parse main') == (rival if mode == 'advance' else old)
            assert r.git('rev-parse side') == old and r.git('write-tree') == before
            assert not (r.root/'incoming').exists() and not (r.root/'rival').exists()
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            if mode in ('branch', 'rebase'):
                assert r.git('symbolic-ref HEAD') == b'refs/heads/side'
            elif mode == 'detach':
                assert r.run('symbolic-ref -q HEAD').returncode == 1 and r.git('rev-parse HEAD') == old
            elif mode != 'advance':
                assert peer in receipt.read_bytes()
            hook.unlink()
            if mode == 'advance':
                r.git('update-ref refs/heads/main '+old.decode()+' '+rival.decode())
            r.git('symbolic-ref HEAD refs/heads/main')
            retry = r.run('pull -q --ff-only origin main', exe=cli)
            assert not retry.returncode and r.git('rev-parse HEAD') == incoming, retry
            assert (r.root/'incoming').read_bytes() == b'incoming\n' and not r.git('status --porcelain')
            r.git('--no-lazy-fetch fsck --strict --full')
            print(algo, 'staged' if staged else 'ordinary', mode, 'pull peer and retry PASS', flush=True)


def initial_pull_verifier(base, cli, table):
    from run import Repo
    from scenarios.transfer import initial_pull_source
    kind = 'sha256-reftable' if table else 'sha1-files'
    for explicit in (False, True):
        r = Repo(base/str(explicit), overlap.GIT, kind)
        tip = initial_pull_source(r, signed=True)
        r.write('.git/switch', b'''#!/bin/sh
set -e
git symbolic-ref HEAD refs/heads/side
exec ./.git/provider "$@"
''').chmod(0o755)
        r.setup('config', 'gpg.program', './.git/switch')
        index = r.root/'.git/index'
        before = index.read_bytes()
        args = ['pull', '-q', '--verify-signatures', '--ff-only', '.', 'source:empty' if explicit else 'source']
        status, _, err = r.call(cli, args)
        assert status and b'HEAD changed during pull' in err, (status, err)
        assert (r.root/'.git/calls').read_bytes() == b'verified\n'
        assert index.read_bytes() == before and not (r.root/'incoming').exists()
        assert r.setup('symbolic-ref', 'HEAD') == b'refs/heads/side\n'
        assert not r.setup('for-each-ref', 'refs/heads/side')
        assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/heads/empty').strip() == (tip if explicit else b'')
        assert not list((r.root/'.git').rglob('*.lock'))
        r.setup('config', 'gpg.program', './.git/provider')
        r.setup('symbolic-ref', 'HEAD', 'refs/heads/empty')
        if explicit:
            # Fetch created the ref but no files were installed. Undo only that known creation.
            r.setup('update-ref', '-d', 'refs/heads/empty', tip.decode())
        status, _, err = r.call(cli, args)
        assert not status and r.setup('rev-parse', 'HEAD').strip() == tip, err
        assert (r.root/'incoming').read_bytes() == b'initial content\n'
        assert (r.root/'.git/calls').read_bytes() == b'verified\nverified\n'
        r.setup('--no-lazy-fetch', 'fsck', '--strict', '--full')
        print(kind, 'explicit' if explicit else 'implicit', 'initial verifier peer and retry PASS', flush=True)


def initial_pull_peer(base, cli, trace, table):
    algo = 'sha256' if table else 'sha1'
    for phase in ('post-index-change', 'reference-transaction'):
        for mode in ('switch', 'redirect', 'same-tip', 'detach'):
            root = base/phase/mode
            r = overlap.Repo(root, cli, trace, table, algorithm=algo)
            tip = r.git('rev-parse main')
            tree = r.git('rev-parse main^{tree}')
            r.git('switch -q --orphan empty')
            explicit = mode in ('same-tip', 'detach')
            if mode == 'same-tip':
                r.git('branch side main')
            change = 'symbolic-ref HEAD refs/heads/side'
            if mode == 'redirect':
                change = 'symbolic-ref refs/heads/empty refs/heads/side'
            elif mode == 'detach':
                change = 'update-ref --no-deref HEAD main'
            hook = r.dot/'hooks'/phase
            hook.parent.mkdir(exist_ok=True)
            # Fetch may run an earlier transaction. Target only the initial HEAD edit.
            guard = '''if test -f ../changed; then
    echo "$1" >>../phases
    exit 0
fi
test "$1" = preparing && grep -q ' HEAD$' || exit 0
''' if phase == 'reference-transaction' else ''
            hook.write_text(f'''#!/bin/sh
set -e
{guard}git -c core.hooksPath=/dev/null {change}
touch ../changed
''')
            hook.chmod(0o755)
            result = r.run('pull -q --ff-only . main'+(':empty' if explicit else ''), exe=cli)
            assert (root/'changed').exists() and result.returncode, result
            assert b'HEAD changed during pull' in result.stderr, result
            if guard:
                assert (root/'phases').read_bytes() == b'prepared\naborted\n'
            hook.unlink()
            assert r.git('write-tree') == tree and not r.git('diff-files --name-only')
            assert (r.dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t\t')
            assert r.git('rev-parse main') == tip
            if mode == 'detach':
                assert r.run('symbolic-ref -q HEAD').returncode == 1 and r.git('rev-parse HEAD') == tip
            else:
                assert r.git('symbolic-ref HEAD') == b'refs/heads/side'
            if explicit:
                assert r.git('rev-parse empty') == tip
                assert b'initial pull' not in r.git('reflog --format=%gs HEAD').splitlines()
                if mode == 'same-tip':
                    assert r.git('rev-parse side') == tip
            else:
                assert not r.git('for-each-ref refs/heads/side')
                assert r.run('rev-parse -q --verify refs/heads/empty').returncode == 1
                if mode == 'redirect':
                    assert r.git('symbolic-ref --no-recurse HEAD') == b'refs/heads/empty'
                    r.git('symbolic-ref --delete refs/heads/empty')
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            # Checkout completed before the peer edit. Restore only the intended
            # branch selection, never discard the installed files or staged work.
            r.git('symbolic-ref HEAD refs/heads/empty')
            retry = r.run('pull -q --ff-only . main', exe=cli)
            assert not retry.returncode and r.git('rev-parse HEAD') == tip, retry
            assert not r.git('status --porcelain')
            r.git('--no-lazy-fetch fsck --strict --full')
            print(algo, phase, mode, 'initial pull peer and retry PASS', flush=True)


def shallow_pull_retry(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('clone -q . ../source')
    r.git('-C ../source branch old')
    r.git('-C ../source commit --allow-empty -qm next')
    tip = r.git('-C ../source rev-parse HEAD')
    r.git('remote add origin ../source')
    r.git('fetch -q --depth=1 origin old')
    (r.dot/'modules').mkdir()
    shallow = r.dot/'shallow'
    lock = r.dot/'shallow.lock'
    cut = shallow.read_bytes(), shallow.stat().st_ino
    receipt = (r.dot/'FETCH_HEAD').read_bytes()
    refs = r.git('for-each-ref')
    index = (r.dot/'index').read_bytes()
    objects = 'cat-file --batch-all-objects --batch-check=%(objectname)'
    before = r.git(objects)
    pull = 'pull --recurse-submodules --ff-only'

    def unchanged():
        assert (shallow.read_bytes(), shallow.stat().st_ino) == cut
        assert (r.dot/'FETCH_HEAD').read_bytes() == receipt and not (r.dot/'ORIG_HEAD').exists()
        assert (r.dot/'index').read_bytes() == index and r.git('for-each-ref') == refs
        assert r.git(objects) == before and not list(r.packs.glob('*.keep'))

    # A depth-one proposal disconnects the tip even though its parent is
    # present. Never plan the checkout using the live, deeper graph.
    blocked = r.run(pull+' --depth=1 origin main', exe=cli)
    assert blocked.returncode == 128 and b'recursive non-fast-forward pull' in blocked.stderr, blocked
    unchanged()
    lock.write_bytes(b'peer\n')
    inode = lock.stat().st_ino
    for command in ('fetch --dry-run --recurse-submodules --deepen=1', pull):
        result = r.run(command+' origin main', exe=cli)
        assert result.returncode and b'shallow.lock' in result.stderr, result
        assert lock.stat().st_ino == inode and lock.read_bytes() == b'peer\n'
        unchanged()
    lock.unlink()
    retry = r.run(pull+' origin main', exe=cli)
    assert retry.returncode == 0 and r.git('rev-parse HEAD') == r.git('rev-parse origin/main') == tip, retry
    assert r.git('rev-parse ORIG_HEAD') == r.b.encode() and (r.dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t\t')
    assert (shallow.read_bytes(), shallow.stat().st_ino) == cut
    assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
    r.git('fsck --full --strict')
    print('reftable' if table else 'files', 'shallow pull preflight, peer lock and retry PASS', flush=True)


def competing_staged_shallow(base, cli, trace, table):
    r = overlap.Repo(base, cli, trace, table, algorithm='sha256' if table else 'sha1')
    r.git('clone -q . ../source')
    r.git('-C ../source branch old')
    r.git('-C ../source commit --allow-empty -qm next')
    tip = r.git('-C ../source rev-parse HEAD')
    r.git('remote add origin ../source')
    r.git('fetch -q --depth=1 origin old')
    (r.dot/'modules').mkdir()
    shallow = r.dot/'shallow'
    assert shallow.read_bytes() == r.b.encode()+b'\n'
    receipt = (r.dot/'FETCH_HEAD').read_bytes()
    refs = r.git('for-each-ref')
    packs = set(r.packs.iterdir())
    gate = base/'gate'
    gate.write_bytes(b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git fetch -q --unshallow --no-write-fetch-head ../source old
test ! -e .git/shallow
exec git upload-pack --stateless-rpc "$@"
''')
    gate.chmod(0o755)
    command = 'fetch --recurse-submodules=on-demand --atomic'
    # Staging an existing boundary must not imply --update-shallow.
    r.git('clone -q --no-local --depth=1 ../source ../short')
    blocked = r.run(command+' ../short main:refs/heads/other', exe=cli)
    assert blocked.returncode == 128 and b'shallow roots are not allowed' in blocked.stderr, blocked
    assert shallow.read_bytes() == r.b.encode()+b'\n' and (r.dot/'FETCH_HEAD').read_bytes() == receipt
    assert r.git('for-each-ref') == refs and set(r.packs.iterdir()) == packs
    assert r.run('cat-file -e '+tip.decode()).returncode != 0
    result = r.run(command+' --upload-pack=../gate origin main', exe=cli)
    assert result.returncode == 128 and b'shallow file changed' in result.stderr, result
    assert not shallow.exists() and (r.dot/'FETCH_HEAD').read_bytes() == receipt
    assert r.git('for-each-ref') == refs and set(r.packs.iterdir()) == packs
    assert r.run('cat-file -e '+tip.decode()).returncode != 0
    assert not list(r.dot.rglob('*.lock'))
    r.git('fsck --full --strict')
    retry = r.run(command+' origin main', exe=cli)
    assert retry.returncode == 0 and r.git('rev-parse origin/main') == tip, retry
    assert not shallow.exists() and r.git('rev-list --count origin/main') == b'3'
    assert (r.dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t\t')
    assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
    r.git('fsck --full --strict')
    print('reftable' if table else 'files', 'staged fetch retained peer unshallow; retry PASS', flush=True)


def shallow_retry(base, cli):
    base.mkdir()
    trace = overlap.build_trace(base, io_errors=True)
    seed = overlap.Repo(base/'seed', cli, {}, True, algorithm='sha1')
    writer = 'fetch-shallow'

    def trial(name, site=None):
        r = overlap.Repo(base/name, cli, {}, True, seed=seed)
        cmd, data = writers.prepare(r, writer)
        p, events = io_errors.run(trace, r.base, r.root, overlap.argv(cli, cmd), r.env,
                                  data, site, writer, full=bool(site))
        if site:
            assert p.returncode, (site, p.stderr)
            assert (r.dot/'shallow').read_text().splitlines() == [r.incoming]
            tracking = r.git('for-each-ref --format=%(objectname) refs/remotes/origin/main')
            assert tracking == (b'' if name == 'publish' else r.incoming.encode()), (site, tracking)
            if tracking:
                assert r.git('reflog show --format=%H origin/main') == tracking
            else:
                assert r.run('reflog exists refs/remotes/origin/main').returncode == 1
            writers.check_locks(r)
            tables = r.dot/'reftable'
            assert {p.name for p in tables.glob('*.ref')} == set((tables/'tables.list').read_text().splitlines())
            r.git('fsck --full --strict')
            r.git(cmd, data)
        else:
            p.check_returncode()
        writers.check_publication(r, writer)
        writers.check_locks(r)
        r.git('fsck --full --strict')
        # Compare every active ref and log across compaction layouts; unlisted files remain in the image.
        return writers.logical_refs(writers.retry_state(r, 'sha1')), events

    expected, events = trial('control')
    # Each new table separates runs of list writes. Target both sides of tracking publication.
    groups = []
    for op, nth, path in events:
        if op == 'write' and path == '.git/reftable/tables.list.lock':
            if not groups or groups[-1][-1][1] + 1 != nth:
                groups.append([])
            groups[-1].append((op, nth, path, errno.ENOSPC))
    assert len(groups) >= 2, groups
    for name, site in [('publish', groups[0][0]), ('compact', groups[1][-1])]:
        actual, _ = trial(name, site)
        assert actual == expected, (site, [k for k in actual.keys() | expected.keys() if actual.get(k) != expected.get(k)])
        print('shallow retry', name, site, 'PASS', flush=True)


def recovery_advice(base, cli):
    from run import Repo
    from scenarios.transfer import seed
    r = Repo(base, overlap.GIT, 'sha1-files')
    seed(r)
    replacement = r.setup('rev-parse', 'HEAD').strip()
    for backend in ('rebase-merge', 'rebase-apply'):
        path = backend+'/autostash'
        receipt = r.write('.git/'+path, replacement+b'\n')
        code, _, err = r.call(cli, ('pull', '--rebase', '--autostash', '.', 'missing'))
        assert code and err.count(path.encode()) == err.count(b'git stash apply') == 1, err
        assert b'original commit ID' in err and b'Changes saved in' not in err and replacement not in err, err
        assert receipt.read_bytes() == replacement+b'\n'
        receipt.unlink()
        receipt.parent.rmdir()
        print(backend, 'unverified receipt not recommended PASS', flush=True)


def check(base, cli):
    recovery_advice(base/'recovery', cli)
    shallow_retry(base/'shallow', cli)
    trace = overlap.build_trace(base)
    overlap.require_dynamic(cli, trace, base)
    locked_submodule_head(base/'locked-child', cli, trace)
    for table in (False, True):
        competing_head(base/('head'+str(table)), cli, trace, table)
        pack_receipts(base/('pack-receipts'+str(table)), cli, trace, table)
        direct_promisor_gates(base/('direct-promisor'+str(table)), cli, table)
        repo = promisor_receipts(base/('promisor-receipts'+str(table)), cli, trace, table)
        blocked_parent_marker(repo, cli)
        filtered_pack_retry(base/('filter-retry'+str(table)), cli, trace, table)
        protected_shallow_parents(base/('protected-shallow'+str(table)), cli, trace, table)
        interrupted_legacy_depth(base/('legacy-depth'+str(table)), cli, trace, table)
        interrupted_shallow_round(base/('depth-round'+str(table)), cli, trace, table, deepen=True)
        interrupted_shallow_round(base/('shallow-round'+str(table)), cli, trace, table)
        filtered_cut_retry(base/('filtered-cut'+str(table)), cli, trace, table)
        partial_depth_retry(base/('partial-retry'+str(table)), cli, trace, table)
        competing_pack_depth(base/('partial-depth'+str(table)), cli, trace, table, partial=True)
        competing_pack_depth(base/('pack-depth'+str(table)), cli, trace, table)
        competing_pack_depth(base/('stage-depth'+str(table)), cli, trace, table, staged=True)
        competing_pack_depth(base/('stage-filter'+str(table)), cli, trace, table, staged=True, partial=True)
        staged_filter_retry(base/('stage-retry'+str(table)), cli, trace, table)
        staged_alias_retry(base/('aliases'+str(table)), cli, trace, table)
        staged_alias_retry(base/('alias-cut'+str(table)), cli, trace, table, peer_cut=True)
        staged_alias_retry(base/('alias-tag'+str(table)), cli, trace, table, tagged=True)
        staged_alias_retry(base/('interior'+str(table)), cli, trace, table, interior=True)
        staged_alias_retry(base/('interior-cut'+str(table)), cli, trace, table, interior=True, peer_cut=True)
        staged_alias_boundary(base/('alias-boundary'+str(table)), cli, trace, table)
        staged_alias_promises(base/('alias-promises'+str(table)), cli, trace, table)
        staged_pair_retry(base/('pair'+str(table)), cli, trace, table)
        staged_ref_prune(base/('tag-prune'+str(table)), cli, trace, table)
        staged_ref_prune(base/('tracking-prune'+str(table)), cli, trace, table, tracking=True)
        staged_mixed_tags(base/('mixed-tags'+str(table)), cli, trace, table)
        staged_mixed_tags(base/('successor'+str(table)), cli, trace, table, successor=True)
        family_preflight(base/('family'+str(table)), cli, trace, table)
        competing_pull(base/('pull-peer'+str(table)), cli, trace, table)
        initial_pull_peer(base/('initial-peer'+str(table)), cli, trace, table)
        initial_pull_verifier(base/('initial-verifier'+str(table)), cli, table)
        shallow_pull_retry(base/('pull-shallow'+str(table)), cli, trace, table)
        competing_staged_shallow(base/('stage-shallow'+str(table)), cli, trace, table)
        preparing_redirect(base/('preparing'+str(table)), cli, trace, table)
        competing_tags(base/('tags'+str(table)), cli, trace, table)
        competing_wanted_ref(base/('wanted-tag'+str(table)), cli, trace, table, tag=True)
        competing_wanted_ref(base/('wanted'+str(table)), cli, trace, table)
        competing_wanted_ref(base/('wanted-head'+str(table)), cli, trace, table, head=True)
        protected_registration(base/('protect-register'+str(table)), cli, table)
        competing_registration(base/('register'+str(table)), cli, trace, table)
        competing_upstream(base/('upstream'+str(table)), cli, trace, table)
        redirected_upstream(base/('redirect'+str(table)), cli, trace, table)
        protected_updates(base/('updates'+str(table)), cli, trace, table)
        protected_prune(base/('protected'+str(table)), cli, trace, table)
        for peer in ('fetch', 'push'):
            competing_tracking(base/(peer+str(table)), cli, trace, table, peer)
    for name, opts, gate, peer in [
        ('incoming', '--keep', 'link .pack', 'prune --expire=now'),
        ('index', '--keep', 'link .idx', 'gc --prune=now'),
        ('private', '--recurse-submodules', 'link .idx', 'prune --expire=now'),
        ('staged-keep', '--recurse-submodules --keep', 'append FETCH_HEAD', 'gc --prune=now'),
        ('staged-error', '--recurse-submodules --keep', None, None),
        ('kept', '--keep', 'append FETCH_HEAD', 'gc --prune=now'),
        ('loose', '', 'append FETCH_HEAD', 'prune --expire=now'),
        ('late-exit', '--keep', None, None),
    ]:
        r = overlap.Repo(base/name, cli, trace, False)
        r.git('clone -q . ../source')
        source = r.base/'source'
        (source/'three').write_text('third\n')
        r.git('add three', cwd=source)
        r.git('commit -qm third', cwd=source)
        tip = r.git('rev-parse HEAD', cwd=source)
        r.git('remote add origin ../source')
        if name == 'private' or name.startswith('staged-'):
            (r.dot/'modules').mkdir()
        cmd = f'fetch {opts} origin'
        if gate:
            def stopped():
                if name in ('kept', 'index', 'staged-keep'):
                    assert list(r.packs.glob('*.keep'))
                if name == 'private':
                    assert not list(r.packs.glob('*.pack'))
            status, _ = r.overlap(cmd, gate, peer, pause_candidate=True, receipt=stopped, success=(None, True))
            assert not r.errors, r.errors
        elif name == 'staged-error':
            (r.dot/'FETCH_HEAD').write_bytes(b'previous\n')
            r.packs.chmod(0o555)
            try:
                status = r.run(cmd, exe=cli).returncode
                assert status == 128 and not list(r.packs.iterdir())
            finally:
                r.packs.chmod(0o755)
        else:
            helper = r.base/'late'
            helper.write_text('#!/bin/sh\ngit-upload-pack "$@" || exit 2\nexit 17\n')
            helper.chmod(0o755)
            status = r.run('fetch --keep --upload-pack=../late origin', exe=cli).returncode
            assert status == 1 and not list(r.packs.iterdir())
        if status:
            assert not r.git('for-each-ref refs/remotes/origin')
            assert not (r.dot/'FETCH_HEAD').read_bytes()
            assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
            r.git('fsck --full --strict')
            assert not r.run(cmd, exe=cli).returncode
        assert r.git('rev-parse origin/main') == tip
        assert (r.dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t')
        assert not list(r.dot.rglob('*.lock')) and not list(r.packs.glob('*.keep'))
        r.git('fsck --full --strict')
        print(name, status, 'PASS', flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
