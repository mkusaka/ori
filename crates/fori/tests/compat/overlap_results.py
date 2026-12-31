"""Check overlap evidence against the tested checkout, not just the pair total."""
import argparse
from contextlib import nullcontext
from pathlib import Path
import re
import zipfile
import zlib

from names_pairs import PAIRS
from overlap import CASES, check

MAX_LOG_BYTES = 8 << 20


def pairs(lines):
    negative = 'PASS negative: detected missing ref + log with clean fsck'
    check(lines and lines[0] == negative, 'missing lost-ref control')
    check(len(lines) == len(CASES) + 2, f'expected {len(CASES)} pairs and two controls')
    # ThreadPoolExecutor.map preserves registry order. Some cases have no exit detail.
    for name, line in zip(CASES, lines[1:-1]):
        check(line.startswith(f'PASS {name} '), f'expected pair {name}, got {line[:150]}')
    check(re.fullmatch(rf'{len(CASES)} pairs, 0 failures, [0-9]+\.[0-9]s', lines[-1]),
          'missing or unsuccessful pair summary')
    return f'{len(CASES)} pairs'


def reference_pairs(lines):
    # names_pairs.run permits a held lock, an existing fetch ref or a failed preflight.
    result = r'\((?:0, (?:0|1|128)|128, 0)\)'
    orders = re.compile(rf'\[{result}(?:, {result}){{3}}\]')
    for number, (first, second) in enumerate(PAIRS, 1):
        label = f'{number} {first} {second} '
        line = lines[number-1] if number <= len(lines) else ''
        if not line.startswith(label) or not orders.fullmatch(line[len(label):]):
            # A traceback is not a receipt, even when it fills the remaining rows.
            detail = lines[-1] if line.startswith('Traceback ') else line
            raise AssertionError(f'{number-1}/{len(PAIRS)} complete; expected four results for reference pair '
                                 f'{label.strip()}, got {detail[:512]!a}')
        # These peers do not edit the submodule mapping. Neither writer should refuse.
        if 'submodule' in (first, second):
            check(line[len(label):] == str([(0, 0)] * 4), f'wrong set-url receipt for reference pair {number}')
        # The last invocation pauses native rebase against Git pull or merge.
        if second == 'rebase' and first in ('pull', 'merge'):
            check(line.endswith(', (0, 1)]'), f'wrong rebase receipt for reference pair {number}')
    check(len(lines) == len(PAIRS), 'unexpected output after final reference pair')
    return f'{len(PAIRS)} reference pairs, {4 * len(PAIRS)} orders'


TABLE_REPLACEMENT = 'table replacement: early refusal, manifest guard, second-link EIO with peer and clean rollback'


def stopped_branches(lines, *, require_folded=False, require_replacement=False):
    expected = [f'linked draft controls {algorithm} damage 16 replacement 8 obstruction 3'
                for algorithm in ('sha1', 'sha256')]
    # Preserve the failing function and line, not absolute paths or exception payloads.
    if 'Traceback (most recent call last):' in lines:
        frames = []
        for line in lines:
            match = re.fullmatch(r'  File "(?:.*/)?(names_stopped|linked_drafts)\.py", line ([0-9]{1,6}), in ([a-zA-Z0-9_<>]{1,64})', line)
            if match:
                module, number, function = match.groups()
                frames.append(f'{module}.py:{number} {function}')
        location = ' -> '.join(frames[-3:]) or 'unknown location'
        # A later writer can fail after the five replacement controls have finished.
        prefix = ''
        if require_replacement:
            seen = lines[:3] == [*expected, TABLE_REPLACEMENT] and lines.count(TABLE_REPLACEMENT) == 1
            prefix = ' (table replacement receipt: ' + ('present' if seen else 'missing or invalid') + ')'
        raise AssertionError(f'stopped branch traceback: {location}{prefix}')
    replacement = lines[2:3] == [TABLE_REPLACEMENT]
    if require_replacement:
        check(replacement, 'missing table replacement and second-link rollback controls')
    if replacement:
        lines = lines[:2] + lines[3:]
    check(len(lines) == 7 and lines[:2] == expected, 'missing or unexpected stopped branch controls')
    aliases = []
    for i, algorithm in enumerate(('sha1', 'sha256')):
        files, tables = lines[2 + 2*i:4 + 2*i]
        prefix = f'occupied aliases {algorithm} '
        check(files in (prefix + 'files folding protected', prefix + 'files distinct names'),
              f'missing {algorithm} files alias control')
        check(tables == prefix + 'reftable distinct names', f'missing {algorithm} reftable alias control')
        if require_folded:
            check(files == prefix + 'files folding protected', f'{algorithm} files did not exercise folded aliases')
        aliases.append(files.removeprefix('occupied aliases '))
    check(lines[-1] == 'Stopped branch changes passed in all four formats', 'missing stopped branch verdict')
    if replacement:
        aliases.append(TABLE_REPLACEMENT)
    return 'linked draft controls for both hashes, stopped branches in four formats; ' + '; '.join(aliases)


def trace_controls(lines, *, require_publication=None):
    # Other suites share this log. Keep their diagnostics out of these receipts.
    publication = ('PASS recovery drafts', 'PASS packed draft', 'PASS direct lock commits')
    prefixes = publication + ('PASS git ', 'PASS fori ', 'PASS git/fori ', 'PASS fori/git ',
                'PASS install collisions', 'PASS config drafts', 'PASS migration drafts',
                'PASS migration switch', 'PASS commit drafts',
                'PASS rejected damaged rebase receipts', 'PASS rejected damaged object directory receipts',
                'PASS Git removal baseline', 'injected unlink ', 'injected rmdir ', 'injected rename ',
                'PASS draft creation', 'Index preimages:', 'PASS hook indexes', 'PASS graft retirement',
                'PASS journal reservations', 'PASS marker reservations', 'PASS compaction boundary')
    events = iter(line for line in lines if line.startswith(prefixes))
    for errors in (False, True):
        for client in ('git', 'fori'):
            for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
                expected = f'PASS {client} {writer} IO_ERRORS {errors}'
                check(next(events, '') == expected, f'missing path trace: {expected}')
        if not errors:
            for kind in ('sha1 files', 'sha256 reftable'):
                check(next(events, '') == f'PASS rejected damaged rebase receipts {kind} 14',
                      f'missing damaged rebase controls for {kind}')
        for order in ('git/fori', 'fori/git'):
            expected = f"PASS {order} prune commit receipts 13 before+after {{'loose': 2}}"
            check(next(events, '') == expected, f'missing linked collector trace: {order} IO_ERRORS {errors}')
    for writer in ('module-rm-populated', 'module-rm-embedded'):
        for site in ('unlink tmp', 'rmdir tmp_objdir'):
            for error in ('ENOSPC', 'EIO'):
                if site == 'rmdir tmp_objdir' and error == 'EIO':
                    check(next(events, '') == f'PASS rejected damaged object directory receipts {writer} 5',
                          f'missing damaged directory controls for {writer}')
                expected = f'injected {site} exit 128 {writer} {error} peer preserved, retry 0'
                check(next(events, '') == expected, f'missing retirement receipt: {expected}')
    controls = [
        'injected unlink one exit 128',
        'injected rename .gitmodules exit 128',
        'PASS draft creation edit 5 link 5 close 10',
        'PASS install collisions clean 2 disputed 8 unlink 6',
    ]
    if require_publication or any(line.startswith(publication) for line in lines):
        for algo in ('sha1', 'sha256'):
            controls.append(f'PASS recovery drafts {algo} collision 4 close 8 linked 6')
        controls.append('PASS packed draft close 3')
        if require_publication == 'locks' or any(line.startswith('PASS direct lock commits') for line in lines):
            controls.append('PASS direct lock commits clean 4 disputed 16 close 8')
    controls.append('PASS config drafts: disputed 14 exclusive 2 clean 6')
    for suite, counts in [('migration drafts', 'creation 8 close 4 retries 12 clean 2 preview 2'),
                          ('migration switch', 'retained 9 writer 1'), ('commit drafts', 'clean 2 peer 10')]:
        for algo in ('sha1', 'sha256'):
            controls.append(f'PASS {suite} {algo} {counts}')
    controls.extend([
        'Index preimages: full and sparse close 6, exclusive 1, FIFO 4, before rm 2, commit hooks 2, split 2, clean 8',
        'PASS hook indexes regular 4 rejected 6 veto 6',
    ])
    for kind in ('sha1-files', 'sha256-reftable'):
        controls.append(f'PASS graft retirement {kind} reservation 1 initial 1 hooks 14 faults 6')
    for backend in ('merge', 'apply'):
        controls.append(f'PASS journal reservations {backend} created 3 moved 2 close 2')
    for kind in ('sha1-files', 'sha256-reftable'):
        controls.append(f'PASS marker reservations {kind} quit 6 commit 6 graft 4')
    for algorithm in ('sha1', 'sha256'):
        for client, late in (('Git', 26), ('native', 23)):
            controls.append(f'PASS compaction boundary {algorithm} {client} early 2 contention 1 late {late} '
                            'exact [1-3,4] maintenance [1-4]')
    for expected in controls:
        check(next(events, '') == expected, f'missing trace receipt: {expected}')
    check(next(events, None) is None, 'unexpected trace control')
    return ('12 path traces, 4 linked collectors, 28 damaged rebase controls, 10 damaged directory controls, '
            f'8 removal retries, 2 injected failures, {len(controls) - 2} draft, index, graft, journal, marker and compaction controls')


