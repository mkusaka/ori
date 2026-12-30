"""Check previous GC log reporting and foreground diagnostic write failures."""
import argparse
import os
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, check
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_draft import loose_pressure
from upkeep_worktrees import inventory


RUN = 'maintenance run --no-detach --task='
HEADER = (b'warning: The last gc run reported the following. Please correct the root cause\n'
          b'and remove .git/gc.log\nAutomatic cleanup will not be performed until the file is removed.\n\n')


def previous(base, seed, table):
    for i, tool in enumerate((GIT, FORI)):
        r = Repo(base / str(i), tool, {}, table, seed=seed)
        log = r.dot / 'gc.log'
        limit = 4095 - len(HEADER)
        cases = [(b'x' * n, b'x' * min(n, limit)) for n in (1, limit - 1, limit, limit + 1, 8192, 65537)]
        cases += [(b'last line\n', b'last line\n'), (b'pre\0tail', b'pre'), (b'\0', b''),
                  (b'a\r\n\tb\x1b[1mX\x7f\xff!', b'a?\n\tb?[1mX?\xff!')]
        for data, expected in cases:
            log.write_bytes(data)
            before = inventory(r.dot)
            p = r.run('gc --detach', exe=tool)
            check(not p.returncode and not p.stdout and p.stderr == HEADER + expected + b'\n',
                  ('previous log', tool.name, len(data), p.returncode, len(p.stderr)))
            check(inventory(r.dot) == before, 'changed repository while reporting previous failure')
        print('PASS previous GC diagnostic', tool.name, len(cases), flush=True)


def locations(base, seed, table):
    r = Repo(base, GIT, {}, table, seed=seed)
    r.git('worktree add -q --detach ../other')
    r.git('clone --bare --quiet . ../bare')
    other = r.base / 'other'
    linked = Path(r.git('-C ../other rev-parse --absolute-git-dir').decode())
    bare = r.base / 'bare'
    (r.root / 'sub').mkdir()
    for label, cwd, path, display in (
        (b'primary', r.root / 'sub', r.dot / 'gc.log', b'.git/gc.log'),
        (b'linked', other, linked / 'gc.log', os.fsencode(linked / 'gc.log')),
        (b'bare', bare, bare / 'gc.log', b'gc.log'),
    ):
        data = label + b'\t\r' + b'x' * 4096
        path.write_bytes(data)
        before = private_stamp(path)
        header = HEADER.replace(b'.git/gc.log', display)
        expected = (header + data.replace(b'\r', b'?'))[:4095] + b'\n'
        for tool in (GIT, FORI):
            p = r.run('gc --detach', exe=tool, cwd=cwd)
            check(not p.returncode and not p.stdout and p.stderr == expected, (label, 'wrong log path or limit'))
            check(private_stamp(path) == before, (label, 'changed diagnostic'))
    print('PASS GC warning paths primary linked bare', flush=True)


def socket_padding():
    # Linux rounds SO_SNDBUF up. Find a fill level that permits only a
    # partial warning, without consuming any bytes from the real writer.
    for padding in range(8):
        reader, writer = socket.socketpair()
        with reader, writer:
            writer.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1024)
            writer.setblocking(False)
            for _ in range(padding):
                writer.sendall(b'.')
            if 0 < writer.send(b'x' * 4096) < 4096:
                return padding
    raise AssertionError('could not block a GC warning')


def blocked(r, change, padding):
    log = r.dot / 'gc.log'
    data = b'x' * 8192
    r.git('config gc.logExpiry never')
    log.write_bytes(data)
    os.utime(log, (100, 100))
    reader, writer = socket.socketpair()
    with reader, writer:
        reader.settimeout(20)
        writer.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1024)
        for _ in range(padding):
            writer.sendall(b'.')
        with subprocess.Popen(argv(FORI, 'gc --detach'), cwd=r.root, env=r.env,
                              stdout=subprocess.PIPE, stderr=writer) as child:
            writer.close()
            try:
                with reader.makefile('rb') as stream:
                    deadline = time.monotonic() + 20
                    while len(reader.recv(4096, socket.MSG_PEEK)) <= padding:
                        check(time.monotonic() < deadline and child.poll() is None, 'missing GC diagnostic')
                        time.sleep(.005)
                    check(child.poll() is None, 'missed blocked warning')
                    if change == 'truncate':
                        log.write_bytes(b'peer')
                    elif change == 'append':
                        with log.open('ab') as f:
                            f.write(b'peer')
                    elif change == 'rewrite':
                        log.write_bytes(b'y' * len(data))
                    elif change == 'replace':
                        log.rename(r.base / 'saved')
                        log.write_bytes(b'peer')
                    elif change == 'remove':
                        log.unlink()
                    elif change == 'retime':
                        os.utime(log, (1, 1))
                    else:
                        check(change == 'stable', change)
                    before = inventory(r.dot)
                    check(stream.read(padding) == b'.' * padding, 'lost socket padding')
                    output = stream.read()
            finally:
                reader.close()
            status = child.wait(timeout=20)
            check(not child.stdout.read(), 'unexpected acknowledgement')
    check(inventory(r.dot) == before, (change, 'lost peer state or ran collection'))
    expected = HEADER + data[:4095 - len(HEADER)] + b'\n'
    if change == 'stable':
        check(status == 0 and output == expected, 'incomplete stable diagnostic')
    else:
        check(status == 128 and output == expected + b'fatal: gc.log changed while reporting previous collection\n',
              (change, 'reported a stale or mixed log', status, len(output)))
    if change == 'replace':
        check((r.base / 'saved').read_bytes() == data, 'changed retired generation')
    print('PASS previous GC log during output', change, flush=True)


