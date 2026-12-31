"""Compare ordinary writer faults in two saved mixed-io runs, independent of sharding."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile
import zlib

from mixed_jobs import KINDS, SYSTEMS, io_jobs


ARCHIVE = re.compile(r'writer-errors-(.+)-[0-9]+\.zip')
LOG = re.compile(r'(sha1|sha256)-(files|reftable)\.log')
SUMMARY = re.compile(r'I/O writers (\d+) planned (\d+) passed (\d+) failures (\d+)(?: classified ([1-9]\d*))?')
GC_STOP = 'GC stopped earlier '
GC_REPACK = 'GC stopped before repack '
GC_DRAFT = 'GC draft retired '
GC_PRIVATE = 'GC no Git counterpart, failed before publication '
GC_CLASSES = (GC_STOP, GC_REPACK, GC_DRAFT, GC_PRIVATE)
DRIVER = 'persistent ENOSPC merge-driver '
CLASSIFIED = 'classified: GC stopped earlier than Git'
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


MAINTENANCE = 'verified Git and native maintenance only '
PUBLISHED = 'verified exact published transaction and pending compaction '
MERGE = 'verified pending merge reference only '
HEAD = 'verified committed HEAD and maintenance-only recovery '
FILTER = 'verified filter pair before retry '
FILTER_CLASS = 'filter-branch published with its backup'
FILTER_PRIVATE = FILTER_CLASS + ', no Git counterpart '
# These are the fixture's rewritten topic and original backup, not interchangeable tips.
FILTER_TIPS = {
    'sha1-reftable': ('02ca6acbc589fd61e83bace050d9555445d3c607', '24fe3b6cd18b4e352023249704df3ee5c4c15b6d'),
    'sha256-reftable': ('5c9acbfa97c5970d47a56eb9362157fb39982a450121eb7ad985ade3166c6d87',
                        '842cc351fdc6122ecc3e2d14164f11faad8f5b5037005e542968f35ed41b6b3c'),
}


def filter_trace(platform):
    """Native targets in publication order, with Git ordinals only for mapped late faults."""
    write, close, unlock = (13, 7, 9) if platform == 'macos-26' else (17, 23, 25)
    tmp = '.git/reftable/tmp'
    listing = '.git/reftable/tables.list'
    lock = listing + '.lock'

    def table(first, last):
        return f'.git/reftable/0x{first:012x}-0x{last:012x}-#.ref'

    for n in range(1, 8):
        yield 'write', n, tmp if n < 3 else lock, None
    yield 'close', 1, lock, None
    for n in (1, 2):
        yield 'close', n, tmp, None
        yield 'link', n, table(n + 5, n + 5), None
    yield 'rename', 1, listing, None
    for first, last in ((6, 6), (5, 5), (1, 4)):
        yield 'close', 1, table(first, last) + '.lock', 1
    yield 'close', 7, lock, close
    yield 'write', 8, tmp, None
    for n in range(9, 13):
        yield 'write', n, lock, write
    yield 'close', 8, lock, unlock
    yield 'close', 3, tmp, None
    yield 'link', 3, table(1, 6), None
    yield 'rename', 2, listing, 5
    yield 'close', 10, lock, None


def filter_evidence(platform, kind):
    tip, backup = FILTER_TIPS[kind]
    head = f"{{'HEAD': '{tip[:10]}'}}"
    for full in (True, False):
        for index, (op, n, path, git) in enumerate(filter_trace(platform)):
            if full and op != 'write':
                continue
            for mode, error in ([('full disk', 28)] if full else [('ENOSPC', 28), ('EIO', 5)]):
                site = op, n, path, error
                if full:
                    yield f'full disk filter-branch fori {site} before status 128 {head}'
                if index < 13:
                    yield f'verified filter unchanged before retry {site}'
                    yield f'PASS retry state filter-branch {site}'
                    if full:
                        yield f'full disk filter-branch fori {site} after status 0 {head}'
                    yield f'verified site filter-branch {mode} {site}'
                    continue
                phase = 'guard' if op == 'close' and n == 10 else 'compact'
                yield f'{FILTER}{phase} {site} {tip} {backup}'
                if full:
                    yield f'full disk filter-branch fori {site} after status 1 {head}'
                if git is None:
                    yield f'{FILTER_PRIVATE}{mode} {site} status 128 retry 1 recovery 0 fsck clean'
                else:
                    peer = op, git, path, error
                    if full:
                        yield f'full disk filter-branch Git {peer} before status 1 {head}'
                        yield f'full disk filter-branch Git {peer} after status 0 {head}'
                    yield f'{FILTER_CLASS} {mode} {site} Git {peer} status 128/1 retry 1/0 recovery 0 fsck clean'


def pending_compaction(markers, writer, site):
    """Only attribute a late retry to the first image observed in this trial."""
    if writer == 'filter-branch':
        return len(markers) == 1 and markers[0].startswith(f'{FILTER}compact {site} ')
    if len(markers) != 2 or not markers[0].startswith(f'{MAINTENANCE}{writer} '):
        return False
    if writer in ('merge-pending', 'merge-driver'):
        return markers[1].startswith(f'{MERGE}{site} ')
    if writer == 'pull':
        return markers[1].startswith(f'{HEAD}pull ')
    return markers[1] == f'{PUBLISHED}{writer} {site}'


def paired_retry(receipts, writer, mode, site, error):
    prefix = f'{writer} {site} Git '
    suffix = f" full {mode == 'full disk'}"
    if len(receipts) == 2:
        first, verified = receipts
        if first == verified and first.startswith(prefix) and first.endswith(suffix):
            peer = first[len(prefix):-len(suffix)]
            match = SITE.fullmatch(f'{writer} {mode} {peer}')
            if match and match[4] == error and (mode != 'full disk' or peer.startswith("('write', ")):
                return peer
    raise ValueError(f'unmatched late Git retry: {writer} {mode} {site}')


def gc_stops():
    # Three native list writes correspond to one Git list write per edit.
    for i, (lo, hi) in enumerate(((6, 6), (5, 6), (7, 7), (5, 7))):
        start, git = 8 + 4*i, 5 + 3*i
        yield start, 'reftable/tmp', git, f'reftable/0x{lo:012x}-0x{hi:012x}-#.temp'
        for n in range(start + 1, start + 4):
            yield n, 'reftable/tables.list.lock', git + 2, 'reftable/tables.list.lock'
    yield 29, 'info/tmp', 23, 'info/refs_#'
    yield 30, 'objects/info/tmp', 25, 'objects/info/packs_#'


def gc_stop_pairs():
    for n, path, git_n, git_path in gc_stops():
        for error, mode in ((5, 'EIO'), (28, 'ENOSPC')):
            site = ('write', n, '.git/' + path, error)
            peer = ('write', git_n, '.git/' + git_path, error)
            yield ('gc-full', mode, repr(site)), repr(peer)


def gc_recovery(sites, markers):
    """Bind the supplemental comparisons to ordinary targets, never to their verdicts."""
    expected = {f'GC recovery stops earlier than Git {key[2]} Git {peer} full False': key
                for key, peer in gc_stop_pairs()}

    for n in (27, 28):
        for error, mode in ((5, 'EIO'), (28, 'ENOSPC'), (28, 'full disk')):
            site = ('write', n, '.git/objects/pack/tmp', error)
            line = f"GC recovery no Git counterpart, recovery verified {site} full {mode == 'full disk'}"
            expected[line] = ('gc-full', mode, repr(site))
    if (markers != ['PASS Git server writes existing 4 forced 4', *expected, 'GC recovery counts stops 36 private 6']
            or set(expected.values()) - sites.keys()):
        raise ValueError('missing, displaced or contradictory GC recovery evidence')


def gc_classifications():
    from late_retry import GC_OUTPUTS

    for key, peer in gc_stop_pairs():
        yield key, (GC_STOP, peer)
    for n, path, git_n, git_path in gc_stops():
        if 8 <= n <= 23:
            site = ('write', n, '.git/' + path, 28)
            peer = ('write', git_n, '.git/' + git_path, 28)
            yield ('gc-full', 'full disk', repr(site)), (GC_REPACK, repr(peer))
    for n, ordinal in ((24, 17), (25, 21), (26, 19), (27, None), (28, None)):
        for mode, error in (('full disk', 28), ('ENOSPC', 28), ('EIO', 5)):
            site = ('write', n, '.git/objects/pack/tmp', error)
            peer = ordinal and repr(('write', ordinal, '.git/' + GC_OUTPUTS[n], error))
            yield ('gc-full', mode, repr(site)), (GC_DRAFT if peer else GC_PRIVATE, peer)


def driver_pairs():
    lock = '.git/reftable/tables.list.lock'
    temp = '.git/reftable/0x000000000001-0x00000000000b-#.temp'
    for n in (17, 18, 19):
        site = ('write', n, '.git/reftable/tmp' if n == 17 else lock, 28)
        peer = ('write', 16, temp, 28) if n == 17 else ('write', 19, lock, 28)
        yield ('merge-driver', 'full disk', repr(site)), repr(peer)


def driver_recovery(sites, markers):
    expected = []
    for key, peer in driver_pairs():
        site = key[2]
        if key not in sites:
            raise ValueError(f'missing ordinary driver target {site}')
        expected.append(f'Driver recovery preserved output {site} Git {peer} full True')
    if markers != expected + ['Driver recovery counts preserved 3']:
        raise ValueError('missing, displaced or contradictory driver recovery evidence')


TRAILER_DISK = 'full disk trailers-in-place fori '


def trailer_receipts(mode, site, receipts):
    # The first rename is itself interrupted; only later operations may have published it.
    from trailer_faults import schedule

    events = schedule(False)
    first = events.index(('rename', 1, 'out/first'))
    error = 5 if mode == 'EIO' else 28
    prefixes = {repr((*event, error)): 'first' if i > first else 'empty' for i, event in enumerate(events)}
    if site not in prefixes:
        raise ValueError('unexpected trailer site')
    prefix = f'checked trailer prefix {site} {prefixes[site]}'
    retry = f'PASS retry state trailers-in-place {site}'
    expected = [prefix, retry]
    if mode == 'full disk':
        # Persistent and one-shot ENOSPC have identical site tuples.
        disk = TRAILER_DISK + site
        before = re.fullmatch(re.escape(disk) + r" before status 128 (\{'HEAD': '[0-9a-f]{10}'\})",
                              receipts[1] if len(receipts) == 4 else '')
        if not before:
            raise ValueError(f'missing trailer publication failure: {site}')
        expected = [prefix, before[0], retry, f'{disk} after status 0 {before[1]}']
    if receipts != expected:
        raise ValueError(f'missing or incorrect trailer publication evidence: {site}')


def read_log(lines, kind, *, platform=None, require_targets=False, late=None, pairs=None, gc=None, driver=None,
             late_counts=None, require_filter=False):
    baselines = {}
    targets = {}
    refused = set()
    expected = {}
    sites = {}
    extra = []
    summary = None
    markers = []
    receipts = []
    trailers = []
    paired = Counter()
    reported = {}
    recovery = [] if gc is None else gc
    gc_events = gc_prefix = None
    driver_markers = [] if driver is None else driver
    driver_sites = set()
    filter_rows = filter_evidence(platform, kind) if kind in FILTER_TIPS and platform in SYSTEMS else iter(())
    filter_error = None
    filter_classes = 0
    gc_classes = {}
    classified = {}
    disk = []
    failures = special_passes = linked_failures = supplemental_failures = 0
    for line in lines:
        if summary is not None:
            raise ValueError('data after I/O summary')
        summary = SUMMARY.fullmatch(line)
        if summary:
            continue
        if line.startswith(('verified filter ', 'full disk filter-branch ', 'PASS retry state filter-branch ',
                            'verified site filter-branch ', FILTER_CLASS, 'late counterpart filter-branch ',
                            'verified late Git retry filter-branch ', 'filter-branch late retry counts ')):
            # Compare in order, but leave historical failure logs readable without a classification.
            if filter_error is None:
                wanted = next(filter_rows, None)
                if line != wanted or 'filter-branch' not in expected:
                    filter_error = f'wrong filter recovery evidence: expected {wanted}, got {line[:256]}'
        if line.startswith(('checked trailer prefix ', 'PASS retry state trailers-in-place ', TRAILER_DISK)):
            if len(trailers) == 4 or 'trailers-in-place' not in expected:
                raise ValueError('unexpected trailer publication evidence')
            trailers.append(line)
            continue
        if line.startswith(('full disk gc-full fori ', 'full disk merge-driver ', 'PASS retry state merge-driver ',
                            'failed first-state check ')):
            if len(disk) < 4:
                disk.append(line)
            continue
        if line.startswith('Driver recovery '):
            # Keep ordinary failures visible even if a supplemental receipt is malformed.
            if len(driver_markers) < 5:
                driver_markers.append(line if not baselines and not refused and kind.endswith('-reftable') else None)
            continue
        if line.startswith('verified GC expiry prefix '):
            gc_prefix = line if gc_prefix is None else False
            continue
        if line.startswith('PASS retry state gc-full '):
            gc_prefix = False
            continue
        if line.startswith(('GC recovery ', 'PASS Git server writes')):
            # Save at most one excess row; a broken supplement must not hide ordinary failures.
            if len(recovery) < 45:
                recovery.append(line if not baselines and not refused and kind.endswith('-reftable') else None)
            continue
        if line.startswith(('late counterpart ', 'verified late Git retry ')):
            prefix = 'late counterpart ' if not receipts else 'verified late Git retry '
            if (len(receipts) == 2 or not line.startswith(prefix) or not kind.endswith('-reftable')
                    or line[len(prefix):].partition(' ')[0] not in expected):
                raise ValueError('unexpected late retry receipt')
            receipts.append(line[len(prefix):])
            continue
        totals = re.fullmatch(r'(\S+) late retry counts (.*)', line)
        if totals:
            writer, text = totals.groups()
            if (writer not in baselines or writer in reported or receipts
                    or not re.fullmatch(r"\{'\w+': [1-9]\d*(?:, '\w+': [1-9]\d*){0,2}\}", text)):
                raise ValueError(f'invalid late retry counts: {line}')
            counts = json.loads(text.replace("'", '"'))
            stops = {'gc-full': len(classified), 'merge-driver': len(driver_sites)}.get(writer, 0)
            if (len(counts) != text.count(':') or counts.keys() - {'verified', 'failed', 'classified'}
                    or counts.get('verified', 0) != paired[writer]
                    or counts.get('classified', 0) != stops):
                raise ValueError(f'inconsistent late retry counts: {line}')
            reported[writer] = counts.get('failed', 0)
            if late_counts is not None:
                late_counts[writer] = paired[writer], reported[writer]
            continue
        if late is not None and line.startswith((MAINTENANCE, PUBLISHED, MERGE, HEAD, FILTER)):
            # More than two receipts are ambiguous. Never carry them to the next fault.
            if len(markers) < 3:
                markers.append(line)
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
            if writer == 'gc-full':
                gc_events = [tuple(e) for e in events]
                gc_classes = dict(gc_classifications())
            if writer == 'trailers-in-place':
                from trailer_faults import schedule
                if events != [list(e) for e in schedule(False)]:
                    raise ValueError('unexpected trailer targets')
            continue
        if line.startswith('site trials '):
            _, _, writer, count = line.split()
            if writer not in baselines or writer in expected or int(count) <= 0:
                raise ValueError(f'invalid trial count: {line}')
            expected[writer] = int(count)
            continue
        baseline = re.match(r'^(\S+) (sha\S+) baseline ', line)
        if baseline:
            markers.clear()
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
                if receipts:
                    raise ValueError('late retry without an ordinary fault')
                markers.clear()
                extra.append(body)
                continue
            message = body[match.end():].strip()
            if not message:
                raise ValueError('missing failure detail')
            outcome = 'failure: ' + reason(message)
        elif line.startswith(GC_CLASSES):
            label = next(prefix for prefix in GC_CLASSES if line.startswith(prefix))
            match = SITE.match(line[len(label):])
            if not match or not gc_events or not kind.endswith('-reftable'):
                raise ValueError('unexpected classified GC stop')
            writer, mode, site, _ = match.groups()
            required, peer = gc_classes.get((writer, mode, site), (None, None))
            full = mode == 'full disk'
            status = '128/0' if label == GC_STOP else '128/128'
            tail = f'Git {peer} status {status} retry 0/0' if peer else 'status 128 retry 0'
            before = f"full disk gc-full fori {site} before status 128 {{'packs': 0, 'indexes': 0}}"
            after = f"full disk gc-full fori {site} after status 0 {{'packs': 1, 'indexes': 1}}"
            if (label != required or line != f'{label}{writer} {mode} {site} {tail} fsck clean'
                    or disk != ([before, after] if full else [])
                    or receipts != ([f'gc-full {site} Git {peer} full {full}'] if peer else [])):
                raise ValueError('wrong classified GC site, status or counterpart')
            classified[writer, mode, site] = gc_prefix
            outcome = CLASSIFIED if label == GC_STOP else 'classified: ' + label.rstrip()
        elif line.startswith(FILTER_CLASS):
            prefix = FILTER_PRIVATE if line.startswith(FILTER_PRIVATE) else FILTER_CLASS + ' '
            match = SITE.match('filter-branch ' + line[len(prefix):])
            if not match or kind not in FILTER_TIPS or 'filter-branch' not in targets or receipts:
                raise ValueError('unexpected classified filter site')
            filter_classes += 1
            if prefix == FILTER_PRIVATE:
                phase = 'already compact' if match[3].startswith("('close', 10,") else 'pending compaction'
                outcome = 'classified: filter backup without Git counterpart, ' + phase
            else:
                outcome = 'classified: filter backup retained, Git retry succeeded'
        elif line.startswith(DRIVER):
            match = SITE.match('merge-driver full disk ' + line[len(DRIVER):])
            key = match.groups()[:3] if match else None
            peer = dict(driver_pairs()).get(key)
            if (not peer or 'merge-driver' not in targets or not kind.endswith('-reftable')
                    or receipts or len(disk) != 3):
                raise ValueError('unexpected classified driver site')
            site = key[2]
            before = re.escape(f'full disk merge-driver fori {site} before status 128 ')
            head = re.fullmatch(before + r"(\{'HEAD': '[0-9a-f]{10}'\})", disk[0])
            if (line != f'{DRIVER}{site} Git {peer} status 128/128 retry 2/2 preserved output'
                    or not head or disk[1] != f"failed first-state check ('lost clean merge preimage', {site}, 'changed')"
                    or disk[2] != f'full disk merge-driver Git {peer} before status 128 {head[1]}'):
                raise ValueError('wrong classified driver evidence')
            driver_sites.add(key)
            outcome = 'classified: persistent ENOSPC merge-driver'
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
        if writer in reported:
            raise ValueError(f'ordinary site after late retry counts: {writer}')
        if writer == 'trailers-in-place':
            if outcome == 'passed':
                trailer_receipts(mode, site, trailers)
            trailers.clear()
        elif trailers:
            raise ValueError('displaced trailer evidence')
        if receipts and outcome == 'passed':
            peer = paired_retry(receipts, writer, mode, site, error)
            paired[writer] += 1
            if pairs is not None:
                pairs[key] = peer
        receipts.clear()
        disk.clear()
        gc_prefix = None
        sites[key] = outcome
        if (late is not None and kind.endswith('-reftable') and outcome == 'failure: retry differs from uninterrupted run'
                and pending_compaction(markers, writer, site)):
            late.add(key)
        markers.clear()
    if not summary:
        raise ValueError('missing I/O summary')
    if trailers:
        raise ValueError('trailing trailer evidence')
    if receipts or paired.keys() - reported.keys():
        raise ValueError('incomplete late retry evidence')
    if filter_classes or (require_filter and kind in FILTER_TIPS and 'filter-branch' in baselines):
        if filter_classes != 33 or 'filter-branch' in reported:
            raise ValueError('incomplete classified filter schedule or unexpected late counts')
        if filter_error:
            raise ValueError(filter_error)
        if next(filter_rows, None) or expected['filter-branch'] != 66:
            raise ValueError('incomplete filter recovery evidence')
    if driver_sites:
        if driver_sites != dict(driver_pairs()).keys() or 'merge-driver' not in reported:
            raise ValueError('missing classified driver sites or counts')
        driver_recovery(sites, driver_markers)
    if classified:
        import gc_faults
        gc_recovery(sites, recovery)
        try:
            phases = gc_faults.phases(gc_events)
        except RuntimeError as exc:
            raise ValueError('invalid classified GC trace') from exc
        prefixes = {('gc-full', mode, repr((*event, error))):
                    f'verified GC expiry prefix {phase} {ranges} {(*event, error)}'
                    for event, (phase, ranges) in phases.items()
                    for mode, error in (('ENOSPC', 28), ('EIO', 5), ('full disk', 28))}
        if (classified.keys() not in (dict(gc_stop_pairs()).keys(), gc_classes.keys())
                or 'gc-full' not in reported
                or paired['gc-full'] + reported['gc-full'] + len(classified) != 72
                or any(not prefix or prefix != prefixes.get(key) for key, prefix in classified.items())):
            raise ValueError('missing classified GC sites, prefixes or counts')
    failed_sites = Counter(key[0] for key, result in sites.items() if result.startswith('failure:'))
    if any(n > failed_sites[writer] for writer, n in reported.items()):
        raise ValueError('late failures exceed ordinary failures')
    count, planned, passed, failed, stopped = map(int, summary.groups('0'))
    if stopped != len(classified) + len(driver_sites) + filter_classes:
        raise ValueError('inconsistent classified GC, driver or filter total')
    successes = sum(value == 'passed' for value in sites.values())
    if targets or gc or driver or (require_targets and baselines):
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
            or failures != failed or planned < passed or passed < successes + special_passes
            or not failures - len(extra) + linked_failures <= planned - passed - stopped <= failures):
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


def writer_plan(platform):
    """Map each numbered archive and format to its assigned ordinary writers."""
    linux = 'ubuntu-24.04-arm' if platform == 'macos-26' else platform
    plan = {}
    for row in io_jobs(linux):
        if row['os'] != platform or row['shard'] == 'volume':
            continue
        name = f"writer-errors-{platform}-{row['shard']}.zip"
        for line in row['writers'].splitlines():
            kind, *writers = line.split()
            plan[name, kind] = set(writers)
    return plan


def load(directory, *, require_targets=False, require_plan=None, late=None, pairs=None, gc=None, require_gc=False,
         driver=None, require_driver=False, require_filter=False):
    selected = set()
    outcomes = {}
    other = []
    remaining = writer_plan(require_plan) if require_plan else {}
    for name, system, kind, lines in logs(directory):
        assigned = system == require_plan
        local = set() if late is not None else None
        peers = {}
        markers = []
        driver_markers = []
        try:
            writers, sites, extra = read_log(lines, kind, platform=system, require_filter=require_filter and assigned,
                                            require_targets=require_targets or assigned,
                                            late=local, pairs=peers, gc=markers, driver=driver_markers)
        except ValueError as exc:
            # A failed control can truncate just one format. Keep its sibling's
            # receipts, but never use any evidence from the incomplete log.
            other.append((name, kind, f'invalid log: {exc}'))
            continue
        if assigned:
            planned = remaining.pop((name, kind), set())
            if writers != planned:
                other.append((name, kind, f'missing baselines: {sorted(planned - writers)}; '
                              f'unassigned baselines: {sorted(writers - planned)}'))
                # A displaced shard must not turn an earlier failure into a pass.
                writers &= planned
                sites = {key: result for key, result in sites.items() if key[0] in writers}
        for writer, required, evidence, check, verified in (
                ('gc-full', require_gc, markers, gc_recovery, gc),
                ('merge-driver', require_driver, driver_markers, driver_recovery, driver)):
            if not evidence and not (required and assigned and writer in writers and kind.endswith('-reftable')):
                continue
            try:
                check(sites, evidence)
            except ValueError as exc:
                other.append((name, kind, str(exc)))
            else:
                if verified is not None:
                    verified.add((system, kind))
        for writer in writers:
            key = (system, kind, writer)
            if key in selected:
                raise ValueError(f'duplicate selection {key}')
            selected.add(key)
        if pairs is not None:
            pairs.update({(system, kind, *key): peer for key, peer in peers.items() if key in sites})
        if local:
            late.update((system, kind, *key) for key in local if key in sites)
        outcomes.update({(system, kind, *key): result for key, result in sites.items()})
        other.extend((name, kind, line) for line in extra)
    for (name, kind), writers in remaining.items():
        other.append((name, kind, f'no valid log for {len(writers)} assigned writers'))
    if not selected and not other:
        raise ValueError(f'{directory}: no writer evidence')
    return selected, outcomes, other


def lost_found_transition(before, after, platform):
    """Check both fsck spellings without suppressing the lost rename receipts in the delta."""
    for run, op in [(before, 'rename'), (after, 'link')]:
        for kind in KINDS:
            # writers.prepare creates this dangling blob, not a commit or a private draft.
            oid = hashlib.new(kind.split('-')[0], b'blob 5\0lost\n').hexdigest()
            root = '.git/lost-found/other/'
            events = [['write', 1, root + 'tmp'], ['close', 1, root + 'tmp'], [op, 1, root + oid]]
            for writer in ('fsck', 'fsck-objects'):
                selected = platform, kind, writer
                actual = [(key[2:], result) for key, result in run[1].items() if key[:3] == selected]
                plan = planned_sites(writer, events, str({'write': 1, 'close': 1, op: 1}))
                if selected not in run[0] or actual != [(key, 'passed') for key in plan]:
                    raise ValueError(f'{platform} {kind} {writer}: expected seven passing {op} publication trials')


def changes(before, after, *, details=False):
    previous, old, _ = before
    current, new, _ = after
    for key in sorted(old.keys() | new.keys()):
        left, right = old.get(key), new.get(key)
        if right == 'passed' and left in (None, 'passed'):
            if details:
                yield 'still passed' if left else 'new receipt', key, left, right
            continue
        if not left:
            label = 'newly reported' if key[:3] in previous else 'no earlier baseline'
        elif not right:
            if left == 'passed':
                label = 'lost receipt' if key[:3] in current else 'lost baseline'
            else:
                label = 'not reported' if key[:3] in current else 'no later baseline'
        elif right.startswith('classified: '):
            label = 'still classified' if left == right else 'now classified'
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
    parser.add_argument('--require-plan', choices=SYSTEMS,
                        help='require all assigned AFTER logs, baselines and targets for this platform')
    parser.add_argument('--details', action='store_true', help='print every site as JSON, including new positives')
    parser.add_argument('--require-gc-recovery', action='store_true', help='require separate GC controls in the AFTER plan')
    parser.add_argument('--require-driver-recovery', action='store_true', help='require full-disk driver controls in AFTER')
    parser.add_argument('--require-filter-recovery', action='store_true', help='require the paired backup schedule in AFTER')
    parser.add_argument('--require-lost-found-transition', action='store_true',
                        help='require fsck rename in BEFORE and exclusive link in AFTER for both spellings')
    args = parser.parse_args()
    if args.require_lost_found_transition and not args.require_plan:
        parser.error('--require-lost-found-transition needs --require-plan')
    if args.require_filter_recovery and not args.require_plan:
        parser.error('--require-filter-recovery needs --require-plan')
    if args.require_driver_recovery and not args.require_plan:
        parser.error('--require-driver-recovery needs --require-plan')
    if args.require_gc_recovery and not args.require_plan:
        parser.error('--require-gc-recovery needs --require-plan')
    before = load(args.before)
    late = set()
    pairs = {}
    gc = set()
    driver = set()
    after = load(args.after, require_targets=args.require_targets, require_plan=args.require_plan, late=late, pairs=pairs,
                 gc=gc, require_gc=args.require_gc_recovery, driver=driver, require_driver=args.require_driver_recovery,
                 require_filter=args.require_filter_recovery)
    if args.require_lost_found_transition:
        try:
            lost_found_transition(before, after, args.require_plan)
        except ValueError as exc:
            after[2].append(('lost-found', args.require_plan, str(exc)))
        else:
            print(args.require_plan, 'fsck and fsck-objects: 56 rename-schedule and 56 link-schedule trials verified')
    for platform, kind in sorted(driver):
        print('after', platform, kind, 'driver output preserved at 3 full-disk sites; not equality')
    for platform, kind in sorted(gc):
        print('after', platform, kind, 'Git server writes existing 4 forced 4;',
              'GC stopped earlier than Git 36, no Git counterpart 6; not equality')
    for label, (writers, sites, other) in [('before', before), ('after', after)]:
        print(label, len(writers), 'successful baselines;', dict(Counter(sites.values())))
        for path, kind, failure in other:
            print(label, 'separate failure', path, kind, failure)
    counts = Counter()
    for label, key, left, right in changes(before, after, details=args.details):
        counts[label] += 1
        if args.details:
            print(json.dumps(dict(label=label, key=key, before=left, after=right,
                                  pending_retry=key in late, verified_git_retry=pairs.get(key))))
        else:
            print(label, *key, left or '?', '->', right or '?')
    for platform in sorted({key[0] for key in after[0]}):
        matched = Counter(key[2] for key in pairs if key[0] == platform)
        print('after', platform, 'verified late Git retries', sum(matched.values()), dict(sorted(matched.items())))
        writers = Counter(key[2] for key in late if key[0] == platform)
        print('after', platform, 'retry differences with pending compaction evidence', sum(writers.values()),
              dict(sorted(writers.items())))
    print('Reported sites only; verify run identity and digests separately.', dict(counts))
    unresolved = counts.keys() - {'now passed', 'still passed', 'new receipt'}
    return int(bool(before[2] or after[2] or unresolved))


if __name__ == '__main__':
    raise SystemExit(main())
