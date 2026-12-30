"""Compare hook job diagnostics byte for byte, including warnings before failure."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo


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


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    check(args.upstream.resolve(), args.fori.resolve(), args.kind)
    print(args.kind, len(VALUES)*4, 'exact job diagnostics without hook launches')
