"""Standalone safety check: staging while am is still reading its input."""
import argparse
import array
import fcntl
import os
from pathlib import Path
import subprocess
import tempfile
import termios
import time

from run import Repo


def check(repo, client):
    repo.write('p', b'base\n')
    repo.setup('add', '.')
    repo.setup('commit', '-qm', 'base')
    repo.write('p', b'incoming\n')
    repo.setup('commit', '-qam', 'incoming')
    mail = repo.setup('format-patch', '--stdout', '-1')
    repo.setup('reset', '--hard', 'HEAD^')
    head = repo.setup('rev-parse', 'HEAD')
    read, write = os.pipe()
    with os.fdopen(read, 'rb') as reader, os.fdopen(write, 'wb') as writer, subprocess.Popen(
        [client, 'am'], cwd=repo.root, env=repo.env, stdin=reader, stderr=subprocess.PIPE
    ) as child:
        try:
            # Wait for consumption, not a fixed delay. Keep EOF pending until add finishes.
            writer.write(mail)
            writer.flush()
            pending = array.array('i', [0])
            deadline = time.monotonic() + 10
            while True:
                fcntl.ioctl(reader, termios.FIONREAD, pending, True)
                if not pending[0]:
                    break
                assert child.poll() is None and time.monotonic() < deadline
                time.sleep(.01)
            repo.write('peer', b'unrelated\n')
            repo.setup('add', 'peer')
            index = (repo.root / '.git/index').read_bytes()
            writer.close()
            _, err = child.communicate(timeout=10)
            assert child.returncode == 128 and b'index changed while preparing am' in err, err
        finally:
            if child.poll() is None:
                child.kill()
    assert repo.setup('rev-parse', 'HEAD') == head
    assert (repo.root / '.git/index').read_bytes() == index
    assert (repo.root / 'p').read_bytes() == b'base\n'
    assert not (repo.root / '.git/rebase-apply').exists()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True)
    parser.add_argument('--fori', required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        check(Repo(Path(directory) / 'repo', args.upstream, 'sha1-files'), Path(args.fori).resolve())
