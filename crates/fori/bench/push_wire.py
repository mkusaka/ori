"""Record and validate one untimed push to a disposable benchmark receiver."""

import hashlib
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import threading


def write_all(fd, block):
    view = memoryview(block)
    while view:
        n = os.write(fd, view)
        if not n:
            raise OSError('short push write')
        view = view[n:]


def record():
    env = os.environ.copy()
    env.pop('GIT_EXEC_PATH', None)
    env['PATH'] = env['ORIGINAL_PATH']
    peer = env['PROFILE_PEER']
    if sys.argv[1:] not in ([peer], ['receive-pack', peer]):
        raise SystemExit('unexpected receive-pack arguments')
    with open(env['WIRE'], 'xb', buffering=0) as wire, sp.Popen(
        [env['REAL_GIT'], 'receive-pack', peer], stdin=sp.PIPE, env=env, bufsize=0
    ) as child:
        # send-pack may wait for the receiver to exit before closing stdin.
        # Record every byte before forwarding it; never wait for the sender's EOF.
        def copy():
            try:
                while block := os.read(0, 65536):
                    write_all(wire.fileno(), block)
                    write_all(child.stdin.fileno(), block)
                child.stdin.close()
            except OSError:
                child.kill()
                raise

        threading.Thread(target=copy, daemon=True).start()
        raise SystemExit(child.wait())


def describe(data, label, base, tip):
    # The receiver already points at HEAD in the no-op fixture. A successful
    # exit and a matching branch alone do not prove that a push took place.
    volume = label.split('-')[-1]
    if volume == 'uptodate':
        if base != tip or data != b'0000':
            raise ValueError('expected only a flush for up-to-date push')
        return dict(commands=0, wire_bytes=4, pack_bytes=0, objects=0)
    if not re.fullmatch(b'[0-9a-fA-F]{4}', data[:4]):
        raise ValueError('invalid push packet length')
    size = int(data[:4], 16)
    if size < 4 or data[size:size + 4] != b'0000':
        raise ValueError('expected one push command and a flush')
    target = b'refs/heads/main'
    if volume == 'new':
        base, target = b'0' * len(tip), b'refs/heads/topic'
    if data[4:size].partition(b'\0')[0] != b' '.join([base, tip, target]):
        raise ValueError('unexpected push update')
    pack = data[size + 4:]
    width = len(tip) // 2
    if len(pack) < 12 + width or not pack.startswith(b'PACK') or not int.from_bytes(pack[8:12], 'big'):
        raise ValueError('expected nonempty push pack')
    digest = hashlib.new({20: 'sha1', 32: 'sha256'}[width], pack[:-width]).digest()
    if pack[-width:] != digest:
        raise ValueError('incomplete or damaged push recording')
    return dict(commands=1, wire_bytes=len(data), pack_bytes=len(pack), objects=int.from_bytes(pack[8:12], 'big'))


def capture(cmd, root, git, label):
    peer = Path.cwd().parent / 'receiver'
    base = sp.check_output([git, '-C', peer, 'rev-parse', 'refs/heads/main']).strip()
    tip = sp.check_output([git, 'rev-parse', 'HEAD']).strip()
    wire = root / 'input.pack-stream'
    wire.unlink(missing_ok=True)
    helper = root / 'helpers' / 'git-receive-pack'
    if not helper.exists():
        helper.parent.mkdir()
        helper.write_bytes(f'#!{sys.executable}\n'.encode() + Path(__file__).read_bytes())
        helper.chmod(0o700)
    env = dict(os.environ, PROFILE_PEER=str(peer), WIRE=str(wire), REAL_GIT=str(git),
               FORI_SERVER=str(helper), GIT_EXEC_PATH=str(helper.parent), ORIGINAL_PATH=os.environ['PATH'],
               PATH=str(helper.parent) + os.pathsep + os.environ['PATH'])
    sp.run(cmd, env=env, check=True, timeout=60)
    return wire, describe(wire.read_bytes(), label, base, tip)


if __name__ == '__main__' and Path(sys.argv[0]).name == 'git-receive-pack':
    record()
