"""Compare option negotiation on a single snapshot export to an empty helper."""
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile

from export_branches import DEST


OPTION = b'option push-option '
CONNECT = b'connect git-receive-pack'


def check(root, client, fmt):
    git = Path(os.environ['FORI_GIT']).resolve()
    env = dict(PATH=str(root)+':'+os.environ['PATH'], HOME=str(root), LC_ALL='C', GIT_CONFIG_NOSYSTEM='1',
               GIT_AUTHOR_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid', GIT_COMMITTER_NAME='Test',
               GIT_COMMITTER_EMAIL='test@example.invalid', FORMAT=fmt)
    helper = root/'git-remote-outgoing'
    helper.write_text('#!/bin/sh\nexec python3 -B "$DRIVER" --serve "$2"\n')
    helper.chmod(0o700)
    stream, log, hook = root/'stream', root/'calls', root/'hook'

    def setup(*args, data=None):
        return sp.check_output([git, *args], cwd=root, env=env, input=data, stderr=sp.PIPE, timeout=10)

    init = ['init', '-q', '--object-format='+fmt]
    setup(*init, '-b', 'main', 'source')
    for name in ('base', 'tip'):
        (root/'source/data').write_bytes(name.encode()+b'\ndone\n\x00')
        setup('-C', 'source', 'add', 'data')
        setup('-C', 'source', 'commit', '-qm', name)
        setup('-C', 'source', 'branch', name)
    heads = setup('-C', 'source', 'for-each-ref', 'refs/heads')
    sources = ['main', 'base', 'tip']
    expected = [setup('-C', 'source', 'rev-parse', src).strip()+b' '+dst+b'\n'
                for src, dst in zip(sources, DEST, strict=True)]
    script = root/'source/.git/hooks/pre-push'
    script.write_text('#!/bin/sh\ncat >>"$HOME/hook"\ntest ! -f "$HOME/veto"\n')
    script.chmod(0o700)
    count = 0

    def invoke(tool, mode, values, *, many=False, config=(), flags=()):
        nonlocal count
        count += 1
        remote = 'peer'+str(count)
        prefix = 'refs/remotes/'+remote+'/'
        driver = 'export_branches.py' if many else 'helper_export.py'
        log.write_bytes(b'')
        stream.unlink(missing_ok=True)
        hook.unlink(missing_ok=True)
        args = [tool, '-C', 'source', '-c', 'protocol.outgoing.allow=always',
                '-c', f'remote.{remote}.url=outgoing::{mode}', '-c', f'remote.{remote}.fetch=+refs/heads/*:{prefix}*']
        for setting in config:
            args.extend(['-c', setting])
        args.extend(['push', '--porcelain', *flags])
        for value in values:
            args.extend(['--push-option', value])
        args.append(remote)
        for src, dst in zip(sources, DEST, strict=True):
            args.append(src.encode()+b':'+dst)
            if not many:
                break
        result = sp.run(args, cwd=root, env=dict(env, DRIVER=str(Path(__file__).resolve().with_name(driver))),
                        capture_output=True, timeout=15)
        calls = log.read_bytes().split(b'\n')
        assert calls.count(b'capabilities') == 1 and calls.count(b'list') <= 1, calls
        assert calls.count(b'export') == int(stream.exists()), calls
        assert not any(c.startswith(b'push ') for c in calls), calls
        assert setup('-C', 'source', 'for-each-ref', 'refs/heads') == heads
        assert not setup('-C', 'source', 'for-each-ref', 'refs/internal')
        refs = setup('-C', 'source', 'for-each-ref', '--format=%(objectname) %(refname)', prefix)
        options = [c[len(OPTION):] for c in calls if c.startswith(OPTION)]
        return result, calls, options, refs.replace(prefix.encode(), b'refs/heads/')

    def pair(mode, values, quoted, many=False, config=()):
        outputs = []
        for tool in (git, client):
            result, calls, options, tracked = invoke(tool, mode, values, many=many, config=config)
            denied = mode in ('reject', 'partial')
            assert result.returncode == int(denied), (mode, tool.name, result.stderr[:180], calls)
            assert options == quoted, (mode, options, quoted)
            assert calls.count(b'export') == 1 and calls.count(b'list') == 1, calls
            first = calls.index(OPTION+quoted[0])
            assert calls[first+len(quoted)] == b'export', calls
            if mode in ('fallback', 'reject'):
                assert calls.count(CONNECT) == 2 and calls[first-1] == CONNECT, calls
            else:
                assert CONNECT not in calls and calls[first-1] == b'list', calls
            updates = expected if many else expected[:1]
            assert tracked == b''.join(updates[int(denied):]), (mode, tracked)
            assert len(hook.read_bytes().splitlines()) == len(updates)
            receiver = 'receiver'+str(count)
            setup(*init, '--bare', receiver)
            setup('-C', receiver, 'fast-import', '--quiet', '--done', data=stream.read_bytes())
            refs = setup('-C', receiver, 'for-each-ref', '--format=%(objectname) %(refname)')
            assert refs == b''.join(updates), (mode, refs)
            setup('-C', receiver, 'fsck', '--strict')
            outputs.append(result.stdout)
        if not denied:
            assert outputs[0] == outputs[1], outputs
        print(fmt, mode, len(quoted), 'paired', flush=True)

    values = [b'one', b'two words', b'one', b'']
    pair('plain', values, values)
    pair('fallback', [b' tab\t"\\\r'], [b'" tab\\t\\"\\\\\\r"'])
    pair('plain', [b'\xff'], [b'"\\377"'])
    pair('plain', [b'\xff'], [b'\xff'], config=['core.quotePath=false'])
    pair('reject', [b'only'], [b'only'])
    pair('fallback', values, values, many=True)
    pair('partial', [], [b'first', b'last'], many=True, config=['push.pushOption=first', 'push.pushOption=last'])
    pair('reverse', [b'override'], [b'override'], many=True, config=['push.pushOption=default'])
    if client == git:
        return
    for mode in ('occupied', 'switch', 'marks', 'private', 'unmapped', 'trailing'):
        result, calls, options, refs = invoke(client, mode, [b'withheld'])
        assert result.returncode and not options and not refs and not stream.exists(), (mode, calls, result.stderr[:180])
    for flag in ('--dry-run', '--atomic', '--signed', '--signed=if-asked', '--recurse-submodules=check'):
        result, calls, options, refs = invoke(client, 'plain', [b'withheld'], flags=[flag])
        assert result.returncode and not options and not refs and not stream.exists(), (flag, calls, result.stderr[:180])
    print(fmt, 'eleven ineligible exports withheld options and stream', flush=True)
    for mode in ('declined-value', 'declined-second', 'bad-value', 'cut-value'):
        result, calls, options, refs = invoke(client, mode, [b'private-value', b'second', b'unsent'])
        assert result.returncode and not refs and not stream.exists() and not hook.exists(), (mode, calls)
        assert options == ([b'private-value', b'second'] if mode == 'declined-second' else [b'private-value']), options
        assert b'private-value' not in result.stderr and b'private-reply' not in result.stderr
    veto = root/'veto'
    veto.touch()
    result, calls, options, refs = invoke(client, 'fallback', [b'checked'], many=True)
    assert result.returncode and hook.exists() and options == [b'checked'] and not refs and not stream.exists(), calls
    veto.unlink()
    print(fmt, 'four option failures before hooks and one hook veto before export', flush=True)
    for mode in ('wrong', 'cut', 'extra', 'delayed'):
        result, calls, options, refs = invoke(client, mode, [b'once'])
        assert result.returncode and options == [b'once'] and not refs and calls.count(b'export') == 1, (mode, calls)
    print(fmt, 'four failed reports without tracking or replay', flush=True)
    pair('plain', values, values)


if __name__ == '__main__':
    for algorithm in ('sha1', 'sha256'):
        with tempfile.TemporaryDirectory() as tmp:
            check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm)
