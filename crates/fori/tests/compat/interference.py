#!/usr/bin/env python3
"""Search for lost content with a random peer, failure or kill inside random commands.

    FORI_GIT=... FORI=... python3 interference.py [--seed N] [--minutes M | --count N] [--jobs 4]

A case is a function of its seed: set-up steps, then one to four commands. In each
command one publication or deletion is picked. There the writer stops for one action
of a peer (which may be a second client), fails with ENOSPC or EIO, or is killed, or
is interrupted twice. Every piece of content carries a unique marker. Afterwards each one must still be readable, apart from what Git itself
discards for the same command without a peer. Nothing compares expected output.

A finding is repeated with Git as the writer: without a site, with the peer acting before
the command starts, and at Git's own sites. When Git shows every one of its problems, it
is only counted ("shared ..." in the totals). Any other finding is repeated with fewer
steps and printed. Not part of CI.
Limits: only the writer itself stops, not its helpers, and plain reads are not sites.
Merge and bisect drafts, gc.pid and immediate expiry are left out on purpose.
"""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import errno
import json
import os
from pathlib import Path
import shlex
import random
import re
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import time

import overlap

FORMATS = [('sha1', False), ('sha1', True), ('sha256', False), ('sha256', True)]
MARK = re.compile(rb'mk[0-9a-z]+zz')
OID = re.compile(rb'\b[0-9a-f]{7,64}\b')
HEX = re.compile(OID.pattern.decode())
WEIGHT = {'rename': 6, 'before-exclusive': 6, 'unlink': 6, 'create': 4, 'link': 1, 'append': 1,
          'after-rename': 2, 'after-exclusive': 2, 'after-unlink': 2, 'after-create': 1}
LOGGED = {'rename': 'rename', 'before-exclusive': 'rename', 'unlink': 'unlink', 'create': 'create', 'link': 'link'}
FAULTS = {'write': errno.ENOSPC, 'create': errno.ENOSPC, 'rename': errno.EIO, 'link': errno.EIO,
          'unlink': errno.EIO, 'close': errno.EIO, 'fsync': errno.EIO}
SETUP = ('side', 'topic', 'ahead', 'tag', 'stash', 'stash-untracked', 'staged', 'both', 'unstaged', 'untracked',
         'ignored', 'linked', 'linked-edit', 'pack', 'history', 'cased', 'symlinks', 'filter', 'hooks', 'mbox',
         'remote', 'submodule', 'sub-edit', 'astray')
# An operation left unfinished; at most one, chosen for the command which continues it.
STATES = {'merge': 'merging', 'cherry-pick': 'picking', 'rebase': 'rebasing', 'am': 'applying',
          'bisect': 'bisecting'}
NEEDS = dict(am=('side', 'mbox'), bisect=('history',), submodule=('submodule',), fetch=('remote',),
             pull=('remote',), push=('remote',), clone=('remote',))
PATHS = ('f0', 'f1', 'f2', 'd/f3', 'd/f4')
COMMANDS = '''add -A;add -u;add {p};add {u};commit -m {m};commit -a -m {m};commit --amend -m {m};commit -m {m} -- {p}
switch {b};switch -f {b};switch -c fresh;switch --detach;checkout {b};checkout -- {p};checkout {b} -- {p}
restore {p};restore --staged {p};restore --source={b} --staged --worktree {p};restore .
reset;reset --hard;reset --hard {b};reset --soft {b};reset --keep {b};reset --merge;reset -- {p}
merge --no-edit {b};merge --no-edit {b};merge --squash {b};merge --abort;rebase {b};rebase --autostash {b}
rebase --abort;cherry-pick {b};cherry-pick --abort;revert --no-edit HEAD
stash push;stash push -u;stash push -- {p};stash push --staged;stash pop;stash pop --index;stash apply;stash drop
rm {p};rm -f {p};rm --cached {p};mv {p} moved;mv -f {p} {u};mv d e;clean -fd;clean -fdx;clean -f {u}
branch -d {b};branch -D {b};branch -m {b} renamed;branch -f {b} HEAD;branch fresh;tag -d v1;tag -f v1
worktree add ../second {b};worktree remove ../linked;worktree remove --force ../linked;worktree move ../linked ../away
worktree repair ../astray;worktree prune
gc;repack -a -d;repack --cruft -d;repack -A -d;pack-refs --all
maintenance run;maintenance run --task=loose-objects --task=incremental-repack --task=commit-graph
rebase -i {b};rebase -i -x true {b};rebase -i -x ../exec.sh {b};rebase -i -x false {b};rebase -i --autostash {b}
rebase --continue;rebase --skip;rebase --quit;merge --autostash {b};merge --continue;cherry-pick --continue
cherry-pick --skip;am ../patch.mbox;am --3way ../patch.mbox;am --continue;am --skip;am --abort
bisect start HEAD HEAD~3;bisect run ../judge.sh;bisect good;bisect reset
submodule add ../subsrc more;submodule update --init;submodule update --force;submodule update --remote
submodule deinit sub;submodule deinit -f sub;submodule deinit --all;rm sub;mv sub moved
switch --recurse-submodules {b};reset --hard --recurse-submodules {b}
sparse-checkout set d;sparse-checkout add d;sparse-checkout disable;sparse-checkout reapply
fetch;fetch --prune;fetch --tags -f;pull --no-rebase;pull --rebase;pull --rebase --autostash;pull --ff-only;push origin main
clone ../origin.git ../dest;clone ../origin.git ../empty;clone ../origin.git ../linked
mv f1 F1;mv -f f2 F2;mv d D;switch cased;merge --no-edit cased;reset --hard cased'''.replace('\n', ';').split(';')
PEERS = ('edit', 'edit', 'replace', 'replace', 'create', 'delete', 'stage', 'stage', 'move-ref', 'move-ref',
         'create-ref', 'delete-ref', 'commit', 'attributes', 'config', 'message', 'stash', 'worktree',
         'symlink', 'resolve', 'run', 'run', 'run')
