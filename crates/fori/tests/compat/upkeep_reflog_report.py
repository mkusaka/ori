"""Check verbose log edits before publication, including peers active during output."""

import argparse
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from upkeep_faults import locks, receipts, verify
from upkeep_worktrees import inventory


EXPIRE = 'reflog expire --verbose --expire=all'
DELETE = 'reflog delete --verbose --rewrite --updateref'
COMMANDS = {
    'expire': EXPIRE + ' main',
    'all': EXPIRE + ' --all',
    'stale': EXPIRE + ' --stale-fix main',
    'keep': 'reflog expire --verbose --rewrite --updateref --expire=never --expire-unreachable=never main',
    'delete': DELETE + ' main@{0}',
    'repeat': DELETE + ' main@{0} main@{0}',
    'pair': DELETE + ' other@{0} main@{0}',
    'preview': EXPIRE + ' --dry-run main',
    'preview-delete': DELETE + ' -n main@{0}',
}


def compare(base, seed, table, names):
    for case, cmd in COMMANDS.items():
        results = []
        for label, tool in (('oracle', GIT), ('candidate', FORI)):
            r = Repo(base / case / label, tool, {}, table, seed=seed)
            if case == 'all':
                r.git(['reflog', 'write', 'refs/heads/gone', r.a, r.b, 'abandoned'])
            before = inventory(r.dot)
            p = r.run(cmd, exe=tool)
            if case == 'all':
                check(b'prune abandoned\n' in p.stdout, 'missing log-only target')
            check(not p.returncode and p.stdout and not p.stderr and not locks(r), (case, label, p.returncode))
            if case.startswith('preview'):
                check(inventory(r.dot) == before, (case, label, 'preview wrote files'))
            state = receipts(r, GIT, names)
            verify(r, names, state)
            results.append((p.stdout, state))
        check(results[0] == results[1], (case, 'different verbose output or post-edit state'))
    print('PASS verbose reflog pairs', len(COMMANDS), flush=True)


def closed(base, seed, table, names):
    for case, cmd in COMMANDS.items():
        r = Repo(base / case, FORI, {}, table, seed=seed)
        before = inventory(r.dot)
        initial = receipts(r, GIT, names)
        peer, sink = socket.socketpair(type=socket.SOCK_DGRAM)
        peer.close()
        with sink:
            p = subprocess.run(argv(FORI, cmd), cwd=r.root, env=r.env, stdout=sink, stderr=subprocess.PIPE, timeout=20)
        check(p.returncode == 128 and b"cannot write 'stdout'" in p.stderr and b'warning:' not in p.stderr,
              (case, 'wrong output failure', p.returncode))
        check(inventory(r.dot) == before, (case, 'changed repository on output failure'))
        verify(r, names, initial)
    print('PASS verbose reflog closed stdout', len(COMMANDS), flush=True)


def rows(r, name='main'):
    return r.git('reflog show --date=raw --format=%gD:%H:%gn:%ge:%gs ' + name).splitlines()


def change(r, case, tip):
    original = rows(r, 'HEAD' if case == 'symbolic' else 'main')
    check(len(original) == 14, (case, 'edited before flushing', len(original)))
    if case == 'symbolic':
        r.git('symbolic-ref HEAD refs/heads/other')
        r.git('reflog delete HEAD@{0}')
        check(rows(r, 'HEAD') == original and r.git('symbolic-ref HEAD') == b'refs/heads/other', 'not retargeted')
        return
    if case in ('append', 'stale', 'delete', 'second', 'preview', 'tip', 'second-tip'):
        r.git('update-ref -m peer refs/heads/main ' + tip)
        if case in ('tip', 'second-tip'):
            # Restore the reported rows without reverting the reference.
            r.git('reflog delete main@{0}')
            check(rows(r) == original and r.oid() == tip, 'expected changed tip alone')
        else:
            check(rows(r)[0].endswith(b':peer'), 'missing appended entry')
    elif case == 'replace':
        r.git('reflog delete main@{0}')
        r.git(['reflog', 'write', 'refs/heads/main', r.b, r.b, 'y' * 952])
        current = rows(r)
        check(current[1:] == original[1:] and len(current[0]) == len(original[0]) and current != original,
              'expected a same-size replacement')
    elif case == 'shorten':
        r.git('reflog delete main@{4}')
    elif case == 'drop':
        r.git('reflog drop main')
        check(r.run('reflog exists refs/heads/main').returncode == 1, 'peer drop failed')
    elif case == 'unrelated':
        r.git('update-ref refs/tags/unrelated ' + tip)
    elif case == 'packed':
        r.git('pack-refs --all')
    else:
        check(case == 'stable', case)


