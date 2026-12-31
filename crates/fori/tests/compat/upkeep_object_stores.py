"""Do not claim a Git temporary object store while its writer is paused."""
import argparse
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import time

from overlap import FORI, GIT, Repo, argv, check
from upkeep_faults import receipts, verify
from upkeep_staging import COMMANDS, PRUNE, finish, stage
from upkeep_worktrees import inventory


PAYLOADS = (b'pending object', b'last object')
NOW = ('gc --quiet --no-detach --prune=now',
       '-c gc.pruneExpire=now maintenance run --quiet --no-detach --task=gc')


def wait(child, ready):
    deadline = time.monotonic() + 20
    while not ready():
        check(child.poll() is None and time.monotonic() < deadline, 'missed writer gate')
        time.sleep(0.01)


def sweep(r, tool, cmd, directory, age):
    stale, _ = stage(r)
    os.utime(directory, (age, age))
    saved = inventory(directory)
    stamp = directory.stat()
    check(saved, 'empty peer stage')
    p = r.run(cmd, exe=tool)
    check(not p.returncode and not p.stderr, (cmd, p.returncode, p.stderr))
    check(directory.is_dir() and directory.stat().st_ino == stamp.st_ino and inventory(directory) == saved,
          (cmd, 'changed peer store'))
    check(stale.exists() == ('-n' in cmd.split()), (cmd, 'unrelated stale control'))
    check(directory.name.encode() not in p.stdout, (cmd, 'reported live stage'))


def receive(r, tool, cmd, age, packed):
    r.git('clone -q --no-local . ../sender')
    (r.base / 'sender/one').write_bytes(PAYLOADS[0])
    r.git('-C ../sender commit -qam incoming')
    tip = r.git('-C ../sender rev-parse HEAD')
    r.git('config receive.unpackLimit ' + ('1' if packed else '100'))
    hook = r.dot / 'hooks/pre-receive'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\n'
                    'test -d "$GIT_QUARANTINE_PATH" || exit 1\n'
                    'echo ready >ready\n'
                    'n=0\n'
                    'while test ! -f go; do\n'
                    '    n=$((n+1)); test "$n" -le 1500 || exit 1\n'
                    '    sleep 0.02\n'
                    'done\n')
    hook.chmod(0o755)
    push = '-C ../sender push -q origin HEAD:refs/heads/incoming'
    with subprocess.Popen(argv(GIT, push), cwd=r.root, env=r.env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            wait(child, (r.dot / 'ready').exists)
            directory, = (r.dot / 'objects').glob('tmp_objdir-incoming-*')
            check(bool(list((directory / 'pack').glob('*.pack'))) == packed, 'wrong receive layout')
            check(r.run('cat-file -e ' + tip.decode()).returncode == 1, 'already visible')
            sweep(r, tool, cmd, directory, age)
        finally:
            (r.dot / 'go').touch()
        out, err = child.communicate(timeout=30)
    check(not child.returncode and not out and not err, (cmd, child.returncode, err))
    check(not directory.exists() and r.git('rev-parse refs/heads/incoming') == tip, 'unpublished receive')
    check(r.git('cat-file blob incoming:one') == PAYLOADS[0], 'lost incoming payload')
    names = tip + b'\n' + r.git('rev-parse incoming:one') + b'\n'
    rows = receipts(r, GIT, names)
    verify(r, names, rows)
    finish(r)
    return rows


def unpack(r, tool, cmd, age):
    r.git('clone -q --no-local . ../sender')
    ids = [r.git('-C ../sender hash-object -w --stdin', data) for data in PAYLOADS]
    names = b'\n'.join(ids) + b'\n'
    pack = r.run('-C ../sender pack-objects --window=0 --stdout', names)
    check(not pack.returncode and pack.stdout.startswith(b'PACK'), 'pack creation')
    # Withhold the end of the second compressed stream, not just the trailer:
    # the object transaction commits before the trailer is read.
    cut = len(pack.stdout) - len(ids[0]) // 2 - 3
    objects = r.dot / 'objects'
    with subprocess.Popen(argv(GIT, 'unpack-objects -q'), cwd=r.root, env=r.env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            child.stdin.write(pack.stdout[:cut])
            child.stdin.flush()
            paths = [f'tmp_objdir-transaction-*/{oid[:2]}/{oid[2:]}' for oid in names.decode().splitlines()]
            wait(child, lambda: any(p.stat().st_nlink == 1 for path in paths for p in objects.glob(path)))
            directory, = objects.glob('tmp_objdir-transaction-*')
            check(all(r.run('cat-file -e ' + oid.decode()).returncode == 1 for oid in ids), 'early publication')
            sweep(r, tool, cmd, directory, age)
        finally:
            out, err = child.communicate(pack.stdout[cut:], timeout=30)
    check(not child.returncode and not out and not err and not directory.exists(), (cmd, child.returncode, err))
    for i, oid in enumerate(ids):
        check(r.git('cat-file blob ' + oid.decode()) == PAYLOADS[i], 'missing unpacked object')
        r.git('update-ref refs/tags/peer-' + str(i) + ' ' + oid.decode())
    rows = receipts(r, GIT, names)
    verify(r, names, rows)
    finish(r)
    return rows


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])

    def repo(name):
        return Repo(base / name, FORI, {}, table, seed=seed)

    for name, case in [('unpack', unpack), ('receive', receive)]:
        args = (False,) if name == 'receive' else ()
        rows = [case(repo(f'{name}-{i}'), tool, PRUNE, 1700000001, *args) for i, tool in enumerate((GIT, FORI))]
        check(rows[0] == rows[1], ('young store', name))
        print('PASS young object store pair', name, flush=True)
    if not native:
        return
    for i, cmd in enumerate([*COMMANDS.values(), *NOW]):
        unpack(repo(f'unpack-old-{i}'), FORI, cmd, 100)
        for packed in (False, True):
            receive(repo(f'receive-old-{i}-{packed}'), FORI, cmd, 100, packed)
        print('PASS active object stores', cmd, '3 gates', flush=True)
    for i, cmd in enumerate((PRUNE + ' -n', PRUNE + ' -v', *NOW)):
        r = repo(f'remerge-{i}')
        directory = r.dot / 'objects/tmp_objdir-remerge-diff-abcdef'
        directory.mkdir()
        (directory / 'peer').write_bytes(PAYLOADS[0])
        sweep(r, FORI, cmd, directory, 100)
        finish(r)
    print('PASS remerge store retention 4 controls', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