# What a second client may be asked to do meanwhile: nothing which asks to discard.
SECOND = ('add -A', 'add -u', 'commit -a -m {m}', 'commit --allow-empty -m {m}', 'stash push -u -m {m}', 'gc',
          'repack -a -d', 'pack-refs --all', 'switch side', 'switch -c {m}', 'merge --no-edit side',
          'maintenance run', 'fetch', 'worktree add ../peer HEAD', 'status')


def plan(seed):
    """Everything random, decided per step, so dropping one step keeps the others."""
    rng = random.Random(seed)
    steps = [s for s in SETUP if rng.random() < (.3 if s in ('filter', 'hooks', 'astray') else .6)]
    commands, state = [], None
    for n in range(rng.randint(1, 4)):
        words = dict(p=rng.choice(PATHS), u=rng.choice(('u0', 'd/u1')), b=rng.choice(('side', 'topic', 'main')),
                     m=f'mk{seed}c{n}zz')
        # Each trial starts from the same state; the next command goes on from the last one.
        trials = [dict(mode=rng.choices(('peer', 'fail', 'kill', 'twice'), (7, 2, 1, 3))[0], peer=rng.choice(PEERS),
                       then=rng.choice(('peer', 'peer', 'fail', 'kill')), peer2=rng.choice(PEERS),
                       mark=f'mk{seed}p{n}t{t}zz', seed=f'{seed}/{n}/{t}') for t in range(3)]
        args = [w.format(**words) for w in rng.choice(COMMANDS).split()]
        needs = NEEDS.get(args[0], ())
        if args[0] in STATES and args[1] in ('--continue', '--skip', '--abort', '--quit', 'run', 'good', 'reset') and not state:
            state = STATES[args[0]]
            needs = ('side', 'topic', 'ahead', 'history', *needs)
        if args[:2] == ['worktree', 'repair']:
            needs = ('linked', 'astray')
        steps += [s for s in needs if s not in steps]
        commands.append(dict(args=args, trials=trials))
    steps += [state] if state else []
    return dict(seed=seed, format=FORMATS[seed % 4], steps=steps, commands=commands)


