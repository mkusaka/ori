"""Reconcile the release client's damaged-repository campaign with every reported difference."""
import argparse
from contextlib import nullcontext
import json
from pathlib import Path
import zipfile

from damaged import READ
from overlap import check
from overlap_results import read_log
from sequence_results import unique


def review(summary, cases, findings, *, seed=None):
    check(cases, 'no damaged repositories')
    seen = set()
    differences = []
    unpaired = 0
    native_only = 0
    for line in cases:
        row = json.loads(line, object_pairs_hook=unique)
        check(type(row) is dict and row.keys() == {'seed', 'file', 'commands'}, 'invalid damage receipt')
        number, path, commands = row['seed'], row['file'], row['commands']
        check(type(number) is int and number >= 0 and number not in seen, 'invalid or duplicate damage seed')
        seen.add(number)
        check(isinstance(path, str) and path.startswith('.git/') and '\0' not in path
              and not {'', '.', '..', 'hooks'}.intersection(path.split('/')) and not path.endswith('.sample'),
              f'invalid damage target at seed {number}')
        check(type(commands) is list and len(commands) == 6, f'expected six commands at seed {number}')
        sampled = set()
        for entry in commands:
            check(type(entry) is list and len(entry) == 3, f'invalid damage command at seed {number}')
            index, git, native = entry
            check(type(index) is int and 0 <= index < len(READ) and index not in sampled,
                  f'invalid or duplicate command at seed {number}')
            sampled.add(index)
            check(native in ('ok', 'error'), f'crash, hang or missing native result at seed {number}, command {index}')
            check(git in ('ok', 'error', 'crash', 'hang'), f'missing Git result at seed {number}, command {index}')
            if git not in ('ok', 'error'):
                unpaired += 1
            elif git != native:
                native_only += native == 'ok'
                differences.append(dict(seed=number, file=path, args=list(READ[index]),
                                        result=f'upstream {git}, fori {native}'))
    first = min(seen) if seed is None else seed
    check(min(seen) == first and max(seen) == first + len(seen) - 1, 'wrong or incomplete damage seed range')
    check(len(findings) == len(differences), 'wrong number of damage findings')
    for expected, line in zip(differences, findings):
        found = json.loads(line, object_pairs_hook=unique)
        check(type(found) is dict and type(found.get('seed')) is int and isinstance(found.pop('stderr', None), str)
              and found == expected, f'wrong damage finding at seed {expected["seed"]}')
    count = len(seen) * 6
    check(summary == [f'First damage seed: {first}',
                      f'{len(seen)} damaged repositories, {count} commands: 0 crashes or hangs, '
                      f'{len(differences)} other results than upstream'], 'wrong damage summary')
    return (f'{len(seen)} repositories from seed {first}, {count} commands, {unpaired} unpaired, '
            f'{len(differences) - native_only} Git-only successes, {native_only} native-only successes')


def audit(path, *, seed=None):
    with (nullcontext(None) if isinstance(path, Path) and path.is_dir() else zipfile.ZipFile(path)) as archive:
        logs = [read_log(path, archive, name) for name in ('damaged.txt', 'damaged-cases.jsonl', 'damaged.jsonl')]
    print('Damage:', review(*logs, seed=seed))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path)
    parser.add_argument('--seed', type=int, required=True)
    args = parser.parse_args()
    audit(args.path, seed=args.seed)
