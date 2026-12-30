"""Worktree representation versus the mode and stat tuple kept in the index."""

import hashlib
import os
from pathlib import Path
import tempfile
from state import index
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
    # The regular replacement can reuse the symlink's inode in the same second.
    # Force a stat refresh for both paths regardless of inode reuse.
    assert not (r.root / 'link').is_symlink()
    for name in ('exec', 'link'):
        os.utime(r.root / name, (1550000000, 1550000000))
    yield status
    cached = index((r.root / '.git/index').read_bytes(), r.root, r.algo)
    for i in (0, 1):
        assert cached[i]['stat'][:2] == ('match', 'match'), cached[i]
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


def large_sizes(r):
    # The compat snapshot reads every regular file. Keep the sparse worktree
    # outside that walk and check its inode, length and allocation separately.
    with tempfile.TemporaryDirectory() as work:
        huge = Path(work) / 'huge'
        r.env['GIT_WORK_TREE'] = work
        r.env['GIT_DIR'] = str(r.root / '.git')
        try:
            for size in (1 << 32, (1 << 32) + 7):
                with huge.open('wb') as f:
                    f.truncate(size)
                before = huge.stat()
                assert before.st_size == size and before.st_blocks < 4096
                yield step('add', '-N', 'huge')
                yield step('ls-files', '--stage', '-z')
                after = huge.stat()
                assert os.path.samestat(before, after) and after.st_size == size
                assert before.st_blocks == after.st_blocks and before.st_mtime_ns == after.st_mtime_ns
                r.setup('read-tree', '--empty')
        finally:
            del r.env['GIT_WORK_TREE'], r.env['GIT_DIR']
    oid = r.setup('hash-object', '-w', '--stdin', data=b'small').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '100644', oid, 'huge')
    index = r.root / '.git/index'
    original = index.read_bytes()
    digest = hashlib.new(r.algo).digest_size
    for stored in (1 << 31, 7, 0xffffffff):
        # DIRC header + nine 32-bit fields precede the cached size.
        body = original[:48] + stored.to_bytes(4, 'big') + original[52:-digest]
        index.write_bytes(body + hashlib.new(r.algo, body).digest())
        yield step('ls-files', '--debug')


cases = {'platform.file-modes': modes, 'platform.stat-policy': stat_policy,
         'platform.long-path': long_path, 'platform.large-sizes': large_sizes}