class Case:
    def __init__(self, base, trace, table, algorithm):
        self.base, self.trace = base, trace
        self.live, self.saved = base / 'live', base / 'saved'
        self.repo = overlap.Repo(self.live, overlap.GIT, trace, table, algorithm=algorithm)
        # Expiry by age must not depend on fixed dates.
        for key in ('GIT_AUTHOR_DATE', 'GIT_COMMITTER_DATE'):
            del self.repo.env[key]
        self.repo.env.update(
            GIT_EDITOR='true', GIT_SEQUENCE_EDITOR="sed -i.bak -e '1s/^pick/edit/'", GIT_MERGE_AUTOEDIT='no',
            GIT_CONFIG_COUNT='2', GIT_CONFIG_KEY_0='protocol.file.allow', GIT_CONFIG_VALUE_0='always',
            # A detached writer would outlive its trial.
            GIT_CONFIG_KEY_1='maintenance.autoDetach', GIT_CONFIG_VALUE_1='false')
        self.root, self.linked = self.repo.root, self.live / 'linked'

    def git(self, *args, data=b'', cwd=None):
        return self.repo.run(list(args), data, cwd=cwd)

    def must(self, *args, **kw):
        p = self.git(*args, **kw)
        overlap.check(not p.returncode, (args, p.returncode, p.stderr[:300]))
        return p.stdout.strip().decode()

    def build(self, seed, steps):
        """Each step is optional; a step without its precondition does less."""
        marks = iter(range(1000))

        def lines(path, at=None, root=self.root):
            mark = f'mk{seed}s{next(marks)}zz'
            file = root / path
            file.parent.mkdir(parents=True, exist_ok=True)
            old = [f'{path} {i}' for i in range(9)]
            if at is not None and file.exists():
                old = file.read_text().splitlines()
            old[at or 0] = mark
            file.write_text('\n'.join(old) + '\n')
            return mark

        def commit(root=self.root):
            self.must('add', '-A', cwd=root)
            self.must('commit', '-qm', f'mk{seed}s{next(marks)}zz', cwd=root)

        for path in PATHS:
            lines(path)
        def script(file, body):
            file.write_text('#!/bin/sh\n' + body + '\n')
            file.chmod(0o755)

        (self.root / '.gitignore').write_text('ig*\n')
        if 'symlinks' in steps:
            (self.root / 'link').symlink_to('f0')
            (self.root / 'dlink').symlink_to('d')
        commit()
        script(self.live / 'exec.sh', f'echo mk{seed}ezz >>f2')
        script(self.live / 'judge.sh', 'test "$(git rev-list --count HEAD)" -lt 3')
        for name in ('side', 'topic'):
            self.must('switch', '-qc', name, 'main')
            if name in steps:
                lines('f1', 4) if name == 'side' else lines('f0', 4)
                lines('s-' + name)
                commit()
        self.must('switch', '-q', 'main')
        if 'cased' in steps:
            self.must('switch', '-qc', 'cased')
            self.must('mv', '-f', 'f2', 'F2')
            self.must('mv', 'd', 'moved')
            self.must('mv', 'moved', 'D')
            commit()
            self.must('switch', '-q', 'main')
        if 'history' in steps:
            for at in (1, 2, 3):
                lines('f2', at)
                commit()
        if 'mbox' in steps:
            (self.live / 'patch.mbox').write_bytes(self.git('format-patch', '--stdout', 'main..side').stdout)
        if 'ahead' in steps:
            lines('f0', 4)
            lines('d/f3', 8)
            commit()
        if 'tag' in steps:
            self.must('commit-tree', '-m', f'mk{seed}s{next(marks)}zz', 'HEAD^{tree}')
            self.must('tag', 'v1', self.must('commit-tree', '-m', f'mk{seed}s{next(marks)}zz', 'HEAD^{tree}'))
        if 'remote' in steps:
            self.must('clone', '-q', '--bare', '.', '../origin.git')
            self.must('remote', 'add', 'origin', '../origin.git')
            self.must('fetch', '-q', 'origin')
            self.must('branch', '-q', '-u', 'origin/main')
            other = self.live / 'pusher'
            self.must('clone', '-q', 'origin.git', 'pusher', cwd=self.live)
            lines('d/f4', 6, other)
            commit(other)
            self.must('tag', 'v2', cwd=other)
            self.must('push', '-q', 'origin', 'main', 'v2', ':topic', cwd=other)
            shutil.rmtree(other)
        if 'submodule' in steps:
            source, sub = self.live / 'subsrc', self.root / 'sub'
            algorithm = self.must('rev-parse', '--show-object-format')
            self.must('init', '-qb', 'main', '--object-format=' + algorithm, 'subsrc', cwd=self.live)
            lines('m1', root=source)
            commit(source)
            self.must('submodule', '--quiet', 'add', '../subsrc', 'sub')
            commit()
            lines('m1', 4, source)
            commit(source)
            if 'sub-edit' in steps:
                lines('m2', root=sub)
                commit(sub)
                lines('m1', 5, sub)
                lines('mu', root=sub)
        for name in ('stash', 'stash-untracked'):
            if name in steps:
                lines('f2', 2)
                lines('n0')
                self.must('add', 'f2')
                self.must('stash', 'push', '-q', *(['-u'] if name != 'stash' else []))
                (self.root / 'n0').unlink(missing_ok=True)
        if 'pack' in steps:
            self.must('gc', '-q')
        if 'linked' in steps:
            self.must('worktree', 'add', '-q', '-b', 'elsewhere', '../linked', 'HEAD')
            if 'linked-edit' in steps:
                lines('f1', 6, self.linked)
                self.must('add', 'f1', cwd=self.linked)
                lines('f1', 7, self.linked)
                lines('u2', root=self.linked)
        if 'astray' in steps and self.linked.is_dir():
            self.linked.rename(self.live / 'astray')
        if 'filter' in steps:
            self.must('config', 'filter.mk.clean', "sed 's/^S://'")
            self.must('config', 'filter.mk.smudge', "sed 's/^/S:/'")
            (self.repo.dot / 'info').mkdir(exist_ok=True)
            (self.repo.dot / 'info/attributes').write_text('f* filter=mk\n')
        if 'hooks' in steps:
            (self.repo.dot / 'hooks').mkdir(exist_ok=True)
            for hook in ('pre-commit', 'post-checkout', 'post-merge', 'post-rewrite', 'pre-rebase'):
                script(self.repo.dot / 'hooks' / hook,
                       f'echo mk{seed}hzz >>hooked' + (f'; echo mk{seed}hzz >>f2' if hook != 'pre-rebase' else ''))
        # These stop at a conflict or an edit; without one they simply finish.
        for name, args in (('merging', ['merge', 'topic']), ('picking', ['cherry-pick', 'topic']),
                           ('rebasing', ['rebase', '-i', 'side']), ('applying', ['am', '--3way', '../patch.mbox']),
                           ('bisecting', ['bisect', 'start', 'HEAD', 'HEAD~3'])):
            if name in steps:
                if name == 'applying':
                    lines('f1', 4)
                    commit()
                self.git(*args)
        if 'staged' in steps:
            lines('f1', 0)
            lines('staged')
            self.must('add', 'f1', 'staged')
        if 'both' in steps:
            lines('f2', 5)
            self.must('add', 'f2')
            lines('f2', 5)
        for name, path in (('unstaged', 'd/f4'), ('untracked', 'u0'), ('untracked', 'd/u1'), ('ignored', 'ig0')):
            if name in steps:
                lines(path, 3)

    def save(self):
        shutil.rmtree(self.saved, ignore_errors=True)
        shutil.copytree(self.live, self.saved, symlinks=True)

    def restore(self):
        # Always the same path, so registrations and messages keep their meaning.
        shutil.rmtree(self.live)
        shutil.copytree(self.saved, self.live, symlinks=True)
        for root in (self.root, self.linked, self.root / 'sub'):
            if root.is_dir():
                self.git('update-index', '-q', '--refresh', cwd=root)

    def refs(self):
        p = self.git('for-each-ref', '--format=%(refname) %(objectname)')
        return dict(line.split() for line in p.stdout.decode().splitlines())

    def holds(self, old, new):
        """Whether a reference or commit leads to the old value. Stashes are kept by their log."""
        walk = ['-g', new] if new == 'refs/stash' else [new]
        return old.encode() in self.git('rev-list', *walk).stdout.split()

    def files(self):
        """Every file outside the object store, the logs and the tables. A link reads as its target."""
        for top, dirs, names in os.walk(self.live):
            if Path(top) == self.repo.dot:
                dirs[:] = [d for d in dirs if d not in ('objects', 'logs', 'reftable')]
            for name in names:
                file = Path(top, name)
                if file.is_symlink():
                    yield file, os.fsencode(os.readlink(file))
                elif file.is_file():
                    yield file, file.read_bytes()

    def readable(self, said=b''):
        """marker -> 'object', 'worktree', 'state' or the private file which alone holds it."""
        found, ids = {}, set(OID.findall(said))
        for file, data in self.files():
            inside = self.repo.dot in file.parents
            private = inside and re.search(r'fori|tmp', str(file.relative_to(self.repo.dot)))
            if inside and not private and len(data) < 4096:
                ids.update(OID.findall(data))
            for mark in MARK.findall(data):
                where = str(file.relative_to(self.live)) if private else 'state' if inside else 'worktree'
                if not private or mark not in found:
                    found[mark] = where
        known = self.git('cat-file', '--batch-check=%(objectname)', data=b'\n'.join(ids) + b'\n').stdout if ids else b''
        extra = [line for line in known.splitlines() if b' ' not in line]
        walk = self.git('rev-list', '--objects', '--no-object-names', '--all', '--reflog', '--indexed-objects',
                        '--stdin', data=b''.join(line + b'\n' for line in extra))
        if walk.returncode:
            return None, walk.stderr[:300].decode(errors='replace')
        objects = self.git('cat-file', '--batch', data=walk.stdout).stdout
        # Submodules, remotes and clones have stores of their own.
        for head in self.live.rglob('HEAD'):
            store = head.parent
            if store == self.repo.dot or not (store / 'objects').is_dir():
                continue
            walk = self.git('--git-dir', str(store), 'rev-list', '--objects', '--no-object-names', '--all', '--reflog',
                            '--indexed-objects', cwd=self.live)
            objects += self.git('--git-dir', str(store), 'cat-file', '--batch', data=walk.stdout, cwd=self.live).stdout
        found.update((mark, 'object') for mark in MARK.findall(objects))
        return found, ''

    def start(self, exe, args, **env):
        """Outputs are short enough for a pipe, and failures of regular files cannot reach one."""
        env = dict(self.repo.env, **self.trace, OV_IO_UNLINK='1', OV_IO_UNLINK_AT='1', OV_IO_CREATE='1',
                   OV_IO_LOG=str(self.base / 'io'), **env)
        (self.base / 'io').write_bytes(b'')
        with (self.base / 'kinds').open('wb') as kinds:
            if 'OV_IO_OP' not in env or 'OV_OP' in env:
                env['OV_TRACE_FD'] = str(kinds.fileno())
            self.child = sp.Popen([exe, *args], cwd=self.root, env=env, stdin=sp.DEVNULL, stdout=sp.PIPE,
                                  stderr=sp.STDOUT, start_new_session=True, pass_fds=(kinds.fileno(),))

    def wait(self):
        """The exit status, or None when the writer has stopped at its site."""
        end = time.monotonic() + overlap.TIMEOUT
        while time.monotonic() < end:
            pid, status = os.waitpid(self.child.pid, os.WNOHANG | os.WUNTRACED)
            if pid:
                if os.WIFSTOPPED(status):
                    return None
                self.child.returncode = os.waitstatus_to_exitcode(status)
                with self.child.stdout as out:
                    self.said = out.read()
                return self.child.returncode
            time.sleep(.002)
        os.killpg(self.child.pid, signal.SIGKILL)
        self.child.wait()
        raise RuntimeError(('timeout', self.child.args))

    def log(self):
        data = (self.base / 'io').read_bytes()
        rows = [data[i:i + 1024].rstrip(b'\0').decode(errors='replace') for i in range(0, len(data), 1024)]
        return [tuple(row.replace(str(self.live) + '/', '').split(' ', 1)) for row in rows]

    def sites(self):
        """(kind, ordinal, path) of each stop. Paths are known unless helpers wrote too."""
        kinds, count, out = (self.base / 'kinds').read_text().split(), Counter(), []
        paths = [(op, path) for op, path in self.log() if op in LOGGED.values()]
        paired = [k for k in kinds if k in LOGGED]
        known = [LOGGED[k] for k in paired] == [op for op, _ in paths]
        rest, last = iter(paths), ''
        for kind in kinds:
            count[kind] += 1
            if known and kind in LOGGED:
                last = next(rest)[1]
            if kind in WEIGHT and 'gc.pid' not in last:
                out.append((kind, count[kind], last if known else ''))
        return out

    def interfere(self, item, before, touched, client):
        """One completed action of a peer: (its description, markers it wrote, reference it set)."""
        rng, mark, kind = random.Random(item['seed'] + 'peer' + item['peer']), item['mark'], item['peer']
        text = mark + '\n'
        root = self.linked if self.linked.is_dir() and rng.random() < .15 else self.root
        names = [n for n in touched if not n.startswith('ref:') and rng.random() < .8]
        path = root / rng.choice((*PATHS, 'u0', 'd/u1', 'new', 'ig0'))
        if names:
            path = self.live / rng.choice(names)
        refs = sorted(before) or ['refs/heads/main']
        changed = [n[4:] for n in touched if n.startswith('ref:')]
        ref = rng.choice(changed) if changed and rng.random() < .7 else rng.choice(refs)
        done, moved = sp.CompletedProcess([], 0), None
        try:
            if kind == 'edit' and path.is_file():
                with path.open('a') as file:
                    file.write(text)
            elif kind in ('edit', 'replace', 'create'):
                path.parent.mkdir(parents=True, exist_ok=True)
                draft = self.live / 'draft'
                draft.write_text(text)
                draft.replace(path)
            elif kind == 'delete':
                path.unlink()
                return f'delete {path.relative_to(self.live)}', [], None
            elif kind == 'attributes':
                path = self.root / '.gitattributes'
                with path.open('a') as file:
                    file.write(f'# {mark}\nf1 text eol=crlf\n')
            elif kind == 'message':
                path = self.repo.dot / 'COMMIT_EDITMSG'
                path.write_text(text)
        except OSError as error:
            return f'{kind} {path.name}: {error.strerror}', [], None
        if kind == 'symlink':
            # What a command meets behind a link is not its own to write or remove.
            path = self.root / rng.choice((*PATHS, 'd', 'd'))
            outside = self.live / 'outside' / mark
            outside.mkdir(parents=True)
            written = []
            for name in ('f0', 'f3', 'f4'):
                (outside / name).write_text(f'{mark}{name}zz\n')
                written.append(f'{mark}{name}zz'.encode())
            try:
                if path.is_dir() and not path.is_symlink():
                    shutil.rmtree(path)
                else:
                    path.unlink(missing_ok=True)
                path.symlink_to(outside if path.name == 'd' else outside / 'f0')
            except OSError as error:
                return f'symlink {path.name}: {error.strerror}', written, None
            return f'symlink {path.relative_to(self.live)}', written, None
        if kind == 'resolve':
            unmerged = self.git('diff', '--name-only', '--diff-filter=U').stdout.decode().split()
            for name in unmerged:
                (self.root / name).write_text(f'{mark}\n')
            done = self.git('add', '--', *unmerged) if unmerged else done
            path, mark = self.root / 'resolved', mark if unmerged else None
        elif kind == 'run':
            args = rng.choice(SECOND).format(m=mark).split()
            old = self.refs()
            done = sp.run([client, *args], cwd=self.root, env=self.repo.env, stdin=sp.DEVNULL, stdout=sp.PIPE,
                          stderr=sp.STDOUT, timeout=overlap.TIMEOUT)
            head = self.git('symbolic-ref', '-q', 'HEAD').stdout.strip().decode()
            new = self.refs().get(head)
            moved = (head, new) if head and args[0] in ('commit', 'merge') and new != old.get(head) else None
            path, mark = Path(shlex.join(args[:2])), mark if args[0] == 'commit' else None
            if moved and done.returncode:
                # It may fail after publishing; what it published must stay.
                done = sp.CompletedProcess([], 0)
        elif kind == 'config':
            done = self.git('config', 'peer.key', mark)
        elif kind == 'stage':
            cwd = self.linked if self.linked in path.parents else self.root
            name = path.relative_to(cwd) if cwd in path.parents else Path('f0')
            path = cwd / name
            oid = self.must('hash-object', '-w', '--stdin', data=text.encode(), cwd=cwd)
            done = self.git('update-index', '--add', '--cacheinfo', f'100644,{oid},{name}', cwd=cwd)
        elif kind in ('move-ref', 'create-ref', 'stash'):
            old = self.refs()
            ref = 'refs/heads/' + mark if kind == 'create-ref' else 'refs/stash' if kind == 'stash' else ref
            parent = old.get(ref) or self.git('rev-parse', 'HEAD').stdout.strip().decode()
            tree = self.git('rev-parse', parent + '^{tree}').stdout.strip().decode()
            new = self.must('commit-tree', '-p', parent, *(['-p', parent] if kind == 'stash' else []), '-m', mark, tree)
            done = (self.git('stash', 'store', '-m', mark, new) if kind == 'stash'
                    else self.git('update-ref', '--create-reflog', ref, new, old.get(ref, '0' * len(new))))
            path, moved = Path(ref), (ref, new)
        elif kind == 'delete-ref':
            done, path, moved, mark = self.git('update-ref', '-d', ref), Path(ref), (ref, None), None
        elif kind == 'commit':
            done, path = self.git('commit', '-q', '--allow-empty', '-m', mark), Path('HEAD')
            head = self.git('symbolic-ref', '-q', 'HEAD').stdout.strip().decode()
            moved = (head, self.refs().get(head)) if head else None
        elif kind == 'worktree':
            done = self.git('worktree', 'add', '-q', '--lock', '--reason', mark, '--detach', '../peer', 'HEAD')
            path = Path('peer')
        what = f'{kind} {path.relative_to(self.live) if path.is_absolute() else path}'
        if done.returncode:
            return f'{what}: refused', [], None
        return what, [mark.encode()] if mark else [], moved


