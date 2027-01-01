#!/usr/bin/env python3
"""Several writers at once in one repository: is any written content gone afterwards?

    FORI_GIT=... FORI=... python3 writers_load.py [--seconds 120] [--keep]

Two writers share the main worktree and two have linked worktrees of their own. Each
operation first writes a unique marker line. At the end every marker must be in a
worktree or in an object (index, commit, stash or unreachable). A loss is a finding
only when the reference with itself does not lose the same kind. Timing is random,
so a finding is a lead for a deterministic case in overlap.py. Not part of CI.
"""
import argparse
from collections import Counter
import os
from pathlib import Path
import random
import re
import shutil
import subprocess as sp
import sys
import tempfile
import threading
import time

import overlap
from interference import MARK

OPS = ('add', 'commit', 'stash', 'switch', 'restore', 'worktree')
PAIRS = {'git-git': ('git', 'git'), 'fori-git': ('fori', 'git'), 'fori-fori': ('fori', 'fori')}
# Commands that may replace or remove a file of a worktree.
REPLACING = ('switch', 'stash', 'restore', 'worktree remove')


class Run:
    def __init__(self, base, pair, table):
        self.base, self.pair = base, pair
        self.repo = overlap.Repo(base, overlap.FORI, {}, table)
        self.events, self.markers = [], {}
        git = self.repo.git
        for i in range(4):
            (self.repo.root / f'own{i}').write_text(f'writer {i}\n')
        git('add -A')
        git('commit -qm own')
        # Writers 0 and 1 share the main worktree and its branches.
        self.trees, self.branches = [self.repo.root] * 2, [('main', 'other')] * 2
        for i in (2, 3):
            git(f'worktree add -q -b a{i} ../linked{i}')
            self.trees.append(base / f'linked{i}')
            self.branches.append((f'a{i}', f'b{i}'))
        for branch in ('other', 'b2', 'b3'):
            git('switch -qc ' + branch + ' main')
            (self.repo.root / 'side').write_text(branch + '\n')
            git('add side')
            git('commit -qm ' + branch)
            git('switch -q main')

    def run(self, i, cmd, cwd):
        tool = self.pair[i % 2]
        exe = overlap.FORI if tool == 'fori' else overlap.GIT
        start = time.monotonic()
        try:
            p = sp.run(overlap.argv(exe, cmd), cwd=cwd, env=self.repo.env, stdin=sp.DEVNULL,
                       capture_output=True, timeout=overlap.TIMEOUT)
            status, err = p.returncode, p.stderr
        except sp.TimeoutExpired:
            status, err = 'timeout', b''
        line = err.decode(errors='replace').strip().split('\n')[0].replace(str(self.base), '')
        line = re.sub(r'mk\w+zz|\b[0-9a-f]{7,64}\b|\d+', 'N', line)[:150] if status else ''
        self.events.append((start, time.monotonic(), i, tool, cwd, cmd, status, line))
        return status

    def mark(self, i, op, path):
        marker = f'mk{i}n{len(self.markers)}r{random.getrandbits(32):x}zz'
        self.markers[marker.encode()] = (time.monotonic(), i, op, path)
        with open(path, 'a') as f:
            f.write(marker + '\n')
        return marker

    def writer(self, i, end):
        rng = random.Random()
        tree, own = self.trees[i], self.trees[i] / f'own{i}'
        n = 0
        while time.monotonic() < end:
            n += 1
            op = rng.choice(OPS)
            path = own if op == 'restore' or rng.random() < .6 else tree / f'new{i}-{n}'
            marker = self.mark(i, op, path)
            if op == 'add':
                self.run(i, rng.choice(['add -A', 'add -- ' + path.name]), tree)
            elif op == 'commit':
                self.run(i, 'add -- ' + path.name, tree)
                self.run(i, rng.choice(['commit -qm ', 'commit -qam ']) + marker, tree)
            elif op == 'stash':
                if not self.run(i, rng.choice(['stash push -q', 'stash push -q -u']), tree):
                    self.run(i, 'stash pop -q', tree)
            elif op == 'switch':
                current = self.repo.run('symbolic-ref --short HEAD', cwd=tree).stdout.decode().strip()
                self.run(i, 'switch -q ' + self.branches[i][current == self.branches[i][0]], tree)
            elif op == 'restore':
                # Only what follows the add may be discarded.
                if not self.run(i, 'add -- ' + own.name, tree):
                    with open(own, 'a') as f:
                        f.write('discard\n')
                    self.run(i, 'restore -- ' + own.name, tree)
            else:
                temp = self.base / f'temp{i}-{n}'
                if not self.run(i, f'worktree add -q --detach {temp}', tree):
                    inner = self.mark(i, 'temp', temp / rng.choice(['own0', 'fresh']))
                    if not self.run(i, f'worktree remove {temp}', tree):
                        continue  # a dirty tree was removed: the marker check reports it
                    self.run(i, 'add -A', temp)
                    self.run(i, 'commit -qm ' + inner, temp)
                    self.run(i, f'worktree remove {temp}', tree)

    def found(self):
        """Marker -> the strongest place that still has it."""
        places, aside = {}, []

        def scan(data, place):
            for marker in MARK.findall(data):
                places.setdefault(marker, place)

        for file in self.base.rglob('*'):
            # A refusing command may keep a worktree file aside under .git/.fori-*.
            if '.git' not in file.parts:
                if file.is_file():
                    scan(file.read_bytes(), 'worktree')
            elif any(p.startswith('.fori') for p in file.parts) and file.is_file():
                aside.append(file)
        reachable = set()
        for tree in dict.fromkeys(self.trees):
            for cmd in ('rev-list --all --reflog --objects --no-object-names', 'ls-files -s'):
                p = self.repo.run(cmd, cwd=tree)
                reachable.update(re.findall(rb'[0-9a-f]{40}', p.stdout))
        data = self.repo.run('cat-file --batch-all-objects --batch').stdout
        at = 0
        while at < len(data):
            eol = data.index(b'\n', at)
            oid, _, size = data[at:eol].split()
            scan(data[eol + 1:eol + 1 + int(size)], 'reachable' if oid in reachable else 'unreachable')
            at = eol + int(size) + 2
        for file in aside:
            scan(file.read_bytes(), 'set aside')
        return places

    def kind(self, marker):
        """(when the command ran, command, layout). 'during' means it was running at the
        write; 'after' that it started later, so it had the whole line to look at."""
        when, i, op, path = self.markers[marker]
        layout = 'shared' if path.parent == self.repo.root else 'temp' if op == 'temp' else 'linked'
        here = [e for e in self.events if e[1] > when and e[5].startswith(REPLACING) and
                (e[4] == path.parent or str(path.parent) in e[5])]
        timing = 'during' if any(e[0] <= when for e in here) else 'after'
        if timing == 'during':
            here = [e for e in here if e[0] <= when]
        if not here:
            return ('after', 'none', layout), f'writer op {op}'
        # A command which succeeded is the likelier cause.
        e = min(here, key=lambda e: (e[6] != 0, e[1]))
        verb = ' '.join(e[5].split()[:2]) if e[5].startswith(('stash', 'worktree')) else e[5].split()[0]
        return (timing, verb, layout), f'{e[3]} {e[5]!r} status {e[6]}, writer {self.pair[i % 2]} op {op} {path.name}'

    def report(self, seconds):
        end = time.monotonic() + seconds
        threads = [threading.Thread(target=self.writer, args=(i, end)) for i in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        places = self.found()
        lost = [m for m in self.markers if m not in places]
        failures = Counter((e[3], ' '.join(w for w in e[5].split()[:2] if not MARK.search(w.encode())), e[6], e[7])
                           for e in self.events if e[6] != 0)
        fsck = self.repo.run('fsck --full --strict')
        left = sorted(str(f.relative_to(self.base)) for f in self.base.rglob('*')
                      if re.search(r'\.lock$|\.tmp$|^tmp_|~$|^\.tmp|^\.fori', f.name))
        print(f'  {len(self.events)} commands, {len(self.markers)} markers, {sum(failures.values())} failures, '
              f'{len(lost)} lost, {list(places.values()).count("unreachable")} only unreachable, '
              f'{list(places.values()).count("set aside")} only set aside')
        for (tool, cmd, status, line), n in sorted(failures.items(), key=lambda x: -x[1]):
            print(f'  {n:5} {tool} {cmd}: {status} {line}')
        kinds = {}
        for m in lost:
            kind, who = self.kind(m)
            kinds.setdefault(kind, []).append(who)
        for kind, who in sorted(kinds.items()):
            tools = dict(Counter(w.split()[0] for w in who))
            print(f'  LOST {kind} x{len(who)} by {tools}: {who[0]}')
        print(f'  left over: {len(left)} {left[:8]}')
        if fsck.returncode:
            print(f'  FSCK {fsck.returncode}: {(fsck.stderr + fsck.stdout)[:600]!r}')
        return set(kinds), fsck.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--seconds', type=float, default=120)
    parser.add_argument('--backend', choices=('files', 'reftable'), action='append')
    parser.add_argument('--pair', choices=PAIRS, action='append')
    parser.add_argument('--keep', action='store_true', help='keep the repositories')
    args = parser.parse_args()
    overlap.check(overlap.GIT.is_file() and overlap.FORI.is_file(), 'set FORI_GIT and FORI to the built binaries')
    bad = False
    for backend in args.backend or ('files', 'reftable'):
        control = set()
        for name in args.pair or PAIRS:
            base = Path(tempfile.mkdtemp(prefix='writers-load-')).resolve()
            try:
                print(f'{backend} {name}' + (f' in {base}' if args.keep else ''), flush=True)
                kinds, fsck = Run(base, PAIRS[name], backend == 'reftable').report(args.seconds)
                if name == 'git-git':
                    control = kinds
                new = sorted(kinds - control)
                if new:
                    print('  kinds the reference pairing did not lose:', new)
                bad |= bool(new) or bool(fsck)
            finally:
                if not args.keep:
                    shutil.rmtree(base, ignore_errors=True)
    return int(bad)


if __name__ == '__main__':
    sys.exit(main())
