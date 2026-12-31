"""Review supplemental incremental MIDX close receipts in saved native writer logs."""
import argparse
from pathlib import Path
from zipfile import BadZipFile

from io_delta import SUMMARY, logs, read_log


KINDS = ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable')
WRITER = 'repack-rollup'
PACK = '.git/objects/pack/'
LAYER = PACK + 'multi-pack-index.d/'
CHAIN = 'multi-pack-index-chain.lock'
GUARD = 'multi-pack-index.lock'


def schedule():
    # Pin the contract independently of the live trace selector. Adopting an
    # existing index skips just its close, shifting every following ordinal.
    for case in ('write', 'detached', 'compact'):
        for mode in ('new', 'adopt'):
            outputs = [('.rev', LAYER + 'tmp'), ('.bitmap', LAYER + 'tmp')]
            if mode == 'new':
                outputs.insert(0, ('.midx', LAYER + 'tmp'))
            if case == 'compact':
                outputs.insert(0, (GUARD, PACK + GUARD))
            if case != 'detached':
                outputs.append((CHAIN, LAYER + CHAIN))
            for ordinal, (purpose, path) in enumerate(outputs, 1):
                for error in (28, 5):
                    label = mode, purpose, ('close', ordinal, path, error)
                    yield f'verified MIDX {WRITER} {case} {label}'


def review(lines, kind, *, platform=None):
    expected = iter(schedule())
    received = passed = other = 0
    planned = False

    def collect():
        nonlocal received, passed, other, planned
        for line in lines:
            if line.startswith('verified MIDX'):
                needed = next(expected, None)
                if line != needed:
                    raise ValueError(f'unexpected MIDX receipt {received + 1}: expected {needed}, got {line}')
                received += 1
            elif line.startswith(('FAIL MIDX', f'FAIL {WRITER} baseline ')):
                raise ValueError(line)
            elif line.startswith(f'site trials {WRITER} '):
                planned = True
            elif line.startswith(('verified retirement ', 'verified merge cleanup without replay ',
                                  'verified linked draft check ', 'verified linked update-ref ')):
                if not line.startswith('verified linked update-ref Git baseline '):
                    other += 1
            elif summary := SUMMARY.fullmatch(line):
                passed = int(summary[3])
            yield line

    baselines, sites, _ = read_log(collect(), kind, platform=platform)
    if WRITER not in baselines:
        if received:
            raise ValueError('MIDX receipts without repack-rollup baseline')
        return False
    if missing := next(expected, None):
        raise ValueError(f'missing MIDX receipt {received + 1}: {missing}')
    if not planned:
        raise ValueError('missing ordinary repack-rollup trial inventory')
    if passed < received + other + sum(result == 'passed' for result in sites.values()):
        raise ValueError('summary cannot cover the verified MIDX and other receipts')
    return True


def audit(directory, platform):
    verified = set()
    valid = True
    for name, system, kind, lines in logs(directory):
        if system != platform:
            continue
        try:
            if not review(lines, kind, platform=platform):
                continue
        except ValueError as exc:
            print(name, kind, 'invalid:', exc)
            valid = False
            continue
        if kind in verified:
            raise ValueError(f'duplicate MIDX selection: {kind}')
        verified.add(kind)
        print(name, kind, 'MIDX write 14 detached 10 compact 18')
    for kind in KINDS:
        if kind not in verified:
            print(kind, 'missing complete MIDX selection')
    print(f'{platform}: {len(verified)}/{len(KINDS)} MIDX selections verified; ordinary outcomes not assessed')
    return valid and len(verified) == len(KINDS)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26'))
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.platform))
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
