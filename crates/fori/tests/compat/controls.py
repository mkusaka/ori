#!/usr/bin/env python3
"""Run each mutation in a separate executable, against a real upstream."""
import argparse
import os
import subprocess
from unittest.mock import patch
from pathlib import Path
import shlex
import sys
import tempfile

from run import binary, compare, cases


PROGRAM = '''import hashlib, os, subprocess, sys
from pathlib import Path
args = sys.argv[1:]
if change == 'hook':
    args = ['-c','core.hooksPath=/dev/null'] + args
if change.startswith('unsupported'):
    if change.endswith('stdout'):
        print('partial answer')
    if change.endswith('dirty'):
        Path('.git/index.lock').touch()
    if change.endswith('touch'):
        os.utime('.git/HEAD',(1000000000,1000000000))
    sys.exit('not supported by fori yet: control')
if change == 'hook-env':
    os.environ['EXTRA_HOOK_VARIABLE'] = 'unexpected'
p = subprocess.run([git,*args],capture_output=True)
out,err = p.stdout,p.stderr
if change == 'diagnostic':
    err = b'changed diagnostic'
elif change == 'quiet':
    err = b''
elif change == 'child':
    err = err.replace(b'pre-commit',b'pre-commix')
elif change == 'summary':
    out = b'new summary'
elif change == 'no-summary':
    out = b''
elif change == 'tmp-extra':
    Path('.git/objects/pack/tmp_pack_ABC123').touch()
elif change == 'tmp-clean':
    for path in Path('.git/objects/pack').glob('tmp_pack_*'):
        path.unlink()
sys.stderr.buffer.write(err)
if change == 'stdout':
    out = bytes([out[0]^1])+out[1:]
elif change == 'table-log':
    subprocess.run([git,'reflog','delete','HEAD@{0}'],check=True)
elif change == 'reflog':
    log = Path('.git/logs/HEAD')
    log.write_bytes(b''.join(log.read_bytes().splitlines(True)[:-1]))
elif change in ('rename-ctime', 'rename-mtime') and 'mv' in args:
    index = Path('.git/index')
    body = bytearray(index.read_bytes()[:-20])
    # Change only one nanosecond in the first entry, with a valid checksum.
    body[19 if change == 'rename-ctime' else 27] ^= 1
    index.write_bytes(body + hashlib.sha1(body).digest())
elif change == 'stat':
    index = Path('.git/index')
    body = index.read_bytes()[:-20]
    body = body[:12]+bytes(24)+body[36:]
    index.write_bytes(body+hashlib.sha1(body).digest())
elif change in ('zero-size', 'missing-smudge') and args[0] == 'mv' and '-nf' not in args:
    index = Path('.git/index')
    body = bytearray(index.read_bytes()[:-20])
    path, before, after = ((b'out/a', 2, 0) if change == 'zero-size' else (b'new/dir/sibling', 0, 7))
    # SHA-1 v2: cached size, object ID and flags immediately precede the path.
    offset = body.index(path + bytes(1)) - (4 + 20 + 2)
    assert int.from_bytes(body[offset:offset+4], 'big') == before
    body[offset:offset+4] = after.to_bytes(4, 'big')
    index.write_bytes(body + hashlib.sha1(body).digest())
elif change == 'lock':
    Path('.git/index.lock').touch()
elif change == 'object':
    oid = subprocess.check_output([git,'rev-parse',':a']).strip().decode()
    (Path('.git/objects')/oid[:2]/oid[2:]).unlink()
elif change == 'unreachable':
    subprocess.run([git,'hash-object','-w','--stdin'],input=b'unreferenced',stdout=subprocess.DEVNULL,check=True)
elif change == 'orphan':
    (Path('.git/objects/pack')/('pack-'+'a'*40+'.pack')).write_bytes(b'orphan')
elif change == 'unlink':
    alias = Path('alias')
    payload = alias.read_bytes()
    alias.unlink()
    alias.write_bytes(payload)
elif change == 'symlink':
    Path('link').symlink_to('absent')
elif change == 'mode':
    Path('a').chmod(0o755)
sys.stdout.buffer.write(out)
sys.exit(42 if change=='exit' else p.returncode)
'''


def linked_files(r):
    import os
    r.write('file',b'same content')
    os.link(r.root/'file',r.root/'alias')
    yield ('status','--porcelain=v2','-z'), b''


