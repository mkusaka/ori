"""Count a single client tree. Large fixtures and /proc sampling are Linux CI only."""
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tests/compat'))
from https import certificates


def sample(pid, peaks, files, procfs=Path('/proc')):
    proc = procfs / str(pid)
    try:
        status = (proc / 'status').read_text().splitlines()
        name = status[0].split()[1]
        for row in status:
            if row.startswith('VmHWM:'):
                key = f'{name}:{pid}'
                peaks[key] = max(peaks.get(key, 0), int(row.split()[1]) * 1024)
        for fd in (proc / 'fd').iterdir():
            try:
                target = os.readlink(fd)
                if target.startswith(str(root) + '/') and ('(deleted)' in target or '/tmp' in target[len(str(root)):] or '.fori-' in target):
                    st = fd.stat()
                    files[st.st_dev, st.st_ino] = st.st_size
            except (FileNotFoundError, PermissionError):
                pass
        for task in (proc / 'task').iterdir():
            for child in (task / 'children').read_text().split():
                sample(child, peaks, files, procfs)
    except (FileNotFoundError, ProcessLookupError, PermissionError):
        pass


def sampler_check():
    # Simulate procfs on hosts that do not have it. Duplicate handles count only once.
    tree = root / 'proc'
    tmp = root / 'tmp_fori_probe'
    tmp.write_bytes(b'abc')
    for pid, name, child in [('1', 'fori', '2'), ('2', 'fori-http', '')]:
        p = tree / pid
        (p / 'task' / pid).mkdir(parents=True)
        (p / 'task' / pid / 'children').write_text(child)
        (p / 'status').write_text(f'Name:\t{name}\nVmHWM:\t{pid} kB\n')
        (p / 'fd').mkdir()
        (p / 'fd/4').symlink_to(tmp)
    files, peaks = {}, {}
    sample(1, peaks, files, tree)
    assert peaks == {'fori:1': 1024, 'fori-http:2': 2048} and sum(files.values()) == 3
    shutil.rmtree(tree)
    tmp.unlink()


def git(*args):
    return sp.check_output([env['FORI_GIT'], *args], cwd=root, env=env, timeout=120).strip()


def measure(size, proto, op, tip, expected):
    fetch = op == 'fetch'
    fail = op == 'failed-spool'
    dest = 'copy' if fetch else 'sink'
    git('init', '-q', '--bare', '-b', 'main', dest)
    args = ['fetch', url, 'main:refs/heads/result'] if fetch else ['push', url, 'HEAD:refs/heads/result']
    scratch = root / 'tmp'
    (root / 'events').write_text('')
    peaks = {}
    temporary = 0
    with (root / 'err').open('wb') as err:
        proc = sp.Popen([cli, '-C', dest if fetch else 'source', '-c', 'http.version=' + proto, *args],
                        cwd=root, env=dict(env, TMPDIR=str(root / 'blocked' if fail else scratch)),
                        stdout=sp.DEVNULL, stderr=err)
        while proc.poll() is None:
            if large:
                files = {}
                sample(proc.pid, peaks, files)
                temporary = max(temporary, sum(files.values()))
            time.sleep(0.005)
    events = [json.loads(line) for line in (root / 'events').read_text().splitlines()]
    refs = git('-C', dest, 'for-each-ref', '--format=%(objectname)')
    objects = len(git('-C', dest, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    print(json.dumps(dict(size_bytes=size, protocol=proto, operation=op, exit=proc.returncode,
                          resident_peak_bytes=peaks, temporary_peak_bytes=temporary if large else None,
                          requests=len(events), connections=len({e[1] for e in events}),
                          request_bytes=sum(e[3] for e in events), response_bytes=sum(e[4] for e in events),
                          objects=objects, refs=len(refs.splitlines()))), flush=True)
    assert events and all(e[0] == (2 if proto == 'HTTP/2' else 1) and e[5] == 0 for e in events), events
    assert not list(scratch.iterdir()) and not list((root / dest).rglob('*.lock'))
    assert not list(root.rglob('tmp_fori_*'))
    if fail:
        assert proc.returncode == 128 and not refs and not objects and all(e[3] <= 4 for e in events), events
        assert b'Not a directory' in (root / 'err').read_bytes(), (root / 'err').read_bytes()[:300]
    else:
        assert proc.returncode == 0 and refs == tip and objects == expected, (root / 'err').read_bytes()[:300]
        assert sum(e[4 if fetch else 3] >= size for e in events) == 1
        git('-C', dest, 'fsck', '--strict', '--no-dangling')
        if large:
            assert {'fori', 'fori-http', 'fori-tls'} <= {name.split(':')[0] for name in peaks}
            if not fetch:
                assert temporary >= size
    shutil.rmtree(root / dest)


if __name__ == '__main__':
    cli = Path(sys.argv[1]).resolve()
    large = '--large' in sys.argv
    if large and not (os.getenv('GITHUB_ACTIONS') == 'true' and sys.platform == 'linux'):
        raise SystemExit('large counts require Linux CI')
    sizes = {
        'small': 8 << 20,
        'over-former-limit': 80 << 20,
        'large': 256 << 20,
    } if large else {'self-check': 96 << 10}
    cases = {
        'http1-fetch': ('HTTP/1.1', 'fetch'),
        'http1-push': ('HTTP/1.1', 'push'),
        'http1-failed': ('HTTP/1.1', 'failed-spool'),
        'h2-fetch': ('HTTP/2', 'fetch'),
        'h2-push': ('HTTP/2', 'push'),
        'h2-failed': ('HTTP/2', 'failed-spool'),
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        sampler_check()
        certificates(root)
        (root / 'tmp').mkdir()
        (root / 'blocked').touch()
        env = dict(os.environ, HOME=str(root), GIT_CONFIG_NOSYSTEM='1', NO_PROXY='*', no_proxy='*', LC_ALL='C',
                   GIT_AUTHOR_NAME='Test', GIT_COMMITTER_NAME='Test', GIT_AUTHOR_EMAIL='test@example.invalid',
                   GIT_COMMITTER_EMAIL='test@example.invalid', GIT_SSL_CAINFO=str(root / 'ca.pem'))
        with sp.Popen(['node', Path(__file__).with_suffix('.cjs').resolve()], cwd=root, env=env, stdout=sp.PIPE) as server:
            try:
                url = f'https://127.0.0.1:{int(server.stdout.readline())}/repo.git'
                for size in sizes.values():
                    git('init', '-q', '-b', 'main', 'source')
                    chunk = min(size, 1 << 20)
                    for i in range(size // chunk):
                        (root / 'source' / str(i)).write_bytes(os.urandom(chunk))
                    git('-C', 'source', 'add', '.')
                    git('-C', 'source', 'commit', '-qm', 'fixture')
                    git('-C', 'source', 'repack', '-ad', '--window=0')
                    tip = git('-C', 'source', 'rev-parse', 'HEAD')
                    for proto, op in cases.values():
                        measure(size, proto, op, tip, size // chunk + 2)
                    shutil.rmtree(root / 'source')
            finally:
                server.terminate()
