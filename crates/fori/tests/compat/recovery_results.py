"""Review saved upkeep recovery evidence, not the outcome of the whole workflow."""
import argparse
from collections import Counter
import hashlib
from io import BytesIO
import json
from pathlib import Path
import re
from zipfile import BadZipFile, ZipFile


COMMANDS = {
    'gc': 'gc --no-detach',
    'repack': 'repack -ad',
    'prune': 'prune --expire=2.weeks.ago',
    'maintenance': 'maintenance run --task=loose-objects --task=incremental-repack --no-detach',
    'pack-refs': 'pack-refs --all',
}
KINDS = ('sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable')
ERRORS = ('ENOSPC', 'EIO', 'EACCES', 'SIGKILL')
READ = 'both clients read every receipt before and after retry '
ROLLBACK = 'PASS table rollback before retry'
PIN = 'PASS retained pin diagnostics and GC receipts'
LATE_GC = 'Check interrupted reflog edits and private GC pin writes'
BLOCKER = 'MATCHED BLOCKER'
FAILURES = ('FAILED CONTROL', 'FAILED TABLE ROLLBACK', 'UNPAIRED', 'WORSE', 'BOTH INCOMPLETE')
START = re.compile(r'''##\[group\]Run .*upkeep_faults\.py["']? --kind ['"]?([\w-]+)['"]? --command ['"]?([\w-]+)\b''')
STAMP = re.compile(r'^\d{4}-\d\d-\d\dT[\d:.]+Z ')


def require(ok, detail):
    if not ok:
        raise ValueError(detail)


def job_sections(lines, kind):
    sections = {}
    current = None
    for line in lines:
        line = STAMP.sub('', line.rstrip('\r\n'))
        if line.startswith('##[group]Run '):
            current = None
            match = START.match(line)
            if match:
                name = match[2]
                require(match[1] == kind and name in COMMANDS and name not in sections, 'wrong or repeated job step')
                require(not re.search(r' --(?:git-site|site|error|list)\b', line), 'partial recovery invocation')
                current = sections[name] = []
        elif current is not None:
            current.append(line)
    return sections


def evidence(directory, kind, job, single):
    archive = directory / f'recovery-{kind}.zip'
    manifest = directory / 'artifacts.json'
    listed = []
    if manifest.exists():
        snapshot = json.loads(manifest.read_text())
        require(len(snapshot['artifacts']) == snapshot['total_count'], 'incomplete artifact snapshot')
        listed = [a for a in snapshot['artifacts'] if a['name'] == archive.stem]
    if not listed and not archive.exists():
        with (directory / f"{int(job['id'])}.log").open(encoding='utf-8-sig') as stream:
            return job_sections(stream, kind)
    require(not single and len(listed) == 1, 'unmatched recovery archive')
    item, = listed
    run = item['workflow_run']
    require(run['id'] == job['run_id'] and run['head_sha'] == job['head_sha'], 'wrong archive revision or run')
    data = archive.read_bytes()
    require(item['digest'] == 'sha256:' + hashlib.sha256(data).hexdigest(), 'archive digest mismatch')
    with ZipFile(BytesIO(data)) as z:
        names = z.namelist()
        require(len(names) == len(set(names)) and set(names) <= {c + '.log' for c in COMMANDS},
                'duplicate or unexpected command log')
        return {name[:-4]: z.read(name).decode().splitlines() for name in names}