def blocked(base, seed, table, names, tip, case):
    r = Repo(base / 'candidate', FORI, {}, table, seed=seed)
    control = Repo(base / 'control', GIT, {}, table, seed=seed)
    second = case in ('second', 'second-tip')
    cmd = COMMANDS.get(case, COMMANDS['expire'])
    if second:
        cmd = COMMANDS['pair']
    elif case == 'tip':
        cmd = COMMANDS['delete']
    # HEAD is the first --all target. A disputed HEAD must stop before later logs.
    if case == 'symbolic':
        cmd = COMMANDS['all']
    expected = control.run(EXPIRE + ' HEAD' if case == 'symbolic' else cmd)
    check(not expected.returncode and not expected.stderr and len(expected.stdout) > 8192, (case, 'missing report'))
    # Consume the first log only. The next peek must be from main, not other.
    first = expected.stdout.splitlines(keepends=True)[0] if second else b''
    reader, writer = socket.socketpair()
    with reader, writer:
        reader.settimeout(20)
        writer.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1024)
        check(writer.getsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF) < len(expected.stdout) - len(first), 'small report')
        with subprocess.Popen(argv(FORI, cmd), cwd=r.root, env=r.env,
                              stdout=writer, stderr=subprocess.PIPE) as child:
            writer.close()
            try:
                if first:
                    check(reader.recv(len(first), socket.MSG_WAITALL) == first, 'wrong first edit output')
                prefix = reader.recv(4096, socket.MSG_PEEK)
                check(prefix and expected.stdout.startswith(first + prefix) and child.poll() is None, 'missed output gate')
                if second:
                    check(not r.git('reflog show other'), 'first edit not published')
                change(r, case, tip)
                before = inventory(r.dot)
                with reader.makefile('rb') as stream:
                    output = first + stream.read()
            finally:
                reader.close()
            status = child.wait(timeout=20)
            err = child.stderr.read()
    check(output == expected.stdout, (case, 'wrong report', len(output)))
    if case in ('stable', 'unrelated', 'packed'):
        check(not status and not err and not rows(r), (case, 'stable expiry failed', status))
        if case == 'unrelated':
            check(r.oid('refs/tags/unrelated') == tip, 'lost unrelated change')
    else:
        if case == 'preview':
            check(not status and not err, 'preview should not need a publication check')
        else:
            warning = b"warning: reflog edit 2 of 2 for 'refs/heads/main' failed; inspect the logs before retrying\n"
            target = b' target' if case in ('tip', 'second-tip', 'symbolic', 'drop') else b''
            fatal = b'fatal: reflog' + target + b' changed before update\n'
            check(status == 128 and err == (warning if second else b'') + fatal, (case, 'wrong refusal', status, err[:180]))
        check(inventory(r.dot) == before, (case, 'lost peer change or edited disputed log'))
    check(not locks(r), (case, 'leaked lock'))
    verify(r, names, receipts(r, GIT, names))
    r.git('fsck --full --strict')
    print('PASS verbose reflog stalled', case, flush=True)


def lock_gate(base, seed, table, names, tip):
    trace = build_trace(base)
    require_dynamic(FORI, trace, base)
    gate = 'reftable/tables.list.lock' if table else 'refs/heads/main.lock'
    for case in ('expire', 'stale', 'delete'):
        r = Repo(base / ('gate-' + case), FORI, trace, table, seed=seed)
        original = rows(r)
        control = Repo(base / ('oracle-' + case), GIT, {}, table, seed=seed)
        cmd = COMMANDS[case]
        expected = control.run(cmd)
        check(not expected.returncode and expected.stdout and not expected.stderr, 'missing lock control')
        before = {}

        def receipt():
            if case == 'delete':
                r.git('reflog delete main@{0}')
                check(rows(r) == original, 'peer did not restore reported rows')
            else:
                check(rows(r)[0].endswith(b':peer'), 'peer did not append')
            check(r.oid() == tip, 'peer did not advance branch')
            before.update(inventory(r.dot))

        code, peer = r.overlap(cmd, 'create ' + gate, 'update-ref -m peer refs/heads/main ' + tip,
                               pause_candidate=True, receipt=receipt, success=(False, True),
                               expected_status=128, expected_stdout=expected.stdout)
        check(not r.errors and code == 128 and not peer, (case, 'missed locked check', r.errors))
        target = b' target' if case == 'delete' else b''
        check(r.gated_stderr == b'fatal: reflog' + target + b' changed before update\n', (case, 'wrong rejection'))
        check(inventory(r.dot) == before and not locks(r), (case, 'changed peer under lock'))
        verify(r, names, receipts(r, GIT, names))
        print('PASS verbose reflog lock gate', gate, case, flush=True)


def run(base, kind, native):
    algo, backend = kind.split('-')
    table = backend == 'reftable'
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=algo)
    seed.git('branch other')
    tip = seed.git('commit-tree HEAD^{tree} -p HEAD -m peer').decode()
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    compare(base / 'pairs', seed, table, names)
    if not native:
        return
    closed(base / 'closed', seed, table, names)
    lock_gate(base, seed, table, names, tip)
    for i in range(12):
        seed.git(['reflog', 'write', 'refs/heads/main', seed.b, seed.b, str(i) + 'x' * 950])
    for case in ('stable', 'unrelated', 'packed', 'append', 'stale', 'delete', 'replace', 'shorten', 'drop',
                 'tip', 'second', 'second-tip', 'preview'):
        blocked(base / case, seed, table, names, tip, case)
    for i in range(12):
        seed.git(['reflog', 'write', 'HEAD', seed.b, seed.b, str(i) + 'h' * 950])
    blocked(base / 'symbolic', seed, table, names, tip, 'symbolic')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