def private(where):
    return where not in (None, 'object', 'worktree', 'state')


def judge(before, discard, destroyed, written, after, said, killed):
    """The one oracle: markers which had to survive and cannot be read back."""
    problems = []
    for mark in sorted((set(before) - set(discard) - set(destroyed)) | set(written)):
        where = after.get(mark)
        if where is None:
            problems.append('lost ' + mark.decode())
        elif private(where) and where != before.get(mark) and not killed:
            # A private copy only helps if the message leads to it.
            if not any(part.encode() in said for part in Path(where).parts if re.search('fori|tmp', part)):
                problems.append(f'unnamed {mark.decode()} in {where}')
    return problems


def judge_refs(before, clean, after, moves, ancestor, success):
    # An autostash which no longer applies joins the stashes, as in Git.
    problems = [f'reference {ref} changed' for ref, old in before.items()
                if clean.get(ref) == old != after.get(ref) and ref not in moves
                and not (ref == 'refs/stash' and after.get(ref) and ancestor(old, ref))]
    for ref, new in moves.items() if success else ():
        now = after.get(ref)
        kept = not now or now != before.get(ref) if new is None else now == new or bool(now) and ancestor(new, now)
        if not kept:
            problems.append(f"peer's {ref} replaced")
    return problems


def attempt(case, exe, args, item, sites, clean, first=False):
    """Run one command from the saved state. Returns problems and a description."""
    case.restore()
    (before, _), refs = case.readable(), case.refs()
    discard, clean_refs, touched = clean
    destroyed, written, moves, done = set(), [], {}, []
    killed = False
    site, second = sites or (None, None)
    mode = item['mode']
    then = item['then'] if mode == 'twice' else None

    def act(this=item):
        nonlocal written
        old, _ = case.readable()
        what, new, moved = case.interfere(this, refs, touched, exe)
        gone = set(old or ()) - set(case.readable()[0] or ())
        destroyed.update(gone)
        written = [m for m in written if m not in gone] + new
        if moved:
            moves[moved[0]] = moved[1]
        done.append(what)

    def next_peer():
        return dict(item, peer=item['peer2'], mark=item['mark'][:-2] + 'bzz')

    def failing(where):
        hit = case.base / 'hit'
        shutil.rmtree(hit, ignore_errors=True)
        full = {'OV_IO_FULL': '1'} if where[0] == 'write' and where[1] % 2 else {}
        return hit, dict(OV_IO_OP=where[0], OV_IO_NTH=str(where[1]), OV_IO_ERR=str(FAULTS[where[0]]),
                         OV_IO_HIT=str(hit), **full)

    if first:
        act()
        if second and then == 'peer':
            act(next_peer())
        case.start(exe, args)
        status = case.wait()
    elif not site:
        case.start(exe, args)
        status = case.wait()
    elif mode == 'fail':
        hit, env = failing(site)
        case.start(exe, args, **env)
        status = case.wait()
        if not hit.is_dir():
            return None, 'missed'
    else:
        env = dict(OV_OP=site[0], OV_NTH=str(site[1]))
        if then == 'fail' and second:
            env.update(failing(second)[1])
        elif second:
            env['OV_NTH'] += f',{second[1]}'
        case.start(exe, args, **env)
        status = case.wait()
        if status is not None:
            return None, 'missed'
        stops = 0
        while status is None:
            stops += 1
            if mode == 'kill' or then == 'kill' and stops == 2:
                killed = True
                os.killpg(case.child.pid, signal.SIGKILL)
            else:
                try:
                    act(item if stops == 1 else next_peer())
                except (AssertionError, FileNotFoundError):
                    # Between two steps of a rename even Git cannot run there.
                    os.killpg(case.child.pid, signal.SIGKILL)
                    case.wait()
                    return None, 'missed'
                except BaseException:
                    os.killpg(case.child.pid, signal.SIGKILL)
                    case.wait()
                    raise
                os.killpg(case.child.pid, signal.SIGCONT)
            status = case.wait()
    said = case.said
    locks = [str(p.relative_to(case.live)) for p in case.live.rglob('*.lock')]
    for lock in locks:
        # What the user does after making sure that no writer is left.
        (case.live / lock).unlink(missing_ok=True)
    # The trial itself kept the lock whose removal it made fail.
    fault = site if mode == 'fail' else second if then == 'fail' else None
    log = case.log()
    held = log[fault[1] - 1][1] if fault and fault[0] == 'unlink' and len(log) >= fault[1] else None
    # A staged directory moves into place with the lock it could not remove.
    held = held and re.sub(r'\.git/\.fori-stage-[^/]*/', '', held)
    problems = [f'lock {lock} after success' for lock in locks if not status and lock != held]
    if status < 0 and not killed or status in (101, 124, 125):
        problems.append(f'abnormal exit {status}')
    after, error = case.readable(said)
    if after is None:
        problems.append('unreadable ' + error)
    else:
        problems += judge(before, discard, destroyed, written, after, said, killed)
    problems += judge_refs(refs, clean_refs, case.refs(), moves, case.holds, not status)
    # Git itself leaves a commit graph naming commits which repack has dropped.
    fsck = case.git('-c', 'core.commitGraph=false', 'fsck', '--strict', '--no-dangling')
    if fsck.returncode:
        problems.append('fsck ' + (fsck.stderr + fsck.stdout)[:200].decode(errors='replace'))
    return problems, dict(exit=status, peer=', '.join(done) or mode, said=said[-400:].decode(errors='replace'))