def harness_controls(git):
    import faults
    import io_errors
    import sequences

    with tempfile.TemporaryDirectory() as td:
        install = Path(td)/'fori-work/upstream-install'
        (install/'bin').mkdir(parents=True)
        (install/'bin/git').symlink_to(git)
        env = dict(os.environ, HOME=td, RUNNER_TEMP=td, GIT_EXEC_PATH=str(install/'libexec/git-core'))

        root = Path(__file__).resolve().parents[4]

        def verify(cwd=root):
            return subprocess.run(['bash', root/'crates/fori/ci/upstream.sh', '--verify'],
                                  cwd=cwd, env=env, capture_output=True)

        assert b'helper directory' in verify().stderr
        helpers = install/'libexec/git-core'
        helpers.mkdir(parents=True)
        for helper in ('git-submodule', 'git-http-backend'):
            (helpers/helper).symlink_to(git)
        assert b'missing its info template' in verify().stderr
        template = install/'share/git-core/templates/info/exclude'
        template.parent.mkdir(parents=True)
        template.touch()
        if sys.platform == 'darwin':
            installed = Path(subprocess.check_output([git, '--exec-path'], text=True).strip())
            (helpers/'git-remote-http').symlink_to(installed/'git-remote-http')
        result = verify()
        assert result.returncode == 0, result.stderr
        # A script is rejected by the Mach-O guard before its version can be checked.
        upstream = Path(td)/'compat/upstream'
        upstream.mkdir(parents=True)
        (upstream/'mac_libraries.py').symlink_to(root/'compat/upstream/mac_libraries.py')
        version = subprocess.check_output([git, 'version'], text=True).strip().split()[-1]
        for wrong in ('0.0.0', version + '1', version[:-1]):
            (upstream/'BASE').write_text('tag=' + shlex.quote('v' + wrong) + '\n')
            rejected = verify(td)
            expected = f'Expected Git {wrong}, got git version {version}'.encode()
            assert rejected.returncode != 0 and expected in rejected.stderr, rejected.stderr

    unlink = ('unlink', 1, 'object')
    rmdir = ('rmdir', 1, 'fanout')
    assert io_errors.descriptor_free('prune-loose', [unlink, rmdir])
    assert not io_errors.descriptor_free('prune-loose', [rmdir])
    assert not io_errors.descriptor_free('prune-loose', [unlink, ('write', 1, 'file')])
    assert not io_errors.descriptor_free('multi-pick', [unlink])
    assert io_errors.descriptor_free('apply-link', [('rename', 1, 'pointer')])
    assert not io_errors.descriptor_free('apply-link', [('rename', 1, 'other')])

    # A successful shell is not evidence that the writer was still interposed.
    with tempfile.TemporaryDirectory() as td, patch('subprocess.run', return_value=subprocess.CompletedProcess([], 0)):
        trace = {'DYLD_INSERT_LIBRARIES': 'probe'}
        for writer, missing in [('push', 'receiver object link'), ('external-diff', 'external diff input write')]:
            try:
                io_errors.run(trace, Path(td), Path(td), [], {}, b'', None, writer)
            except RuntimeError as exc:
                assert missing in str(exc)
            else:
                raise AssertionError(f'accepted untraced {writer}')

    module = [('write', 1, '.gitmodules.lock'), ('write', 2, 'sub/two'),
              ('write', 3, '.git/modules/sub/index.lock'), ('write', 4, '.git/index.lock')]
    io_errors.check_module_add(module)
    for i in range(len(module)):
        try:
            io_errors.check_module_add(module[:i] + module[i+1:] + [('close', 1, module[i][2])])
        except RuntimeError as exc:
            assert exc.args[0][1] == [module[i][2]]
        else:
            raise AssertionError('accepted a partially traced submodule add')

    os.environ['FORI_GIT'] = str(git)
    opts = argparse.Namespace(upstream=git, fori=git, io_errors=False, probe=False)
    replay = ('sparse-set', 'multi-pick', 'rebase-ff', 'merge-driver', 'merge-pending', 'quiltimport', 'am-apply')
    for writer in (*replay, *getattr(faults.writers, 'STASH_POP', ())):
        with patch('os.utime', wraps=os.utime) as touch:
            faults.effect_trial(opts, writer, probe=True)
        aged = {Path(call.args[0]).name for call in touch.call_args_list
                if call.args[1:] == ((1000000000, 1000000000),)}
        expected = {'one'} if writer == 'am-apply' else {'one', 'two'}
        assert expected <= aged and (writer != 'sparse-set' or 'file' in aged), writer
    for writer in replay:
        opts.effects = [writer]
        missed = RuntimeError(('missed kill', ('openat', 138)))
        for fresh, result, status in [('openat', None, 0), ('openat', missed, 1), ('rename', None, 1)]:
            trials = [[('openat', 138)], missed, [(fresh, 137)], result]
            with patch.object(faults, 'effect_trial', side_effect=trials) as trial, patch('builtins.print'):
                assert faults.effects(opts) == status
                if not status:
                    assert trial.call_args.args[-1] == ('openat', 137)
    with tempfile.TemporaryDirectory() as td:
        repo = argparse.Namespace(base=Path(td))
        path = repo.base/'a'
        path.touch()
        os.utime(path, (10, 10))
        with patch('time.time_ns', return_value=10_990_000_000), patch('time.sleep') as pause:
            for cmd in ('merge-recursive-theirs', 'status'):
                sequences.pair_clock([repo], {'tree': '.', 'args': [cmd]})
                pause.assert_called_once()
                pause.reset_mock()
            os.utime(path, (9, 9))
            sequences.pair_clock([repo], {'tree': '.', 'args': ['status']})
            pause.assert_not_called()

    opts.trials = 3
    for outcome in (True, False):
        with patch.object(faults, 'attempt', side_effect=[False] * 3 + [outcome]) as attempt:
            try:
                assert faults.timed_kills(opts, faults.random.Random(42)) == 1 and outcome
            except SystemExit as error:
                assert not outcome and 'no timed kill' in str(error)
            delays = [call.kwargs['delay'] for call in attempt.call_args_list]
            assert delays[3] == min(delays[:3]) / 2
    print('PASS installation, descriptor-free, non-racy writer and bounded replay controls')


