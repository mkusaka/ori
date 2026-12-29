"""Run explicit helper batches in isolated repositories. Never use the fallback wrapper."""
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def helper(mode):
    root = Path(os.environ['HOME'])
    scratch = Path(os.environ['GIT_DIR'])
    assert scratch.is_absolute() and not scratch.is_relative_to(root)
    with (root / 'seen').open('a') as log:
        def read():
            line = input()
            print(line, file=log, flush=True)
            return line
        assert read() == 'capabilities'
        print('fetch\npush')
        if mode != 'no-option':
            print('option')
        print(flush=True)
        depth = False
        while cmd := read():
            if cmd.startswith('option '):
                depth |= cmd == 'option depth 1'
                print('unsupported' if mode == 'decline' or mode == 'decline-cas' and ' cas ' in cmd else 'ok', flush=True)
            elif cmd == 'list':
                print('@refs/heads/main HEAD')
                for name in ['main', 'topic']:
                    print((root / 'source/.git/refs/heads' / name).read_text().strip(), 'refs/heads/' + name)
                print(flush=True)
            elif cmd == 'list for-push':
                if mode in ('delete', 'stale', 'advance'):
                    old = (root / 'source/.git/refs/heads/topic').read_text().strip()
                    print(old, 'refs/heads/main')
                print(flush=True)
            elif cmd.startswith('fetch '):
                ids = [cmd.split()[1]]
                while row := read():
                    assert row.startswith('fetch ')
                    ids.append(row.split()[1])
                if mode != 'missing':
                    shutil.copytree(root / 'source/.git/objects', scratch / 'objects', dirs_exist_ok=True)
                if depth:
                    (scratch / 'shallow').write_text(''.join(oid + '\n' for oid in ids))
                # A helper's own refs must never appear in the user repository.
                (scratch / 'refs/heads/unwanted').write_text(ids[0] + '\n')
                if mode == 'lock':
                    print('lock ' + str(root / 'sentinel'))
                print(flush=True)
            elif cmd.startswith('push '):
                changes = [cmd]
                while row := read():
                    changes.append(row)
                for row in reversed(changes):
                    oid, name = row[5:].split(':')
                    oid = oid.lstrip('+')
                    if oid:
                        assert (Path(os.environ['GIT_ALTERNATE_OBJECT_DIRECTORIES']) / oid[:2] / oid[2:]).is_file()
                    if mode in ('partial', 'mixed') and name.endswith('/topic'):
                        print('error', name, 'refused')
                    elif mode != 'incomplete':
                        print('ok', name)
                        if mode == 'duplicate':
                            print('ok', name)
                print(flush=True)
            else:
                raise AssertionError(cmd)


