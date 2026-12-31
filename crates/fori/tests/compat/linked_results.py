"""Review linked reftable publication probes in native mixed-I/O archives."""
import argparse
from collections import Counter
from pathlib import Path
import re
from zipfile import BadZipFile

from io_delta import logs, read_log
from linked_sites import BRANCH, COMMON, PRIVATE, publication

RELATIVE = 'HEAD~ HEAD'
PEERS = ('update-ref refs/heads/peer HEAD', '-C ../linked update-ref refs/worktree/peer HEAD')
KINDS = ('sha1-reftable', 'sha256-reftable')
UPDATE = re.compile(r"(HEAD~ HEAD|[0-9a-f]+) \('([a-z]+)', ([1-9][0-9]*), '([^']+)', (5|28)\) (.+)")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def inspect(rows, kind):
    """Account for every attempted probe without inferring a repair from the next one."""
    pending = iter(rows)
    passed = Counter()
    failed = Counter()
    fixed = None

    def receipt(group, action):
        line = next(pending, '')
        status, _, body = line.partition(' ')
        prefix = f'linked {action} {target} '
        require(status in ('verified', 'FAIL') and body.startswith(prefix), f'expected {prefix}{group}')
        counts = passed if status == 'verified' else failed
        counts[group] += 1
        return body[len(prefix):], status == 'FAIL'

    def site(group, op, directory, leaf, *, absolute=False, error=5, extra=None):
        nonlocal fixed
        body, red = receipt(group, 'update-ref')
        match = UPDATE.fullmatch(body)
        require(match, f'{target}: invalid {group} trial or failed baseline')
        revision, action, ordinal, path, code, detail = match.groups()
        if absolute:
            width = 40 if kind == 'sha1-reftable' else 64
            require(len(revision) == width and revision.strip('0') and revision != RELATIVE, 'wrong fixed ID')
            if fixed is None:
                fixed = revision
            require(fixed == revision, 'changed fixed ID')
        else:
            require(revision == RELATIVE, 'expected relative revision')
        require(action == op and int(code) == error, f'{target}: wrong {group} operation or error')
        if leaf == 'member':
            require(path.startswith(directory) and path.endswith('.ref'), 'wrong table member')
        else:
            require(path == directory + leaf, f'{target}: wrong {group} path')
        require(first_hit.get((op, path)) == int(ordinal), f'{target}: shifted {group} site')
        # Compare the producer's literal dictionary. Never evaluate archived commands or diagnostics.
        expected = repr(extra or {})
        if red:
            require(detail.startswith(expected + ' ') and detail[len(expected):].strip(), 'missing failure detail')
        else:
            require(detail == expected, f'{target}: unexpected {group} peer or restore site')
        return action, int(ordinal), path

    for target in ('HEAD', BRANCH):
        # The first list depends on whether the edit names HEAD or the shared branch.
        first, second = (PRIVATE, COMMON) if target == 'HEAD' else (COMMON, PRIVATE)
        first_hit = {}
        for op, n, path in publication(target, True):
            first_hit.setdefault((op, path), n)
        for change in ('candidate', 'first', 'second', 'list'):
            body, red = receipt('draft-' + change, 'draft check')
            name, _, detail = body.partition(' ')
            require(name == change and bool(detail) == red, f'{target}: expected draft check {change}')

        moves = {}
        for directory in (COMMON, PRIVATE):
            for leaf in ('tmp', 'tables.list.lock'):
                for op in ('write', 'close'):
                    site('staging', op, directory, leaf)
            site('staging', 'link', directory, 'member')
            moves[directory] = site('relative', 'rename', directory, 'tables.list')
        require(moves[first][1] < moves[second][1], f'{target}: wrong publication order')
        for directory in (COMMON, PRIVATE):
            move = site('fixed', 'rename', directory, 'tables.list', absolute=True)
            require(move == moves[directory], 'fixed and relative rename targets differ')
        for peer in PEERS:
            race = moves[first], '-c reftable.lockTimeout=0 ' + peer
            move = site('peer', 'rename', second, 'tables.list', absolute=True, extra={'race': race})
            require(move == moves[second], 'peer missed the second rename')
        move = site('restore', 'rename', second, 'tables.list', absolute=True,
                    error=28, extra={'restore': moves[first]})
        require(move == moves[second], 'restore missed the second rename')

        for directory in (COMMON, PRIVATE):
            for op, leaf in (('fsync', 'tmp'), ('fsync', 'tables.list.lock'), ('unlink', 'tmp')):
                site('barrier', op, directory, leaf)
        for op in ('write', 'fsync', 'close'):
            site('replacement', op, first, 'tables.list.new')
        site('backup', 'link', first, 'tables.list.prev')
        site('discard', 'unlink', first, 'tables.list.prev')
    require(next(pending, None) is None, 'extra linked receipt')
    return passed, failed


def review(lines, kind, *, platform=None):
    rows = []

    def collect():
        for line in lines:
            if line.startswith(('verified linked draft check ', 'verified linked update-ref ',
                                'FAIL linked draft check ', 'FAIL linked update-ref ')):
                rows.append(line)
            yield line

    baselines, _, other = read_log(collect(), kind, platform=platform)
    if 'update-ref' not in baselines:
        require(not rows and not any(s.startswith('update-ref baseline ') for s in other),
                'linked trials without a successful update-ref baseline')
        return None
    return inspect(rows, kind)


def audit(directory, platform):
    seen = set()
    ok = True
    for name, system, kind, lines in logs(directory):
        if system != platform or kind not in KINDS:
            continue
        try:
            result = review(lines, kind, platform=platform)
        except ValueError as exc:
            print(name, kind, 'incomplete:', exc)
            ok = False
            continue
        if result is None:
            continue
        require(kind not in seen, f'duplicate linked selection: {kind}')
        seen.add(kind)
        passed, failed = result
        print(name, kind, 'verified', dict(passed), 'failed', dict(failed))
        ok &= not failed
    for kind in KINDS:
        if kind not in seen:
            print(platform, kind, 'missing linked selection')
    return ok and seen == set(KINDS)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('platform', choices=('ubuntu-24.04-arm', 'ubuntu-24.04', 'macos-26'))
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.platform))
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