def review(lines, kind, command, conclusion):
    """Return site and finding counts even for a completed, failing comparison."""
    clients = ['git', 'linked-fori']
    sites = Counter()
    findings = Counter()
    seen = set()
    required = set()
    pins = set()
    tool = previous = None
    invocation = COMMANDS[command]
    paired = error = False
    for line in lines:
        if line.startswith('baseline '):
            require(tool is None and clients, 'unexpected baseline')
            tool = clients.pop(0)
            prefix = f'baseline {tool} {kind} {invocation} '
            require(line.startswith(prefix), line)
            expected_ops = line[len(prefix):]
            ops = set()
            previous = None
        elif line.startswith('site '):
            _, client, number, op, ordinal, path = line.split(maxsplit=5)
            require(tool == client and int(number) == sites[tool] + 1 and int(ordinal) > 0, line)
            sites[tool] += 1
            ops.add(op)
            target = op, int(ordinal), path
            # Only the unlink immediately following installation of a new table is a draft gate.
            if (tool != 'git' and previous and previous[0] == 'link'
                    and previous[1].startswith('.git/reftable/') and previous[1].endswith('.ref')
                    and (op, path) == ('unlink', '.git/reftable/tmp')):
                required.update((number, fault) for fault in ERRORS if fault != 'SIGKILL')
            previous = op, path
        elif line.startswith('effects '):
            _, client, number, fault, effects = line.split(maxsplit=4)
            require(tool == client and number == str(sites[tool]) and fault in ERRORS, 'misplaced effects')
            if tool != 'git' and fault == 'SIGKILL' and "('pin', '.keep')" in effects:
                pins.add(number)
        elif line.startswith(PIN + ' '):
            number = line.removeprefix(PIN + ' ')
            require(tool == 'linked-fori' and number == str(sites[tool]) and number in pins, 'unexpected pin receipt')
            pins.remove(number)
            findings[PIN] += 1
        elif line.startswith(READ):
            require(tool and sites[tool] and line == f'{READ}{tool} {ERRORS}', line)
            require(str(sorted(ops)) == expected_ops, 'baseline operation missing or changed')
            tool = None
        elif line.startswith('PASS ') and line.endswith(' paired recovery'):
            require(not paired and not clients and tool is None
                    and line == f'PASS {kind} {invocation} paired recovery', line)
            paired = True
        elif line.startswith(('##[error]', 'Traceback ', 'AssertionError:')):
            error = True
        else:
            label = next((s for s in (*FAILURES, ROLLBACK, BLOCKER) if line.startswith(s + ' ')), None)
            if not label:
                continue
            data = line[len(label)+1:]
            if label in ('WORSE', 'BOTH INCOMPLETE'):
                prefix = f'{kind} {command} '
                require(data.startswith(prefix), 'wrong recovery comparison')
                data = data[len(prefix):]
            number, fault, *detail = data.split(maxsplit=2)
            require(tool and sites[tool] and number == str(sites[tool]) and fault in ERRORS, 'misplaced finding')
            require((tool == 'git') == (label == 'FAILED CONTROL'), 'wrong client for finding')
            if label == 'FAILED CONTROL':
                # Do not interpret or print diagnostic bytes following the exit status.
                prefix = repr(target) + ' '
                require(detail and detail[0].startswith(prefix), 'failed control target changed')
                status, _, diagnostic = detail[0][len(prefix):].partition(' ')
                require(re.fullmatch(r'-?\d+', status) and int(status) not in (0, 1, 125, 128, 255)
                        and fault != 'SIGKILL', 'invalid control status')
                require(diagnostic.startswith(("b'", 'b"')) or re.fullmatch(r'stderr-sha256 [0-9a-f]{64}', diagnostic),
                        'missing control diagnostic or digest')
                findings[f'control exit {status}'] += 1
            result = 'comparison' if label in ('WORSE', 'BOTH INCOMPLETE', 'UNPAIRED') else label
            require((tool, result, number, fault) not in seen, 'duplicate or conflicting finding')
            seen.add((tool, result, number, fault))
            if label in (ROLLBACK, 'FAILED TABLE ROLLBACK'):
                require(tool != 'git' and (number, fault) in required, line)
                required.remove((number, fault))
            if label == ROLLBACK:
                require(not detail, line)
            else:
                require(detail, line)
            findings[label] += 1
    require(not clients and tool is None, 'missing baseline or two-reader completion')
    require(not pins, 'missing retained pin diagnostics')
    failed = any(findings[s] for s in FAILURES)
    require(conclusion in ('success', 'failure') and paired == (conclusion == 'success'),
            'paired verdict and step outcome disagree')
    require((failed and not paired) or (paired and not error and not failed), 'missing or conflicting verdict')
    if kind.endswith('reftable') and command in ('gc', 'pack-refs'):
        require(required or findings[ROLLBACK] or findings['FAILED TABLE ROLLBACK'], 'missing table draft gate')
    if required:
        findings['missing rollback evidence'] = len(required)
    return sites, findings


