#!/usr/bin/env python3
"""Run each selected Git script against the reference, then against the test shim."""
import argparse
import collections
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

import plan

HERE = Path(__file__).resolve().parent
TAP = re.compile(r'^(not ok|ok) (\d+)(?: - (.*?))?(?: # (SKIP|skip|TODO)\b.*)?$')


def prepare(root, build, binary, wrapper):
    tests = root / 't'
    shutil.copytree(build / 't', tests, symlinks=True,
                    ignore=shutil.ignore_patterns('trash directory.*', 'test-results'))
    (root / 'GIT-BUILD-DIR').write_text(str(build) + '\n')
    lib = tests / 'test-lib.sh'
    marker = 'test_count=$(($test_count+1))'
    text = lib.read_text()
    if text.count(marker) != 1:
        raise ValueError('unexpected test-lib case counter')
    lib.write_text(text.replace(marker, marker + '\n\texport FORI_CASE=$test_count'))
    (root / 'upstream').symlink_to(build)
    (root / 'fori').symlink_to(binary)
    for name in ('baseline', 'candidate'):
        dest = root / name
        dest.mkdir()
        for p in build.iterdir():
            if p.name in ('git', 'scalar', 'mergetools') or p.name.startswith('git-'):
                if (name == 'candidate' and p.name.startswith('git') and p.is_file()
                        and os.access(p, os.X_OK) and '.' not in p.name):
                    if p.name == 'git':
                        shutil.copy2(wrapper, dest / p.name)
                    else:
                        (dest / p.name).symlink_to('git')
                else:
                    (dest / p.name).symlink_to(p)


def parse(text):
    cases = {}
    for line in text.splitlines():
        m = TAP.match(line)
        if m:
            ok, n, title, directive = m.groups()
            cases[n] = dict(title=title, status=directive or ('pass' if ok == 'ok' else 'fail'))
    return cases


