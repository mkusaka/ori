"""Check macOS I/O archives against the writer plan of the tested checkout."""
import argparse
from collections import Counter
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile

from mixed_jobs import io_jobs


def receipts(path, row):
    groups = [line.split() for line in row['writers'].splitlines()]
    expected = [kind + '.log' for kind, *_ in groups]
    if row['shard'] < 6:
        expected.append('durability.log')
    totals = Counter()
    with ZipFile(path) as archive:
        if sorted(archive.namelist()) != sorted(expected):
            raise ValueError(f'{path.name}: wrong log inventory, expected {expected}')
        if row['shard'] < 6 and not archive.getinfo('durability.log').file_size:
            raise ValueError(f'{path.name}: empty durability evidence')
        for kind, *writers in groups:
            with archive.open(kind + '.log') as lines:
                baselines = []
                failed = 0
                summaries = []
                for line in lines:
                    match = re.match(rb'^(\S+) (sha\S+) baseline ', line)
                    if match:
                        baselines.append(tuple(field.decode() for field in match.groups()))
                    missed = re.match(rb'^FAIL (\S+) baseline ', line)
                    if missed:
                        baselines.append((missed[1].decode(), kind))
                        failed += 1
                    summary = re.fullmatch(rb'I/O writers (\d+) planned (\d+) passed (\d+) failures (\d+)',
                                           line.rstrip())
                    if summary:
                        summaries.append(tuple(map(int, summary.groups())))
            if baselines != [(writer, kind) for writer in writers]:
                raise ValueError(f'{path.name}: {kind} writer baselines differ from the plan')
            if len(summaries) != 1:
                raise ValueError(f'{path.name}: expected one {kind} summary')
            count, planned, passed, failures = summaries[0]
            if count != len(writers) or not planned or passed > planned or failures < failed:
                raise ValueError(f'{path.name}: invalid {kind} totals')
            totals.update(writers=count, baseline_failures=failed, planned=planned, passed=passed, failures=failures)
    return totals


def replay(directory):
    rows = {f"writer-errors-macos-26-{row['shard']}.zip": row
            for row in io_jobs('ubuntu-24.04') if row['os'] == 'macos-26'}
    found = {path.name for path in directory.glob('writer-errors-macos-26-*.zip')}
    if found != rows.keys():
        raise ValueError(f'missing {sorted(rows.keys() - found)}, unexpected {sorted(found - rows.keys())}')
    totals = Counter()
    for name, row in rows.items():
        totals.update(receipts(directory / name, row))
    print(f"{len(rows)} archives, {totals['writers']} writer selections, "
          f"{totals['baseline_failures']} failed baselines, "
          f"{totals['passed']}/{totals['planned']} trials passed, {totals['failures']} failures")
    return int(bool(totals['failures']) or totals['passed'] != totals['planned'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    try:
        raise SystemExit(replay(parser.parse_args().directory))
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
