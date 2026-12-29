"""Stop native fetch before publication and check the receipt with upstream Git."""
from pathlib import Path
import sys
import tempfile

import overlap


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
    print('reftable' if table else 'files', peer, 'tracking update retained')


def check(base, cli):
    trace = overlap.build_trace(base)
    overlap.require_dynamic(cli, trace, base)
    for table in (False, True):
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
        print(name, status, 'PASS')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
