"""Worktree representation versus the mode and stat tuple kept in the index."""

import os
from . import step, status


def modes(r):
    r.write('exec', b'first\n').chmod(0o755)
    os.symlink('exec', r.root / 'link')
    r.setup('add', 'exec', 'link')
    r.setup('commit', '-qm', 'base')
    r.setup('config', 'core.symlinks', 'false')
    r.setup('config', 'core.fileMode', 'false')
    (r.root / 'link').unlink()
    yield step('checkout-index', 'link')
    (r.root / 'exec').chmod(0o644)
    yield status
    r.write('exec', b'changed\n')
    r.write('link', b'elsewhere')
    r.write('new', b'new\n').chmod(0o755)
    yield step('add', 'exec', 'link', 'new')
    yield step('ls-files', '--stage', '-z')
    yield status


def stat_policy(r):
    stamp = 1550000000000000000
    for mode in ('minimal', 'default'):
        for trust in ('false', 'true'):
            r.setup('config', 'core.checkStat', mode)
            r.setup('config', 'core.trustCtime', trust)
            name = mode + trust
            path = r.write(name, b'old\n')
            os.utime(path, ns=(stamp, stamp))
            r.setup('add', name)
            # A second inode with the same coarse mtime and length. Keep the
            # first inode live until the new one exists to prevent recycling.
            other = r.write('replacement', b'new\n')
            os.utime(other, ns=(stamp, stamp))
            other.replace(path)
            yield step('diff-files', '--raw', '-z', '--', name)
            yield step('status', '--porcelain=v2', '-z', '--', name)


def long_path(r):
    name = '/'.join(['longpart' * 20] * 5 + ['end'])
    r.write(name, b'content\n')
    yield step('add', name)
    yield step('ls-files', '-s', '-z')
    yield status


cases = {'platform.file-modes': modes, 'platform.stat-policy': stat_policy,
         'platform.long-path': long_path}
