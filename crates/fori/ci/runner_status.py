"""Inspect saved Actions jobs responses without contacting or changing CI."""
import argparse
from collections import Counter
from datetime import datetime
import json
from pathlib import Path


def classify(job):
    if job['status'] != 'completed':
        return job['status']
    if job['conclusion'] != 'failure':
        return job['conclusion']
    steps = job['steps']
    if any(step['conclusion'] == 'failure' for step in steps):
        return 'failed-step'
    # A lost runner leaves a started step open. Never infer this from an
    # empty log or an unassigned job's synthetic start timestamp alone.
    if job.get('runner_id') and any(step['started_at'] and not step['completed_at']
                                    and not step['conclusion'] for step in steps):
        return 'interrupted?'
    return 'unexplained'


def peak(intervals):
    # End before start at ties: adjacent jobs need not overlap.
    events = [(t, delta) for start, end in intervals if start < end
              for t, delta in ((start, 1), (end, -1))]
    active = maximum = 0
    when = None
    for t, delta in sorted(events):
        active += delta
        if active > maximum:
            maximum, when = active, t
    return maximum, when


def inspect(paths):
    seen = set()
    pools = {}
    pickups = {}
    review = False
    for path in paths:
        data = json.loads(path.read_text())
        if data['total_count'] != len(data['jobs']):
            raise ValueError(f'{path}: incomplete jobs response')
        states = Counter()
        for job in data['jobs']:
            if job['id'] in seen:
                raise ValueError(f"duplicate job {job['id']}")
            seen.add(job['id'])
            state = classify(job)
            if state == 'skipped':
                continue
            states[state] += 1
            label = ','.join(job['labels']) or 'unlabeled'
            if state != 'success':
                review = True
                print(job['run_id'], job['id'], label, state, job['name'],
                      job['created_at'], job['started_at'] if job.get('runner_id') else 'unassigned',
                      job['completed_at'] or '-')
            if not job.get('runner_id') or not job['started_at']:
                continue
            if any(step['conclusion'] == 'success' for step in job['steps']):
                pickup = (job['started_at'], job['id'])
                pickups[label] = max(pickup, pickups.get(label, pickup))
            if job['completed_at']:
                pools.setdefault(label, []).append((job['started_at'], job['completed_at']))
        if not states:
            review = True
        print(path, dict(states) or 'no executed jobs')
    for label, (start, job_id) in pickups.items():
        print(label, 'latest start with a successful step:', start, 'job', job_id)
    for label, intervals in pools.items():
        count, when = peak(intervals)
        seconds = sum((datetime.fromisoformat(end.replace('Z', '+00:00')) -
                       datetime.fromisoformat(start.replace('Z', '+00:00'))).total_seconds()
                      for start, end in intervals if start < end)
        print(label, 'closed job intervals: peak', count, 'at', when, 'minutes', round(seconds/60, 2))
    return int(review)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('paths', type=Path, nargs='+')
    raise SystemExit(inspect(parser.parse_args().paths))
