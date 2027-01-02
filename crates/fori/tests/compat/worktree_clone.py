"""Check opt-in worktree population against the ordinary checkout."""
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import threading


def main():
    git = os.environ['FORI_GIT']
    fori = os.environ['FORI']
    os.umask(0o022)
    with tempfile.TemporaryDirectory(prefix='worktree-clone-') as tmp:
        base = Path(tmp)
        src = base / 'source'
        src.mkdir()

        def run(exe, cwd, *args):
            return subprocess.check_output([exe, '-C', cwd, *args])

        run(git, src, 'init', '-q')
        run(git, src, 'config', 'core.filemode', 'true')
        old = 946684800
        for path in ('clean/nested/file', 'clean/executable', 'ignored/nested/file', 'edited/file', 'racy/file', 'writer/file'):
            file = src / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(b'original\n' * 2048)
            os.utime(file, (old, old))
        (src / 'clean/executable').chmod(0o755)
        (src / 'links').mkdir()
        (src / 'links/link').symlink_to('../clean/executable')
        (src / '.gitignore').write_text('*.ignored\n', encoding='ascii')
        run(git, src, 'add', '.')
        run(git, src, '-c', 'user.name=Example', '-c', 'user.email=example@example.invalid', 'commit', '-qm', 'base')
        (src / 'ignored/extra.ignored').write_bytes(b'untracked\n')
        (src / 'edited/file').write_bytes(b'edited\n')
        racy = src / 'racy/file'
        racy.write_bytes(b'modified\n' * 2048)
        os.utime(racy, (old, old))
        os.utime(src / '.git/index', (old, old))
        # Keep this one source entry racy without making the clean group racy.
        for subtree in ('clean', 'ignored/nested'):
            for file in (src / subtree).rglob('*'):
                if file.is_file():
                    os.utime(file, (old - 2, old - 2))
        run(git, src, 'add', '--', 'clean', 'ignored/nested')
        os.utime(src / '.git/index', (old, old))

        ordinary, candidate = base / 'ordinary', base / 'candidate'
        run(fori, src, '-c', 'fori.worktreeClone=false', 'worktree', 'add', '-q', '--detach', ordinary)
        started, finished = threading.Event(), threading.Event()

        def writer():
            while not finished.is_set():
                temp = src / 'writer/replacement'
                temp.write_bytes(b'concurrent\n')
                temp.replace(src / 'writer/file')
                started.set()
                finished.wait(0.001)

        with_writer = threading.Thread(target=writer)
        with_writer.start()
        started.wait()
        try:
            run(fori, src, '-c', 'fori.worktreeClone=true', 'worktree', 'add', '-q', '--detach', candidate)
        finally:
            finished.set()
            with_writer.join()

        def contents(root):
            result = {}
            for path in root.rglob('*'):
                relative = path.relative_to(root)
                if relative == Path('.git'):
                    continue
                mode = path.lstat().st_mode
                body = os.readlink(path) if stat.S_ISLNK(mode) else path.read_bytes() if stat.S_ISREG(mode) else None
                result[relative] = (mode, body)
            return result

        assert contents(candidate) == contents(ordinary)
        staged = run(git, candidate, 'ls-files', '--stage', '-z')
        assert staged == run(git, ordinary, 'ls-files', '--stage', '-z')
        for line in staged.rstrip(b'\0').split(b'\0'):
            fields, name = line.split(b'\t', 1)
            mode, oid, _ = fields.split()
            if mode.startswith(b'100'):
                data = (candidate / os.fsdecode(name)).read_bytes()
                blob = b'blob %d\0' % len(data) + data
                assert hashlib.new('sha1' if len(oid) == 40 else 'sha256', blob).hexdigest().encode() == oid
        assert run(fori, candidate, 'status', '--porcelain', '--ignored') == b''
        assert run(fori, ordinary, 'status', '--porcelain', '--ignored') == b''
        assert (src / 'writer/file').read_bytes() == b'concurrent\n'
        if os.environ.get('EXPECT_CLONE') == '1':
            for file in ('clean/nested/file', 'ignored/nested/file'):
                assert (candidate / file).stat().st_mtime_ns == (src / file).stat().st_mtime_ns
                assert (candidate / file).stat().st_ino != (src / file).stat().st_ino
                assert (ordinary / file).stat().st_mtime_ns != (src / file).stat().st_mtime_ns
        print('worktree checkout matches ordinary population')


if __name__ == '__main__':
    main()