def check(root, cli):
    env = dict(HOME=str(root), PATH=str(root) + ':' + os.environ['PATH'], LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
               GIT_COMMITTER_EMAIL='test@example.invalid', TMPDIR=str(root.parent))
    program = root / 'git-remote-sample'
    program.write_text('#!/bin/sh\necho launched >>"$HOME/seen"\nexec python3 "$DRIVER" --helper "$2"\n')
    program.chmod(0o700)
    env['DRIVER'] = str(Path(__file__).resolve())
    seen = root / 'seen'

    def run(*args, client=False, error=0):
        exe = [cli, '-c', 'protocol.sample.allow=always'] if client else [os.environ['FORI_GIT']]
        result = sp.run([*exe, *args], cwd=root, env=env, capture_output=True, timeout=20)
        assert result.returncode == error, (args, result.returncode, result.stderr[:500])
        return result.stdout.strip()

    run('init', '-qb', 'main', 'source')
    run('-C', 'source', 'commit', '-qm', 'base', '--allow-empty')
    run('-C', 'source', 'branch', 'topic')
    run('-C', 'source', 'commit', '-qm', 'tip', '--allow-empty')
    main = run('-C', 'source', 'rev-parse', 'main')
    topic = run('-C', 'source', 'rev-parse', 'topic')
    (root / 'sentinel').write_text('untouched')
    cases = {
        'list': ['ls-remote', '--symref', 'sample::good'],
        'clone': ['clone', '-v', '--no-progress', 'sample::good', 'copy'],
        'depth': ['clone', '--depth=1', 'sample::good', 'shallow'],
        'vcs': ['clone', '-c', 'remote.origin.vcs=sample', 'good', 'vcs'],
        'vcs-list': ['-C', 'vcs', '-c', 'remote.origin.vcs=sample', 'ls-remote', '-q', 'origin'],
        'vcs-no-url': ['-C', 'empty', '-c', 'remote.other.vcs=sample', 'ls-remote', 'other'],
        'vcs-fetch': ['-C', 'vcs', '-c', 'remote.origin.vcs=sample', 'fetch', 'origin'],
        'lock': ['clone', 'sample::lock', 'locked'],
        'fetch': ['-C', 'empty', 'fetch', '-q', '--progress', 'sample::good', 'main:refs/heads/a', 'topic:refs/heads/b'],
    }
    run('init', '-q', 'empty')
    for label, args in cases.items():
        seen.write_text('')
        output = run(*args, client=True)
        log = seen.read_text()
        if label == 'list':
            assert b'ref: refs/heads/main\tHEAD' in output and main in output and 'fetch ' not in log
        elif label == 'vcs-list':
            assert main in output and 'option verbosity 1' in log
        elif label == 'vcs-no-url':
            assert main in output and 'list' in log
        elif label == 'vcs-fetch':
            assert 'list' in log and run('-C', 'vcs', 'rev-parse', 'origin/main') == main
        elif label == 'lock':
            assert (root / 'sentinel').read_text() == 'untouched' and run('-C', 'locked', 'rev-parse', 'HEAD') == main
        elif label == 'fetch':
            assert log.count('fetch ') == 2 and 'option progress true' in log and 'option verbosity 0' in log
            assert run('-C', 'empty', 'rev-parse', 'a', 'b') == main + b'\n' + topic
            assert not run('-C', 'empty', 'for-each-ref', 'refs/heads/unwanted')
        elif label == 'depth':
            assert 'option depth 1' in log and (root / 'shallow/.git/shallow').read_bytes().strip() == main
        else:
            assert run('-C', args[-1], 'rev-parse', 'HEAD') == main
            if label == 'clone':
                assert 'option verbosity 2' in log and 'option progress false' in log
        print(label, 'passed', flush=True)
    for repo in ['copy', 'empty', 'shallow', 'vcs']:
        run('-C', repo, 'fsck', '--strict')
    refusals = {
        'decline': ['clone', '--depth=1', 'sample::decline', 'bad'],
        'no-option': ['clone', '--progress', 'sample::no-option', 'bad'],
        'missing': ['clone', 'sample::missing', 'bad'],
        'fetch-missing': ['-C', 'clean', 'fetch', 'sample::missing', 'main:refs/heads/a', 'topic:refs/heads/b'],
        'filtered': ['clone', '--filter=blob:none', 'sample::good', 'bad'],
        'unprotected-vcs': ['-C', 'vcs', 'fetch', 'origin'],
    }
    run('init', '-q', 'clean')
    for args in refusals.values():
        run(*args, client=True, error=128)
        assert not (root / 'bad').exists() and not run('-C', 'clean', 'for-each-ref')
    print('missing objects, unsupported options and unprotected vcs refused')
    pushes = {
        'good': (['--atomic', '--force-with-lease=refs/heads/main:', '--progress'], 0),
        'partial': ([], 1),
        'incomplete': ([], 128),
        'mixed': (['--atomic'], 128),
        'duplicate': ([], 128),
        'preview': (['--dry-run'], 0),
        'decline': (['--atomic'], 128),
        'decline-cas': (['--force-with-lease=refs/heads/main:'], 128),
    }
    for name, (options, code) in pushes.items():
        seen.write_text('')
        run('-C', 'source', 'remote', 'add', name, 'sample::' + name)
        run('-C', 'source', 'push', *options, name, 'main', 'topic', client=True, error=code)
        log = seen.read_text()
        refs = run('-C', 'source', 'for-each-ref', '--format=%(objectname)', 'refs/remotes/' + name)
        if name == 'good':
            assert refs == main + b'\n' + topic and log.count('push ') == 2
            assert 'option atomic true' in log and 'option cas refs/heads/main:' + '0' * 40 in log
        elif name == 'partial':
            assert refs == main
        else:
            assert not refs
            if name.startswith('decline') or name == 'preview':
                assert 'push ' not in log
        print('push', name, code, 'tracking verified', flush=True)
    existing = {
        'advance': (['--force-with-lease=main:' + topic.decode()], 'main', 0),
        'stale': (['--force-with-lease=main:' + main.decode()], 'main', 1),
        'delete': ([], ':refs/heads/main', 0),
    }
    for name, (options, spec, code) in existing.items():
        seen.write_text('')
        run('-C', 'source', 'push', *options, 'sample::' + name, spec, client=True, error=code)
        log = seen.read_text()
        if name == 'advance':
            assert 'option cas refs/heads/main:' + topic.decode() in log and main.decode() + ':refs/heads/main' in log
        elif name == 'stale':
            assert 'push ' not in log
        else:
            assert 'push :refs/heads/main' in log
        print('push', name, code, 'verified')
    run('init', '-q', 'parent')
    run('-C', 'parent', 'config', '-f', '.gitmodules', 'submodule.child.path', 'child')
    run('-C', 'parent', 'config', '-f', '.gitmodules', 'submodule.child.url', 'sample::good')
    run('-C', 'parent', 'add', '.gitmodules')
    run('-C', 'parent', 'update-index', '--add', '--cacheinfo', '160000,' + main.decode() + ',child')
    run('-C', 'parent', 'commit', '-qm', 'child')
    policies = {
        'default': [],
        'user': ['-c', 'protocol.sample.allow=user'],
        'always': ['-c', 'protocol.sample.allow=always'],
    }
    for label, flags in policies.items():
        seen.unlink(missing_ok=True)
        r = sp.run([cli, *flags, 'clone', '--recurse-submodules', 'parent', 'sub-' + label],
                   cwd=root, env=env, capture_output=True, timeout=15)
        assert r.returncode > 0 and not seen.exists() and b'helper' in r.stderr, (label, r.stderr[:300])
        print('submodule', label, 'helper not started')
    run('-C', 'source', 'config', 'uploadpack.advertiseBundleURIs', 'true')
    run('-C', 'source', 'config', 'bundle.version', '1')
    run('-C', 'source', 'config', 'bundle.mode', 'all')
    offers = {
        'server-bundle': 'sample::good',
    }
    for label, url in offers.items():
        run('-C', 'source', 'config', 'bundle.x.uri', url)
        trace = root / 'trace'
        env['GIT_TRACE_PACKET'] = str(trace)
        run('-c', 'transfer.bundleURI=true', 'clone', (root / 'source').as_uri(), label, client=True)
        assert 'clone< bundle.x.uri=' + url in trace.read_text() and not seen.exists()
        assert run('-C', label, 'rev-parse', 'HEAD') == main
        print(label, 'advertisement received, helper not started')


if __name__ == '__main__':
    if sys.argv[1] == '--helper':
        helper(sys.argv[2])
    else:
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve())
