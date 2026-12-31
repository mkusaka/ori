"""Compare legacy and batched clone tracking receipts from saved mixed-io runs."""
import argparse
import json
from pathlib import Path

import clone_faults
import io_delta


KINDS = ('sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable')
RECEIPT = 'verified clone tracking '


def review(lines, kind, batches, *, platform=None):
    targets = {}
    receipts = []

    def collect():
        # A tracking receipt belongs to the next ordinary verdict, not just this log.
        pending = []
        for line in lines:
            if line.startswith(RECEIPT):
                pending.append(line)
            if line.startswith(('verified site ', 'FAIL ')) and pending:
                receipts.extend((receipt, line) for receipt in pending)
                pending.clear()
            if line.startswith('site targets '):
                _, _, writer, data = line.split(maxsplit=3)
                if writer in clone_faults.WRITERS:
                    targets[writer] = data
            yield line
        if pending:
            raise ValueError(f'{kind}: misplaced clone tracking receipt')

    _, sites, _ = io_delta.read_log(collect(), kind, platform=platform, require_targets=True)
    expected = {}
    selected = {}
    for writer, data in targets.items():
        events = json.loads(data)
        batch = clone_faults.tracking(writer, events, expected=batches)
        passed = set()
        other = []
        for op, nth, path in events:
            if not path.endswith(('/config', '/config.lock')):
                continue
            role = batch.get((op, nth, path))
            if not role:
                other.append((op, path))
            for mode, error in [('ENOSPC', 28), ('EIO', 5)] + ([('full disk', 28)] if op == 'write' else []):
                site = repr((op, nth, path, error))
                if sites.get((writer, mode, site)) != 'passed':
                    raise ValueError(f'{kind} {writer}: unverified {mode} {site}')
                passed.add((mode, site))
                if role:
                    label = 'full' if mode == 'full disk' else 'once'
                    expected[writer, mode, site] = (f'{RECEIPT}{writer} {role} {label} {site}',
                                                    f'verified site {writer} {mode} {site}')
        selected[writer] = passed, other
    # The earlier run predates tracking diagnostics. Never borrow them for the new run.
    if (batches == 1 or receipts) and receipts != [expected[key] for key in sites if key in expected]:
        raise ValueError(f'{kind}: missing, duplicate or shifted clone tracking receipt')
    return selected


def inventory(directory, platform, batches):
    found = {}
    for name, system, kind, lines in io_delta.logs(directory):
        if system != platform:
            continue
        for writer, passed in review(lines, kind, batches, platform=platform).items():
            if (kind, writer) in found:
                raise ValueError(f'{name}: duplicate {kind} {writer}')
            found[kind, writer] = passed
    missing = {(kind, writer) for kind in KINDS for writer in clone_faults.WRITERS} - found.keys()
    if missing:
        raise ValueError(f'{directory}: missing {sorted(missing)}')
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    parser.add_argument('platform')
    args = parser.parse_args()
    try:
        old = inventory(args.before, args.platform, 2)
        new = inventory(args.after, args.platform, 1)
    except (ValueError, OSError) as exc:
        parser.error(str(exc))
    changed = []
    for key in sorted(old):
        before, original = old[key]
        after, current = new[key]
        if original != current:
            changed.append(key)
        print(*key, 'config positives', len(before), '->', len(after), 'same keys', len(before & after))
        for label, delta in [('lost', before-after), ('new', after-before)]:
            for mode, site in sorted(delta):
                print(*key, label, mode, site)
    if changed:
        parser.error(f'config schedule changed outside tracking: {changed}')
    print(args.platform, '8/8 clone config selections verified; identical keys need not mean identical edits')


if __name__ == '__main__':
    main()