def storage_schedule():
    """Expected publication boundaries, independently of the producer's observed trace."""
    pack = '.git/objects/pack/tmp'
    barrier = '.git/objects/tmp'
    directory = '.git/objects/tmp_objdir'
    loose = directory + '/tmp'
    release = ('ENOSPC', 'EIO', 'EACCES')
    close = ('EIO', 'ENOSPC')

    def faults(site, errors, outcome):
        for error in errors:
            yield f'PASS {site} {error} 128, {outcome}'

    intact = 'receipts intact, retry 0'
    for mode, extensions in [('publish', '.pack .keep .promisor .rev .idx'), ('adopt', '.pack .keep .rev .idx')]:
        yield f'PASS {mode} Git pack publication'
        for number, ext in enumerate(extensions.split(), 1):
            yield from faults(f'{mode} {ext} unlink {number} {pack}', release, intact)
    yield 'PASS tag-return Git pack membership'
    for number in (5, 9):
        yield from faults(f'tag-return unlink {number} {pack}', (*close, 'EACCES'), intact)

    for mode, path, number in [('named', barrier, 1), ('loose', pack, 2)]:
        yield f'PASS {mode} Git pack output'
        for op, ordinal in [('close', number), ('unlink', 1)]:
            yield from faults(f'{mode} {op} {ordinal} {path}', ('ENOSPC', 'EIO'), 'no publication, retry 0')
    for mode, path, number in [('split-named', barrier, 1), ('split-cruft', pack, 5), ('split-filter', pack, 5)]:
        yield f'PASS {mode} Git split output'
        for op in ('close', 'unlink'):
            yield from faults(f'{mode} {op} {number} {path}', close, 'donor intact, retry split')
    for mode, number in [('single', 1), ('loosen', 5)]:
        yield f'PASS {mode} loose object Git publication'
        for site in (f'unlink {number} {loose}', f'rmdir 1 {directory}'):
            yield from faults(f'{mode} {site}', ('ENOSPC', 'EIO'), 'publication intact, retry 0')

    for mode, objects, inputs in [('unpack', 2, [pack, loose, loose, pack, barrier]),
                                  ('import', 3, [pack, pack, pack, loose, loose, loose, pack, barrier])]:
        yield f'PASS {mode} Git object set {objects}'
        for number in range(1, 5 if mode == 'import' else 2):
            yield from faults(f'{mode} unlink {number} {pack}', release, 'no publication retry matches Git')
        if mode == 'import':
            # The last empty pack is private, but its checkpoint is already visible.
            for site in ('unlink 10', 'close 12'):
                yield from faults(f'import {site} {pack}', release, 'checkpoint intact retry matches Git')
        for number, path in enumerate(inputs, 1):
            yield from faults(f'{mode} close {number} {path}', close, 'no publication, retry matches Git')


def storage_controls(lines):
    events = iter(lines)
    for number, expected in enumerate(storage_schedule(), 1):
        actual = next(events, '')
        check(actual == expected, f'line {number}: expected {expected}, got {actual[:150]}')
    check(next(events, None) is None, 'unexpected storage receipt')
    return '12 Git baselines, 108 storage faults and retries'


def path_controls(events):
    def passed(label):
        check(next(events, '') == 'PASS ' + label, f'missing path control: {label}')

    for backend in ('files', 'reftable'):
        passed(f'descriptor limit 256, 1500 refs, update-ref and fetch {backend}')
    passed('descriptor limit 256, nested move 1500')
    passed('skipped move retained peer paths and index, retry succeeded')
    passed('dirty move preserved edits and path notice without hints')
    passed('tracking config kept conflicting and independent peer edits')
    passed('sparse refresh preserved the peer index')
    passed('archive list retained existing output and symbolic link')
    passed('nonregular ignore and attribute sources stopped before clean or add')
    passed('post-save cleanup failure named the saved stash and retained the peer lock')
    passed('stash publication retained peer slots and hook observations')
    for case in ('dirty', 'clean', 'scoped', 'missing', 'recreated', 'blocker', 'staged', 'staged-delete',
                 'extra', 'index', 'same-index', 'head', 'outside'):
        passed('stash cleanup peer ' + case)
    passed('stash cleanup retained post-publication peers and respected path scope')
    previous = 0
    for phase in ('before', 'after'):
        site = re.fullmatch(rf"PASS stash reservation close EIO {phase} \('close', ([1-9][0-9]*), '\.git/index\.lock'\)",
                            next(events, ''))
        check(site and int(site[1]) > previous, f'missing or shifted {phase} stash reservation close')
        previous = int(site[1])
    passed('hunk reader accepted regular save and refused symlink and pipe')
    passed('failed directory tool preserved worktree and named edits')
    passed('nested move retained in-place gitfile edit')
    passed('prune preserved concurrent index updates and reserved retirement')
    passed('submodule registration preserved concurrent pin change')
    passed('fetched sibling rechecked before publication')
    for backend in ('files', 'reftable'):
        prune = 'worktree prune --expire 2.days.ago'
        early = 'after-create worktrees/linked/gitdir.lock'
        head = 'update-ref HEAD HEAD^'
        private = 'update-ref refs/worktree/peer HEAD^'
        for command, edit in ((prune, 'commit --allow-empty -qm peer'), (prune, private),
                              ('worktree remove ../linked', head), ('worktree add --force --detach ../linked HEAD', head),
                              ('worktree move --force ../source ../linked', head), ('worktree remove --force ../linked', private)):
            passed(f'retirement peer {backend} {command} {early} {edit} live')
        passed(f'retirement peer {backend} {prune} rename retired {head} blocked')
        # Only a loose private ref can bypass the late HEAD reservation.
        outcome = 'retained' if backend == 'files' else 'blocked'
        passed(f'retirement peer {backend} {prune} rename retired {private} {outcome}')
        for command in ('add', 'move'):
            changes = ['create', 'create-file', 'replace', 'populate', 'parent']
            if command == 'move':
                changes.extend(('lock', 'source-lock', 'last-rename'))
            for change in changes:
                expected = f'Verified destination peer {backend} {command} {change}'
                check(next(events, '') == expected, f'missing path control: {expected}')
        passed(f'worktree retirement preserved private refs and logs {backend}')
        peers = ['stage', 'pinned', 'config', 'parent', 'directory', 'unchanged']
        if backend == 'files':
            peers.extend(('commit', 'attach', 'current'))
        for peer in peers:
            passed(f'fetched checkout peer {backend} {peer}')
        passed(f'fetched submodule preserved peer checkout {backend} {len(peers)}')
        # retained_peer prints the table flag, not the backend name.
        for case in ('staged', 'deleted', 'special', 'init-stage', 'init-attach', 'init-config', 'init-unchanged',
                     'connect-stage', 'connect-file', 'connect-extra', 'connect-attach', 'connect-unchanged',
                     'checkout-index', 'checkout-replace', 'checkout-file', 'checkout-extra', 'checkout-attach',
                     'checkout-config', 'checkout-pointer', 'checkout-unchanged', 'fetch-file', 'fetch-stage',
                     'fetch-unchanged'):
            passed(f"retained submodule peer {backend == 'reftable'} {case}")
        for peer in ('stage', 'attach', 'config', 'index', 'manifest', 'policy', 'unchanged'):
            passed(f'local sibling peer {backend} {peer}')
        passed(f'local submodule siblings preserved peer and parent changes {backend} 7')


