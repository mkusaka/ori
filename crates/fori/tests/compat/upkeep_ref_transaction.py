"""Protect object closures while a Git reference transaction awaits commit."""
import argparse
from pathlib import Path
import select
import subprocess
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, argv, check
from upkeep_faults import private_stamp, receipts, verify
from upkeep_object_stores import wait
from upkeep_recent import COMMANDS
from upkeep_worktrees import inventory


BUSY = b'fatal: cannot prune during a reference transaction\n'
TAG = 'refs/tags/nested/peer'


def isolate_expiry(r):
    # Exercise final loose expiry even on backends where foreground packing
    # would otherwise stop on the same reservation.
    r.git('config gc.packRefs false')
    r.git('config gc.reflogExpire never')
    r.git('config gc.reflogExpireUnreachable never')


def prepare(r, ref):
    if ref != TAG:
        r.git('worktree add -q --detach ../linked')
    isolate_expiry(r)
    victim = r.git('hash-object -w --stdin', b'unrelated')
    blob = r.git('hash-object -w --stdin', b'pending content')
    tree = r.git('mktree', b'100644 blob ' + blob + b'\tpeer\n')
    tip = blob if ref == TAG else r.git(['commit-tree', tree.decode(), '-p', 'HEAD'], b'pending commit')
    return victim, blob, tree, tip


def reservations(r):
    held = {p: private_stamp(p) for p in r.dot.rglob('*.lock')}
    check(held, 'no reference reservation')
    return held


def refuse(r, ref, cmd, held):
    before = inventory(r.dot) if cmd.startswith('prune') else None
    p = r.run(cmd, exe=FORI)
    check(p.returncode == 128 and not p.stdout and p.stderr == BUSY,
          (cmd, ref, p.returncode, p.stdout, p.stderr))
    check(before is None or inventory(r.dot) == before, 'prune changed repository before refusal')
    check(held == reservations(r), 'changed reservation')


