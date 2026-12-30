"""Check overlap evidence against the tested checkout, not just the pair total."""
import argparse
from contextlib import nullcontext
from pathlib import Path
import re
import zipfile
import zlib

from overlap import CASES, check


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
        passed(f'worktree retirement preserved private refs and logs {backend}')
        peers = ['stage', 'pinned', 'config', 'parent', 'directory', 'unchanged']
        if backend == 'files':
            peers.extend(('commit', 'attach', 'current'))
        for peer in peers:
            passed(f'fetched checkout peer {backend} {peer}')
        passed(f'fetched submodule preserved peer checkout {backend} {len(peers)}')
        for peer in ('stage', 'attach', 'config', 'index', 'manifest', 'policy', 'unchanged'):
            passed(f'local sibling peer {backend} {peer}')
        passed(f'local submodule siblings preserved peer and parent changes {backend} 7')


def paths(lines):
    # Diagnostic lines from the removal baseline are not checkpoint receipts.
    events = iter(line for line in lines if line.startswith(("('", 'PASS ', 'Planned stops ', 'FAIL ', 'Traceback ')))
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


def audit(path):
    reviews = {'overlap.txt': pairs, 'interrupt.txt': interruptions, 'path-overlap.txt': paths}
    failures = []
    with (nullcontext(None) if path.is_dir() else zipfile.ZipFile(path)) as archive:
        for name, review in reviews.items():
            try:
                if archive is None:
                    data = (path / name).read_bytes()
                else:
                    check(archive.namelist().count(name) == 1, f'expected one {name}')
                    data = archive.read(name)
                print(name, review(data.decode().splitlines()))
            except (OSError, AssertionError, ValueError, zipfile.BadZipFile, zlib.error) as exc:
                failures.append(f'{name}: {exc}')
    check(not failures, '; '.join(failures))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path, help='overlap artifact directory or ZIP')
    audit(parser.parse_args().path)