def run(root, script, side, out, kind, timeout):
    fixture = root / 'fixture'
    fixture.mkdir()
    env = {k: os.environ[k] for k in ('PATH', 'USER', 'LOGNAME', 'SHELL') if k in os.environ}
    h, refs = kind.split('-')
    env.update(HOME=str(fixture), GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null',
               TEST_OUTPUT_DIRECTORY=str(root), LC_ALL='C', TEST_NO_MALLOC_CHECK='1',
               GIT_TEST_CHAIN_LINT='0', GIT_TEST_EXT_CHAIN_LINT='0',
               GIT_TEST_INSTALLED=str(root / side), GIT_TEST_EXEC_PATH=str(root / side),
               GIT_TEST_DEFAULT_HASH=h, GIT_TEST_DEFAULT_REF_FORMAT=refs,
               # Git 2.98's test-lib consumes the longer spelling.
               GIT_TEST_DEFAULT_REF_STORAGE_FORMAT=refs)
    tap = out / f'{script}.{side}.tap'
    start = time.monotonic()
    expired = False
    with tap.open('wb') as log:
        p = subprocess.Popen(['/bin/sh', script, '--root=' + str(fixture), '--verbose-log'],
                             cwd=root / 't', env=env, stdin=subprocess.DEVNULL,
                             stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            p.wait(timeout)
        except subprocess.TimeoutExpired:
            expired = True
        finally:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            p.wait()
    elapsed = round(time.monotonic() - start, 2)
    logs = root / 'test-results'
    for path in logs.glob('*.out'):
        shutil.copyfile(path, out / f'{script}.{side}.log')
    shutil.rmtree(logs, ignore_errors=True)
    subprocess.run(['chmod', '-R', 'u+rwx', fixture], check=False, stderr=subprocess.DEVNULL)
    shutil.rmtree(fixture)
    text = tap.read_text(errors='replace')
    plan = re.search(r'^1\.\.(\d+)', text, re.M)
    return dict(exit=p.returncode, seconds=elapsed, timeout=expired, cases=parse(text),
                plan=int(plan[1]) if plan else None)


def collect_trace(root, trace):
    # Start a fresh trace even if a script skipped before its first Git call.
    with trace.open('wb') as log:
        for path in [root / 'calls', *root.glob('pending-*')]:
            if path.exists():
                with path.open('rb') as source:
                    shutil.copyfileobj(source, log)
                path.unlink()


def calls(path):
    if path.exists():
        with path.open(errors='replace') as stream:
            for line in stream:
                fields = line.rstrip('\n').split('\t', 3)
                if len(fields) != 4:
                    yield '', '(incomplete)', 'interrupted', line
                    continue
                case, reason, cmd, rest = fields
                yield case, cmd.strip('"'), reason, rest


# These installed Git helpers can dispatch back to the shim recursively. Keep
# their raw records and alerts, but never credit them as command coverage.
HELPERS = frozenset(('difftool--helper', 'web--browse', 'sh-i18n--envsubst'))


def compare(script, baseline, candidate, trace, expected):
    counts = collections.defaultdict(collections.Counter)
    used = collections.defaultdict(set)
    alerts = collections.defaultdict(list)
    native = set()
    assisted = set()
    fallback = set()
    reasons = collections.Counter()
    for case, cmd, reason, detail in calls(trace):
        counts[cmd][reason] += 1
        if reason == 'fori':
            native.add(case)
        elif reason != 'server':
            assisted.add(case)
        if reason == 'unsupported':
            fallback.add(case)
        if reason == 'unsupported' and cmd not in HELPERS:
            # Parse only the final Rust-debug field, never a matching argument.
            message = detail.rsplit('\t', 1)[-1].strip('"').split(r'\n', 1)[0]
            reasons[message.partition('not supported by fori yet')[2].lstrip(': ') or 'unspecified'] += 1
        elif reason == 'server':
            reasons['direct server'] += 1
        used[case].add(cmd)
        if reason in ('panic', 'signal', 'changed', 'unverified', 'interrupted'):
            alerts[case].append([cmd, reason, detail])
    differences = []
    passed = alone = passed_with_fallback = 0
    for n, ref in baseline['cases'].items():
        if ref['status'] != 'pass':
            continue
        got = candidate['cases'].get(n, {}).get('status', 'missing')
        ok = got == 'pass'
        passed += ok
        alone += ok and n in native and n not in assisted
        passed_with_fallback += ok and n in fallback
        for cmd in used[n]:
            counts[cmd]['passed' if ok else 'failed'] += 1
        if not ok:
            why = expected.get((script, n, ref['title']))
            flags = {row[1] for row in alerts[n]}
            category = ('wrong state' if 'changed' in flags else
                        'crash' if flags & {'panic', 'signal'} else
                        'time limit' if got == 'missing' and candidate['timeout'] else
                        'wording' if why and got == 'fail' and not flags else 'review')
            differences.append(dict(case=n, title=ref['title'], status=got, category=category,
                                    reason=why if category == 'wording' else None))
    return dict(script=script, baseline=baseline, candidate=candidate, commands=counts,
                passed=passed, passed_by_fori_alone=alone, passed_with_fallback=passed_with_fallback, reasons=reasons,
                failed=len(differences), findings=differences,
                alerts={n: rows for n, rows in alerts.items() if rows})


DISPOSITIONS = 'fori unsupported server changed unverified interrupted panic signal'.split()


def call_count(values):
    return sum(values[k] for k in DISPOSITIONS)


def coverage(totals):
    inventory = (HERE.parents[1] / 'COMMANDS.md').read_text()
    rows = dict(re.findall(r'^\|\s*`([^`]+)`\s*\|\s*(done|partly)\s*\|', inventory, re.M))
    if not rows:
        raise ValueError('no registered commands found in COMMANDS.md')
    # Some shares (currently the whole inventory) have no done commands.
    # Do not let a blanket refusal silently pass in that case.
    for status in ('done', 'partly'):
        values = collections.Counter()
        for cmd, counts in totals.items():
            if cmd not in HELPERS and rows.get(cmd) == status:
                values.update(counts)
        clients = call_count(values) - values['server']
        if clients:
            return status, values['fori'], clients
    return 'done', 0, 0


def recount(row, trace):
    """Verify a stored comparison without depending on today's wording exceptions."""
    stats = compare(row['script'], row['baseline'], row['candidate'], trace, {})
    fields = ['passed', 'failed', 'commands']
    fields.extend(k for k in ('passed_by_fori_alone', 'passed_with_fallback') if k in row)
    if any(stats[k] != row[k] for k in fields):
        raise ValueError(f'count mismatch: {trace}')
    # The same totals can conceal a guard violation attributed to another case.
    if row['alerts'] != stats['alerts']:
        raise ValueError(f'alert mismatch: {trace}')
    if sorted(f['case'] for f in row['findings']) != sorted(f['case'] for f in stats['findings']):
        raise ValueError(f'failed case mismatch: {trace}')
    return stats


def table(results):
    totals = collections.defaultdict(collections.Counter)
    reasons = collections.Counter()
    all_calls = collections.Counter()
    excluded = collections.Counter()
    for row in results:
        reasons.update(row['reasons'])
        for cmd, values in row['commands'].items():
            totals[cmd].update(values)
            if cmd in HELPERS:
                excluded.update(values)
            else:
                all_calls.update(values)
    columns = DISPOSITIONS + ['passed', 'failed']
    print(f'{"command":24} {"fori %":>8}', *(f'{k:>11}' for k in columns))
    for cmd, values in sorted(totals.items()):
        share = 'excluded' if cmd in HELPERS else f"{values['fori'] / call_count(values):.1%}"
        print(f'{cmd:24} {share:>8}', *(f'{values[k]:11}' for k in columns))
    counted = call_count(all_calls)
    percent = f"{all_calls['fori'] / counted:.2%}" if counted else 'n/a'
    summary = dict(by_fori=all_calls['fori'], passed_on=all_calls['unsupported'] + all_calls['server'],
                   counted_calls=counted, excluded_helpers=call_count(excluded),
                   passed=sum(r['passed'] for r in results), failed=sum(r['failed'] for r in results),
                   passed_by_fori_alone=sum(r['passed_by_fori_alone'] for r in results),
                   passed_with_fallback=sum(r['passed_with_fallback'] for r in results), reasons=reasons)
    print('Calls: {by_fori} by fori, {passed_on} passed on'.format(**summary),
          f"({percent} by fori of {counted} counted; {summary['excluded_helpers']} helper calls excluded)")
    print('Cases: {passed} passed, {failed} failed, {passed_by_fori_alone} passed by fori alone'.format(**summary))
    print('Cases passed with explicit unsupported fallback:', summary['passed_with_fallback'])
    print('Top reasons for passing on:')
    for reason, count in reasons.most_common(10):
        print(f'{count:9}  {reason}')
    return summary, totals


def tap_issues(row):
    for side, other in (('candidate', 'baseline'), ('baseline', 'candidate')):
        result = row[side]
        cases = result['cases'].keys()
        if result['timeout']:
            yield side, 'timeout'
        elif result['plan'] != len(cases) or any(str(n) not in cases for n in range(1, len(cases) + 1)):
            yield side, 'incomplete TAP'
        # Even a complete zero plan can silently omit the other side's skipped cases.
        absent = row[other]['cases'].keys() - cases
        if absent:
            yield side, 'missing cases ' + ','.join(sorted(absent, key=int))


def exit_status(results):
    _, totals = table(results)
    status, native, clients = coverage(totals)
    print(f'Coverage ({status}): {native}/{clients} by fori', flush=True)
    if native * 4 < clients:
        print(f'ERROR: fori handled less than 25% of {status} client calls ({native}/{clients})', file=sys.stderr)
        return 2
    return int(any(r['alerts'] or any(f['category'] != 'wording' for f in r['findings']) or
                   any(tap_issues(r))
                   for r in results))


def share(scripts, spec, *, balanced=False):
    if not re.fullmatch(r'[1-9][0-9]*/[1-9][0-9]*', spec):
        raise ValueError('expected --share K/N, both positive')
    k, total = map(int, spec.split('/'))
    if k > total:
        raise ValueError('need 1 <= K <= N')
    if balanced:
        if total > len(scripts):
            raise ValueError('more balanced shares than scripts')
        return plan.balanced(scripts, total)[k-1]
    return scripts[k-1::total]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('scripts', nargs='*')
    ap.add_argument('--upstream', type=Path, default=Path('.work/upstream'))
    ap.add_argument('--fori', type=Path, required=True)
    ap.add_argument('--wrapper', type=Path, required=True)
    ap.add_argument('--out', type=Path, required=True)
    ap.add_argument('--timeout', type=int, default=180)
    shares = ap.add_mutually_exclusive_group()
    shares.add_argument('--share', default='1/1')
    shares.add_argument('--balanced-share', metavar='K/N')
    ap.add_argument('--scope', choices=plan.SCOPES, default='full')
    ap.add_argument('--kind', choices=plan.KINDS,
                    default=os.getenv('GIT_TEST_DEFAULT_HASH', 'sha1')+'-'+os.getenv('GIT_TEST_DEFAULT_REF_FORMAT', 'files'))
    a = ap.parse_args()
    if a.timeout < 1:
        ap.error('need a positive timeout')
    build = a.upstream.resolve(strict=True)
    scripts = plan.scripts(build, a.kind, a.scope)
    for prefix in a.scripts:
        if not any(s.startswith(prefix) for s in scripts):
            ap.error('unknown script: ' + prefix)
    try:
        selected = [s for s in scripts if not a.scripts or s.startswith(tuple(a.scripts))]
        scripts = share(selected, a.balanced_share if a.balanced_share is not None else a.share,
                        balanced=a.balanced_share is not None)
    except ValueError as error:
        ap.error(str(error))
    if not scripts:
        ap.error('empty share: check --upstream and --share')
    if sys.platform == 'darwin' and len(scripts) != 1:
        ap.error('select one script on macOS')
    expected = {}
    for line in (HERE / 'expected.tsv').read_text().splitlines():
        if line and not line.startswith('#'):
            kind, script, n, title, why = line.split('\t')
            if kind in ('*', a.kind) and why.strip():
                expected[script, n, title] = why
    a.out.mkdir(parents=True, exist_ok=True)
    results = []
    with tempfile.TemporaryDirectory(prefix='fo-', dir='/tmp') as tmp:
        root = Path(tmp).resolve()
        prepare(root, build, a.fori.resolve(strict=True), a.wrapper.resolve(strict=True))
        for script in scripts:
            print(a.kind, script, flush=True)
            ref = run(root, script, 'baseline', a.out, a.kind, a.timeout)
            got = run(root, script, 'candidate', a.out, a.kind, a.timeout)
            trace = a.out / (script + '.calls')
            collect_trace(root, trace)
            row = compare(script, ref, got, trace, expected)
            results.append(row)
            (a.out / (script + '.json')).write_text(json.dumps(dict(kind=a.kind, scope=a.scope, **row))+'\n')
            print(row['passed'], 'passed', row['failed'], 'failed', ref['seconds'], got['seconds'], flush=True)
    return exit_status(results)


if __name__ == '__main__':
    sys.exit(main())