def result_controls(git):
    import json
    import zipfile
    from results import load, review
    from run import Repo, files_only_gap, rename_command, wait_for_rename
    from scenarios import step

    assert rename_command(('mv', 'a', 'b'))
    assert rename_command(('-C', 'dir', '-c', 'color.ui=bad', 'mv', 'a', 'b'))
    assert not rename_command(('commit', '-m', 'mv'))
    assert not rename_command(('-C', 'mv', 'status'))
    # The second side alone can still be in the source entry's ctime second.
    old = dict(cached=(6, 9, 5), disk=(6, 9, 5))
    fresh = dict(cached=(7, 1, 5), disk=(7, 1, 5))
    with patch('run.time.time_ns', return_value=7_750_000_000), patch('run.time.sleep') as sleep:
        wait_for_rename([old, dict(fresh, disk=(7, 1, 4))])
        sleep.assert_not_called()
        wait_for_rename([old, fresh])
        sleep.assert_called_once_with(0.26)

    def broken(repo):
        yield step('version')
        raise AssertionError('post-command assertion')

    def trial(scenario, kind='sha1-files'):
        with tempfile.TemporaryDirectory() as directory:
            row = dict(kind=kind, scenario='first')
            result, detail = compare(Path(directory), git, git, kind, scenario, row)
            return dict(row, result=result, detail=detail)

    # Check the pin at each replacement without depending on inode reuse or clock resolution.
    with tempfile.TemporaryDirectory() as directory:
        repo = Repo(Path(directory), git, 'sha256-reftable')
        conflict = repo.root / 'conflict'
        opened = []
        original = Path.open

        def observe(path, *args, **kwargs):
            stream = original(path, *args, **kwargs)
            if path == conflict:
                opened.append(stream)
            return stream

        with patch.object(Path, 'open', observe):
            for args, data in cases['checkout-index.stage-cycle'](repo):
                if conflict.exists():
                    assert any(not f.closed and os.path.samestat(os.fstat(f.fileno()), conflict.stat()) for f in opened)
                repo.setup(*args, data=data)
        assert opened and all(f.closed for f in opened)

    row = trial(broken)
    assert row['result'] == 'failed' and 'post-command assertion' in row['detail']
    assert row['steps'] == 1 and set(row['fsck']) == {'upstream', 'candidate'}
    assert review([row], 'sha1-files', '^first$') == 1
    call = Repo.call

    def interrupted(repo, tool, args, data=b''):
        if args[0] == 'fsck' and repo.base.name == 'client-a':
            raise TimeoutError('observer timeout')
        if args[0] == 'version':
            return -15, b'', b''
        return call(repo, tool, args, data)

    with patch.object(Repo, 'call', interrupted):
        row = trial(lambda repo: iter([step('version')]))
    assert row['result'] == 'failed' and 'observer timeout' in row['detail']
    assert row['detail'].count('terminated by signal 15') == 2 and 'candidate' in row['fsck']
    def killed_check(repo, tool, args, data=b''):
        if args[0] == 'fsck':
            return -9, b'', b''
        return call(repo, tool, args, data)

    with patch.object(Repo, 'call', killed_check):
        killed = trial(lambda repo: iter([step('version')]))
    assert killed['result'] == 'failed' and killed['detail'].count('fsck terminated by signal 9') == 2
    kind = 'sha1-reftable'
    assert files_only_gap(kind, 'names.pack-missing-tip')
    assert not files_only_gap('sha1-files', 'names.pack-missing-tip')
    assert not files_only_gap(kind, 'names.pack-missing-tip-extra')
    gap = trial(cases['checkout.null-head'], kind)
    assert gap['result'] == 'not exercised' and not gap['steps']
    gap['scenario'] = 'checkout.null-head'
    assert review([gap], kind, r'^checkout\.null-head$', self_test=True) == 0

    def path_length(repo):
        yield step('hash-object', '--stdin', data=str(len(repo.base.as_uri())).encode())

    good = trial(path_length)
    assert good['result'] == 'equal' and good['steps'] == 1
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / 'compat.zip'
        with zipfile.ZipFile(path, 'w') as archive:
            archive.writestr('run.json', json.dumps([good]))
        assert review(load(path), 'sha1-files', '^first$', self_test=True) == 0
        with zipfile.ZipFile(path, 'w') as archive:
            archive.writestr('other.json', json.dumps([good]))
        try:
            load(path)
        except ValueError as exc:
            assert 'run.json' in str(exc)
        else:
            raise AssertionError('archive without run.json accepted')
    check = good['fsck']['upstream']
    # Corrupt fixtures may deliberately give both observers the same positive exit.
    damaged = dict(check, exit=2, stderr='missing object')
    assert review([dict(good, fsck=dict(upstream=damaged, candidate=damaged))], 'sha1-files', '^first$') == 0
    mismatch = dict(upstream=check, candidate=dict(check, stderr='extra'))
    for rows in ([], [good, good], [dict(good, kind=kind)], [dict(good, steps=0)],
                 [dict(good, result='not exercised', steps=0)], [dict(good, fsck=killed['fsck'])],
                 [dict(good, result='not supported')], [dict(good, result='unknown')],
                 [dict(good, fsck=mismatch)], [dict(good, fsck=dict(upstream=check))]):
        try:
            review(rows, 'sha1-files', '^first$', self_test=True)
        except ValueError:
            continue
        raise AssertionError('incomplete compatibility evidence accepted')
    print('PASS paired commands, post-failure checks and compatibility evidence')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    git = parser.parse_args().upstream
    harness_controls(git)
    result_controls(git)
    return mutation_controls(git)


