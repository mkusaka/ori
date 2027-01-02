#!/usr/bin/env python3
"""Check a shared worktree, with an independent full-scan oracle after each step."""
import argparse
import collections
from concurrent.futures import ThreadPoolExecutor
import contextlib
import mmap
import os
from pathlib import Path
import random
import secrets
import shutil
import signal
import socket
import struct
import subprocess as sp
import sys
import tempfile
import time

STATUS = ['status', '--porcelain=v2', '-z']
PRIVATE = ['-c', 'fori.watch=true']
BUILTIN = ['-c', 'core.fsmonitor=true']
FULL = ['--no-optional-locks', '-c', 'core.fsmonitor=false', '-c', 'core.untrackedCache=false']
PRIVATE_FULL = [*FULL, '-c', 'fori.watch=false']


class Fixture:
    def __init__(self, args, home):
        self.git = args.git.resolve()
        self.fori = args.fori.resolve()
        self.root = home / 'r'
        self.root.mkdir()
        session = secrets.token_hex(8)
        self.socket_dir = Path(f'/tmp/fori-watch-{os.geteuid()}-test-{session}')
        self.socket_dir.mkdir(mode=0o700)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
        self.env.update(HOME=str(home), XDG_CONFIG_HOME=str(home), GIT_CONFIG_NOSYSTEM='1',
                        GIT_CONFIG_GLOBAL='/dev/null', FORI_TRACE_WATCH='1', FORI_TEST_WATCH_ID=session,
                        PATH=str(self.git.parent) + os.pathsep + self.env['PATH'])
        self.traces = collections.Counter()
        self.daemon = None
        self.previous = None
        self.private_only = args.private_only

    def run(self, exe, *argv, index=None, ok=(0,), result=False):
        env = self.env if index is None else dict(self.env, GIT_INDEX_FILE=str(index))
        p = sp.run([exe, *argv], cwd=self.root, env=env, capture_output=True, timeout=60)
        if p.returncode not in ok:
            raise AssertionError((str(exe), argv, p.returncode, p.stdout[:500], p.stderr[:500]))
        self.traces.update(s.decode() for s in p.stderr.splitlines() if s.startswith(b'watch '))
        return (p.returncode, p.stdout) if result else p.stdout

    def g(self, *argv, **kwargs):
        return self.run(self.git, *argv, **kwargs)

    def f(self, *argv, **kwargs):
        return self.run(self.fori, *argv, **kwargs)

    def start(self):
        self.stop()
        sock = self.socket_dir / 'socket'
        sock.unlink(missing_ok=True)
        with (self.root.parent / 'daemon.log').open('wb') as errors:
            self.daemon = sp.Popen([self.fori.with_name('fori-watch')], cwd='/', env=self.env,
                                   stdout=sp.DEVNULL, stderr=errors)
        deadline = time.monotonic() + 60
        while not sock.is_socket():
            if self.daemon.poll() is not None or time.monotonic() > deadline:
                raise AssertionError('test daemon did not start')
            time.sleep(.01)

    def stop(self):
        if self.daemon is not None:
            self.daemon.kill()
            self.daemon.wait(timeout=60)
            self.daemon = None

    def setup(self, seed):
        algo = 'sha256' if seed & 1 else 'sha1'
        refs = 'reftable' if seed & 2 else 'files'
        self.g('init', '-q', '-b', 'main', '--object-format=' + algo, '--ref-format=' + refs)
        (self.root / '.git/info').mkdir(exist_ok=True)
        for key, value in [('user.name', 'Watch'), ('user.email', 'watch@example.org'),
                           ('maintenance.auto', 'false'), ('gc.auto', '0')]:
            self.g('config', key, value)
        (self.root / 'd').mkdir()
        for name in ['base', 'd/x', 'd/y', 'tracked']:
            path = self.root / name
            path.write_text(name + '\n')
            os.utime(path, (1000000000, 1000000000))
        self.g('add', '-A')
        self.g('commit', '-qm', 'first')
        self.g('branch', 'side')
        self.initial = self.g('rev-parse', 'HEAD').strip().decode('ascii')
        hook = self.root / '.git' / 'monitor'
        hook.write_text('''#!/bin/sh
printf '%s %s\\n' "$1" "$2" >>.git/queries
case "$1" in
1) ;;
2) printf 'hook-token\\000' ;;
*) exit 1 ;;
esac
cat .git/reported
''')
        hook.chmod(0o755)
        (self.root / '.git/reported').write_bytes(b'')
        self.start()
        if not self.private_only:
            self.g(*BUILTIN, 'fsmonitor--daemon', 'start')

    def close(self):
        self.stop()
        try:
            if not self.private_only:
                self.g(*BUILTIN, 'fsmonitor--daemon', 'stop', ok=(0, 1, 128))
        finally:
            shutil.rmtree(self.socket_dir)

    def compare(self, step, names):
        if isinstance(step, tuple) and step[-1] == 'dir-mode':
            # The scanner's permission-error policy is independent of the cache.
            # Compare errors as well as successful porcelain results.
            want = self.f(*PRIVATE_FULL, *STATUS, ok=(0, 128), result=True)
            got = self.f(*PRIVATE, *STATUS, ok=(0, 128), result=True)
            if got != want:
                raise AssertionError((step, 'permission', want, got))
            return
        want = self.g(*FULL, *STATUS)
        if self.private_only:
            got = self.f(*PRIVATE, *STATUS)
            if got != want:
                full = self.f(*PRIVATE_FULL, *STATUS)
                raise AssertionError((step, 'private', names, 'Git', want[-450:], 'full', full[-450:],
                                      'observed', got[-450:], dict(self.traces)))
            return
        (self.root / '.git/reported').write_bytes(b''.join(os.fsencode(s) + b'\0' for s in names))
        original = (self.root / '.git/index').read_bytes()
        # Keep the providers' FSMN tokens separate. On an index replacement,
        # start each provider from the new image, never from another tree.
        for label, options in [('private', PRIVATE), ('builtin', BUILTIN), *[
            (f'hook{v}', ['-c', 'core.fsmonitor=.git/monitor', '-c', f'core.fsmonitorHookVersion={v}'])
            for v in (1, 2)
        ]]:
            index = self.root / '.git' / ('index-' + label)
            if original != self.previous or not index.exists():
                index.write_bytes(original)
            got = self.f(*options, *STATUS, index=index)
            if got != want:
                raise AssertionError((step, label, names, 'expected', want[:1800], 'observed', got[:1800]))
        self.previous = original

    def control(self, fault):
        # Inject faults only in an isolated test peer. The executable under
        # comparison is the same binary used by the non-mutated runs.
        self.stop()
        sock = self.socket_dir / 'socket'
        sock.unlink(missing_ok=True)
        index = self.root / '.git/index-private'
        pending = [b'tracked\0']
        (self.root / 'tracked').write_bytes(b'proof of a missed change\n')
        want = self.g(*FULL, *STATUS)
        before = self.traces['watch private partial']
        with socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(max_workers=1) as pool:
            listener.bind(str(sock))
            listener.listen()
            listener.settimeout(60)
            task = pool.submit(self.f, *PRIVATE, *STATUS, index=index)
            conn, _ = listener.accept()
            with conn, conn.makefile('rb') as req:
                conn.settimeout(60)
                assert req.read(4) == b'FW01'
                for _ in range(2):
                    size, = struct.unpack('>I', req.read(4))
                    req.read(size)
                assert req.read(1) == b'\1', 'missing baseline for control'
                token = req.read(24)
                journal = []
                if fault == 'omit-path':
                    # Keep a second path and make the reply internally consistent.
                    # This exercises partial selection, not the length check.
                    journal.extend([b'd/x\0', *pending])
                    journal.pop()
                    pos, = struct.unpack('>Q', token[16:])
                    token = token[:16] + struct.pack('>Q', pos + len(journal[0]))
                elif fault == 'no-cookie':
                    # The change is still queued when the answer is sent.
                    assert pending
                elif fault == 'stale-token':
                    # A new journal wrongly accepts the previous epoch.
                    pending.clear()
                else:
                    raise AssertionError(fault)
                conn.sendall(b'FW01' + token + b'\1' + struct.pack('>I', len(b''.join(journal))) + b''.join(journal))
            got = task.result()
            if not want or got == want:
                raise AssertionError(('control not caught', fault, want, got))
            if fault == 'omit-path':
                assert self.traces['watch private partial'] > before, self.traces
            print('control caught:', fault, flush=True)
        sock.unlink()
        (self.root / 'tracked').write_text('tracked\n')
        old = 1000000000 + ['omit-path', 'no-cookie', 'stale-token'].index(fault) + 1
        os.utime(self.root / 'tracked', (old, old))
        self.start()
        self.g('update-index', '--refresh')
        self.compare('recover', ['/'])
        self.compare('clean', [])

    def smoke(self):
        self.compare('cold', [])
        self.compare('warm', [])
        self.compare('hot', [])
        if not self.traces['watch private empty reuse=true']:
            raise AssertionError(('no private reuse', self.traces))
        if not self.traces['watch git empty reuse=true']:
            raise AssertionError(('no Git reuse', self.traces))
        builtin = (self.root / '.git/index-builtin').read_bytes()
        if b'builtin:' not in builtin or b'builtin:fake' in builtin:
            raise AssertionError('missing live builtin cursor')
        queries = (self.root / '.git/queries').read_bytes().splitlines()
        if [q.split()[0] for q in queries] != [b'1', b'2'] * 3:
            raise AssertionError(('expected one query per command', queries))
        index = self.root / '.git/index-private'
        witness, = [p for p in self.socket_dir.glob('clean-*') if p.stat().st_size > 56]
        data = witness.read_bytes()
        witness.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
        before = self.traces['watch private full reuse=false']
        assert self.f(*PRIVATE, *STATUS, index=index) == b''
        assert self.traces['watch private full reuse=false'] == before + 1
        for fault in ['omit-path', 'no-cookie', 'stale-token']:
            self.control(fault)
        (self.root / 'tracked').write_text('modified and longer\n')
        self.compare('write', ['tracked'])
        self.f(*PRIVATE, 'add', '-u')
        self.g('commit', '-qm', 'upstream after fori')
        self.compare('commit', ['/'])
        (self.root / 'fresh').write_text('new file\n')
        self.f(*BUILTIN, 'add', '-A')
        self.g(*BUILTIN, 'commit', '-qm', 'shared index')
        (self.root / 'fresh').write_text('new body\n')
        if not self.f(*PRIVATE, 'diff', '--raw', '-z'):
            raise AssertionError('worktree diff missed change')
        self.f(*PRIVATE, 'commit', '-a', '-m', 'changed')
        self.compare('commit -a', ['/'])
        self.start()
        self.compare('restart', [])
        self.daemon.send_signal(signal.SIGSTOP)
        try:
            (self.root / 'fresh').write_text('after daemon stop\n')
            self.compare('stopped', ['fresh'])
        finally:
            self.daemon.send_signal(signal.SIGCONT)
        self.compare('resumed', ['fresh'])
        self.g('reset', '--hard', 'HEAD')

    def edges(self):
        # Same index, alternating clients. Neither the status output nor the
        # new FSMN bitmap is allowed to hide a change from the next command.
        self.g(*BUILTIN, *STATUS)
        for n, (first, second) in enumerate(((self.g, self.f), (self.f, self.g))):
            (self.root / 'tracked').write_text(f'other reader {n}\n')
            expected = self.g(*FULL, *STATUS)
            assert first(*BUILTIN, *STATUS) == expected
            assert second(*BUILTIN, *STATUS) == expected
        self.g('reset', '--hard', 'HEAD')
        self.g('init', '-q', 'nested')
        self.compare('nested repository', ['nested/'])
        shutil.rmtree(self.root / 'nested')
        (self.root / 'd').rename(self.root / 'elsewhere')
        (self.root / 'd').symlink_to('elsewhere', target_is_directory=True)
        self.compare('directory replaced by link', ['nested/', 'd/', 'elsewhere/'])
        (self.root / 'd').unlink()
        (self.root / 'elsewhere').rename(self.root / 'd')
        self.compare('directory restored', ['d/', 'elsewhere/'])
        # The worktree has not changed between the last two observations.
        # The externally supplied exclusion rule has.
        (self.root / 'exclude-me').write_text('untracked')
        exclude = self.root / '.git/info/exclude'
        previous = exclude.read_bytes() if exclude.exists() else b''
        exclude.write_bytes(b'exclude-me\n')
        self.compare('ignored', ['exclude-me'])
        self.compare('ignored warm', [])
        assert b'exclude-me' not in self.g(*FULL, *STATUS)
        exclude.write_bytes(previous)
        self.compare('external ignore rule', [])
        (self.root / 'exclude-me').unlink()
        self.compare('removed', ['exclude-me'])
        # A rule reached through a second link can change without an event
        # on the directory containing its worktree name.
        rules = self.root.parent / 'outside'
        rules.write_text('hidden\n.gitignore\n')
        os.link(rules, self.root / '.gitignore')
        (self.root / 'hidden').touch()
        self.compare('linked rules', ['hidden', '.gitignore'])
        self.compare('linked rules warm', [])
        rules.write_text('.gitignore\n')
        self.compare('external writer', [])
        (self.root / 'hidden').unlink()
        (self.root / '.gitignore').unlink()
        self.compare('rules removed', ['hidden', '.gitignore'])

        # Automatic hook negotiation may issue two process calls for the
        # one observation. A disabled optional lock cannot publish FSMN.
        fallback = self.root / '.git/fallback'
        fallback.write_text('''#!/bin/sh
printf '%s\\n' "$1" >>.git/attempt
if test "$1" != 1; then exit 1; fi
cat .git/reported
''')
        fallback.chmod(0o755)
        cfg = ['--no-optional-locks', '-c', 'core.fsmonitor=.git/fallback']
        index = self.root / '.git/index'
        before = index.read_bytes()
        assert self.f(*cfg, *STATUS) == self.g(*FULL, *STATUS)
        assert (self.root / '.git/attempt').read_bytes() == b'2\n1\n'
        (self.root / 'tracked').write_text('protocol check\n')
        expected = self.g(*FULL, *STATUS)
        assert expected
        for script in ['exit 1', 'printf invalid']:
            fallback.write_text('#!/bin/sh\n' + script + '\n')
            assert self.f(*cfg, *STATUS) == expected
        assert before == index.read_bytes() and not (self.root / '.git/index.lock').exists()
        self.g('reset', '--hard', 'HEAD')

    def nested(self):
        # Each provider has a different GIT_INDEX_FILE. It belongs to the
        # superproject, not the child, even when both have a monitor.
        root = self.root / 'nested'
        algo = self.g('rev-parse', '--show-object-format').decode().strip()
        self.g('init', '-q', '-b', 'main', '--object-format=' + algo, 'nested')

        def child(*args):
            return self.g('-C', 'nested', *args)

        def check(label, expected):
            want = self.g(*FULL, *STATUS)
            assert (want.startswith(expected) if expected else not want), (label, want)
            self.compare(label, ['nested/'])
            print('nested:', algo, label, repr(want[:10]), '4/4 equal', flush=True)

        child('config', 'user.name', 'Nested')
        child('config', 'user.email', 'nested@example.org')
        shutil.copy(self.root / '.git/monitor', root / '.git/monitor')
        (root / '.git/reported').write_bytes(b'/\0')
        (root / 'f').write_text('first\n')
        child('add', 'f')
        child('commit', '-qm', 'first')
        check('embedded repository', b'? nested/')
        self.g('add', 'nested')
        self.g('commit', '-qm', 'record gitlink')
        check('clean gitlink', b'')
        check('unchanged gitlink', b'')
        (root / 'new').touch()
        check('untracked in child', b'1 .M S..U')
        (root / 'new').unlink()
        (root / 'f').write_text('modified child\n')
        check('modified in child', b'1 .M S.M.')
        child('add', 'f')
        check('staged in child', b'1 .M S.M.')
        child('switch', '-qc', 'side')
        child('commit', '-qm', 'child changes')
        check('child HEAD moved', b'1 .M SC..')
        child('switch', '-q', 'main')
        check('child switched back', b'')
        shutil.rmtree(root)
        check('removed gitlink', b'1 .D S...')
        root.mkdir()
        check('empty gitlink directory', b'')
        print('nested repository: 10 states x 4 providers equal full Git', flush=True)

    def bitmap(self):
        # Hold the hook cursor constant so the entire extension, including
        # dirty ordinals and EWAH framing, can be compared byte for byte.
        def pair(args, names, stamp):
            (self.root / '.git/reported').write_bytes(names)
            observations = []
            for tool in [self.g, self.f]:
                index = self.root / '.git' / ('bitmap-' + tool.__name__)
                if not index.exists():
                    shutil.copyfile(self.root / '.git/index', index)
                # Each preceding command may have rewritten its own index on
                # a different clock tick. Give both clients the same racy set.
                os.utime(index, (stamp, stamp))
                out = tool('-c', 'core.fsmonitor=.git/monitor', '-c', 'core.fsmonitorhookversion=2',
                           *args, index=index)
                data = index.read_bytes()
                start = data.index(b'FSMN') + 8
                size = int.from_bytes(data[start-4:start], 'big')
                observations.append((out, data[start:start+size]))
            assert observations[0] == observations[1], (args, observations)
        # Stage and refresh treat racy entries differently. Exercise both
        # sides of the second boundary for two slots, leaving base racy.
        tick = int(time.time()) - 3600
        for name in ('tracked', 'fresh'):
            os.utime(self.root / name, (tick, tick))
        os.utime(self.root / 'base', (tick + 1, tick + 1))
        self.g('update-index', '--refresh')
        for stage, stamp in [('-u', tick), ('-A', tick + 1)]:
            pair(['add', stage], b'/\0', stamp)
            pair(STATUS, b'', stamp)
        pair(STATUS, b'', tick + 1)
        (self.root / 'base').write_text('changed once\n')
        pair(STATUS, b'base\0', tick + 1)
        pair(['add', '-u'], b'base\0', tick + 1)
        pair(STATUS, b'', tick + 1)
        (self.root / 'new').write_text('new\n')
        pair(['add', '-A'], b'new\0', tick + 1)
        pair(STATUS, b'', tick + 1)
        (self.root / 'new').unlink()
        self.g('reset', '--hard', 'HEAD')
        self.compare('bitmap cleanup', ['/'])
        print('hook v2 shared FSMN bytes equal', flush=True)

    def barrier(self, root, since=None):
        # The public command must fall back on a gap. Also ask directly to
        # prove this stress run retained all the subscriptions concurrently.
        gitfile = (root / '.git').read_bytes().rstrip(b'\n')
        assert gitfile.startswith(b'gitdir: ')
        gitdir = (root / os.fsdecode(gitfile[8:])).resolve()
        query = bytearray(b'FW01')
        for name in (root, gitdir):
            raw = os.fsencode(name)
            query.extend(struct.pack('>I', len(raw)) + raw)
        query.extend(b'\0' if since is None else b'\1' + since)
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(60)
            conn.connect(str(self.socket_dir / 'socket'))
            conn.sendall(query)
            with conn.makefile('rb') as reply:
                header = reply.read(4)
                if not header and since is None:
                    # No answer means no token. At cold start, e.g. when a
                    # pending root event arrives, reset the entire fixture's
                    # subscriptions before generating any workload.
                    return None, set()
                assert header == b'FW01', ('missing delivery barrier', root,
                                          (self.root.parent / 'daemon.log').read_bytes()[-500:])
                token = reply.read(24)
                assert len(token) == 24
                if since is None:
                    assert reply.read(1) == b'\0'
                    return token, set()
                assert reply.read(1) == b'\1', ('lost subscription', root)
                assert since[:16] == token[:16]
                size, = struct.unpack('>I', reply.read(4))
                assert size <= 256 * 1024
                paths = reply.read(size)
                assert size == len(paths) == int.from_bytes(token[16:], 'big') - int.from_bytes(since[16:], 'big')
                return token, set(paths.split(b'\0'))

    def stress(self, trees, changes):
        roots = [self.root.parent / f'wt-{i}' for i in range(trees)]
        for root in roots:
            self.g('worktree', 'add', '-q', '--detach', str(root), self.initial)
        self.start()
        try:
            for _ in range(5):
                tokens = {}
                for root in roots:
                    token, _ = self.barrier(root)
                    if token is None:
                        print('cold subscription gap', root.name,
                              (self.root.parent / 'daemon.log').read_bytes()[-500:], flush=True)
                        break
                    tokens[root] = token
                if len(tokens) == trees:
                    break
            assert len({token[:16] for token in tokens.values()}) == trees
            for root in roots:
                self.f('-C', str(root), *PRIVATE, *STATUS)
            expected = {root: {b'base'} for root in roots}
            for n in range(changes):
                root = roots[n % trees]
                name = f'd/name-{n}'
                (root / name).write_text(f'event {n}')
                expected[root].add(os.fsencode(name))
            for root in roots:
                (root / 'base').write_text('tracked in linked worktree\n')
            for root in roots:
                _, events = self.barrier(root, tokens[root])
                assert expected[root] <= events, (root, expected[root] - events)
            print('verified subscriptions', trees, 'delivered paths', changes + trees, flush=True)
            def pair(root):
                cwd = ['-C', str(root)]
                self.g(*cwd, *BUILTIN, 'fsmonitor--daemon', 'start')
                want = self.g(*cwd, *FULL, *STATUS)
                with ThreadPoolExecutor(max_workers=2) as clients:
                    replies = [clients.submit(self.f, *cwd, *provider, *STATUS)
                               for provider in (PRIVATE, BUILTIN)]
                    for reply in replies:
                        if reply.result() != want:
                            raise AssertionError(('linked worktree', root))
                if self.g(*cwd, *BUILTIN, *STATUS) != want:
                    raise AssertionError(('upstream after fori', root))
                self.g(*cwd, *BUILTIN, 'fsmonitor--daemon', 'stop')
            with ThreadPoolExecutor(max_workers=2) as pool:
                list(pool.map(pair, roots))
            print('linked worktrees', trees, 'changes', changes, 'concurrent clients and upstream equal', flush=True)
        finally:
            for root in roots:
                if (self.root / '.git/worktrees' / root.name / 'fsmonitor--daemon.ipc').is_socket():
                    self.g('-C', str(root), *BUILTIN, 'fsmonitor--daemon', 'stop', ok=(0, 1, 128))

    def mapped_write(self):
        with (self.root / 'tracked').open('r+b') as fd:
            data = mmap.mmap(fd.fileno(), 0, access=mmap.ACCESS_WRITE)
        with data:
            # The mapping is already open when a clean baseline is saved.
            before = self.traces['watch private empty reuse=true']
            for _ in range(4):
                self.compare('warm mapped baseline', [])
                if self.traces['watch private empty reuse=true'] > before:
                    break
            else:
                raise AssertionError(('no reusable baseline for mapped edit', self.traces))
            data[0] = ord('o')
            data.flush()
            content = data[:]
        time.sleep(2)
        self.compare('mapping closed', ['tracked'])
        self.f(*PRIVATE, 'add', '-A')
        assert self.g('diff', '--cached', '--name-only') == b'tracked\n'
        self.g('reset', '-q', 'HEAD', '--', 'tracked')
        self.f(*PRIVATE, 'commit', '-qam', 'mapped write')
        assert self.g('show', 'HEAD:tracked') == content
        print('closed mapping detected and staged by both commands', flush=True)

    def changed_index(self):
        self.g('update-index', '--index-version=4')
        self.compare('compressed index anchor', [])
        self.compare('live compressed index', [])
        self.g('rm', '-q', '--cached', 'd/y')
        before = self.traces['watch private partial']
        self.compare('index-only deletion exposes an untracked path', [])
        assert self.traces['watch private partial'] > before, self.traces
        self.g('add', 'd/y')
        self.compare('restored index row', [])

    def refresh_diff(self):
        self.compare('anchor', [])
        staged = self.root / 'd/y'
        staged.write_text('staged for diff HEAD\n')
        os.utime(staged, (1000000001, 1000000001))
        self.f(*PRIVATE, 'add', 'd/y')
        self.compare('staged anchor', ['d/y'])
        self.compare('live staged anchor', [])
        (self.root / 'tracked').write_text('updated for diff\n')
        for argv in [('diff',), ('diff', '--stat'), ('diff', 'HEAD')]:
            before = self.traces['watch private partial']
            assert self.f('--no-optional-locks', *PRIVATE, *argv) == self.g(*FULL, *argv)
            assert self.traces['watch private partial'] > before, (argv, self.traces)
        before = self.traces['watch private partial']
        self.f(*PRIVATE, 'commit', '-qam', 'diff edit')
        assert self.traces['watch private partial'] > before, self.traces
        self.g(*FULL, 'diff-files', '--quiet')

    def linux_topology(self):
        self.compare('topology anchor', [])
        before = self.traces['watch private unavailable reuse=false']
        (self.root / 'new').mkdir()
        (self.root / 'new/file').write_text('created before subscription\n')
        self.compare('created and filled', ['new/file'])
        assert self.traces['watch private unavailable reuse=false'] > before, self.traces
        self.compare('fresh subscription', [])
        (self.root / 'd/x').rename(self.root / 'new/x')
        self.compare('move between watched directories', ['d/x', 'new/x'])
        self.g('reset', '--hard', 'HEAD')
        shutil.rmtree(self.root / 'new')
        self.start()

    def refresh_writes(self):
        self.compare('anchor', [])
        for argv in [('add', '-A'), ('commit', '-qam', 'edit'), ('stash', 'push', '-qm', 'edit'),
                     ('reset', '--hard', 'HEAD'), ('switch', '-f', 'side')]:
            (self.root / 'tracked').write_text(f'change before {argv[0]}\n')
            self.f(*PRIVATE, *argv)
            self.g(*FULL, 'diff-files', '--quiet')
            before = self.traces['watch private partial']
            self.compare(argv[0], ['tracked'])
            assert self.traces['watch private partial'] > before, (argv, self.traces)
        print('partial after add, commit -a, stash, reset, and switch', flush=True)
        (self.root / 'tracked').write_text('stage before ordinary commit\n')
        self.f(*PRIVATE, 'add', '-A')
        self.compare('staged', ['tracked'])
        self.f(*PRIVATE, 'commit', '-qm', 'staged')
        before = self.traces['watch private empty reuse=true'] + self.traces['watch private partial']
        self.compare('ordinary commit', [])
        after = self.traces['watch private empty reuse=true'] + self.traces['watch private partial']
        assert after > before, self.traces

    def random_steps(self, seed, steps):
        rng = random.Random(seed)
        files = ['base', 'tracked', 'd/x', 'd/y', 'Case', 'case', 'é', 'e\u0301', 'ignored.tmp']
        order = ['write', 'delete', 'rename', 'symlink', 'chmod', 'ignore', 'add', 'commit', 'switch', 'reset',
                 'kill', 'stop', 'link', 'exclude', 'unchanged', 'dir-mode']
        branch = 'main'
        counts = collections.Counter()
        for n in range(steps):
            op = order[n] if n < len(order) else rng.choice(order + ['write'] * 6 + ['add', 'delete', 'rename'])
            if n >= len(order) and op in ('stop', 'kill') and rng.randrange(10):
                op = 'write'
            name, other = rng.sample(files, 2)
            a, b = self.root / name, self.root / other
            # A commit deleting both tracked children can remove d on switch.
            if op in ('write', 'symlink', 'link', 'stop', 'rename'):
                a.parent.mkdir(exist_ok=True)
                if op == 'rename':
                    b.parent.mkdir(exist_ok=True)
            tool = rng.choice([self.git, self.fori])
            names = [name]
            counts[op] += 1
            if op == 'write':
                a.unlink(missing_ok=True)
                a.write_text(f'{seed} changed {n}\n')
            elif op == 'delete':
                a.unlink(missing_ok=True)
            elif op == 'rename':
                if os.path.lexists(a):
                    a.replace(b)
                names.append(other)
            elif op == 'symlink':
                a.unlink(missing_ok=True)
                a.symlink_to('base')
            elif op == 'link':
                a.unlink(missing_ok=True)
                (self.root / 'fresh').touch(exist_ok=True)
                os.link(self.root / 'fresh', a)
                names.append('fresh')
            elif op == 'chmod':
                if a.is_file() and not a.is_symlink():
                    a.chmod(a.stat().st_mode ^ 0o100)
                names = ['/']
            elif op in ('ignore', 'exclude'):
                name = '.gitignore' if op == 'ignore' else '.git/info/exclude'
                (self.root / name).write_text(rng.choice(['*.tmp\n', 'case\n', '!case\n', '']))
                names = [name] if op == 'ignore' else []
            elif op in ('add', 'commit', 'switch', 'reset'):
                args = list(PRIVATE if tool == self.fori else FULL if self.private_only else BUILTIN)
                if op == 'add':
                    args += ['add', rng.choice(['-u', '-A'])]
                elif op == 'commit':
                    args += ['commit', '-a', '-m', f'seed {seed} step {n}']
                elif op == 'switch':
                    branch = 'side' if branch == 'main' else 'main'
                    args += ['switch', '-f', branch]
                else:
                    args += ['reset', '--hard', 'HEAD']
                self.run(tool, *args, ok=(0, 1) if op == 'commit' else (0,))
                counts[tool.name + ':' + op] += 1
                names = ['/']
            elif op == 'kill':
                self.start()
            elif op == 'stop':
                self.daemon.send_signal(signal.SIGSTOP)
                a.unlink(missing_ok=True)
                a.write_text('during stop\n')
            else:
                names = []
            directory = self.root / 'd'
            if op == 'dir-mode' and directory.is_dir():
                directory.chmod(rng.choice([0o400, 0o100]))
            try:
                self.compare((seed, n, op), names)
            finally:
                if op == 'dir-mode' and directory.is_dir():
                    directory.chmod(0o755)
                if op == 'stop':
                    self.daemon.send_signal(signal.SIGCONT)
        self.g('fsck', '--no-dangling')
        print('seed', seed, 'steps', steps, 'comparisons', steps * (1 if self.private_only else 4), dict(counts), dict(self.traces), flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--git', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--first', type=int, default=0)
    parser.add_argument('--seeds', type=int, default=20)
    parser.add_argument('--steps', type=int, default=500)
    parser.add_argument('--linked', type=int)
    parser.add_argument('--private-only', action='store_true')
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    for seed in range(args.first, args.first + args.seeds):
        with tempfile.TemporaryDirectory(prefix='fw-', dir='/tmp') as tmp:
            with contextlib.closing(Fixture(args, Path(tmp).resolve())) as test:
                test.setup(seed)
                if args.private_only:
                    if seed == args.first:
                        test.mapped_write()
                        test.changed_index()
                    test.refresh_diff()
                    if sys.platform.startswith('linux'):
                        test.linux_topology()
                    else:
                        test.refresh_writes()
                else:
                    test.smoke()
                    test.edges()
                    test.bitmap()
                test.random_steps(seed, args.steps)
                if seed == args.first and not args.private_only:
                    count = args.linked if args.linked is not None else (150 if args.steps >= 500 else 0)
                    if count:
                        test.stress(count, 2048 if count >= 150 else 8)
        if seed == args.first and not args.private_only:
            with tempfile.TemporaryDirectory(prefix='fw-child-', dir='/tmp') as child:
                with contextlib.closing(Fixture(args, Path(child).resolve())) as nested:
                    nested.setup(seed)
                    nested.nested()


if __name__ == '__main__':
    main()
