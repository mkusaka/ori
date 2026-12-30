"""Collect while a receiver's only copy is packed but not yet referenced."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_faults import check_pins, diagnostic, pinned_files


def run(repo, tool, command, data=b''):
    p = repo.run(command, data, exe=tool)
    check(not p.returncode, (tool.name, command, p.returncode, diagnostic(tool, p.stderr)))
    return p


def pending(sender, receiver, label, message):
    data = f'pending {label}\n'.encode()
    oid = sender.git('hash-object -w --stdin', data)
    pack = run(sender, GIT, 'pack-objects --stdout', oid + b'\n').stdout
    args = ['index-pack', '--stdin']
    if message is not None:
        args.append('--keep=' + message)
    reply = run(receiver, GIT, args, pack).stdout.split()
    check(len(reply) == 2 and reply[0] == (b'keep' if message is not None else b'pack'), 'missing pack receipt')
    path = receiver.packs / ('pack-' + reply[1].decode() + '.pack')
    # Even the unreferenced, old packs are live until the receiver releases its marker.
    os.utime(path, (1500000000, 1500000000))
    marker = path.with_suffix('.keep')
    if message is not None:
        check(marker.read_bytes().rstrip(b'\n') == message.encode(), ('wrong marker', label))
    name = oid.decode()
    check(not (receiver.dot / 'objects' / name[:2] / name[2:]).exists(), 'unexpected loose fallback')
    return name, data, marker


def exercise(base, kind, tool):
    algo, refs = kind.split('-')
    sender, receiver = (Repo(base / role, tool, {}, refs == 'reftable', algorithm=algo)
                        for role in ('sender', 'receiver'))
    receiver.git('config gc.pruneExpire now')
    receiver.git('config gc.cruftPacks false')
    # A local PID may be gone even though another client still needs the pin.
    with subprocess.Popen([GIT, '--version'], env=receiver.env, cwd=receiver.root,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
        check(child.wait(timeout=10) == 0, 'missing exited process')
    prefix = 'fori repack in progress pid '
    markers = {'exited': prefix + str(child.pid), 'live': prefix + str(os.getpid()),
               'foreign': 'received by peer', 'malformed': prefix + 'invalid', 'empty': ''}
    receipts = {label: pending(sender, receiver, label, message) for label, message in markers.items()}
    discard, _, _ = pending(sender, receiver, 'control', None)
    pins = pinned_files(receiver)
    check(sum(p.suffix == '.keep' for p in pins) == len(receipts), 'incomplete pin fixture')
    for command in ('count-objects -v', 'gc --no-detach --prune=now',
                    'maintenance run --no-detach --task=gc', 'prune --expire=now'):
        p = run(receiver, tool, command)
        check_pins(receiver, pins)
        if tool != GIT and command.startswith(('count-objects', 'gc ')):
            warnings = [line for line in p.stderr.splitlines() if b'retained fori repack pin' in line]
            check(warnings and all(os.fsencode(receipts['exited'][2].name) in line for line in warnings),
                  ('wrong pin attribution', command))
        for reader in (GIT, FORI):
            for label, (oid, data, _) in receipts.items():
                check(run(receiver, reader, 'cat-file blob ' + oid).stdout == data, ('lost pending blob', label))
        print('PASS pending packs', kind, tool.name, command, flush=True)
    check(receiver.run('cat-file -e ' + discard).returncode == 1, 'unprotected control was not collected')
    # Only the receiving peer publishes these refs, after collection has finished.
    for label, (oid, _, _) in receipts.items():
        receiver.git(f'update-ref refs/pending/{label} {oid}')
    check_pins(receiver, pins)
    for reader in (GIT, FORI):
        for label, (oid, _, _) in receipts.items():
            ref = 'refs/pending/' + label
            check(run(receiver, reader, 'rev-parse --verify ' + ref).stdout.strip() == oid.encode(), ref)
    run(receiver, GIT, 'fsck --full --strict --no-dangling')
    print('PASS late publication', kind, tool.name, len(receipts), 'pins and collected control', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        for i, exe in enumerate((GIT, FORI)):
            exercise(Path(tmp).resolve() / str(i), args.kind, exe)