def paths(lines):
    # Diagnostic lines from the removal baseline are not checkpoint receipts.
    receipts = ("('", 'PASS ', 'Verified destination peer', 'Planned stops ', 'FAIL ', 'Traceback ')
    events = iter(line for line in lines if line.startswith(receipts))
    path_controls(events)
    trials = stops = 0
    for client in ('fori', 'git'):
        for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
            orders = ['path first', 'peer first']
            if writer != 'mv-batch':
                moved = client == 'fori' and writer == 'module-rm-embedded'
                orders.append('external admin move' if moved else 'dirty commit first')
            for order in orders:
                label = repr((client, writer, order))
                plan = next(events, '').removeprefix(f'Planned stops {label} ')
                check(re.fullmatch('[1-9][0-9]*', plan), f'missing path baseline for {label}')
                n = 0
                for line in events:
                    if line == 'PASS ' + label:
                        break
                    n += 1
                    prefix = f'{label} {n} '
                    point = line.removeprefix(prefix)
                    check(point != line and re.fullmatch(r"\('(?:rename-|rmdir-)?(?:before|after)', '[^']+'\)", point),
                          f'expected {label} checkpoint {n}')
                else:
                    raise AssertionError(f'missing path verdict for {label}')
                check(str(n) == plan, f'expected {plan} checkpoints for {label}, got {n}')
                trials += 1
                stops += n
    check(next(events, '') == 'PASS path overlap cleanup' and lines[-1] == 'PASS path overlap cleanup',
          'missing or misplaced path cleanup verdict')
    check(next(events, None) is None, 'unexpected path trial')
    return f'{trials} path schedules, {stops} checkpoints'


def interruptions(lines):
    # Keep diagnostics in the archive, but only count the server's completed groups.
    events = iter(line for line in lines if line.startswith('Transport:') or ' clean refusals:' in line)
    groups = cuts = 0
    for scheme in ('http', 'https', 'ssh', 'git'):
        check(next(events, '') == f'Transport: {scheme}', f'missing {scheme} start')
        for command in ('clone', 'fetch', 'push'):
            phases = ['greeting', 'capabilities']
            if command == 'push':
                phases += ['commands', 'input-pack', 'before-status', 'unpack', 'report', 'flush']
            else:
                phases.append('ls-refs')
                if command == 'fetch':
                    phases.append('negotiation')
                elif scheme == 'git':
                    phases.append('bundle-uri')
                phases += ['section', 'pack-header', 'body', 'trailer', 'flush']
                if scheme in ('http', 'https'):
                    phases += ['uri-list', 'uri-first', 'uri-second']
            expected = f"{scheme} {command} clean refusals: {','.join(phases)} control passed"
            check(next(events, '') == expected, f'incomplete {scheme} {command} interruptions')
            groups += 1
            cuts += len(phases)
        # The last control is printed before server shutdown and temporary directory cleanup.
        check(next(events, '') == f'Transport: {scheme} exit 0', f'missing successful {scheme} exit')
    check(next(events, None) is None, 'unexpected transport trial')
    return f'{groups} transport groups, {cuts} interruptions'


def recursive_clone(lines):
    expected = []
    for backend in ('files', 'reftable'):
        expected.extend([f'{backend} clean paired', f'{backend} fail paired'])
        for mode in ('config', 'config.lock', 'index.lock', 'head', 'ignored', 'index', 'both', 'public', 'veto',
                     'sibling', 'swap'):
            expected.append(f'{backend} {mode} checked, retry passed')
    check(lines == expected, 'missing, reordered or unexpected recursive clone evidence')
    return '4 paired clones, 22 destination and hook checks with retries'


def folded(lines, *, stopped, require_folded=False):
    forward = 'sha1-files directory-to-file'
    reverse = 'sha256-reftable file-to-directory'
    if stopped:
        cases = [f'folded interruption {direction} SIGKILL' for direction in (forward, reverse)]
        cases.append(f'folded interruption {forward} obstruction')
        success = 'PASS original preserved'
        end = ['Stopped checkouts passed in all four formats']
    else:
        cases = [f'folded transition {direction}' for direction in (forward, reverse)]
        success = 'PASS recovery and retry'
        end = [f'{backend} write, close, rename retries passed' for backend in ('files', 'reftable')]
    check(lines[-len(end):] == end, 'missing checkout completion')
    markers = [line for line in lines if line.startswith('folded ')]
    if markers == [case + ' SKIP distinct names' for case in cases]:
        check(not require_folded, f'{len(cases)} folded checks skipped: distinct names')
        return f'{len(cases)} folded checks skipped: distinct names'
    check(markers == [case + ' ' + success for case in cases], 'missing or inconsistent folded checks')
    return f'{len(cases)} folded checks passed'


def helper_imports(lines):
    expected = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            known = f"{fmt} known clone b'refs/heads/main' paired"
            for mode in ('known', 'unknown', 'reverse', 'fallback'):
                expected.append(f"{fmt} {mode} clone b'refs/heads/main' paired")
            expected.extend([fr"{fmt} known clone b'refs/heads/topic/\xff' paired",
                             fr"{fmt} unknown list b'refs/heads/topic/\xff' paired",
                             f"{fmt} known fetch b'refs/heads/main' paired"])
            if native:
                expected.extend([f'{fmt} empty stream refused; unrelated helper scratch ref isolated',
                                 f'{fmt} destination mismatch preserved local refs',
                                 f"{fmt} {4 if fmt == 'sha1' else 8} refusals before publication", known])
    helper_schedule(lines, expected)
    return '14 Git and 16 native pairs, 12 refusals, both isolation controls per hash'


