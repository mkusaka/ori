"""Replay a proposed matrix against official result archives, without running Git."""
import argparse
import json
from pathlib import Path
import zipfile

import plan
from run import share


def rows(scope, results):
    seen = set()
    for path in sorted(results.glob('official-sha*.zip')):
        with zipfile.ZipFile(path) as archive:
            names = archive.namelist()
            if len(names) != len(set(names)):
                raise ValueError(f'duplicate archive member: {path}')
            for name in names:
                if not name.endswith('.sh.json'):
                    continue
                row = json.loads(archive.read(name))
                key = row['kind'], row['script']
                if row['scope'] != scope or key in seen:
                    raise ValueError(f'wrong scope or duplicate result: {path} {name}')
                if name != row['script'] + '.json' or not path.name.startswith(f'official-{key[0]}-'):
                    raise ValueError(f'mislabeled result: {path} {name}')
                seen.add(key)
                yield key, row, archive


def replay(build, scope, results):
    seconds = {key: row['baseline']['seconds'] + row['candidate']['seconds']
               for key, row, _ in rows(scope, results)}

    jobs = plan.matrix(build, scope)['include']
    for kind in plan.KINDS:
        selected = plan.scripts(build, kind, scope)
        times = []
        for job in jobs:
            if job['kind'] == kind:
                spec = '{part}/{parts}'.format(**job)
                part = share(selected, spec, balanced=True)
                # Consume each measurement once: omitted and repeated scripts both fail.
                try:
                    times.append(sum(seconds.pop((kind, script)) for script in part))
                except KeyError as error:
                    raise ValueError(f'missing result: {error}') from error
        if times:
            print(kind, len(selected), 'scripts; seconds per share:', *map(round, times))
    if seconds:
        raise ValueError(f'unplanned results: {len(seconds)}; first: {next(iter(seconds))}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('build', type=Path)
    parser.add_argument('scope', choices=plan.SCOPES)
    parser.add_argument('results', type=Path)
    args = parser.parse_args()
    replay(args.build, args.scope, args.results)
