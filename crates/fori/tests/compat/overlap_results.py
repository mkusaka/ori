"""Check overlap evidence against the tested checkout, not just the pair total."""
import argparse
from contextlib import nullcontext
from pathlib import Path
import re
import zipfile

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


def paths(lines):
    # The number of gates is discovered by the live baseline, not fixed across systems.
    events = iter(line for line in lines if line.startswith(("('", "PASS ('")))
    trials = stops = 0
    for client in ('fori', 'git'):
        for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
            orders = ['path first', 'peer first']
            if writer != 'mv-batch':
                moved = client == 'fori' and writer == 'module-rm-embedded'
                orders.append('external admin move' if moved else 'dirty commit first')
            for order in orders:
                label = repr((client, writer, order))
                n = 0
                for line in events:
                    if line == 'PASS ' + label:
                        break
                    n += 1
                    prefix = f'{label} {n} '
                    point = line.removeprefix(prefix)
                    check(point != line and re.fullmatch(r"\('[a-z-]+', '.+'\)", point),
                          f'expected {label} checkpoint {n}')
                else:
                    raise AssertionError(f'missing path verdict for {label}')
                check(n, f'no checkpoints for {label}')
                trials += 1
                stops += n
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
    reviews = {'overlap.txt': pairs, 'interrupt.txt': interruptions}
    if Path(__file__).with_name('path_overlap.py').is_file():
        reviews['path-overlap.txt'] = paths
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
            except (OSError, AssertionError, UnicodeError, zipfile.BadZipFile) as exc:
                failures.append(f'{name}: {exc}')
    check(not failures, '; '.join(failures))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path, help='overlap artifact directory or ZIP')
    audit(parser.parse_args().path)