def helper_exports(lines):
    producer = Path(__file__).resolve().parents[2] / 'net/tls/helper_export.py'
    # Select the schedule from the tested source, never from the receipts being checked.
    no_thin = "    pair('plain', '--no-thin')" in producer.read_text().splitlines()
    expected = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode in ('fallback', 'plain', 'eof', 'reject'):
                expected.append(f'{fmt} {mode} () paired')
            expected.append(f"{fmt} fallback ('--porcelain',) paired")
            if no_thin:
                expected.append(f"{fmt} plain ('--no-thin',) paired")
            if native:
                expected.extend([f'{fmt} guarded fallback, dry run and push precedence passed',
                                 f'{fmt} five failed exports without replay', f'{fmt} fallback () paired'])
    helper_schedule(lines, expected)
    pairs = 12 if no_thin else 10
    return f'{pairs} Git and {pairs + 2} native pairs, 10 failed exports without replay'


def helper_options(lines):
    pairs = ['direct [] paired', "fallback ['--no-thin'] paired", "fallback ['--no-thin', '--thin'] paired",
             "unsupported ['-4'] paired", 'optionless [] paired', "wire ['-6', '--no-thin'] paired",
             "wire ['--no-thin', '--thin', '-4'] paired"]
    expected = [*pairs, 'late batch push output and exit failed without replay', *pairs,
                'invalid thin replies and trailing dry-run data refused',
                'late list and fetch refused before object publication; clean retry passed']
    helper_schedule(lines, expected)
    return '7 Git and 7 native pairs, push and fetch refusal controls'


def helper_schedule(lines, expected):
    for index, row in enumerate(expected):
        if index >= len(lines) or lines[index] != row:
            raise AssertionError(f'helper line {index + 1} of {len(expected)}: expected {row}; got {len(lines)} lines')
    check(len(lines) == len(expected), f'unexpected helper output after line {len(expected)}; got {len(lines)} lines')


def helper_pairs(lines, pairs, guards, retry):
    expected = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            expected.extend(f'{fmt} {row} paired' for row in pairs)
            if native:
                expected.extend(f'{fmt} {row}' for row in guards)
                if retry is not None:
                    expected.append(f'{fmt} {pairs[retry]} paired')
    helper_schedule(lines, expected)
    count = len(pairs) * 2
    extra_pairs = sum(row.endswith(' paired') for row in guards)
    native_count = count + 2 * (extra_pairs + (retry is not None))
    return f'{count} Git and {native_count} native pairs, control groups per hash: {len(guards) - extra_pairs}'


def helper_ref_bytes(lines):
    quoted, utf8, opaque = b'refs/heads/a"b', b'refs/heads/caf\xc3\xa9', b'refs/heads/topic/\xff'
    pairs = [f'create {quoted} None lease', f'create {utf8} True lease', f'create {utf8} False lease',
             f'create {opaque} None lease', f'create {opaque} False lease', f'advance {opaque} None lease',
             f'advance {quoted} False lease', f'export {opaque}', f'export {quoted}', f'export {utf8}',
             f'export-reject {opaque}']
    guards = ['status boundary passed; oversized names refused before dispatch',
              'lease refusals and mismatched status without replay passed']
    return helper_pairs(lines, pairs, guards, retry=7)


def export_branches(lines):
    pairs = ["plain ['main', 'base', 'side']", "reverse ['base', 'middle', 'main']",
             "partial ['main', 'base', 'side']", "fallback ['side', 'main', 'middle']"]
    guards = ['six failed reports without tracking or replay', 'six denied batches and preview sent no export']
    return helper_pairs(lines, pairs, guards, retry=0)


def export_shared(lines):
    pairs = ["plain ['main', 'alias', 'tip']", "partial ['main', 'alias', 'tip']",
             "reverse ['base', 'main', 'alias']", "fallback ['main', 'tip', 'other']",
             "plain ['base', 'main', 'old']", "partial ['main', 'other', 'alias']",
             'rejected sibling kept previous tracking value', 'middle independent tracking', 'ends independent tracking']
    guards = ['six invalid reports with full streams but no tracking or replay',
              'five invalid exchanges left previous tracking intact',
              'four denied shared batches and preview without export',
              'one repeated source exported to three targets', 'clean shared retry passed']
    return helper_pairs(lines, pairs, guards, retry=None)


def helper_push_options(lines):
    pairs = ['plain 4', 'fallback 1', 'plain 3', 'plain 1', 'plain 1', 'plain 2', 'plain 1', 'plain 1',
             'reject 1', 'plain 1']
    guards = ['twelve pre-hook refusals and no options on a no-op',
              'hook veto after negotiation prevented both updates', 'fallback 4 paired']
    return helper_pairs(lines, pairs, guards, retry=None)


def export_options(lines):
    pairs = ['plain 4', 'fallback 1', 'plain 1', 'plain 1', 'reject 1', 'fallback 4', 'partial 2', 'reverse 1']
    guards = ['eleven ineligible exports withheld options and stream',
              'four option failures before hooks and one hook veto before export',
              'four failed reports without tracking or replay']
    return helper_pairs(lines, pairs, guards, retry=0)


def import_selected(lines):
    pairs = ["plain b'topic/base' ()", "reverse b'main' ()", "plain b'also' ()",
             "fallback b'topic/base' ('--no-tags',)", "wide b'topic/base' ('--no-checkout',)",
             "unknown b'topic/base' ()", "unknown b'main' ()", r"opaque b'topic/\xff' ('--ref-format=reftable',)"]
    return helper_pairs(lines, pairs, ['eleven failed selections without publication or replay'], retry=0)


def import_default(lines):
    pairs = ['plain ()', "last ('--ref-format=reftable',)", 'unknown ()', "wide ('--no-checkout',)",
             'optional ()', "fallback ('--no-tags',)", "tags ('--no-tags',)", "tags ('--no-tags', '-b', 'main')"]
    return helper_pairs(lines, pairs, ['ten rejected snapshots without publication or replay'], retry=0)


def import_branches(lines):
    pairs = ['full ()', 'reverse ()', "fallback ('--no-tags',)", "full ('-b', 'feature/one')",
             "early ('--no-tags',)", "full ('--ref-format=reftable',)", 'ordinary bundle']
    return helper_pairs(lines, pairs, ['invalid, incomplete and selective snapshots refused'], retry=0)


def import_duplex(lines):
    pairs = ['plain 4096', 'fallback 4097', 'early 65536']
    guards = ['five refused batches without publication or replay', '4096 native input EOF and retry passed',
              '65536 native input EOF and retry passed']
    return helper_pairs(lines, pairs, guards, retry=None)


def import_tags(lines):
    pairs = ["plain ('--single-branch',)", "reverse ('--single-branch', '--ref-format=reftable')",
             "no-peel ('--single-branch', '-b', 'topic')", "fallback ('--single-branch', '-b', 'main')",
             "absent ('--single-branch', '-b', 'topic')", "plain ('--no-tags',)", "one ('--no-tags',)",
             "one-unknown ('--no-tags',)", "fallback ('--no-tags', '--ref-format=reftable')"]
    return helper_pairs(lines, pairs, ['eleven refused tag snapshots without publication or replay'], retry=0)


