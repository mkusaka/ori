"""Check core.fsync receipts independently of ordinary mixed-I/O writer results."""
import argparse
from pathlib import Path
from zipfile import BadZipFile, ZipFile
import zlib

from io_delta import ARCHIVE


PLATFORMS = ('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26')
METHODS = ('default', 'fsync', 'writeout-only', 'batch')
GROUPS = ('default', 'none', 'objects', 'derived-metadata', 'committed', 'added', 'all')
# The six components exercised by the publication traces, in write-or-die.h bit order.
COMPONENTS = ('loose-object', 'pack', 'pack-metadata', 'commit-graph', 'index', 'reference')
MASKS = 1 << len(COMPONENTS)
SHARDS = 6
TOTAL = (MASKS + len(GROUPS)) * len(METHODS)


def policy(number):
    if number >= MASKS:
        return GROUPS[number - MASKS]
    # Git matches prefixes: explicitly adding pack would also enable pack-metadata.
    # Retain the default pack bit instead and add the other requested bits back.
    terms = ['-pack-metadata', '-commit-graph'] if number & 2 else ['-all']
    for bit, name in enumerate(COMPONENTS):
        if name != 'pack' and number & (1 << bit):
            terms.append(name)
    return ','.join(terms)


def review(lines, shard):
    """A producer prints one line only after both clients and both stores finish."""
    count = 0
    for number in range(shard, MASKS + len(GROUPS), SHARDS):
        for method in METHODS:
            expected = f'PASS durability {policy(number)} {method}'
            line = next(lines, b'')
            if line != (expected + '\n').encode():
                reason = 'missing' if not line else 'unexpected'
                raise ValueError(f'{reason} row {count + 1}; expected {expected}')
            count += 1
    if next(lines, None) is not None:
        raise ValueError(f'extra output after {count} durability rows')
    return count


def partition(archive, shard):
    copies = archive.namelist().count('durability.log')
    if shard >= SHARDS:
        if copies:
            raise ValueError('unexpected durability partition')
        return 0
    if copies != 1:
        raise ValueError('expected one durability.log')
    try:
        with archive.open('durability.log') as stream:
            # Bound even the first line of a damaged compressed log.
            return review(iter(lambda: stream.readline(256), b''), shard)
    except (BadZipFile, EOFError, RuntimeError, zlib.error) as error:
        raise ValueError('unreadable durability.log') from error


def audit(directory, platform):
    verified = {}
    errors = []
    for path in sorted(directory.glob(f'writer-errors-{platform}-*.zip')):
        if path.name == f'writer-errors-{platform}-volume.zip':
            continue
        match = ARCHIVE.fullmatch(path.name)
        if not match:
            errors.append(f'{path.name}: unknown writer archive')
            continue
        if match[1] != platform:  # The x64 prefix also matches ARM filenames.
            continue
        shard = int(path.stem.rsplit('-', 1)[1])
        if path.name != f'writer-errors-{platform}-{shard}.zip':
            errors.append(f'{path.name}: noncanonical shard number')
            continue
        try:
            with ZipFile(path) as archive:
                verified[shard] = partition(archive, shard)
        except (BadZipFile, EOFError, OSError, ValueError, RuntimeError, zlib.error) as exc:
            errors.append(f'{path.name}: {exc}')
    for shard in range(SHARDS):
        if shard not in verified:
            errors.append(f'{platform}: unverified durability shard {shard}')
    for error in errors:
        print(error)
    print(f'{platform}: {sum(verified.values())}/{TOTAL} durability rows in complete partitions')
    return not errors


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=PLATFORMS)
    args = parser.parse_args()
    raise SystemExit(not audit(args.directory, args.platform))
