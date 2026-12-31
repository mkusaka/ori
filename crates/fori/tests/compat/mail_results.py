"""Check staged mail writer inventories, first images and retries in native writer archives."""
import argparse
from collections import defaultdict
from itertools import zip_longest
from pathlib import Path
from zipfile import BadZipFile

from io_delta import logs, read_log


KINDS = ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable')
# Independent of the producer. The subject-only message has no write.
SITES = {
    'mailinfo': [('write', 1, 'out/tmp'), ('close', 1, 'out/tmp'), ('link', 1, 'out/message'),
                 ('close', 2, 'out/tmp'), ('link', 2, 'out/patch')],
    'mailsplit': [('write', 1, 'out/tmp'), ('close', 1, 'out/tmp'), ('link', 1, 'out/0001')],
}
DIRECT = {'mailinfo': 'out/patch', 'mailsplit': 'out/0001'}


def expected(writer, kind):
    events = SITES[writer]
    outputs = 2 if writer == 'mailinfo' else 1
    yield f"{writer} {kind} baseline {{'write': 1, 'close': {outputs}, 'link': {outputs}}}"
    yield f'site trials {writer} {1 + 2 * len(events)}'
    for op in ('write', 'unlink'):
        for n in range(1, outputs + 1):
            for error in (28, 5):
                yield f"checked mail body {writer} ('{op}', {n}, 'out/tmp', {error})"
    for i, event in enumerate([events[0], *events]):
        prefix = 'message' if event[1] == 2 else 'empty'
        for mode, error in ([('full disk', 28)] if i == 0 else [('ENOSPC', 28), ('EIO', 5)]):
            site = (*event, error)
            yield f'checked mail prefix {writer} {site} {prefix}'
            if mode == 'full disk':
                yield f'full disk {writer} fori {site} before status 128'
            yield f'PASS retry state {writer} {site}'
            if mode == 'full disk':
                yield f'full disk {writer} fori {site} after status 0'
            yield f'verified site {writer} {mode} {site}'


def review(lines, kind, *, platform=None):
    rows = defaultdict(list)
    direct = set()
    labels = ('checked mail body ', 'checked mail prefix ', 'PASS retry state ', 'verified site ', 'site trials ',
              'FAIL mail body ', 'FAIL ')
    prefixes = {w: tuple(label + w + ' ' for label in labels) for w in DIRECT}

    def collect():
        for line in lines:
            for writer, path in DIRECT.items():
                if line.startswith(f"full disk {writer} fori ('write', 1, '{path}', 28) before status "):
                    direct.add(writer)
                elif line.startswith(f'full disk {writer} '):
                    rows[writer].append(line.partition(' {')[0])
                elif line.startswith(f'{writer} {kind} baseline ') or line.startswith(prefixes[writer]):
                    rows[writer].append(line)
            yield line

    baselines, _, _ = read_log(collect(), kind, platform=platform)
    if (rows.keys() | direct) - baselines:
        raise ValueError('mail evidence without a matching baseline')
    for writer in sorted(rows):
        if writer in direct:
            yield writer, f'direct full disk write #1 {DIRECT[writer]}; no staged credit'
            continue
        for i, (want, got) in enumerate(zip_longest(expected(writer, kind), rows[writer]), 1):
            if want != got:
                yield writer, f'row {i}: expected {want}, got {got}'
                break
        else:
            yield writer, None


def audit(directory, platform):
    seen = set()
    verified = 0
    valid = True
    for name, system, kind, lines in logs(directory):
        if system != platform:
            continue
        try:
            results = list(review(lines, kind, platform=platform))
        except ValueError as exc:
            print(name, kind, 'invalid:', exc)
            valid = False
            continue
        for writer, problem in results:
            key = kind, writer
            if key in seen:
                raise ValueError(f'duplicate mail selection: {key}')
            seen.add(key)
            if not problem:
                verified += 1
            print(name, kind, writer, problem or f'{1 + 2 * len(SITES[writer])} staged sites; body checks separate')
    for kind in KINDS:
        for writer in SITES:
            if (kind, writer) not in seen:
                print(kind, writer, 'missing selection')
    total = len(KINDS) * len(SITES)
    print(f'{platform}: {verified}/{total} staged mail selections verified')
    return valid and verified == total


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26'))
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.platform))
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
