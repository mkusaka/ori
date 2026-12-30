"""Report the two upkeep panels without counting partial or unplanned replicas."""
import json
import os
from pathlib import Path
import sys

from check_samples import collect, report


def check_rows(path, size):
    # The writer checkpoints samples.json before checking pack size and memory.
    rows = json.loads(path.read_bytes())
    names = {f'{size}/{command}' for command in ('gc', 'repack', 'commit-graph')}
    if not isinstance(rows, list) or len(rows) != len(names) or {row['name'] for row in rows} != names:
        raise ValueError('expected one gc, repack and commit-graph row for this size')
    for row in rows:
        if (row['state'] != 'ok' or row['size_ok'] is not True or row['memory_ok'] is not True
                or row['rss_limit'] != 2147483648):
            raise ValueError(f"{row['name']}: failed or incomplete upkeep checks")
        if not isinstance(row['pairs'], list) or len(row['pairs']) != 20:
            raise ValueError(f"{row['name']}: expected 20 pairs")


def summarize(root, result, producer, download, run, commit):
    sizes = ('go', 'linux')
    expected = {f'sample-{size}-{number}': size for size in sizes for number in range(1, 6)}
    panels, errors = collect(root, 'sample-*', expected, dict.fromkeys(sizes, result))
    return report(panels, errors, commit, '', download, run, dict.fromkeys(sizes, producer), check_rows=check_rows)


if __name__ == '__main__':
    sys.exit(summarize(Path.cwd(), os.environ['BENCH'], os.environ['PRODUCER'], os.environ['DOWNLOAD'],
                       os.environ['GITHUB_RUN_ID'], os.environ['GITHUB_SHA']))