def exercise(r, ref, cmd, *, pause, abort=False):
    victim, blob, tree, tip = prepare(r, ref)
    prefix = [] if ref == TAG else ['-C', '../linked']
    update = [*prefix, 'update-ref', '--stdin']
    with subprocess.Popen(argv(GIT, update), cwd=r.root, env=r.env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            for request in (b'start', b'update ' + ref.encode() + b' ' + tip + b'\nprepare'):
                child.stdin.write(request + b'\n')
                child.stdin.flush()
                check(select.select([child.stdout], [], [], 20)[0], 'reference transaction timed out')
                check(child.stdout.readline() == request.splitlines()[-1] + b': ok\n', 'prepare failed')
            held = reservations(r)
            if pause:
                refuse(r, ref, cmd, held)
                for oid in (victim, blob, tree, tip):
                    r.git('cat-file -e ' + oid.decode())
            finish = b'abort' if abort else b'commit'
            out, err = child.communicate(finish + b'\n', timeout=20)
            check(not child.returncode and not err and out == finish + b': ok\n', (finish, out, err))
        finally:
            if child.poll() is None:
                child.kill()
    if not abort:
        check(r.git([*prefix, 'rev-parse', ref]) == tip, 'peer failed to publish')
    p = r.run(cmd, exe=r.exe)
    check(not p.returncode and not p.stderr, ('retry', cmd, ref, p.returncode, p.stderr))
    keep = set() if abort else {tip, blob}
    if not abort and ref != TAG:
        keep.add(tree)
    for oid in (victim, blob, tree, tip):
        code = r.run('cat-file -e ' + oid.decode()).returncode
        check(code == int(oid not in keep), ('retention', cmd, ref, oid, code))
    if not abort:
        path = ref if ref == TAG else ref + ':peer'
        check(r.git([*prefix, 'cat-file', 'blob', path]) == b'pending content', 'broken published closure')
    names = b'\n'.join([victim, blob, tree, tip]) + b'\n'
    rows = receipts(r, GIT, names)
    verify(r, names, rows)
    check(not list(r.dot.rglob('*.lock')), 'leaked reservation')
    r.git('fsck --full --strict --no-dangling')
    return p.stdout, rows


def conflict(r, op, ref, cmd):
    isolate_expiry(r)
    blob = r.git('hash-object -w --stdin', b'incoming\n')
    tree = r.git('mktree', b'100644 blob ' + blob + b'\tone\n')
    tip = r.git(['commit-tree', tree.decode(), '-p', 'HEAD'], b'pending')
    (r.root / 'one').write_bytes(b'ours\n')
    r.git('commit -qam ours')
    head = r.git('rev-parse HEAD')
    hook = r.dot / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)
    hook.write_text('#!/bin/sh\n'
                    f'if test "$1" = prepared && grep -q " {ref}$"; then\n'
                    '    echo ready >ready\n'
                    '    n=0\n'
                    '    while test ! -f go; do\n'
                    '        n=$((n+1)); test "$n" -le 1500 || exit 1\n'
                    '        sleep 0.02\n'
                    '    done\n'
                    'fi\n')
    hook.chmod(0o755)
    with subprocess.Popen(argv(GIT, [op, tip.decode()]), cwd=r.root, env=r.env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            wait(child, (r.root / 'ready').exists)
            check(not (r.dot / 'sequencer').exists(), 'expected single replay')
            refuse(r, ref, cmd, reservations(r))
        finally:
            (r.root / 'go').touch()
        out, err = child.communicate(timeout=20)
    check(child.returncode == 1 and r.git('ls-files -u'), (op, 'expected conflict', out, err))
    check(r.git('rev-parse ' + ref) == tip, 'wrong conflict head')
    retry = r.run(cmd, exe=FORI)
    check(not retry.returncode and not retry.stderr, (op, 'retry', retry))
    check(r.git('cat-file blob ' + ref + ':one') == b'incoming', 'missing conflict payload')
    names = b'\n'.join([tip, tree, blob]) + b'\n'
    verify(r, names, receipts(r, GIT, names))
    r.git(op + ' --abort')
    check(r.git('rev-parse HEAD') == head and not r.git('ls-files -u'), 'failed to abort replay')
    check((r.root / 'one').read_bytes() == b'ours\n', 'failed to restore file')
    check(not list(r.dot.rglob('*.lock')), 'leaked replay reservation')
    r.git('fsck --full --strict --no-dangling')


def run(base, kind, native):
    algo, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algo)

    def repo(name, exe=FORI):
        return Repo(base / name, exe, {}, table, seed=seed)

    for i, cmd in enumerate(COMMANDS):
        result = [exercise(repo(f'published-{i}-{j}', tool), TAG, cmd, pause=False)
                  for j, tool in enumerate((GIT, FORI))]
        check(result[0] == result[1], ('published tag', cmd))
    print('PASS published tag 4 pairs', flush=True)
    if native:
        for op, ref in [('cherry-pick', 'CHERRY_PICK_HEAD'), ('revert', 'REVERT_HEAD')]:
            for i, cmd in enumerate(COMMANDS):
                conflict(repo(f'{op}-{i}'), op, ref, cmd)
            print('PASS conflict publication', op, '4 refusals, retries and aborts', flush=True)
        for i, ref in enumerate((TAG, 'refs/worktree/peer', 'HEAD', 'CHERRY_PICK_HEAD', 'REVERT_HEAD', 'REBASE_HEAD')):
            for j, cmd in enumerate(COMMANDS):
                exercise(repo(f'held-{i}-{j}'), ref, cmd, pause=True)
            print('PASS prepared transaction', ref, '4 refusals and retries', flush=True)
        for i, cmd in enumerate(COMMANDS):
            exercise(repo(f'abort-{i}'), TAG, cmd, pause=True, abort=True)
        print('PASS prepared transaction abort 4 retries', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