def reference(case, args):
    """What Git does with this command and no peer: discarded markers, references, touched names."""
    case.restore()
    before, refs = case.readable()[0], case.refs()
    old = {str(f.relative_to(case.live)): d for f, d in case.files()}
    case.start(overlap.GIT, args)
    case.wait()
    # Named objects do not count here: the command was asked to drop them.
    after, clean = case.readable()[0], case.refs()
    new = {str(f.relative_to(case.live)): d for f, d in case.files()}
    touched = {n for n in old.keys() | new.keys() if '.git/' not in n and old.get(n) != new.get(n)}
    touched |= {'ref:' + r for r in refs.keys() | clean.keys() if refs.get(r) != clean.get(r)}
    # A private file left by an earlier failure is no reason to expect the content in public places.
    discard = {m for m in before if m not in after or private(after[m]) and not private(before[m])}
    return discard, clean, sorted(touched)


def faults(log):
    """(operation, ordinal, path) of each call which can be made to fail."""
    count, out = Counter(), []
    for op, path in log:
        count[op] += 1
        if op in FAULTS and 'gc.pid' not in path:
            out.append((op, count[op], path))
    return out


def choose(item, points, log):
    """One site, and for two interruptions a second one, or None."""
    rng = random.Random(item['seed'] + 'site')
    options = faults(log) if item['mode'] == 'fail' else points
    if not options:
        return None

    def pick(options):
        # Objects are only ever added; look mostly at what can be replaced or removed.
        weights = [WEIGHT.get(k, 2) * (.1 if re.search(r'objects/|^[0-9a-f]{38,}$', p) else 1) for k, _, p in options]
        return rng.choices(options, weights)[0]

    site = pick(options)
    if item['mode'] != 'twice':
        return site, None
    later = (faults(log) if item['then'] == 'fail'
             else [p for p in points if p[0] == site[0] and p[1] > site[1]])
    return site, pick(later) if later else None