def unwritable(r, command):
    # Failed writes without SIGPIPE, including the very first warning byte.
    peer, sink = socket.socketpair(type=socket.SOCK_DGRAM)
    peer.close()
    with sink:
        return subprocess.run(argv(FORI, command), cwd=r.root, env=r.env, stderr=sink, stdout=subprocess.PIPE,
                              check=False, timeout=30)


def failures(base, seed, table, names, initial):
    cases = [
        ('log', 'gc --detach', 'gc.log', 128),
        ('log-auto', 'gc --auto --detach', 'gc.log', 128),
        ('announcement', 'gc --auto --no-detach', None, 128),
        ('skip', RUN + 'gc --no-quiet', 'objects/maintenance.lock', 128),
        ('skip-quiet', RUN + 'gc --quiet', 'objects/maintenance.lock', 0),
        ('skip-auto', RUN + 'gc --auto --no-quiet', 'objects/maintenance.lock', 0),
        ('settings', '-c gc.writeCommitGraph=bad ' + RUN + 'gc', None, 1),
        ('worktrees', '-c gc.writeCommitGraph=bad ' + RUN + 'worktree-prune', None, 1),
        ('graph', RUN + 'commit-graph', 'objects/info/commit-graphs/commit-graph-chain.lock', 1),
        ('registration', '-c maintenance.repo maintenance register --config-file=.git/registry', None, 128),
        ('option', 'gc --invalid', None, 129),
        ('missing', 'maintenance run --task', None, 129),
        ('duplicate', RUN + 'gc --task=gc', None, 129),
        ('unknown', RUN + 'unknown', None, 129),
    ]
    if not table:
        cases.extend([
            ('pack', RUN + 'pack-refs', 'packed-refs.lock', 1),
            ('gc-pack', 'gc --quiet --no-detach', 'packed-refs.lock', 128),
        ])
    for case, command, path, status in cases:
        r = Repo(base / case, FORI, {}, table, seed=seed)
        r.env['GIT_CONFIG_COUNT'] = '0'
        if path:
            (r.dot / path).parent.mkdir(exist_ok=True)
            (r.dot / path).write_bytes(b'peer\n')
        before = inventory(r.dot)
        p = unwritable(r, command)
        check(p.returncode == status and not p.stdout, (case, 'wrong failed diagnostic status', p.returncode))
        check(inventory(r.dot) == before, (case, 'changed state despite blocked task or failed announcement'))
        verify(r, names, initial)
    print('PASS GC diagnostic admission', len(cases), flush=True)


def late(r, case, names, initial):
    r.env['GIT_CONFIG_COUNT'] = '0'
    pid = r.dot / 'gc.pid'
    if case == 'busy':
        pid.write_bytes(b'123 peer-host\n')
        held = private_stamp(pid)
        command = RUN + 'gc --task=commit-graph'
        status = 1
    else:
        command = 'gc --auto --quiet --no-detach'
        status = 128
    p = unwritable(r, command)
    check(p.returncode == status and not p.stdout and not locks(r), (case, p.returncode))
    check(not (r.dot / 'gc.log').exists() and not (r.dot / 'objects/info/commit-graph').exists()
          and not list((r.dot / 'objects/info').rglob('*.graph')), 'ran later graph task')
    if case == 'busy':
        check(private_stamp(pid) == held and not list(r.packs.glob('*.idx')), 'lost competing collector')
    else:
        check(not pid.exists() and list(r.packs.glob('*.idx')), 'missing repack or leaked PID')
    state = receipts(r, GIT, names)
    check(initial[2] and not state[2] and initial[:2] == state[:2] and initial[3] == state[3], 'wrong GC prefix')
    verify(r, names, state)
    r.git('fsck --strict --full')
    print('PASS GC diagnostic after expiry', case, flush=True)


def run(base, kind, native):
    algo, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algo)
    previous(base / 'previous', seed, table)
    locations(base / 'locations', seed, table)
    if not native:
        return
    padding = socket_padding()
    for case in ('stable', 'truncate', 'append', 'rewrite', 'replace', 'remove', 'retime'):
        blocked(Repo(base / case, FORI, {}, table, seed=seed), case, padding)
    loose_pressure(seed, algo)
    seed.git('config gc.reflogExpire all')
    seed.git('config gc.reflogExpireUnreachable all')
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    failures(base / 'failures', seed, table, names, initial)
    for case in ('busy', 'warning'):
        late(Repo(base / case, FORI, {}, table, seed=seed), case, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
