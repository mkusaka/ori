"""Compare hook job diagnostics byte for byte, including warnings before failure."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import upstream_peer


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


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    parser.add_argument('--warnings', action='store_true')
    args = parser.parse_args()
    if args.warnings:
        warnings(args.upstream.resolve(), args.fori.resolve(), args.kind)
    else:
        check(args.upstream.resolve(), args.fori.resolve(), args.kind)
        print(args.kind, len(VALUES)*4, 'exact job diagnostics without hook launches')
