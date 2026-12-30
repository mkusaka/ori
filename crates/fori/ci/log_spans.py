"""Measure observed runner log intervals without rewriting stale jobs responses."""
import argparse
from collections import Counter
from datetime import datetime
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile

from runner_status import classify, peak, saved_jobs


STAMP = re.compile(rb'(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{7}Z) (.*)')


def read_log(stream, run, head, *, observe=None):
    start = name = checkout = end = None
    errors = 0
    bound = pending = False
    while line := stream.readline(1 << 20):
        if not line.endswith(b'\n') and len(line) == 1 << 20:
            raise ValueError('oversized log line')
        match = STAMP.fullmatch(line.removeprefix(b'\xef\xbb\xbf').rstrip(b'\r\n'))
        if not match:
            continue
        stamp = match[1].decode('ascii')
        if start is None:
            start = stamp
        text = match[2]
        if observe is not None:
            observe(text)
        if text.startswith(b'Complete job name: '):
            if name is not None:
                raise ValueError('repeated job name')
            name = text.split(b': ', 1)[1].decode()
        if pending:
            checkout = text.decode()
            pending = False
        if checkout is None and text.startswith(b'[command]') and text.endswith(b'git log -1 --format=%H'):
            pending = True
        source = re.fullmatch(rb'  run-id: (\d+)', text) or re.fullmatch(
            rb'Artifact download URL: https://\S+/actions/runs/(\d+)/artifacts/\d+', text)
        if source:
            if int(source[1]) != run:
                raise ValueError(f'{name}: conflicting artifact run ID')
            bound = True
        if text.startswith(b'##[error]'):
            errors += 1
        if text == b'Cleaning up orphan processes':
            end = stamp
    if not name or checkout != head:
        raise ValueError(f'{name}: missing job name or incorrect first checkout')
    return name, start, end, bound, errors


def timestamp(value):
    # Runner logs use seven fractional digits; datetime accepts six on older Python.
    return datetime.fromisoformat(value[:26])


def original_jobs(directory):
    jobs = saved_jobs(directory / 'jobs.json', set())
    identities = {(job['run_id'], job['run_attempt'], job['head_sha']) for job in jobs}
    if len(identities) != 1:
        raise ValueError('need a single run, attempt and head')
    run, attempt, head = identities.pop()
    if attempt != 1 or not re.fullmatch('[0-9a-f]{40}', head):
        raise ValueError('need original attempt and exact head')
    by_name = {}
    for job in jobs:
        if job['conclusion'] == 'skipped':
            continue
        if job['name'] in by_name:
            raise ValueError('ambiguous job name')
        by_name[job['name']] = job
    return run, head, by_name


def full_logs(archive):
    for member in archive.infolist():
        # Step logs repeat the same events. The numeric prefix is not a job ID.
        if re.fullmatch(r'\d+_[^/]+\.txt', member.filename):
            if member.file_size > 128 << 20:
                raise ValueError('oversized full job log')
            yield member


def inspect(directory):
    run, head, by_name = original_jobs(directory)
    print(f'run={run} attempt=1 head={head}')
    counts = Counter()
    intervals = []
    latest = longest = None
    seen = set()
    with ZipFile(directory / 'logs.zip') as archive:
        for member in full_logs(archive):
            with archive.open(member) as stream:
                name, start, end, bound, errors = read_log(stream, run, head)
            if name in seen:
                raise ValueError(f'duplicate full log: {name}')
            seen.add(name)
            job = by_name.pop(name, None)
            state = classify(job) if job else 'unlisted'
            if state == 'success' and not job.get('runner_id'):
                state = 'unassigned'
            counts[state] += 1
            if errors:
                counts['annotated'] += 1
            if not bound or not end:
                reason = 'no-run-marker' if not bound else 'no-cleanup'
                counts[reason] += 1
                print(f'excluded={reason} {name}')
                continue
            first, last = timestamp(start), timestamp(end)
            if last <= first:
                raise ValueError(f'{name}: invalid log interval')
            intervals.append((first, last))
            duration = (last - first).total_seconds()
            if not latest or last > latest[0]:
                latest = last, name
            if not longest or duration > longest[0]:
                longest = duration, name
            print(f"job={job['id'] if job else '-'} snapshot={state} errors={errors} "
                  f'log={duration:.2f}s {name}')
    if not seen:
        raise ValueError('no full job logs')
    for name, job in by_name.items():
        print(f"no-log job={job['id']} snapshot={classify(job)} {name}")
    print(f'logs={len(seen)} timed={len(intervals)} no-log={len(by_name)}', dict(sorted(counts.items())))
    if intervals:
        minutes = sum((end - start).total_seconds() for start, end in intervals) / 60
        span = max(end for _, end in intervals) - min(start for start, _ in intervals)
        maximum, when = peak(intervals)
        print(f'observed minutes={minutes:.2f} span={span.total_seconds():.2f}s peak={maximum} at={when}Z')
        print(f'longest={longest[0]:.2f}s {longest[1]}')
        print(f'last-cleanup={latest[0]}Z {latest[1]}')
    return int(bool(by_name) or counts['success'] != len(seen) or counts['annotated'] > 0
               or len(intervals) != len(seen))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    try:
        raise SystemExit(inspect(parser.parse_args().directory))
    except (BadZipFile, KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