def play(base, trace, spec, subject, stats=None):
    """Run a plan until its first finding."""
    shutil.rmtree(base, ignore_errors=True)
    algorithm, table = spec['format']
    case = Case(base, trace, table, algorithm)
    case.build(spec['seed'], spec['steps'])
    exe = subject
    for command in spec['commands']:
        args = command['args']
        case.save()
        clean = reference(case, args)
        problems, info = attempt(case, exe, args, dict(mode='alone', then=None), None, clean)
        said, log = info['said'], case.log()
        points = case.sites()
        if stats is not None and 'not supported by fori yet' in said:
            stats['unsupported ' + args[0]] += 1
        if problems:
            item = dict(mode='alone', then=None)
            return case, args, item, clean, dict(command=' '.join(args), mode='alone', sites=None,
                                                 problems=problems, **info)
        for item in command['trials'] if exe == subject else ():
            sites = choose(item, points, log)
            if not sites:
                continue
            problems, info = attempt(case, exe, args, item, sites, clean)
            if stats is not None:
                if problems is None:
                    stats['missed'] += 1
                else:
                    stats.update((item['mode'], 'on ' + args[0], f"in {algorithm}{'/reftable' if table else ''}"))
            if problems:
                return case, args, item, clean, dict(command=' '.join(args), mode=item['mode'], sites=sites,
                                                     problems=problems, **info)
            if item['mode'] == 'kill' or item['mode'] == 'twice' and item['then'] == 'kill':
                exe = overlap.GIT
                break
    return None