def import_tag_checkout(lines):
    base, tip, branch = b'refs/tags/base', b'refs/tags/release/current', b'refs/heads/base'
    pairs = [f'plain {base} ()', f"plain {base} ('--no-tags',)", f"fallback {tip} ('--ref-format=reftable',)",
             f"plain {tip} ('--no-tags',)", "plain b'refs/tags/alias' ('--ref-format=reftable',)",
             f'shadow {branch} ()', f"shadow {branch} ('--no-tags',)", f'tags-only {base} ()',
             f"tags-only {tip} ('--no-tags',)", f'no-head {branch} ()', f"bare-list {branch} ('--no-tags',)"]
    guards = ['fifteen invalid selections refused without publication or replay', f'fallback {base} () paired']
    return helper_pairs(lines, pairs, guards, retry=None)


def import_bare(lines):
    pairs = ["heads ('--bare',)", "heads ('--mirror',)", "heads ('--bare', '--single-branch', '-b', 'topic')",
             "plain ('--mirror',)", "plain ('--bare',)", "plain ('--bare', '--no-tags')",
             "plain ('--bare', '-b', 'topic')", "fallback ('--bare', '--single-branch')",
             "plain ('--bare', '--single-branch', '-b', 'topic', '--ref-format=reftable')",
             "fallback ('--mirror', '--ref-format=reftable')",
             "plain ('--bare', '--single-branch', '-b', 'base', '--no-tags')",
             "plain ('--mirror', '--single-branch', '-b', 'topic')"]
    guards = []
    for flag in ('--bare', '--mirror'):
        guards.extend([f'{flag} six invalid snapshots refused without publication or replay',
                       f"plain ('{flag}',) paired"])
    for flag, backend in (('--bare', 'files'), ('--mirror', 'reftable')):
        guards.extend([f'{flag} {backend} peer retained without partial publication',
                       f"plain ('{flag}', '--ref-format={backend}') paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_unknown(lines):
    pairs = ['one ()', 'heads ()', 'plain ()', "mixed ('--bare',)", "reverse ('--mirror', '--ref-format=reftable')",
             "fallback ('--no-tags',)", "heads ('--single-branch', '-b', 'topic')",
             "plain ('--single-branch', '-b', 'base', '--no-tags')", "mixed-tag ('--single-branch', '-b', 'base')",
             'direct ()', 'mixed-direct ()', "plain ('--single-branch',)", "reverse ('--single-branch', '-b', 'base')",
             "mixed-tag ('--single-branch',)", "direct-tags ('--single-branch', '-b', 'topic')"]
    guards = ['nine invalid snapshots refused without publication or replay', 'fallback () paired']
    return helper_pairs(lines, pairs, guards, retry=None)


def import_revision(lines):
    pairs = ['plain main ()', 'plain HEAD ()', "reverse heads/main ('--no-checkout',)", 'fallback topic/base ()',
             "plain refs/heads/topic/base ('--bare',)", "plain topic/base ('--ref-format=reftable',)", 'plain base ()',
             "tags-only refs/tags/base ('--no-tags',)", 'fallback tags/release/current ()', 'shadow base ()',
             'shadow heads/base ()', 'no-head refs/heads/base ()']
    guards = ['sixteen revision refusals without publication or replay', "plain base ('--ref-format=reftable',) paired"]
    for backend in ('files', 'reftable'):
        guards.extend([f'{backend} private peer retained before detached checkout',
                       f"plain main ('--ref-format={backend}',) paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_local_revision(lines):
    pairs = ["plain b'main' ()", "plain b'HEAD' ()", "reverse b'heads/main' ('--no-checkout',)", "plain b'also' ()",
             "fallback b'topic/base' ('--no-tags',)", "plain b'refs/heads/topic/base' ('--ref-format=reftable',)",
             "unknown b'topic/base' ()", "unknown b'main' ()", "wide b'also' ()",
             r"opaque b'topic/\xff' ('--ref-format=reftable',)"]
    guards = ['twelve revision refusals without publication or replay', 'single-source object ID fallback retained']
    for backend in ('files', 'reftable'):
        guards.extend([f'{backend} local branch peer retained before checkout',
                       f"plain b'also' ('--ref-format={backend}',) paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def single_branch(name):
    return f"['--single-branch', '-b', b'{name}']"


def import_direct_head(lines):
    main, alias, topic, base = map(single_branch, ('main', 'alias', 'topic', 'base'))
    pairs = [f'plain {main} ()', f"reverse {alias} ('--ref-format=reftable',)", f'plain {topic} ()', f'old {topic} ()',
             f'unlisted {main} ()', f'unknown-branch {main} ()', f'uppercase {main} ()', f'symbolic {alias} ()',
             f"fallback {base} ('--no-tags',)", f'old {base} ()', "plain [b'--revision=refs/tags/base'] ()",
             "plain [b'--revision=refs/heads/main'] ()", f'local {alias} ()', "local [b'--revision=refs/heads/topic'] ()"]
    guards = ['fourteen invalid or implicit selections refused without publication or replay',
              f"plain {main} ('--ref-format=reftable',) paired"]
    return helper_pairs(lines, pairs, guards, retry=None)


def import_unresolved_head(lines):
    main, topic, base = map(single_branch, ('main', 'topic', 'base'))
    selections = [f"plain {main} ('--no-tags',)", f'plain {main} ()', f"reverse {topic} ('--bare',)",
                  f"plain {base} ('--bare', '--no-tags')", f"fallback {topic} ('--mirror', '--ref-format=reftable')",
                  f"reverse {topic} ('--no-tags',)", f"fallback {base} ('--no-tags',)",
                  f"unknown-branch {main} ('--no-tags',)", "plain [b'--revision=base'] ()",
                  "plain [b'--revision=alias'] ('--ref-format=reftable',)", f'local {topic} ()', "local [b'--revision=main'] ()"]
    pairs = [f'{head} {case}' for head in ('unknown', 'dangling') for case in selections]
    pairs.extend([f"shadow plain {base} ('--no-tags',)", "shadow reverse [b'--revision=base'] ()"])
    guards = ['no implicit tag fallback and eight malformed listings refused before import']
    for head in ('unknown', 'dangling'):
        guards.extend([f'{head} fourteen failed snapshots without publication or replay',
                       f"{head} plain [b'--revision=topic'] () paired"])
    for head, backend in (('unknown', 'files'), ('dangling', 'reftable')):
        guards.extend([f'{head} {backend} competing private ref retained before checkout',
                       f"{head} plain [b'--revision=main'] ('--ref-format={backend}',) paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_guess(lines):
    def selection(mode, default, branch, *flags):
        return f"{mode} {default} b'refs/heads/{branch}' {flags}"

    pairs = []
    for flags in ((), ('--single-branch',)):
        pairs.extend([selection('plain', 'main', 'main', *flags), selection('master', 'other', 'master', *flags),
                      selection('master', 'main', 'main', *flags), selection('plain', 'other', 'alias', *flags),
                      selection('reverse', 'other', 'main', *flags), selection('reverse', 'alias', 'alias', *flags, '--no-tags'),
                      selection('old', 'main', 'topic', *flags, '--no-tags'), selection('upper', 'main', 'main', *flags, '--bare'),
                      selection('fallback', 'alias', 'alias', *flags, '--ref-format=reftable')])
    # A full clone can resolve an unknown main from the stream; single-branch must pick before import.
    pairs.extend([selection('mixed', 'main', 'alias', '--single-branch'), selection('plain', 'main', 'main', '--mirror'),
                  selection('plain', 'main', 'main', '-b', 'topic'), selection('mixed', 'main', 'main'),
                  selection('resolve-shift', 'main', 'alias'), selection('resolve-shift-old', 'main', 'main'),
                  selection('resolve-shift-old', 'topic', 'topic'), selection('unknown', 'main', 'main'),
                  selection('resolve-plain', 'main', 'main'), selection('resolve-plain', 'other', 'alias'),
                  selection('resolve-reverse', 'other', 'main'), selection('resolve-reverse', 'alias', 'alias', '--no-tags'),
                  selection('resolve-upper', 'main', 'main', '--bare'), selection('resolve-old', 'main', 'topic', '--ref-format=reftable'),
                  selection('resolve-old', 'main', 'topic', '--no-tags'), selection('resolve-master', 'other', 'master'),
                  selection('resolve-master', 'main', 'main'), selection('resolve-unknown-master', 'other', 'master'),
                  selection('resolve-mixed-known', 'main', 'main'), selection('resolve-other', 'topic', 'alias'),
                  selection('resolve-fallback', 'alias', 'alias', '--mirror'),
                  selection('resolve-fallback', 'main', 'main', '-b', 'topic')])
    guards = ['fourteen failed imports without publication or replay',
              selection('plain', 'main', 'main', '--single-branch') + ' paired',
              'eleven unresolved imports refused without publication or replay',
              selection('resolve-plain', 'main', 'main') + ' paired',
              'four failures before ref preparation and witnessed successful retry']
    for backend in ('files', 'reftable'):
        for mode, label in (('plain', 'private'), ('resolve-plain', 'deferred private')):
            guards.extend([f'{backend} {label} peer retained before checkout',
                           selection(mode, 'main', 'main', '--ref-format=' + backend) + ' paired'])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_exact(lines):
    pairs = [f"head-{mode} ('--revision=HEAD',)" for mode in ('plain', 'only', 'fallback', 'mandatory', 'unknown')]
    pairs.extend(["head-plain ('--revision=HEAD', '--bare')", "head-plain ('--revision=HEAD', '--ref-format=reftable')",
                  "main-symbolic ('--revision=HEAD',)", "base-collision ('--revision=base',)",
                  "topic-plain ('--single-branch', '-b', 'topic')", "main-plain ('--single-branch', '-b', 'main')"])
    for key, namespace in [('main', 'heads'), ('topic', 'heads'), ('base', 'tags')]:
        pairs.extend([f"{key}-plain ('--revision={key}',)", f"{key}-unknown ('--revision=refs/{namespace}/{key}',)",
                      f"{key}-plain ('--single-branch', '-b', '{key}', '--no-tags')",
                      f"{key}-fallback ('--single-branch', '-b', '{key}', '--bare', '--no-tags')"])
    guards = []
    for key, revision in [('head', 'HEAD'), ('main', 'main'), ('base', 'base')]:
        guards.extend([f'{key} eight failed imports without publication or replay',
                       f"{key}-plain ('--revision={revision}',) paired"])
    guards.extend(['eleven ineligible mappings stopped at capabilities', 'eleven unsupported selections refused before import'])
    for backend in ('files', 'reftable'):
        guards.extend([f'{backend} exact private peer retained before checkout',
                       f"head-plain ('--revision=HEAD', '--ref-format={backend}') paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_exact_set(lines):
    main = "b'refs/heads/main'"
    pairs = [f"plain {main} ('--revision=main',)", "two b'HEAD' ('--revision=HEAD',)",
             f"symbolic {main} ('--revision=HEAD',)", "reverse b'HEAD' ('--revision=HEAD', '--bare')",
             "mandatory b'refs/heads/alias' ('--revision=refs/heads/alias',)", "many b'refs/tags/base' ('--revision=base',)",
             f"limit {main} ('--revision=main',)", f"fallback {main} ('--single-branch', '-b', 'main')",
             "plain b'refs/heads/topic' ('--single-branch', '-b', 'topic', '--ref-format=reftable')",
             "reverse b'refs/tags/base' ('--single-branch', '-b', 'base', '--no-tags')",
             "plain b'refs/heads/alias' ('--single-branch', '-b', 'alias', '--bare')"]
    for ref, name in [('HEAD', 'HEAD'), ('refs/heads/main', 'main'), ('refs/heads/topic', 'topic'), ('refs/tags/base', 'base')]:
        pairs.append(f"unknown b'{ref}' ('--revision={name}',)")
    guards = ['twelve invalid mapping sets rejected at capabilities',
              'twelve rejected selections or streams without publication or replay',
              f"reverse {main} ('--revision=main',) paired"]
    for backend in ('files', 'reftable'):
        guards.extend([f'{backend} selected private peer retained before checkout',
                       f"reverse {main} ('--revision=main', '--ref-format={backend}') paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_exact_default(lines):
    pairs = []
    for flags in ((), ('--single-branch',)):
        pairs.extend(f'{mode} {flags}' for mode in ('plain', 'one', 'unknown'))
        pairs.extend([f"reverse {(*flags, '--no-tags')}", f"topic {(*flags, '--ref-format=reftable')}",
                      f"alias {(*flags, '--bare')}", f"fallback {(*flags, '--bare', '--no-tags')}"])
    pairs.extend(["plain ('--mirror',)", "heads ('--no-tags',)", "heads ('--single-branch',)",
                  "unmapped ('--single-branch',)", "unused ('-b', 'topic')", "plain ('--single-branch', '--no-tags')"])
    guards = ['fifteen incomplete or invalid snapshots refused without publication or replay', 'plain () paired']
    for backend in ('files', 'reftable'):
        for flags in ([], ['--single-branch']):
            args = (*flags, '--ref-format=' + backend)
            guards.extend([f'{backend} {flags} private peer retained before checkout', f'plain {args} paired'])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_exact_guess(lines):
    pairs = []
    for mapping in ('exact', 'branches', 'tags'):
        pairs.extend(f"{mapping} {case} {default} b'refs/heads/{branch}' {flags}" for case, default, branch, flags in (
            ('plain', 'main', 'main', ()), ('plain', 'other', 'alias', ('--single-branch',)),
            ('reverse', 'other', 'main', ('--no-tags',)), ('old', 'main', 'topic', ('--single-branch', '--bare')),
            ('mixed', 'main', 'alias', ('--single-branch',)), ('unknown', 'other', 'alias', ('--ref-format=reftable',))))
    pairs.extend(["one plain other b'refs/heads/main' ()", "one plain main b'refs/heads/main' ('--single-branch',)",
                  "exact mixed main b'refs/heads/main' ()", "exact shift main b'refs/heads/alias' ()",
                  "exact unknown main b'refs/heads/main' ('-b', 'topic')", "exact fallback alias b'refs/heads/alias' ('--mirror',)"])
    guards = ['fifteen invalid selections or streams refused without publication or replay']
    for backend in ('files', 'reftable'):
        for case, flags in [('plain', ('--single-branch',)), ('unknown', ())]:
            args = (*flags, '--ref-format=' + backend)
            guards.extend([f'{backend} {case} private peer retained', f"exact {case} main b'refs/heads/main' {args} paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def import_mixed(lines):
    selections = ['plain ()', "reverse ('--mirror',)", "unused ('--bare',)", "unknown ('--ref-format=reftable',)",
                  "required ('--no-tags',)", "fallback ('--single-branch',)",
                  "reverse ('--single-branch', '-b', 'topic')", "plain ('--single-branch', '-b', 'base', '--no-tags')",
                  "reverse ('--single-branch', '-b', 'release/current', '--bare')", "plain ('--revision=topic',)",
                  "unknown ('--revision=base',)", "direct ('--revision=HEAD',)", "symbolic ('--revision=HEAD',)"]
    expected = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            if native:
                expected.append(f'{fmt} twelve overlapping or invalid sets refused before listing')
            for group in ('branches', 'tags'):
                prefix = f'{fmt} {group}'
                expected.extend(f'{prefix} {case} paired' for case in selections)
                if native:
                    expected.append(f'{prefix} nine failures without publication or replay')
                    for backend in ('files', 'reftable'):
                        expected.extend([f'{prefix} {backend} private peer retained',
                                         f"{prefix} plain ('--ref-format={backend}',) paired"])
    helper_schedule(lines, expected)
    return '52 Git and 60 native pairs, two invalid mapping groups, four refusal groups and eight private peers'


def import_private(lines):
    pairs = ['plain ()', 'one ()', 'flat ()', "reverse ('--ref-format=reftable',)", "fallback ('--no-tags',)",
             "plain ('-b', 'topic/base')", "plain ('--single-branch',)",
             "fallback ('--single-branch', '-b', 'topic/base')"]
    return peer_imports(lines, pairs, '21 failed clones and mapped fetch refused without publication or replay',
                        'private peer retained, no tracking publication')


def import_namespaces(lines):
    pairs = ['plain ()', "reverse ('--ref-format=reftable',)", 'heads ()', "fallback ('--no-tags',)",
             "plain ('-b', 'base')", "plain ('--no-tags', '-b', 'topic')", "plain ('--single-branch',)",
             "fallback ('--single-branch', '-b', 'topic')"]
    return peer_imports(lines, pairs, 'seventeen invalid imports refused without publication or replay',
                        'peer tag retained without partial publication')


def peer_imports(lines, pairs, refusals, peer):
    guards = [refusals]
    for backend in ('files', 'reftable'):
        guards.extend([f'{backend} {peer}',
                       f"plain ('--ref-format={backend}',) paired"])
    return helper_pairs(lines, pairs, guards, retry=None)


def ssh_push(lines):
    expected = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            expected.extend([f'{fmt} guard 2 [] paired [0, 0]', f'{fmt} guard 1 [] paired [0, 0]',
                             f"{fmt} guard 0 ['--dry-run'] paired [0, 0]",
                             f'{fmt} late 2 [] paired failures child=17 CLI [1, 1]',
                             f'{fmt} short 2 [] paired [128, 128]', f'{fmt} real 2 [] paired [0, 0]'])
            if native:
                expected.append(f'{fmt} custom echo drained')
            expected.extend([f'{fmt} untraced flush and close paired', f'{fmt} real update paired'])
    helper_schedule(lines, expected)
    return '16 Git and 16 native pairs, two custom echoes'


def receive_close(lines):
    explicit = "('--receive-pack=git-receive-pack',)"
    late = '{} paired failures child=17 CLI [1, 1]'
    expected = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for transport in ('path', 'file'):
                prefix = f'{fmt} {transport} '
                expected.extend(prefix + row for row in (
                    'guard () {} paired', "guard " + explicit + " {'version': '1', 'nested': True} paired",
                    "guard ('--dry-run',) {'version': '0'} paired", "guard () {'configured': True} paired",
                    "guard () {'plumbing': True} paired", late,
                    "{'plumbing': True} paired failures child=17 CLI [17, 17]", 'short () {} paired'))
                if native:
                    for name in ('custom', '../bin/git-receive-pack'):
                        expected.append(f'{prefix}{name} custom echo drained')
            expected.extend(f'{fmt} ssh {row}' for row in (
                f'guard {explicit} {{}} paired', "guard () {'configured': True} paired",
                f"guard {explicit} {{'plumbing': True}} paired", late))
            for transport in ('path', 'file', 'ssh'):
                expected.append(f'{fmt} {transport} real update paired')
                if transport != 'ssh':
                    expected.append(f'{fmt} {transport} paired committed failures child=17 CLI [1, 1] retry clean')
    helper_schedule(lines, expected)
    return '50 Git and 50 native pairs, eight custom echoes, eight committed failures with clean retries'


def push_signing(lines):
    expected = [f'sha1-files {mode} verified both signatures and blocked stale coverage'
                for mode in ('check', 'on-demand')]
    expected.extend(f'sha1-files {mode} verified independent child key, nonce, command and options'
                    for mode in ('on-demand', 'only'))
    expected.append('sha1-files blocked stale coverage after a signed child update')
    expected.extend(f'sha1-files blocked changed child {change}' for change in ('policy', 'provider', 'capability'))
    check(lines == expected, 'missing or unexpected recursive push signing receipts')
    return 'sha1-files parent and child signatures, stale coverage and three child preflight refusals'


def push_atomic(lines):
    expected = [f'{kind} {case} preserved {position} atomic refusal and earlier receipt'
                for kind in ('sha1-files', 'sha256-reftable')
                for position in ('original', 'intermediate')
                for case in ('repair', 'veto', 'delete', 'delivered')]
    check(lines == expected, 'missing or unexpected final or intermediate atomic refusal')
    return '8 final and 8 intermediate atomic refusals with earlier receipts'


def push_exit(lines):
    expected = []
    for kind in ('sha1-files', 'sha256-reftable'):
        expected.extend(f'{kind} {case} verified both receipts and preserved competing tracking edit'
                        for case in ('create', 'advance', 'same', 'delete'))
        expected.extend(f'{kind} {case} kept tracking unchanged after publication'
                        for case in ('single', 'partial', 'batch', 'same', 'push', 'wrong-ref', 'message',
                                     'option', 'control', 'no-name'))
        expected.extend(f'{kind} {case} validated hook configuration before tracking push'
                        for case in ('missing', 'ref', 'unrelated', 'collision', 'reenabled', 'advance', 'delete',
                                     'same', 'lease', 'upstream', 'mapping', 'mixed', 'atomic', 'send', 'send-ref',
                                     'send-delete', 'send-mixed'))
    check(lines == expected, 'missing or unexpected receiver exit, invalid report or tracking hook check')
    return '8 competing tracking edits, 20 invalid reports and 34 tracking hook checks with retries'


def push_dry(lines):
    expected = []
    for kind in ('sha1-files', 'sha256-reftable'):
        expected.extend(f'{kind} {case} verified recursive dry-run feeds without publication'
                        for case in ('normal', 'skip', 'first-veto', 'last-veto', 'child-veto', 'success'))
        expected.extend(f'{kind} {case} kept child and later receivers behind the atomic refusal'
                        for case in ('repair', 'veto', 'skip', 'signed', 'optional', 'reset'))
    check(lines == expected, 'missing or unexpected recursive push preview or atomic boundary')
    return '12 recursive dry runs and 12 live atomic boundaries'


def push_includes(lines):
    revoked = 'drop delete advance expire reset window ancestor config all mixed atomic signer signed-hook no-verify'
    discovery = 'grant delete advance mixed atomic config all no-verify pattern literal group hook urls ancestor'
    expected = []
    for kind in ('sha1-files', 'sha256-reftable'):
        expected.extend(f'{kind} {case} revoked integration evidence prevented publication' for case in revoked.split())
        expected.extend(f'{kind} {case} verified recursive publication boundary'
                        for case in ('parent', 'child', 'dry', 'only'))
        expected.extend(f'{kind} {case} discovery could not grant integration evidence' for case in discovery.split())
    check(lines == expected, 'missing or unexpected force-if-includes receipts')
    return '28 revoked integration checks, 8 recursive publication boundaries and 28 discovery checks'


def push_leases(lines):
    cases = ('grant delete absent create advance source reflog mixed urls atomic custom custom-urls '
             'custom-prune custom-source custom-rename custom-excluded custom-mixed custom-head '
             'custom-revision custom-pattern custom-appear custom-matching custom-current custom-atomic')
    expected = [f'{kind} {case} kept later lease bound to preflight'
                for kind in ('sha1-files', 'sha256-reftable') for case in cases.split()]
    check(lines == expected, 'missing or unexpected later push lease receipts')
    return '24 lease and 24 custom source changes kept later leases bound to preflight'


def push_groups(lines):
    expected = [f'{kind} {policy} blocked conflicting group signing and verified both certificates'
                for kind in ('sha1-files', 'sha256-reftable') for policy in ('true', 'if-asked')]
    check(lines == expected, 'missing or unexpected group signing receipts')
    return 'four signing conflicts blocked before either member, both certificates verified on fresh pushes'


def push_capabilities(lines):
    expected = [f'{kind} {feature} {change} kept failed preview binding'
                for kind in ('sha1-files', 'sha256-reftable')
                for feature in ('signed', 'option')
                for change in ('repair', 'tracking', 'urls', 'parent-urls', 'sibling', 'nested')]
    check(lines == expected, 'missing or unexpected failed push preview receipts')
    return '24 failed previews: signing and options on sha1-files and sha256-reftable'


def helper_archive(lines):
    sessions = 'wire legacy both rpc named file zip tgz tar.gz override virtual fallback v1'.split()
    routes = 'configured no-url explicit reset legacy branch rewrite override'.split()
    rows = iter(lines)
    for client in ('Git', 'native'):
        sizes = {}
        for label in sessions:
            pattern = '0' if label in ('fallback', 'v1') else '[1-9][0-9]{0,18}'
            match = re.fullmatch(re.escape(label) + f' paired ({pattern})', next(rows, ''))
            check(match is not None, f'missing or invalid {client} archive session {label}')
            sizes[label] = match[1]
        check(all(sizes[key] == sizes['wire'] for key in ('rpc', 'named', 'file')),
              f'inconsistent {client} archive sizes')
        for label in routes:
            check(next(rows, '') == f'route-{label} paired', f'missing {client} archive route {label}')
    check(list(rows) == ['unprotected, ungranted, denied and reset archive routes refused before contact',
                         'seven failed sessions, draft edit, competing creation, six preflight refusals and clean retry passed'],
          'missing or unexpected archive publication controls')
    return '21 Git and 21 native pairs, route refusals and output preservation with retry'


def read_log(path, archive, name):
    if archive is None:
        stream = (path / name).open('rb')
    else:
        check(archive.namelist().count(name) == 1, f'expected one {name}')
        stream = archive.open(name)
    with stream:
        data = stream.read(MAX_LOG_BYTES + 1)
        check(len(data) <= MAX_LOG_BYTES, f'oversized overlap log: {name}')
    return data.decode().splitlines()


def audit(path, runner_os='Linux', *, require_folded=False, require_publication=None, require_replacement=False):
    reviews = {'overlap.txt': pairs, 'interrupt.txt': interruptions, 'path-overlap.txt': paths,
               'names-stopped.txt': lambda lines: stopped_branches(lines, require_folded=require_folded,
                                                                require_replacement=require_replacement),
               'names-pairs.txt': reference_pairs,
               'trace-gates.txt': lambda lines: trace_controls(lines, require_publication=require_publication),
               'storage-closes.txt': storage_controls,
               'clone-recursive.txt': recursive_clone, 'helper-archive.txt': helper_archive,
               'switch-stopped.txt': lambda lines: folded(lines, stopped=True, require_folded=require_folded),
               'checkout-publication.txt': lambda lines: folded(lines, stopped=False, require_folded=require_folded)}
    check(runner_os in ('Linux', 'macOS'), 'unknown runner OS')
    if runner_os == 'Linux':
        reviews.update({'ssh-push.txt': ssh_push, 'receive-close.txt': receive_close,
                        'push-signing.txt': push_signing, 'push-capabilities.txt': push_capabilities,
                        'push-groups.txt': push_groups,
                        'push-leases.txt': push_leases, 'push-includes.txt': push_includes,
                        'push-dry.txt': push_dry, 'push-exit.txt': push_exit, 'push-atomic.txt': push_atomic,
                        'import-format.txt': helper_imports, 'helper-export.txt': helper_exports,
                        'helper-options.txt': helper_options, 'helper-ref-bytes.txt': helper_ref_bytes,
                        'export-branches.txt': export_branches, 'import-selected.txt': import_selected,
                        'import-default.txt': import_default, 'import-branches.txt': import_branches,
                        'import-duplex.txt': import_duplex, 'import-tags.txt': import_tags,
                        'import-private.txt': import_private, 'import-namespaces.txt': import_namespaces,
                        'import-tag-checkout.txt': import_tag_checkout, 'import-bare.txt': import_bare,
                        'import-unknown.txt': import_unknown, 'import-revision.txt': import_revision,
                        'import-local-revision.txt': import_local_revision, 'import-direct-head.txt': import_direct_head,
                        'import-unresolved-head.txt': import_unresolved_head, 'import-guess.txt': import_guess,
                        'import-exact.txt': import_exact, 'import-exact-set.txt': import_exact_set,
                        'import-exact-default.txt': import_exact_default, 'import-mixed.txt': import_mixed,
                        'import-exact-guess.txt': import_exact_guess,
                        'export-shared.txt': export_shared, 'helper-push-options.txt': helper_push_options,
                        'export-options.txt': export_options})
    failures = []
    with (nullcontext(None) if isinstance(path, Path) and path.is_dir() else zipfile.ZipFile(path)) as archive:
        for name, review in reviews.items():
            try:
                print(name, review(read_log(path, archive, name)))
            except (OSError, AssertionError, ValueError, RuntimeError, EOFError, zipfile.BadZipFile, zlib.error) as exc:
                failures.append(f'{name}: {exc}')
    check(not failures, '; '.join(failures))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path, help='overlap artifact directory or ZIP')
    parser.add_argument('--runner-os', choices=('Linux', 'macOS'), default='Linux',
                        help='tested runner OS; the helper transfer checks run only on Linux')
    parser.add_argument('--require-folded', action='store_true', help='require folded branch and checkout coverage')
    parser.add_argument('--require-publication-drafts', choices=('recovery', 'locks'),
                        help='require recovery and packed drafts, or those plus direct lock commits')
    parser.add_argument('--require-table-replacement', action='store_true',
                        help='require early replacement refusal and both second-link rollback controls')
    args = parser.parse_args()
    audit(args.path, args.runner_os, require_folded=args.require_folded, require_publication=args.require_publication_drafts,
          require_replacement=args.require_table_replacement)
