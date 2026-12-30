"""Reject non-system dynamic dependencies before transferring macOS clients."""
import argparse
from pathlib import Path
import shutil
import subprocess
import tarfile
from tempfile import TemporaryDirectory


# Thin and universal Mach-O headers, both byte orders. Git also installs scripts and templates.
MAGIC = {n.to_bytes(4, order) for n in (0xfeedface, 0xfeedfacf, 0xcafebabe, 0xcafebabf)
         for order in ('little', 'big')}


def check(path, name):
    lines = subprocess.check_output(['otool', '-L', path], text=True).splitlines()
    libraries = [line.strip().split(' (compatibility version ', 1)[0] for line in lines if line.startswith((' ', '\t'))]
    if not libraries:
        raise ValueError(f'{name}: no dynamic library information')
    for library in libraries:
        if not library.startswith(('/usr/lib/', '/System/')) or '..' in Path(library).parts:
            raise ValueError(f'{name}: non-system dependency {library}')


def archive(path):
    # Read regular members only; never materialize archive paths or follow links.
    with tarfile.open(path) as tar, TemporaryDirectory() as tmp:
        binary = Path(tmp) / 'client'
        for member in tar:
            if not member.isfile():
                continue
            with tar.extractfile(member) as source:
                header = source.read(4)
                if header not in MAGIC:
                    continue
                with binary.open('wb') as dest:
                    dest.write(header)
                    shutil.copyfileobj(source, dest)
                check(binary, member.name)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--archive', action='store_true')
    parser.add_argument('path', type=Path)
    args = parser.parse_args()
    if args.archive:
        archive(args.path)
    else:
        check(args.path, args.path)
