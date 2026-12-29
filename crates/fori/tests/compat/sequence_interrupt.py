"""FORI_GIT=... FORI=... python3 sequence_interrupt.py sha1-files [--case rebase]

One JSON row per injection. GF/FG identify the producer; controls always list
Git then fori. A timeout, untested phase, shifted write or difference is red.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import errno
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile

import io_errors
import overlap
from run import Repo, difference
from scenarios.sequence import divergence
from state import snapshot

TOOLS = (overlap.GIT, overlap.FORI)
CASES = (
    'detach',
    'cherry-pick',
    'revert',
    'rebase',
    'apply',
    'am',
)


def series(r, name):
    if name == 'detach':
        divergence(r, True)
        return ['rebase', 'topic'], b''
    for path, subject in [('file', 'base'), ('one', 'first'), ('file', 'second'), ('three', 'third')]:
        r.write(path, subject.encode()+b'\n')
        r.setup('add', path)
        r.setup('commit', '-qm', subject)
    r.setup('branch', 'topic')
    if name != 'revert':
        r.setup('reset', '-q', '--hard', 'topic~3')
    r.write('file', b'opposing edit\n')
    r.setup('commit', '-qam', 'opposing')
    if name == 'am':
        return ['am', '-3'], r.setup('format-patch', '--stdout', 'topic~3..topic')
    if name in ('rebase', 'apply'):
        r.setup('switch', '-q', 'topic')
        return ['rebase', *(['--apply'] if name == 'apply' else []), 'main'], b''
    return [name, 'topic~3..topic'], b''


def phases(r, name, producer):
    args, data = series(r, name)
    yield 'start', args, data
    if name == 'detach':
        return
    code, _, err = r.call(producer, args, data)
    assert code == (128 if name == 'am' else 1) and r.setup('ls-files', '-u', 'file'), (args, code, err)
    subject = r.setup('log', '-1', '--format=%s').strip()
    assert subject == (b'Revert "third"' if name == 'revert' else b'first'), subject
    yield 'abort', [args[0], '--abort'], b''
    r.write('file', b'resolved\n')
    r.setup('add', 'file')
    if name in ('cherry-pick', 'am', 'rebase'):
        # A killed writer's lock is foreign, even when the staged file is clean.
        lock = r.root/'.git/index.lock'
        with lock.open('xb') as out:
            out.write(b'foreign')
        before = r.state()
        code, _, err = r.call(TOOLS[1], (args[0], '--abort'))
        assert code and b'index.lock' in err and f'git {args[0]} --abort'.encode() in err, err
        assert r.state() == before, name
        lock.unlink()
    yield 'continue', [args[0], '--continue'], b''


def writes(log, root):
    # Git's unpublished table carries both a salt and a temporary suffix.
    temp = r'(/reftable/0x[0-9a-f]+-0x[0-9a-f]+-)[0-9a-f]{8}\.temp\.\w{6}$'
    return [(n, re.sub(temp, r'\1#.temp', path)) for op, n, path in io_errors.sites(log, root) if op == 'write']


def run(base, trace, r, producer, args, data, site=None):
    root = shutil.copytree(r.root, base/'repo')
    if args[-1] in ('--continue', '--abort'):
        # A copied worktree has new inodes. Refresh clean entries before tracing;
        # unmerged entries at the abort checkpoint are expected.
        for path in root.iterdir():
            if path.is_file():
                os.utime(path, (1700000000, 1700000000))
        refresh = subprocess.run([r.git, 'update-index', '--refresh', '--ignore-missing'], cwd=root,
                                 env=r.env, capture_output=True, timeout=10)
        assert refresh.returncode in (0, 1), refresh
    log, marker = base/'log', base/'hit'
    log.touch()
    env = dict(r.env, **trace, OV_IO_LOG=str(log))
    if site:
        n, path, fault = site
        env.update(OV_IO_OP='write', OV_IO_NTH=str(n), OV_IO_HIT=str(marker), OV_IO_ERR=str(errno.EIO))
        if fault == 'kill':
            env['OV_IO_KILL'] = '1'
    p = subprocess.run([producer, *args], cwd=root, env=env, input=data, capture_output=True, timeout=20)
    observed = writes(log, root)
    if site:
        assert marker.is_dir() and observed[n-1:n] == [(n, path)], (args, site, observed[n-1:n])
        assert p.returncode != 125 and (p.returncode >= 0 or (fault == 'kill' and p.returncode == -signal.SIGKILL)), p
    else:
        expected = 0 if args[-1] in ('--continue', '--abort') else (128 if args[0] == 'am' else 1)
        assert observed and p.returncode == expected, (args, p, observed)
    return root, p.returncode, observed


def recover(base, root, r, command, action, tool):
    dest = shutil.copytree(root, base/'repo')
    env = dict(r.env, GIT_SEQUENCE_EDITOR='echo break >> "$1"; :') if action == 'edit-todo' else r.env
    p = subprocess.run([tool, command, '--'+action], cwd=dest, env=env, capture_output=True, timeout=15)
    assert p.returncode >= 0, p
    return p.returncode, snapshot(r.git, base, r.env, r.algo), p.stderr


def check_completion(state):
    # Even identical exits and snapshots cannot prove the pending pick ran.
    head = state['references'][b'HEAD'][1]
    for expected in (b'third', b'second', b'first', b'opposing'):
        commit = state['objects'][head][1]
        assert commit.partition(b'\n\n')[2].splitlines()[0] == expected, (head, expected)
        head = next(line[7:] for line in commit.splitlines() if line.startswith(b'parent '))
    for path, data in [('file', b'resolved\n'), ('one', b'first\n'), ('three', b'third\n')]:
        assert state['repo/'+path][1] == data, path


def compare(trace, r, producer, args, data, actions, key, site):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        root, status, _ = run(base, trace, r, producer, args, data, site)
        row = dict(case=key, site=site, producer=status, controls={})
        failed = False
        for action in actions:
            (g, left, ge), (f, right, fe) = [recover(base/(action+str(i)), root, r, args[0], action, tool)
                                            for i, tool in enumerate(TOOLS)]
            delta = difference(left, right)
            result = [g, f]
            if delta or g != f or b'not supported by fori' in fe:
                failed = True
                result.extend([delta, ge.decode(errors='replace')[:140], fe.decode(errors='replace')[:140]])
            row['controls'][action] = result
            if action == 'continue' and not f and key[0] in ('cherry-pick', 'rebase', 'am'):
                check_completion(right)
        return row, failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind')
    parser.add_argument('--case', choices=CASES)
    parser.add_argument('--producer', choices=('GF', 'FG'))
    parser.add_argument('--probe', action='store_true', help='trace only, without injection')
    parser.add_argument('--sites', type=int, nargs='+', help='focus on selected write numbers')
    parser.add_argument('-j', type=int, default=4)
    opts = parser.parse_args()
    signal.alarm(570)
    failed = False
    with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(opts.j) as pool:
        base = Path(tmp).resolve()
        trace = overlap.build_trace(base, io_errors=True)
        for tool in TOOLS:
            overlap.require_dynamic(tool, trace, base)
        for name in ([opts.case] if opts.case else CASES):
            actions = ['continue', 'abort', 'quit', 'skip']
            if name in ('rebase', 'detach'):
                actions.append('edit-todo')
            for direction, producer in zip(('GF', 'FG'), TOOLS):
                if opts.producer and direction != opts.producer:
                    continue
                r = Repo(base/name/direction, overlap.GIT, opts.kind)
                for phase, args, data in phases(r, name, producer):
                    key = [name, direction, phase]
                    _, _, events = run(r.base/phase, trace, r, producer, args, data)
                    print(json.dumps(dict(case=key, writes=events)), flush=True)
                    if opts.probe:
                        continue
                    sites = [(n, path, fault) for n, path in events if not opts.sites or n in opts.sites
                             for fault in ('error', 'kill')]
                    assert sites, key
                    tasks = [pool.submit(compare, trace, r, producer, args, data, actions, key, site) for site in sites]
                    for site, task in zip(sites, tasks):
                        try:
                            row, mismatched = task.result()
                        except Exception as error:
                            row, mismatched = dict(case=key, site=site, error=repr(error)), True
                        print(json.dumps(row), flush=True)
                        failed |= mismatched
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
