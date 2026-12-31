"""Exercise send-pack with an open producer and a receiver that records contact."""
import argparse
import os
from pathlib import Path
from subprocess import PIPE, Popen
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import upstream_peer


def check(r, client, flags, data, expected):
    # communicate(input=...) would close the writer and hide a read past the error.
    command = [client, 'send-pack', '--stdin', '--exec=./receiver', *flags, '../peer']
    with Popen(command, cwd=r.cwd, env=r.env, stdin=PIPE, stdout=PIPE, stderr=PIPE) as child:
        try:
            child.stdin.write(data)
            child.stdin.flush()
            code = child.wait(timeout=10)
            out, err = child.communicate()
        finally:
            if child.poll() is None:
                child.kill()
    assert (code, out, err) == (128, b'', b"fatal: invalid refspec '"+expected+b"'\n"), (data, code, out, err)
    assert not (r.root/'contacted').exists()


def check_options(r, git, client):
    # Only standalone, usable modes belong in completion. Check the entire
    # ordered line, including required argument suffixes and the separator.
    unsupported = (b'--stateless-rpc', b'--no-exec', b'--no-receive-pack')
    for helper in ('--git-completion-helper', '--git-completion-helper-all'):
        args = ['send-pack', helper]
        code, out, err = r.call(git, args)
        assert code == 0 and not err and out.endswith(b'\n'), (code, out, err)
        words = out[:-1].split(b' ')
        assert all(words.count(word) == 1 for word in unsupported)
        if client != git:
            out = b' '.join(word for word in words if word not in unsupported)+b'\n'
        result = r.call(client, args)
        assert result == (0, out, b''), (args, result)

    # A reset is not an early return: preserve later help on stdout and
    # diagnostics that would otherwise be hidden by the generic usage page.
    code, usage, err = r.call(client, ['send-pack', '-h'])
    assert code == 0 and usage.startswith(b'usage: git send-pack ') and not err
    for clear in ('--no-exec', '--no-receive-pack'):
        start = ['send-pack', '--stdin', '--exec=./receiver', clear]
        for help_flag in ('-h', '--help', '--help-all'):
            result = r.call(client, [*start, help_flag])
            assert result == (0, usage, b''), (help_flag, result)
        for arg in ('--exec', '--receive-pack', '--signed=bad', '--force-with-lease=topic:bad..ref',
                    '--no-exec=x', '--no-receive-pack=x'):
            args = [*start, arg]
            expected = r.call(git, args)
            assert expected[0] in (128, 129) and not expected[1] and expected[2]
            result = r.call(client, args)
            assert result == expected, (args, result, expected)

    # A replacement may follow either spelling, but a final reset must not
    # read the open producer, start the old program or use a default program.
    if client == git:
        return
    r.setup('config', 'remote.origin.receivepack', './receiver')
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ntouch received\nexit 1\n').chmod(0o755)
    for flags in (
            ['--no-exec'],
            ['--no-receive-pack'],
            ['--no-ex'],
            ['--no-rec'],
            ['--no-exec', '--receive-pack=./receiver', '--no-exec'],
            ['--no-receive-pack', '--exec', './receiver', '--no-receive-pack'],
            ['--no-exec', '--no-stdin'],
            ['--no-receive-pack', '--stateless-rpc', '--no-stateless-rpc']):
        args = [client, 'send-pack', '--remote=origin', '--stdin', '--exec=./receiver',
                '../peer', 'main', *flags]
        with Popen(args, cwd=r.cwd, env=r.env, stdin=PIPE, stdout=PIPE, stderr=PIPE) as child:
            try:
                code = child.wait(timeout=10)
                out, err = child.communicate()
            finally:
                if child.poll() is None:
                    child.kill()
        assert code == 129 and not out and err.startswith(b'usage: git send-pack '), (flags, code, out, err)
        assert not (r.root/'contacted').exists() and not (r.root/'../peer/received').exists()


def trial(git, client, kind):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        upstream_peer(r)
        r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 1\n').chmod(0o755)
        valid = b'main:refs/heads/one\r\n'
        for flags, data, expected in (
                ([], b'bad..first\n', b'bad..first'),
                ([], valid+b'\n', b''),
                ([], valid+b'\r\n', b''),
                ([], valid+b'main\r\r\n', b'main?'),
                (['--all'], valid+b'bad..last\n', b'bad..last'),
                (['--mirror'], b'main:refs/heads/*\n', b'main:refs/heads/*'),
                (['--no-stdin', '--stdin'], b'^main:other\n', b'^main:other')):
            check(r, client, flags, data, expected)
        if client != git:
            # Never interpret only part of a binary record as a refspec.
            check(r, client, [], valid+b'main\0:refs/heads/new\n', b'main?:refs/heads/new')
            check(r, client, [], valid+b'main:refs/heads/new\0x\n', b'main:refs/heads/new?x')
            # A read error is not an empty input authorizing a matching push.
            fd = os.open(r.root, os.O_RDONLY)
            try:
                with Popen([client, 'send-pack', '--stdin', '--exec=./receiver', '../peer'],
                           cwd=r.cwd, env=r.env, stdin=fd, stdout=PIPE, stderr=PIPE) as child:
                    out, err = child.communicate(timeout=10)
                    assert child.returncode == 128 and not out and b'stdin' in err, (out, err)
            finally:
                os.close(fd)
        check_options(r, git, client)
        assert not (r.root/'contacted').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
        assert not r.setup('for-each-ref', 'refs/remotes')
        r.setup('fsck', '--strict')
        r.setup('-C', '../peer', 'fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    trial(args.upstream.resolve(), args.fori.resolve(), args.kind)
    print(args.kind, 'rejected invalid input before receiver contact')