def mutation_controls(git):
    failed = False
    for change, wanted in [('stdout','stdout'),('exit','exit'),('reflog','logs/HEAD'),
                           ('table-log','reftable/'),('stat','stat'),('hook','events'),('lock','index.lock'),
                           ('rename-ctime',"'stat'[0]"), ('rename-mtime',"'stat'[1]"),
                           ('zero-size','metadata'),
                           ('missing-smudge','metadata'),
                           ('object','objects'),('mode','repo/a'),('unsupported-dirty','index.lock'),
                           ('unreachable','objects'),('orphan','pack-'),('symlink','repo/link'),
                           ('hook-env','events'),('unsupported-touch','identity'),('unlink','hardlinks'),
                           ('diagnostic','cat-file'),('quiet','stderr'),('child','stderr'),
                           ('summary','commit'),('no-summary','stdout'),('tmp-extra','tmp_pack_'),
                           ('tmp-clean',''),('unsupported-stdout','unsupported wrote stdout'),
                           ('unsupported','not supported')]:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            wrapper = base/'client'
            script = f'git={git!r}\nchange={change!r}\n'+PROGRAM
            # macOS system Python otherwise writes bytecode into the candidate's temporary HOME.
            wrapper.write_text('#!/bin/sh\nexec '+shlex.join([sys.executable,'-B','-c',script])+' "$@"\n')
            wrapper.chmod(0o755)
            scenario = {'mode':'status.empty','hook':'hook.pre-commit','hook-env':'hook.pre-commit',
                        'object':'add.seed','stat':'add.seed','child':'hook.pre-commit',
                        'rename-ctime':'ordinary.advice-color-default-config',
                        'rename-mtime':'ordinary.advice-color-default-config',
                        'zero-size':'ordinary.batch-options',
                        'missing-smudge':'nested.move-parent',
                        'diagnostic':'cat-file.unknown','quiet':'cat-file.unknown',
                        'summary':'commit.seed','no-summary':'commit.seed',
                        'tmp-extra':'index-pack.truncated','tmp-clean':'index-pack.truncated'
                        }.get(change,'rev-parse.seed')
            fixture = linked_files if change=='unlink' else cases[scenario]
            kind = 'sha256-reftable' if change=='table-log' else 'sha1-files'
            result,detail = compare(base,git,str(wrapper),kind,fixture)
            expected = {'unsupported':'not supported','diagnostic':'equal, other wording',
                        'summary':'equal, other wording','tmp-clean':'equal'}.get(change,'different')
            ok = result == expected and wanted in detail
            print(change,'detected' if ok else 'FAILED',detail)
            failed |= not ok
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
