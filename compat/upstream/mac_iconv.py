"""Check the pinned Git build's Shift-JIS mapping, independently of the candidate."""
import argparse
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory


def verify(git, *, system=False):
    git = git.absolute()
    with TemporaryDirectory() as tmp:
        env = dict(HOME=tmp, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
        subprocess.run([git, 'init', '-q', '--template=', '--object-format=sha1'], cwd=tmp, env=env, check=True)
        (Path(tmp) / '.gitattributes').write_bytes(b'sjis working-tree-encoding=SHIFT-JIS\n')
        oid = subprocess.check_output([git, 'hash-object', '-w', '--path=sjis', '--stdin'],
                                      cwd=tmp, env=env, input=b'\x81\x5c').strip()
        data = subprocess.check_output([git, 'cat-file', 'blob', oid], cwd=tmp, env=env)
        expected = '\u2014' if system else '\u2015'
        if data != expected.encode():
            raise ValueError(f'expected Shift-JIS 815c -> U+{ord(expected):04X}, got UTF-8 {data.hex()}')
    print(f'Git Shift-JIS: 815c -> U+{ord(expected):04X} verified')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('git', type=Path)
    parser.add_argument('--system', action='store_true', help='expect the macOS system mapping for gitcore')
    args = parser.parse_args()
    verify(args.git, system=args.system)
