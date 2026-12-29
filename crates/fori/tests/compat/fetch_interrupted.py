"""Stop native fetch before publication and check the receipt with upstream Git."""
from pathlib import Path
import sys
import tempfile

import overlap


def check(base, cli):
    trace = overlap.build_trace(base)
    overlap.require_dynamic(cli, trace, base)
    for name, opts, gate, peer in [
        ('incoming', '--keep', 'link .pack', 'prune --expire=now'),
        ('index', '--keep', 'link .idx', 'gc --prune=now'),
        ('private', '--recurse-submodules', 'link .idx', 'prune --expire=now'),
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
        if name == 'private':
            (r.dot/'modules').mkdir()
        cmd = f'fetch {opts} origin'
        if gate:
            def stopped():
                if name in ('kept', 'index'):
                    assert list(r.packs.glob('*.keep'))
                if name == 'private':
                    assert not list(r.packs.glob('*.pack'))
            status, _ = r.overlap(cmd, gate, peer, pause_candidate=True, receipt=stopped, success=(None, True))
            assert not r.errors, r.errors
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
