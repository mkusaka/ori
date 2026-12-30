"""Compare ordinary writer faults in two saved mixed-io runs, independent of sharding."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile
import zlib


ARCHIVE = re.compile(r'writer-errors-(.+)-[0-9]+\.zip')
LOG = re.compile(r'(sha1|sha256)-(files|reftable)\.log')
SUMMARY = re.compile(r'I/O writers (\d+) planned (\d+) passed (\d+) failures (\d+)')
# Keep the printed tuple as data. A path can contain spaces, parentheses or quotes.
SITE = re.compile(r'''(\S+) (full disk|ENOSPC|EIO) (\('[a-z_]+', [1-9][0-9]*, (?:'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*"), (28|5)\))''')


def reason(message):
    # Use the outer exception label, not a nested Git error or path from stderr.
    label = re.match(r"\w+\(\(?'([^']+)'", message)
    return label[1] if label else message.partition('(')[0]


def planned_sites(writer, events, baseline):
    """Expand the trace itself, independently of the producer's replay loop."""
    from io_errors import unordered_leaf

    counts = Counter()
    leaves = Counter()
    writes, ordinary = [], []
    if not isinstance(events, list) or not events:
        raise ValueError(f'{writer}: missing baseline targets')
    for event in events:
        if not isinstance(event, list) or len(event) != 3:
            raise ValueError(f'{writer}: malformed target')
        op, nth, path = event
        if (not isinstance(op, str) or not re.fullmatch('[a-z_]+', op) or type(nth) is not int
                or not isinstance(path, str) or not path or '\0' in path):
            raise ValueError(f'{writer}: invalid target')
        counts[op] += 1
        ordinal = counts[op]
        if unordered_leaf(op, path):
            leaves[op, path] += 1
            ordinal = leaves[op, path]
        if nth != ordinal:
            raise ValueError(f'{writer}: shifted {op} target {nth}, expected {ordinal}')
        enospc = repr((op, nth, path, 28))
        if op == 'write':
            writes.append((writer, 'full disk', enospc))
        ordinary.append((writer, 'ENOSPC', enospc))
        ordinary.append((writer, 'EIO', repr((op, nth, path, 5))))
    if str(dict(counts)) != baseline:
        raise ValueError(f'{writer}: targets disagree with baseline operation counts')
    return writes + ordinary


def read_log(lines, kind, *, require_targets=False):
    baselines = {}
    targets = {}
    refused = set()
    expected = {}
    sites = {}
    extra = []
    summary = None
    failures = special_passes = linked_failures = supplemental_failures = 0
    for line in lines:
        if summary is not None:
            raise ValueError('data after I/O summary')
        summary = SUMMARY.fullmatch(line)
        if summary:
            continue
        if line.startswith(('verified MIDX ', 'verified migration peer ', 'verified retirement ',
                            'verified merge cleanup without replay ',
                            'verified linked draft check ', 'verified linked update-ref ')):
            if not line.startswith('verified linked update-ref Git baseline '):
                special_passes += 1
            continue
        if line.startswith('site targets '):
            _, _, writer, payload = line.split(maxsplit=3)
            if writer not in baselines or writer in targets or writer in expected:
                raise ValueError(f'unexpected site targets: {writer}')
            try:
                events = json.loads(payload)
            except RecursionError as exc:
                raise ValueError(f'{writer}: nested target inventory') from exc
            targets[writer] = planned_sites(writer, events, baselines[writer])
            continue
        if line.startswith('site trials '):
            _, _, writer, count = line.split()
            if writer not in baselines or writer in expected or int(count) <= 0:
                raise ValueError(f'invalid trial count: {line}')
            expected[writer] = int(count)
            continue
        baseline = re.match(r'^(\S+) (sha\S+) baseline ', line)
        if baseline:
            if baseline[2] != kind or baseline[1] in baselines:
                raise ValueError(f'wrong or duplicate baseline: {line}')
            baselines[baseline[1]] = line[baseline.end():]
            continue
        if line.startswith('FAIL '):
            failures += 1
            body = line.removeprefix('FAIL ')
            match = SITE.match(body)
            if not match:
                # Baseline and multi-fault probes have no single injection site.
                if re.match(r'\S+ (?:ENOSPC|EIO|full disk) ', body):
                    raise ValueError(f'invalid failed site: {line}')
                if re.match(r'\S+ baseline ', body) and not body.startswith('retirement baseline '):
                    writer = body.split()[0]
                    if writer in refused:
                        raise ValueError(f'duplicate failed baseline: {writer}')
                    refused.add(writer)
                if body.startswith(('linked draft check ', 'linked update-ref ')) and ' baseline or coverage ' not in body:
                    linked_failures += 1
                if (body.startswith(('retirement ', 'MIDX ', 'migration peer ', 'merge-driver retirement '))
                        and not body.startswith(('retirement baseline ', 'MIDX setup ', 'merge-driver retirement baseline '))):
                    supplemental_failures += 1
                extra.append(body)
                continue
            message = body[match.end():].strip()
            if not message:
                raise ValueError('missing failure detail')
            outcome = 'failure: ' + reason(message)
        elif line.startswith('verified site '):
            match = SITE.fullmatch(line.removeprefix('verified site '))
            if not match:
                raise ValueError(f'invalid site: {line}')
            outcome = 'passed'
        else:
            continue
        writer, mode, site, error = match.groups()
        key = writer, mode, site
        if (writer not in baselines or key in sites or (mode == 'EIO') != (error == '5')
                or (writer in targets or require_targets) and writer not in expected):
            raise ValueError(f'unexpected or duplicate site: {key}')
        sites[key] = outcome
    if not summary:
        raise ValueError('missing I/O summary')
    count, planned, passed, failed = map(int, summary.groups())
    successes = sum(value == 'passed' for value in sites.values())
    if targets or (require_targets and baselines):
        if targets.keys() != baselines.keys() or not expected:
            raise ValueError('incomplete writer target inventory')
        required = (key for writer in baselines for key in targets[writer])
        for actual in sites:
            if actual != next(required, None):
                raise ValueError(f'site does not match planned target: {actual}')
        if next(required, None) is not None:
            raise ValueError('missing planned target')
        if (passed != successes + special_passes
                or planned != len(sites) + special_passes + linked_failures + supplemental_failures):
            raise ValueError('summary does not match ordinary and supplemental trials')
    if expected or successes:
        if expected.keys() != baselines.keys() or Counter(key[0] for key in sites) != expected:
            raise ValueError('missing or extra ordinary site receipts')
    if (not count or count != len(baselines) + len(refused) or baselines.keys() & refused
            or failures != failed or planned < passed or passed < successes + special_passes or planned - passed > failures
            or planned - passed < failures - len(extra) + linked_failures):
        raise ValueError(f'inconsistent totals: {summary[0]}')
    return set(baselines), sites, extra


