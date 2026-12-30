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
