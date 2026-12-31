"""Check macOS I/O archives against the writer plan of the tested checkout."""
import argparse
from collections import Counter
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile

from durability_results import SHARDS, partition
from io_delta import DRIVER, FILTER_CLASS, GC_CLASSES, SUMMARY, member as log_lines, read_log
from mixed_jobs import io_jobs


GC_VERDICTS = tuple(label.encode() for label in GC_CLASSES)


def marker(line, path, kind, assigned, seen, counts):
    fields = line.split(maxsplit=4)
    baseline = fields[2:3] == [b'baseline']
    if len(fields) != 5 or (baseline and fields[0] != b'FAIL'):
        raise ValueError(f'{path.name}: malformed retirement marker')
    writer = fields[3 if baseline else 2].decode()
    if writer not in assigned or len(seen) >= 1024:
        raise ValueError(f'{path.name}: unexpected retirement marker')
    if fields[0] == b'verified':
        label = line.rstrip()
        if len(label) > 4096 or label in seen:
            raise ValueError(f'{path.name}: invalid or repeated retirement label')
        seen.add(label)
    counts[kind, writer, fields[0].decode()] += 1


def receipts(path, row, *, retirements=None, stream=None, timings=None, durability_errors=None):
    groups = [line.split() for line in row['writers'].splitlines()]
    expected = [kind + '.log' for kind, *_ in groups]
    if row['shard'] < SHARDS:
        expected.append('durability.log')
    totals = Counter()
    with ZipFile(path if stream is None else stream) as archive:
        if sorted(archive.namelist()) != sorted(expected):
            raise ValueError(f'{path.name}: wrong log inventory, expected {expected}')
        if row['shard'] < SHARDS:
            try:
                totals['durability'] = partition(archive, row['shard'])
            except ValueError as error:
                # Platform review can still report independent ordinary trials from a red job.
                if durability_errors is None:
                    raise ValueError(f'{path.name}: invalid durability evidence: {error}') from error
                durability_errors.append(f'{path.name}: {error}')
            if timings is not None:
                timings['durability'] = archive.getinfo('durability.log').date_time
        for kind, *writers in groups:
            member = archive.getinfo(kind + '.log')
            if member.file_size > 128 << 20:
                raise ValueError(f'{path.name}: oversized {kind} log')
            with archive.open(member) as lines:
                remaining = iter(writers)
                failed = retirement_failures = classified = 0
                has_gc = False
                seen = set()
                assigned = set(writers)
                result = None
                while line := lines.readline(1 << 20):
                    if len(line) == 1 << 20 and not line.endswith(b'\n'):
                        raise ValueError(f'{path.name}: oversized {kind} line')
                    if retirements is not None and line.startswith(b'verified merge cleanup without replay '):
                        cleanup = re.fullmatch(rb"verified merge cleanup without replay "
                                               rb"\('unlink', [1-9]\d*, '\.git/\.fori-stage-#(/0)?', (28|5)\)",
                                               line.rstrip())
                        if not cleanup or 'merge-driver' not in assigned:
                            raise ValueError(f'{path.name}: unexpected merge cleanup')
                        if cleanup.groups() in seen:
                            raise ValueError(f'{path.name}: repeated merge cleanup')
                        seen.add(cleanup.groups())
                        retirements[kind, 'merge-driver', 'cleanup'] += 1
                        continue
                    if line.startswith((b'verified retirement ', b'FAIL retirement ')):
                        retirement_failures += line.startswith(b'FAIL ')
                        if retirements is not None:
                            marker(line, path, kind, assigned, seen, retirements)
                        continue
                    match = re.match(rb'^(\S+) (sha\S+) baseline ', line)
                    missed = re.match(rb'^FAIL (\S+) baseline ', line)
                    if match or missed:
                        if result is not None:
                            raise ValueError(f'{path.name}: {kind} baseline after summary')
                        writer = (match or missed)[1].decode()
                        if writer != next(remaining, None) or (match and match[2].decode() != kind):
                            raise ValueError(f'{path.name}: {kind} writer baselines differ from the plan')
                        failed += bool(missed)
                    if line.startswith(GC_VERDICTS):
                        has_gc = True
                        classified += 1
                    elif line.startswith((DRIVER.encode(), FILTER_CLASS.encode())):
                        classified += 1
                    if not line.startswith(b'I/O writers '):
                        continue
                    summary = SUMMARY.fullmatch(line.decode().rstrip())
                    if not summary or result is not None:
                        raise ValueError(f'{path.name}: expected one {kind} summary')
                    result = tuple(map(int, summary.groups('0')))
            if next(remaining, None) is not None:
                raise ValueError(f'{path.name}: {kind} writer baselines differ from the plan')
            if result is None:
                raise ValueError(f'{path.name}: expected one {kind} summary')
            count, planned, passed, failures, stopped = result
            if stopped != classified or classified > planned - passed:
                raise ValueError(f'{path.name}: inconsistent classified GC, driver or filter counts')
            if classified:
                rows = log_lines(archive, member.filename)
                if has_gc:
                    import gc_results
                    gc_results.review(rows, kind, platform=row.get('os'))
                else:
                    read_log(rows, kind, platform=row.get('os'), require_targets=True)
                totals['classified'] += classified
            if (count != len(writers) or not planned or not len(seen) <= passed <= planned
                    or failures < failed + retirement_failures):
                raise ValueError(f'{path.name}: invalid {kind} totals')
            if timings is not None:
                timings[kind] = member.date_time, planned, passed, failures, classified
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
          f"{totals['passed']}/{totals['planned']} trials passed, {totals['failures']} failures, "
          f"{totals['classified']} classified non-passes, {totals['durability']} durability rows")
    return int(bool(totals['failures']) or totals['passed'] != totals['planned'])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    try:
        raise SystemExit(replay(parser.parse_args().directory))
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