def late_gc(lines, kind):
    """These native controls follow the recovery ZIP upload, not a Git retry."""
    algo, backend = kind.split('-')
    require(backend == 'reftable', 'expected reftable recovery')
    expected = [f"PASS private pin {algo} ('write', {n}, '.git/objects/pack/tmp', {error}) {mode}"
                for n in (27, 28) for error, mode in ((5, 'once'), (28, 'once'), (28, 'persistent'))]
    expected += [f'PASS late expiry maintenance {algo} 32', f'PASS repeated ordinal stopped after one edit {algo}']
    header = f"##[group]Run python3 \"$SUITE/upkeep_late_gc.py\" --kind '{kind}'"
    seen = []
    started = active = False
    for line in lines:
        line = STAMP.sub('', line.rstrip('\r\n'))
        if line.startswith('##[group]Run '):
            active = 'upkeep_late_gc.py' in line
            if active:
                require(not started and line == header, 'unexpected or repeated late GC invocation')
                started = True
        elif active:
            require(not line.startswith('##[error]'), 'late GC step error')
            if line.startswith('PASS '):
                seen.append(line)
    require(seen == expected, 'missing or unexpected native GC receipts')


def audit(directory, sha, *, require_late_gc=False):
    snapshot = json.loads((directory / 'jobs.json').read_text())
    jobs = snapshot['jobs']
    require(len(jobs) == snapshot['total_count'] == len({j['id'] for j in jobs}), 'incomplete or duplicate jobs')
    require(re.fullmatch('[0-9a-f]{40}', sha), 'expected full commit ID')
    selected = set()
    native = set()
    passed = 0
    for job in jobs:
        if not job['name'].startswith('recovery ('):
            continue
        # Earlier runs scheduled one job per command rather than five independent steps.
        match = re.fullmatch(r'recovery \(([\w-]+)(?:, ([\w-]+))?\)', job['name'])
        require(match and match[1] in KINDS and (not match[2] or match[2] in COMMANDS), job['name'])
        kind, single = match.groups()
        commands = [single] if single else COMMANDS
        for command in commands:
            require((kind, command) not in selected, 'duplicate recovery selection')
            selected.add((kind, command))
        require(job['head_sha'] == sha and str(job['run_id']) == directory.name, 'wrong revision or run')
        # The artifact manifest identifies the run, not the attempt which produced the ZIP.
        require(job['run_attempt'] == 1, 'ambiguous recovery attempt')
        if require_late_gc and kind.endswith('-reftable') and not single:
            try:
                steps = [s for s in job['steps'] if s['name'] == LATE_GC]
                require(len(steps) == 1, 'missing or duplicate native GC step')
                require(steps[0]['conclusion'] == 'success', 'late GC step did not pass')
                with (directory / f"{int(job['id'])}.log").open(encoding='utf-8-sig') as stream:
                    late_gc(stream, kind)
            except (OSError, ValueError) as exc:
                print(kind, job['id'], 'native GC incomplete:', exc)
            else:
                native.add(kind)
                print(kind, job['id'], 'native only: 6 private pin faults, 32 maintenance checks, repeated edit stopped')
        try:
            logs = evidence(directory, kind, job, single)
        except (OSError, ValueError, BadZipFile) as exc:
            print(kind, job['id'], 'unavailable:', exc)
            continue
        for command in commands:
            prefix = kind, job['id'], command
            try:
                if single:
                    step, = [s for s in job['steps'] if 'upkeep_faults.py' in s['name']]
                    header = START.match('##[group]' + step['name'])
                    require(header and header.groups() == (kind, command), 'wrong recovery step')
                else:
                    step, = [s for s in job['steps'] if s['name'] == command]
                sites, counts = review(logs.get(command, ()), kind, command, step['conclusion'])
            except ValueError as exc:
                print(*prefix, 'incomplete:', exc)
                continue
            print(*prefix, step['conclusion'], 'sites', dict(sites), 'observations', dict(counts))
            if step['conclusion'] == 'success' and not counts['missing rollback evidence']:
                passed += 1
    for kind in KINDS:
        for command in COMMANDS:
            if (kind, command) not in selected:
                print(kind, command, 'missing job')
    total = len(KINDS) * len(COMMANDS)
    print(f'{passed}/{total} paired recovery steps verified; check other steps separately')
    if require_late_gc:
        print(f'{len(native)}/2 native late GC steps verified separately; not paired Git retries')
    return passed == total and (not require_late_gc or len(native) == 2)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('sha', help='full tested commit ID')
    parser.add_argument('--require-late-gc', action='store_true', help='check both native reftable job logs separately')
    args = parser.parse_args()
    try:
        raise SystemExit(not audit(args.directory, args.sha, require_late_gc=args.require_late_gc))
    except (OSError, ValueError, KeyError) as exc:
        parser.error(str(exc))
