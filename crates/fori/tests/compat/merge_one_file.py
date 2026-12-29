#!/usr/bin/env python3
"""Compare the script's missing/identical/different side cases and checkout failures."""
import argparse
from pathlib import Path
import re
import tempfile

from run import KINDS, Repo, binary, difference
from state import index

# a = ancestor, b and c = independent edits, d overlaps b. Equal letters
# deliberately reference the same blob; '-' omits both object and mode.
CASES = ('-b-', '--c', 'a--', 'aa-', 'a-a', 'ab-', 'a-c', '-bb', '-bc',
         'abc', 'abd', 'aaa', 'aac', 'aba', 'abb')
STATES = ('absent', 'stage0', 'unmerged', 'untracked')


def run(repo, tool, sides, state, ids):
    for path in repo.root.iterdir():
        if path.name != '.git':
            path.unlink()
    cache = repo.root / '.git/index'
    cache.unlink(missing_ok=True)
    if state != 'absent':
        repo.write('p', b'initial\n')
    if state == 'stage0':
        repo.setup('add', 'p')
    if state == 'unmerged':
        entries = ''.join(f'100644 {ids[k]} {i}\tp\n' for i, k in enumerate(sides, 1) if k != '-')
        repo.setup('update-index', '--index-info', data=entries.encode())
    args = ['merge-one-file', *(ids[k] for k in sides), 'p',
            *('100644' if k != '-' else '' for k in sides)]
    result = repo.call(tool, args)
    if (repo.root / '.git/index.lock').exists():
        raise AssertionError('index lock left behind')
    files = []
    for path in repo.root.iterdir():
        if path.name == '.git':
            continue
        # Failed stage-two checkout leaves private files. Their suffixes
        # also occur in conflict markers. Compare the contents, not the nonce.
        name = re.sub(r'^\.merge_file_[a-zA-Z0-9]{6}$', '.merge_file', path.name)
        data = re.sub(rb'\.merge_file_[a-zA-Z0-9]{6}', b'.merge_file', path.read_bytes())
        files.append((name, path.stat().st_mode, data))
    image = index(cache.read_bytes(), repo.root, repo.algo) if cache.exists() else None
    return {'result': result, 'files': sorted(files), 'index': image}


def check(kind, upstream, candidate):
    with tempfile.TemporaryDirectory() as base:
        repos = [Repo(Path(base) / name, upstream, kind) for name in ('expected', 'actual')]
        text = b'a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n'
        blobs = dict(a=text, b=text.replace(b'b', b'left'), c=text.replace(b'i', b'right'),
                     d=text.replace(b'b', b'conflict'))
        ids = {'-': ''}
        for key, data in blobs.items():
            for repo in repos:
                ids[key] = repo.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
        failures = 0
        for sides in CASES:
            for state in STATES:
                expected = run(repos[0], upstream, sides, state, ids)
                actual = run(repos[1], candidate, sides, state, ids)
                if expected != actual:
                    print(kind, sides, state, difference(expected, actual), flush=True)
                    failures += 1
        print(kind, len(CASES) * len(STATES), 'cases,', failures, 'differences', flush=True)
        return failures


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=binary)
    parser.add_argument('--fori', required=True, type=binary)
    parser.add_argument('--kind', choices=KINDS, action='append')
    args = parser.parse_args()
    raise SystemExit(int(any([check(k, args.upstream, args.fori) for k in args.kind or KINDS])))
