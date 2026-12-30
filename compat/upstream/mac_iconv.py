"""Check the pinned Git build's Shift-JIS mapping, independently of the candidate."""
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


def verify(git):
    git = git.absolute()
    with TemporaryDirectory() as tmp:
        env = dict(HOME=tmp, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
        subprocess.run([git, 'init', '-q', '--template=', '--object-format=sha1'], cwd=tmp, env=env, check=True)
        (Path(tmp) / '.gitattributes').write_bytes(b'sjis working-tree-encoding=SHIFT-JIS\n')
        oid = subprocess.check_output([git, 'hash-object', '-w', '--path=sjis', '--stdin'],
                                      cwd=tmp, env=env, input=b'\x81\x5c').strip()
        data = subprocess.check_output([git, 'cat-file', 'blob', oid], cwd=tmp, env=env)
        if data != '\u2015'.encode():
            raise ValueError(f'expected GNU Shift-JIS 815c -> U+2015, got UTF-8 {data.hex()}')
    print('Git Shift-JIS: 815c -> U+2015 verified')


if __name__ == '__main__':
    verify(Path(sys.argv[1]))
