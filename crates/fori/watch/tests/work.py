#!/usr/bin/env python3
"""Run bench/count.py probes on repeated, unchanged, non-racy images."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile

from compare import Fixture, PRIVATE, STATUS

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'bench'))
import count


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--git', type=Path, required=True)
    parser.add_argument('--fori', type=Path, required=True)
    parser.add_argument('--sizes', nargs='+', type=int, default=[64, 4096])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='fw-count-', dir='/tmp') as tmp:
        home = Path(tmp).resolve()
        with contextlib.closing(Fixture(args, home)) as f:
            f.setup(0)
            if not count.bench.LINUX:
                sp.run(['cc', '-O2', '-dynamiclib', count.bench.HERE / 'darwin.c',
                        '-o', home / 'count.dylib'], check=True)
            os.environ.clear()
            os.environ.update(f.env)
            os.environ.pop('FORI_TRACE_WATCH', None)
            rows = []
            for size in sorted(args.sizes):
                for i in range(size):
                    name = f.root / 'd' / f'file-{i}'
                    name.write_bytes(b'stable\n')
                    os.utime(name, (1000000000, 1000000000))
                f.g('add', '-A')
                f.g('commit', '-qm', str(size))
                f.traces.clear()
                for _ in range(3):
                    assert f.f(*PRIVATE, *STATUS) == b''
                assert f.traces['watch private empty reuse=true'], f.traces
                # Unlike a mutation benchmark the reset must not replace the
                # index inode. Verify it stayed byte-for-byte identical.
                index = f.root / '.git/index'
                image = index.read_bytes()
                command = [f.fori, '-C', f.root, *PRIVATE, *STATUS]
                probe = count.linux if count.bench.LINUX else count.darwin
                row = probe(command, Path(os.devnull), lambda: None, home)
                assert 'error' not in row and image == index.read_bytes(), row
                print(json.dumps(dict(files=size + 4, index_bytes=len(image), **row)), flush=True)
                rows.append(row)
            for key in ['lstat', 'lstat64', 'fstatat', 'newfstatat', 'getdents64', 'statx', 'opendir', 'readdir']:
                calls = [row['syscalls'].get(key, 0) for row in rows]
                if max(calls) - min(calls) > 2:
                    raise AssertionError((key, calls))


if __name__ == '__main__':
    main()
