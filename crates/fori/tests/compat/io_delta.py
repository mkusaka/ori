"""Compare ordinary writer faults in two saved mixed-io runs, independent of sharding."""
import argparse
from collections import Counter
from pathlib import Path
import re
from zipfile import ZipFile


ARCHIVE = re.compile(r'writer-errors-(.+)-[0-9]+\.zip')
LOG = re.compile(r'(sha1|sha256)-(files|reftable)\.log')
SUMMARY = re.compile(r'I/O writers (\d+) planned (\d+) passed (\d+) failures (\d+)')
# Keep the printed tuple as data. A path can contain spaces, parentheses or quotes.
SITE = re.compile(r'''(\S+) (full disk|ENOSPC|EIO) (\('[a-z_]+', [1-9][0-9]*, (?:'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*"), (28|5)\))''')


def reason(message):
    # Use the outer exception label, not a nested Git error or path from stderr.
    label = re.match(r"\w+\(\(?'([^']+)'", message)
    return label[1] if label else message.partition('(')[0]


def read_log(lines, kind):
    baselines = set()
    refused = set()
    expected = {}
    sites = {}
    extra = []
    summary = None
    failures = special_passes = linked_failures = 0
    for line in lines:
        if summary is not None:
            raise ValueError('data after I/O summary')
        summary = SUMMARY.fullmatch(line)
        if summary:
            continue
        if line.startswith(('verified retirement ', 'verified merge cleanup without replay ',
                            'verified linked draft check ', 'verified linked update-ref ')):
            if not line.startswith('verified linked update-ref Git baseline '):
                special_passes += 1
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
            baselines.add(baseline[1])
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
        if writer not in baselines or key in sites or (mode == 'EIO') != (error == '5'):
            raise ValueError(f'unexpected or duplicate site: {key}')
        sites[key] = outcome
    if not summary:
        raise ValueError('missing I/O summary')
    count, planned, passed, failed = map(int, summary.groups())
    successes = sum(value == 'passed' for value in sites.values())
    if expected or successes:
        if expected.keys() != baselines or Counter(key[0] for key in sites) != expected:
            raise ValueError('missing or extra ordinary site receipts')
    if (not count or count != len(baselines) + len(refused) or baselines & refused
            or failures != failed or planned < passed or passed < successes + special_passes or planned - passed > failures
            or planned - passed < failures - len(extra) + linked_failures):
        raise ValueError(f'inconsistent totals: {summary[0]}')
    return baselines, sites, extra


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
                with z.open(name) as stream:
                    yield path.name, archive[1], kind, (line.decode().rstrip('\r\n') for line in stream)


def load(directory):
    selected = set()
    outcomes = {}
    other = []
    for name, system, kind, lines in logs(directory):
        try:
            writers, sites, extra = read_log(lines, kind)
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
        if left in (None, 'passed') and right in (None, 'passed'):
            continue
        if not left:
            label = 'newly reported' if key[:3] in previous else 'no earlier baseline'
        elif not right:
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
    args = parser.parse_args()
    before, after = load(args.before), load(args.after)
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
