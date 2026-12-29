#!/usr/bin/env python3
"""Replay a working day without fallback. Compare both repositories at every step."""

import argparse
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
import tempfile
import time

from run import KINDS, Repo, binary, difference
from state import FANOUT, object_path, objects, references


def snapshot(repo):
    state = repo.state()
    for key in ('objects', 'references'):
        if 'error' in state[key]:
            raise AssertionError((key, state[key]['error']))
    peer = repo.base/'peer/.git'
    if peer.exists():
        # The two senders may pack the same objects in different orders.
        # Compare decoded contents, keeping orphan pack components visible.
        for read in (objects, references):
            value = read(repo.git, peer, repo.env)
            if 'error' in value:
                raise AssertionError(value['error'])
            state['peer/'+read.__name__] = value
        storage = object_path(repo.algo)
        for path in list(state):
            if not path.startswith('peer/.git/objects/'):
                continue
            key = 'repo/' + path.removeprefix('peer/')
            if FANOUT.fullmatch(key):
                del state[path]
            elif storage.fullmatch(key):
                file = repo.base/path
                if file.parent.name != 'pack' or all(file.with_suffix(ext).is_file() for ext in ('.idx', '.pack')):
                    del state[path]
    return state


class Day:
    def __init__(self, base, git, fori, kind):
        self.kind = kind
        self.count = 0
        self.clients = (git, fori)
        self.repos = [Repo(base/name, git, kind) for name in ('upstream', 'candidate')]
        for repo in self.repos:
            template = repo.base/'empty'
            template.mkdir()
            editor = repo.base/'sequence-editor'
            editor.write_text('#!/bin/sh\nset -eu\ngrep -q "^pick " "$1"\n'
                              'sed "2s/^pick /fixup /" "$1" > "$1.new"\nmv "$1.new" "$1"\n')
            editor.chmod(0o755)
            repo.env.update(FORI_SERVER=git, GIT_SEQUENCE_EDITOR=str(editor),
                            GIT_DEFAULT_HASH=repo.algo, GIT_DEFAULT_REF_FORMAT=kind.split('-')[1],
                            GIT_TEMPLATE_DIR=str(template))

    def write(self, name, text):
        for repo in self.repos:
            repo.write(name, (text+'\n').encode())

    def run(self, *args, code=0, machine=False, cwd='.'):
        self.count += 1
        label = f'{self.kind} #{self.count} {cwd} {args}'
        results, states = [], []
        for repo, client in zip(self.repos, self.clients):
            repo.cwd = repo.root/cwd
            date = f'{1700000000 + self.count} +0000'
            repo.env.update(GIT_AUTHOR_DATE=date, GIT_COMMITTER_DATE=date)
            argv = [arg.replace('$HOME', str(repo.base)) for arg in args]
            result = repo.normalize(repo.call(client, argv))
            repo.cwd = repo.root
            if result[0] != code:
                raise AssertionError(f'{label} {client}: expected {code}, got {result!r}')
            results.append(result)
            states.append(snapshot(repo))
        delta = difference(*states, 'state')
        if not delta and machine:
            delta = difference(results[0][1], results[1][1], 'stdout')
        if delta:
            raise AssertionError(f'{label}: {delta}')
        return results[0][1]

    def inspect(self):
        self.run('status', '--porcelain=v2', '-z', machine=True)
        self.run('diff', '--raw', '-z', machine=True)

    def record(self, path, text, message):
        self.write(path, text)
        self.inspect()
        self.run('add', '--', path)
        self.run('diff', '--cached', '--raw', '-z', machine=True)
        self.run('commit', '-m', message)
        self.run('rev-parse', 'HEAD', machine=True)

    def topic(self):
        run = self.run
        self.record('README', 'Project', 'initial')
        run('tag', 'base')
        run('switch', '-c', 'topic')
        self.record('src/widget', 'prototype', 'widget')
        self.write('src/widget', 'finished')
        run('commit', '-a', '--fixup=HEAD')
        run('rebase', '-i', 'main')
        if run('rev-list', '--count', 'main..HEAD', machine=True) != b'1\n':
            raise AssertionError('editor did not fold fixup')
        self.write('README', 'Topic')
        run('stash', 'push', '-m', 'notes')
        run('stash', 'list', machine=True)
        run('stash', 'pop')
        run('commit', '-a', '-m', 'notes')
        run('commit', '--amend', '-m', 'topic-notes')
        run('switch', 'main')
        self.write('README', 'Main')
        run('commit', '-a', '-m', 'introduction')
        run('merge', 'topic', code=1)
        run('ls-files', '-u', '-z', machine=True)
        self.inspect()
        self.write('README', 'Main\nTopic')
        run('add', 'README')
        run('commit', '-m', 'integrate')
        run('branch', '-d', 'topic')

    def iterations(self):
        run = self.run
        for feature in ('parse', 'render', 'export', 'preview', 'search', 'sort', 'sync', 'print'):
            run('switch', '-c', feature)
            self.record(f'tests/{feature}', f'expect {feature}', f'specify-{feature}')
            self.record(f'src/{feature}', f'implement {feature}', f'implement-{feature}')
            self.record(f'docs/{feature}', f'usage: {feature}', f'document-{feature}')
            run('merge-base', 'main', 'HEAD', machine=True)
            run('log', '--format=%H', 'main..HEAD', machine=True)
            run('diff', '--name-status', '-z', 'main', 'HEAD', machine=True)
            run('ls-files', '-s', '-z', machine=True)
            run('switch', 'main')
            run('merge', '--ff-only', feature)
            run('branch', '-d', feature)
            run('status', '--porcelain', '-z', machine=True)

    def cleanup(self):
        run = self.run
        self.write('README', 'Temporary')
        run('add', 'README')
        run('restore', '--staged', 'README')
        self.inspect()
        run('restore', 'README')
        run('mv', 'docs/print', 'docs/printing')
        run('status', '--porcelain=v2', '-z', machine=True)
        run('commit', '-m', 'rename-manual')
        run('switch', '-c', 'hotfix')
        self.record('src/print', 'print with margins', 'margins')
        run('switch', 'main')
        run('cherry-pick', 'hotfix')
        run('branch', '-D', 'hotfix')
        run('rm', 'docs/printing')
        run('commit', '-m', 'remove-manual')
        run('revert', '--no-edit', 'HEAD')
        self.inspect()

    def release(self):
        run = self.run
        run('worktree', 'add', '-b', 'release', '../linked')
        run('worktree', 'list', '--porcelain', machine=True)
        self.write('../linked/README', 'Release')
        run('commit', '-a', '-m', 'release', cwd='../linked')
        run('worktree', 'remove', '../linked')
        run('merge', '--ff-only', 'release')
        run('tag', '-a', 'v1', '-m', 'release')
        run('tag', '--list', machine=True)
        run('bisect', 'start', '--first-parent', 'HEAD', 'base')
        run('bisect', 'good')
        run('bisect', 'reset')

    def publish(self):
        run = self.run
        run('init', '--bare', '-b', 'main', '../peer/.git')
        # Do not race receive-pack's detached maintenance against the snapshot.
        run('config', 'receive.autoGC', 'false', cwd='../peer/.git')
        run('remote', 'add', 'origin', '$HOME/peer/.git')
        run('push', 'origin', 'main')
        run('push', 'origin', 'v1')
        run('switch', '-c', 'upstream')
        self.record('NEWS', 'Ready', 'announcement')
        run('push', 'origin', 'upstream:main')
        run('switch', 'main')
        run('pull', '--ff-only', 'origin', 'main')
        run('rev-parse', 'HEAD', 'origin/main', machine=True)
        run('init', '-b', 'main', '../source')
        run('config', 'maintenance.auto', 'false', cwd='../source')
        self.write('../source/lib', 'api')
        run('add', 'lib', cwd='../source')
        run('commit', '-m', 'library', cwd='../source')
        run('-c', 'protocol.file.allow=always', 'submodule', 'add', '../../source', 'lib')
        run('submodule', 'status', machine=True)
        run('commit', '-m', 'dependency')
        self.inspect()

    def replay(self):
        self.topic()
        self.release()
        self.iterations()
        self.cleanup()
        self.publish()
        for repo in self.repos:
            for directory in ('.', '../source', 'lib', '../peer/.git'):
                repo.setup('-C', directory, 'fsck', '--full', '--no-dangling')
        print(f'{self.kind}: {self.count} commands equal, fsck clean', flush=True)


def replay(kind, git, fori):
    with tempfile.TemporaryDirectory() as tmp:
        Day(Path(tmp).resolve(), git, fori, kind).replay()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--git', type=binary, required=True)
    parser.add_argument('--fori', type=binary, required=True)
    parser.add_argument('--kinds', nargs='+', choices=KINDS, default=KINDS)
    parser.add_argument('--jobs', type=int, default=4)
    args = parser.parse_args()
    start = time.monotonic()

    # Each snapshot decodes the complete index and reflogs in Python.
    with ProcessPoolExecutor(max_workers=args.jobs) as pool:
        runs = [pool.submit(replay, kind, args.git, args.fori) for kind in args.kinds]
        for run in runs:
            run.result()
    print(f'{time.monotonic() - start:.1f}s elapsed')


if __name__ == '__main__':
    main()