def shared(ours, gits):
    """Whether Git showed every problem. Object IDs and what fsck meets first vary between runs."""
    kind = lambda p: 'fsck' if p.startswith('fsck ') else HEX.sub('ID', p)
    return {kind(p) for p in ours} <= {kind(p) for p in gits or ()}


def like_git(case, args, item, clean, finding):
    """Where Git, as the writer from the same state, shows the same problems; None if nowhere."""
    # Git leaves the deletions to a second program, which does not stop. Ask that one.
    if args[:2] == ['cherry-pick', '--skip']:
        args = ['reset', '--merge']
    elif args[:2] == ['submodule', 'deinit']:
        args = ['submodule--helper', *args[1:]]
    elif args[:2] == ['submodule', 'add']:
        args = ['config', '-f', '.gitmodules', f'submodule.{args[-1]}.path', args[-1]]
    elif args[:2] == ['bisect', 'reset']:
        args = ['checkout', 'main', '--']

    def has(sites, first=False):
        return shared(finding['problems'], attempt(case, overlap.GIT, args, item, sites, clean, first)[0])

    if has(None):
        return 'alone'
    if item['mode'] == 'alone':
        return None
    log, points = case.log(), case.sites()
    site, second = finding['sites']
    if item['mode'] != 'fail' and has(finding['sites'], first=True):
        return 'serial'
    likeness = lambda p: (p[0] != site[0], Path(p[2]).name != Path(site[2]).name)
    tried = 0
    for other in sorted(faults(log) if item['mode'] == 'fail' else points, key=likeness):
        later = [None]
        if second:
            later = faults(log) if item['then'] == 'fail' else [p for p in points if p[0] == other[0] and p[1] > other[1]]
            later = sorted(later, key=lambda p: (p[0] != second[0], Path(p[2]).name != Path(second[2]).name))[:3]
        for then in later:
            tried += 1
            if has((other, then)):
                return f'at {other[0]} {other[2]}#{other[1]}'
            if tried >= 60:
                return None
    return None


