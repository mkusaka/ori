"""Compare hook job diagnostics byte for byte, including warnings before failure."""
import argparse
import os
import sys
from pathlib import Path
from subprocess import PIPE, Popen
from tempfile import TemporaryDirectory

from run import Repo
from scenarios import cases as scenarios
from scenarios.transfer import hook_group_warnings, upstream_peer


# strtoimax overflow precedes the suffix check. Scaling and narrowing follow it.
VALUES = (
    ('9223372036854775808', True),
    ('-9223372036854775809', True),
    ('0x10000000000000000', True),
    ('01000000000000000000000', True),
    ('9223372036854775808x', True),
    ('9223372036854775807x', False),
    ('9007199254740992k', True),
    ('-9223372036854775808g', True),
    ('2147483648', True),
    ('-2147483649', True),
    ('2g', True),
    ('08', False),
    ('', False),
)


def check(git, candidate, kind):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        r.cwd = r.base
        r.env['GIT_CONFIG_GLOBAL'] = str(r.write('global', b'[hook "record"]\n event = pre-push\n command = touch seen\n'))
        for value, overflow in VALUES:
            for key in ('hook.jobs', 'hook.pre-push.jobs', '-j', '--jobs'):
                if key.startswith('hook.'):
                    args = ['-c', key+'='+value, 'hook', 'run', 'pre-push']
                    code = 128
                    reason = b'out of range' if overflow else b'invalid unit'
                else:
                    args = ['hook', 'run', key, value, 'pre-push']
                    code = 129
                    reason = b'not in range' if overflow else b'expects'
                expected = r.call(git, args)
                assert expected[:2] == (code, b'') and reason in expected[2], (args, expected)
                assert not (r.base/'seen').exists()
                actual = r.call(candidate, args)
                assert actual == expected, (args, expected, actual)
                assert not (r.base/'seen').exists()
        r.cwd = r.root
        r.setup('fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


def warnings(git, candidate, kind):
    # Do not normalize diagnostics: distinct invalid declarations may have
    # identical text, and configuration names and values are byte strings.
    cases = (
        ([(b'hook.jobs', b'bad')], 1),
        ([(b'hook.jobs', b'bad')]*2, 2),
        ([(b'hook.jobs', b'bad'), (b'hook.jobs', b'1')], 1),
        ([(b'hook.jobs', b'0'), (b'hook.pre-push.jobs', b'-2')], 2),
        ([(b'hook.jobs', b'\xff')], 1),
        ([(b'hook.reader.parallel', b'\xfe')], 1),
        ([(b'hook.\xff.jobs', b'bad')], 1),
        ([(b'hook.\xff.parallel', b'bad')], 1),
        ([(b'hook.\xff.command', b'true'), (b'hook.\xff.jobs', b'2')], 1),
        ([(b'hook.\xff.enabled', b'false'), (b'hook.\xff.event', b'pre-push')], 1),
        ([(b'hook.\xff.event', b'\xff'), (b'hook.\xff.command', b'true')], 1),
        ([(b'hook.jobs', b'bad'), (b'hook.reader.parallel', b'maybe'),
          (b'hook.pre-push.jobs', b'0'), (b'hook.reader.parallel', b'maybe')], 4),
    )
    for settings, count in cases:
        expected = None
        for tool in (git, candidate):
            with TemporaryDirectory() as directory:
                r = Repo(Path(directory), git, kind)
                upstream_peer(r)
                for key, value in settings:
                    r.setup('config', '--add', key, value)
                results = []
                for args in (['push', '--porcelain', 'origin', 'main:topic', 'main:second'],
                             ['push', '--no-verify', '--porcelain', 'origin', ':topic'],
                             ['send-pack', '--remote=origin', '--helper-status', '../peer', ':second']):
                    result = r.call(tool, args)
                    assert result[0] == 0 and result[2].count(b'warning: ') == count, (settings, args, result)
                    results.append(result)
                if expected is None:
                    expected = results
                else:
                    assert results == expected, (settings, expected, results)
                assert not r.setup('for-each-ref', 'refs/remotes/')
                assert not r.setup('-C', '../peer', 'for-each-ref')
                for repo in ('.', '../peer'):
                    r.setup('-C', repo, 'fsck', '--strict')
                assert not list(r.base.rglob('*.lock'))
    # Explicit job overrides warn per invocation, independently of the
    # configuration scan. Invalid UTF-8 in a friendly name is still data.
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        r.setup('config', b'hook.\xff.event', 'pre-push')
        r.setup('config', b'hook.\xff.command', 'true')
        for jobs in (1, 2, 3):
            args = ['hook', 'run', '-j'+str(jobs), 'pre-push']
            expected = r.call(git, args)
            assert expected[:2] == (0, b'') and (b"hook '\xff'" in expected[2]) == (jobs > 1), expected
            actual = r.call(candidate, args)
            assert actual == expected, (args, expected, actual)
        r.setup('fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))
    print(kind, len(cases)*3+3, 'exact hook warning sequences')


def fanout_warning(r, case):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', 'bad')
    r.setup('config', 'hook.reference-transaction.jobs', '33')
    # The entry count triggers the push fan-out check. Only one registration
    # survives, so no large process pool is needed.
    with (r.root/'.git/config').open('ab') as config:
        config.write(b'[hook "reader"]\n command = true\n parallel = true\n')
        config.write(b' event = reference-transaction\n'*32)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\ntouch unexpected\nexit 1\n').chmod(0o644)
    end = b'exit 1' if case == 'veto' else b'exit 0'
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho begin >&2\ncat >/dev/null\n'+end+b'\n').chmod(0o755)
    args = ['push', '--porcelain']
    if case in ('unmapped', 'skip'):
        args.append('--no-verify')
    if case == 'dry':
        args.append('--dry-run')
    if case == 'quiet-advice':
        r.setup('config', 'advice.ignoredHook', 'false')
    target = 'refs/other/free' if case == 'unmapped' else 'refs/heads/topic'
    yield (*args, 'origin', 'main:'+target), b''
    assert not (r.root/'unexpected').exists()
    tip = r.setup('rev-parse', 'main') if case not in ('veto', 'dry') else b''
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', target) == tip
    assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/') == (b'' if case == 'unmapped' else tip)
    r.setup('-C', '../peer', 'fsck', '--strict')


def groups(git, candidate, kind):
    # The paired runner checks state. Pin literal count and placement here,
    # especially advice relative to pre-push and the individual group errors.
    checks = 0
    for setup, cases in (
            (hook_group_warnings, ('pair', 'single', 'repeat', 'nested', 'urls', 'mixed', 'duplicate',
                                   'ignored', 'ref', 'both', 'advice', 'unverified', 'no-track', 'veto', 'early', 'late')),
            (fanout_warning, ('mapped', 'unmapped', 'veto', 'dry', 'skip', 'quiet-advice'))):
        for case in cases:
            results = []
            for tool in (git, candidate):
                with TemporaryDirectory() as directory:
                    r = Repo(Path(directory), git, kind)
                    steps = setup(r, case)
                    args, data = next(steps)
                    result = r.call(tool, args, data)
                    assert next(steps, None) is None
                    results.append(result)
                    r.setup('fsck', '--strict')
                    assert not list(r.base.rglob('*.lock'))
            expected, actual = results
            assert expected == actual, (case, expected, actual)
            if setup == fanout_warning:
                count = 0 if case == 'unmapped' else 1
                hints = 2 if case in ('mapped', 'skip') else 0
            else:
                count = {'single': 1, 'urls': 1, 'nested': 3, 'duplicate': 4, 'no-track': 1}.get(case, 2)
                hints = {'ignored': 4, 'ref': 4, 'both': 8}.get(case, 0)
            assert expected[2].count(b'warning: ') == count and expected[2].count(b'hint: ') == hints, (case, expected)
            checks += 1
    print(kind, checks, 'exact group and fan-out hook diagnostics')


def paths(git, candidate, kind):
    # These comparisons must not normalize the dispatch directory or decode stderr.
    checks = 0
    for name, setup in scenarios.items():
        if not name.startswith(('hook.input-path-', 'hook.ignored-path-')):
            continue
        results = []
        for tool in (git, candidate):
            with TemporaryDirectory() as directory:
                r = Repo(Path(directory), git, kind)
                steps = setup(r)
                args, data = next(steps)
                results.append(r.call(tool, args, data))
                assert next(steps, None) is None
        expected, actual = results
        assert expected == actual, (name, expected, actual)
        code, out, err = actual
        controls = ('-reset', '-replace', '-missing', '-ignore', '-disabled')
        if name.startswith('hook.input-path-') and not name.endswith(controls):
            assert code == 128 and not out and err.startswith(b"fatal: could not open '"), (name, actual)
        if name.startswith('hook.ignored-path-'):
            # Only run loads default advice settings. Both commands honor GIT_ADVICE.
            case = name.removeprefix('hook.ignored-path-')
            hints = {'quiet': 0, 'off': 0, 'run-disabled': 0, 'invalid': 0, 'absent': 0,
                     'newline': 3, 'blank': 4}.get(case, 2)
            assert err.count(b'hint:') == hints, (name, actual)
            if case == 'invalid':
                assert code == 128 and not out and b'GIT_ADVICE' in err, actual
            elif case == 'absent':
                assert actual == (0, b'reader\n', b''), actual
        checks += 1
    assert checks == 30, checks

    # Missing byte names need not be creatable on the host filesystem.
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        for cwd in (r.root, r.base):
            r.cwd = cwd
            for jobs in ('-j1', '-j2'):
                for path in (b'missing-\xff', b"./missing 'file'\xfe", b'gone\n\xff'):
                    args = ['-c', 'hook.reader.event=pre-push', '-c', 'hook.reader.parallel=true',
                            '-c', 'hook.reader.command=touch seen', 'hook', 'run', jobs,
                            b'--to-stdin='+path, 'pre-push']
                    expected, actual = (r.call(tool, args) for tool in (git, candidate))
                    assert expected == actual and actual[:2] == (128, b''), (path, expected, actual)
                    assert path in actual[2] and not (r.cwd/'seen').exists(), (path, actual)
                    checks += 1
    print(kind, checks, 'exact hook path diagnostics')


def compare_step(git, candidate, kind, name):
    results = []
    for tool in (git, candidate):
        with TemporaryDirectory() as directory:
            r = Repo(Path(directory), git, kind)
            steps = scenarios[name](r)
            args, data = next(steps)
            results.append(r.call(tool, args, data))
            assert next(steps, None) is None
            assert not list(r.base.rglob('*.lock'))
    expected, actual = results
    assert expected == actual, (name, expected, actual)
    return actual


def byte_events(git, candidate, kind):
    checks = 0
    for name in scenarios:
        if not name.startswith('hook.byte-list-'):
            continue
        case = name.removeprefix('hook.byte-list-')
        code, out, err = compare_step(git, candidate, kind, name)
        if case in ('absent', 'reset', 'negate'):
            assert code == 1 and not out and b"'task-\xff'" in err, (case, err)
        elif case == 'incomplete':
            assert code == 128 and not out and b'hook.cli.command' in err, err
        else:
            expected = {
                'plain': b'local\n', 'lines': b'local\tlocal\n',
                'command': b'command\tcli\0', 'both': b'local\tlocal\0command\tcli\0',
                'outside': b'global\tglobal\0', 'outside-command': b'global\tglobal\0',
                'raw-name': b'local\tlocal\0command\tname-\x80\0',
                'disabled': b'local\tdisabled\tlocal\0',
                'event-disabled': b'local\tevent-disabled\tlocal\0',
                'reassign': b'command\tlocal\0',
            }.get(case, b'local\tlocal\0')
            assert (code, out, err) == (0, expected, b''), (case, code, out, err)
        checks += 1
    assert checks == 20, checks
    print(kind, checks, 'exact byte event listings')
    if not sys.platform.startswith('linux'):
        return
    # Some filesystems reject non-UTF-8 names. Require the actual hookdir on Linux.
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        event = b'task-\xff'
        path = r.root/'.git/hooks'/os.fsdecode(event)
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(b'#!/bin/sh\ntouch seen\n')
        args = ['-c', b'hook.first.event='+event, '-c', 'hook.first.command=touch seen',
                'hook', 'list', '--allow-unknown-hook-name', '--show-scope', '-z', event]
        for mode in (0o755, 0o644):
            path.chmod(mode)
            expected, actual = (r.call(tool, args) for tool in (git, candidate))
            assert expected == actual, (mode, expected, actual)
            code, out, err = actual
            assert code == 0 and out.startswith(b'command\tfirst\0')
            if mode == 0o755:
                assert out.endswith(b'hook from hookdir\0') and not err
            else:
                assert out == b'command\tfirst\0' and event in err
            assert not (r.root/'seen').exists()
        print(kind, 'executable and ignored byte hook paths')


def transport_colours(git, candidate, kind):
    checks = 0
    for name in scenarios:
        if not name.startswith('push.transport-colour-'):
            continue
        case = name.removeprefix('push.transport-colour-')
        code, out, err = compare_step(git, candidate, kind, name)
        group = case.startswith('group')
        assert out == (b'Pushing to origin\nPushing to second\n' if group else b''), (name, out)
        count = 2 if group else 1
        if case in ('bare', 'bare-reset', 'group-bare', 'missing-first', 'boolean'):
            assert code == (1 if group else 128) and err.count(b'fatal:') == count, (name, code, err)
        else:
            assert code == 1 and err.count(b'error: invalid color value: bad\n') == count, (name, code, err)
            assert err.count(b"failed to push some refs to '../peer'") == count, (name, err)
        checks += 1
    assert checks == 21, checks

    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        upstream_peer(r)
        r.write('receiver', b'#!/bin/sh\necho call >>calls\nexec git-receive-pack "$@"\n').chmod(0o755)
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho ran >>seen\ncat >/dev/null\n').chmod(0o755)
        for url in (b'../peer', b'../missing-\xff'):
            for value in (b'bad-\xfe', b'bad\nvalue', b' bad '):
                args = ['-c', 'color.transport=always', '-c', b'color.transport.reset='+value,
                        'push', '-v', '--exec=./receiver', url, 'main:topic']
                expected, actual = (r.call(tool, args) for tool in (git, candidate))
                assert actual == expected and actual[:2] == (1, b''), (args, expected, actual)
                assert actual[2].count(url) == 2 and value in actual[2], actual
                checks += 1
        assert not (r.root/'calls').exists() and not (r.root/'seen').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
    print(kind, checks, 'exact transport color refusals')


def colours(git, candidate, kind):
    checks = 0
    for name in scenarios:
        if not name.startswith(('push.colour-config-', 'send-pack.colour-config-',
                                'push.colour-rejected-', 'send-pack.colour-rejected-')):
            continue
        code, out, err = compare_step(git, candidate, kind, name)
        if '.colour-rejected-' in name:
            assert code == 1 and b'\x1b[' not in out, (name, out, err)
            if name.endswith(('-error', '-both', '-porcelain')):
                assert b'\x1b[34merror:' in err and b'\n\x1b[32m' in err, (name, err)
            if name.endswith(('-transport', '-both', '-send')):
                assert b'\x1b[35m! [rejected]' in err and b'\x1b[1;36m main -> main' in err, (name, err)
        elif name.endswith(('-unknown', '-disabled', '-unused', '-last', '-replaced', '-helper', '-ignored')):
            assert code == 0, (name, err)
        else:
            assert code == 128 and not out and b'fatal:' in err, (name, out, err)
        checks += 1
    assert checks == 27, checks
    print(kind, checks, 'exact push color checks')


def advice(git, candidate, kind):
    checks = 0
    for name in scenarios:
        if not name.startswith(('hook.advice-config-', 'push.advice-config-', 'send-pack.advice-config-')) and name != 'push.advice-reset':
            continue
        actual = compare_step(git, candidate, kind, name)
        code, out, err = actual
        if name == 'push.advice-reset':
            hints = [line for line in err.splitlines() if b'hint:' in line]
            assert code == 1 and hints and all(line.startswith(b'\x1b[34m') and line.endswith(b'\x1b[1;31m')
                                               for line in hints), actual
        elif name.endswith(('-ui', '-unknown', '-custom', '-list')):
            assert code == 0, actual
        elif name.endswith('-usage'):
            assert code == 129, actual
        else:
            assert code == 128 and not out and b'advice' in err, actual
        checks += 1
    assert checks == 34, checks

    # An invalid declaration must win before stdin, even if shadowed later.
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        upstream_peer(r)
        r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 1\n').chmod(0o755)
        for tool in (git, candidate):
            args = [tool, '-c', 'advice.ignoredHook=bad', '-c', 'advice.ignoredHook=false',
                    'send-pack', '--stdin', '--exec=./receiver', '../peer']
            with Popen(args, cwd=r.cwd, env=r.env, stdin=PIPE, stdout=PIPE, stderr=PIPE) as child:
                try:
                    code = child.wait(timeout=10)
                    out, err = child.communicate()
                finally:
                    if child.poll() is None:
                        child.kill()
            assert (code, out, err) == (128, b'', b"fatal: bad boolean config value 'bad' for 'advice.ignoredhook'\n")
            assert not (r.root/'contacted').exists()
    print(kind, checks, 'exact advice checks and refusal before stdin')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--warnings', action='store_true')
    mode.add_argument('--groups', action='store_true')
    mode.add_argument('--paths', action='store_true')
    mode.add_argument('--advice', action='store_true')
    mode.add_argument('--colours', action='store_true')
    mode.add_argument('--transport-colours', action='store_true')
    mode.add_argument('--byte-events', action='store_true')
    args = parser.parse_args()
    if args.byte_events:
        byte_events(args.upstream.resolve(), args.fori.resolve(), args.kind)
    elif args.transport_colours:
        transport_colours(args.upstream.resolve(), args.fori.resolve(), args.kind)
    elif args.colours:
        colours(args.upstream.resolve(), args.fori.resolve(), args.kind)
    elif args.advice:
        advice(args.upstream.resolve(), args.fori.resolve(), args.kind)
    elif args.paths:
        paths(args.upstream.resolve(), args.fori.resolve(), args.kind)
    elif args.groups:
        groups(args.upstream.resolve(), args.fori.resolve(), args.kind)
    elif args.warnings:
        warnings(args.upstream.resolve(), args.fori.resolve(), args.kind)
    else:
        check(args.upstream.resolve(), args.fori.resolve(), args.kind)
        print(args.kind, len(VALUES)*4, 'exact job diagnostics without hook launches')