def member(archive, name):
    # Open lazily so a damaged member does not hide its sibling's evidence.
    try:
        if archive.getinfo(name).file_size > 128 << 20:
            raise ValueError('oversized I/O log')
        with archive.open(name) as stream:
            while line := stream.readline(1 << 20):
                if len(line) == 1 << 20 and not line.endswith(b'\n'):
                    raise ValueError('oversized I/O line')
                yield line.decode().rstrip('\r\n')
    except (BadZipFile, EOFError, zlib.error) as error:
        raise ValueError(f'damaged {name}') from error


def logs(directory):
    """Stream one writer log at a time, keeping platforms and formats separate."""
    for path in sorted(directory.glob('writer-errors-*.zip')):
        archive = ARCHIVE.fullmatch(path.name)
        if path.name.endswith('-volume.zip'):  # Separate kernel probes, not interposed sites.
            continue
        if not archive:
            raise ValueError(f'unknown writer archive {path.name}')
        with ZipFile(path) as z:
            names = z.namelist()
            if len(names) != len(set(names)) or not any(LOG.fullmatch(n) for n in names):
                raise ValueError(f'{path.name}: duplicate members or no writer logs')
            for name in names:
                if name == 'durability.log':
                    continue
                if not LOG.fullmatch(name):
                    raise ValueError(f'{path.name}: unknown log {name}')
                kind = name[:-4]
                # Linux x64 and ARM are different machines, not matching repetitions.
                yield path.name, archive[1], kind, member(z, name)


def load(directory, *, require_targets=False):
    selected = set()
    outcomes = {}
    other = []
    for name, system, kind, lines in logs(directory):
        try:
            writers, sites, extra = read_log(lines, kind, require_targets=require_targets)
        except ValueError as exc:
            # A failed control can truncate just one format. Keep its sibling's
            # receipts, but never use any evidence from the incomplete log.
            other.append((name, kind, f'invalid log: {exc}'))
            continue
        for writer in writers:
            key = (system, kind, writer)
            if key in selected:
                raise ValueError(f'duplicate selection {key}')
            selected.add(key)
        outcomes.update({(system, kind, *key): result for key, result in sites.items()})
        other.extend((name, kind, line) for line in extra)
    if not selected and not other:
        raise ValueError(f'{directory}: no writer evidence')
    return selected, outcomes, other


def changes(before, after):
    previous, old, _ = before
    current, new, _ = after
    for key in sorted(old.keys() | new.keys()):
        left, right = old.get(key), new.get(key)
        if right == 'passed' and left in (None, 'passed'):
            continue
        if not left:
            label = 'newly reported' if key[:3] in previous else 'no earlier baseline'
        elif not right:
            if left == 'passed':
                label = 'lost receipt' if key[:3] in current else 'lost baseline'
            else:
                label = 'not reported' if key[:3] in current else 'no later baseline'
        elif right == 'passed':
            label = 'now passed'
        elif left == 'passed':
            label = 'now failed'
        elif left == right:
            label = 'repeated'
        else:
            label = 'changed failure'
        yield label, key, left, right


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    parser.add_argument('--require-targets', action='store_true', help='require baseline target lists in AFTER')
    args = parser.parse_args()
    before, after = load(args.before), load(args.after, require_targets=args.require_targets)
    for label, (writers, sites, other) in [('before', before), ('after', after)]:
        print(label, len(writers), 'successful baselines;', dict(Counter(sites.values())))
        for path, kind, failure in other:
            print(label, 'separate failure', path, kind, failure)
    counts = Counter()
    for label, key, left, right in changes(before, after):
        counts[label] += 1
        print(label, *key, left or '?', '->', right or '?')
    print('Reported differences only; verify archive coverage separately.', dict(counts))
    return int(bool(before[2] or after[2]) or any(label != 'now passed' for label in counts))


if __name__ == '__main__':
    raise SystemExit(main())