def shrink(spec, fails):
    """Drop commands, then set-up steps, while the same kind of finding remains."""
    for key in ('commands', 'steps'):
        at = 0
        while at < len(spec[key]):
            less = dict(spec, **{key: spec[key][:at] + spec[key][at + 1:]})
            if less['commands'] and fails(less):
                spec = less
            else:
                at += 1
    return spec


def kinds(finding):
    return finding['mode'], tuple(sorted({p.split()[0] for p in finding['problems']}))


def label(finding):
    site = finding['sites'][0] if finding['sites'] else ('', 0, '')
    return (*kinds(finding), finding['command'].split()[0], site[0], Path(site[2]).name, finding['peer'].split()[0])


def hunt(seed, trace, subject, known, only=None):
    stats, spec = Counter(), plan(seed)
    if only:
        spec['commands'] = [spec['commands'][i] for i in only[0]]
        spec['steps'] = [s for s in spec['steps'] if s in only[1]]
    with tempfile.TemporaryDirectory(prefix='interference-') as td:
        base = Path(td).resolve() / 'case'
        result = play(base, trace, spec, subject, stats)
        if not result:
            return stats, None

        def count_shared(finding):
            stats[f"shared {finding['command'].split()[0]} {'+'.join(kinds(finding)[1])}"] += 1

        if subject != overlap.GIT and like_git(*result):
            count_shared(result[4])
            return stats, None
        same, seen = kinds(result[4]), label(result[4])
        known[seen] += 1
        if known[seen] > 3 and not only:
            stats['repeated'] += 1
            return stats, None

        def fails(less):
            found = play(base, trace, less, subject)
            return bool(found) and kinds(found[4]) == same

        if not only:
            original = plan(seed)['commands']
            spec = shrink(spec, fails)
            result = play(base, trace, spec, subject)
            if not result:
                return stats, dict(seed=seed, unstable=True, command=seen[2], problems=list(same[1]))
            indexes = [original.index(c) for c in spec['commands']]
            if subject != overlap.GIT and like_git(*result):
                count_shared(result[4])
                return stats, None
        else:
            indexes = only[0]
        again = f"--seed {seed} --only {','.join(map(str, indexes))}/{','.join(spec['steps'])}"
        return stats, dict(again=again, format=spec['format'], **result[4])


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--count', type=int, default=1)
    parser.add_argument('--minutes', type=float)
    parser.add_argument('--jobs', type=int, default=4)
    parser.add_argument('--only', help='COMMANDS/STEPS as printed with a finding')
    parser.add_argument('--git', action='store_true', help='run the same schedule with Git as the writer')
    opts = parser.parse_args()
    only = None
    if opts.only:
        commands, steps = opts.only.split('/')
        only = [int(n) for n in commands.split(',')], steps.split(',')
    subject = overlap.GIT if opts.git else overlap.FORI
    end = time.monotonic() + opts.minutes * 60 if opts.minutes else None
    total, known = Counter(), Counter()
    with tempfile.TemporaryDirectory(prefix='interference-') as td:
        base = Path(td).resolve()
        trace = overlap.build_trace(base, io_errors=True)
        for exe in {subject, overlap.GIT}:
            overlap.require_dynamic(exe, trace, base)

        def run(seed):
            if end and time.monotonic() > end:
                return Counter(), None
            try:
                return hunt(seed, trace, subject, known, only)
            except Exception as error:
                return Counter(errors=1), dict(seed=seed, error=repr(error)[:500])

        seeds = range(opts.seed, opts.seed + (10**6 if end else opts.count))
        with ThreadPoolExecutor(opts.jobs) as pool:
            for at in range(0, len(seeds), 64):
                if end and time.monotonic() > end:
                    break
                for stats, finding in pool.map(run, seeds[at:at + 64]):
                    total += stats
                    if finding:
                        total['findings'] += 1
                        print(json.dumps(finding), flush=True)
    print(json.dumps(total, sort_keys=True), flush=True)
    return int(bool(total['findings']))


if __name__ == '__main__':
    sys.exit(main())
