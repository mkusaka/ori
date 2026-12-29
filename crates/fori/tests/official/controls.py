#!/usr/bin/env python3
"""Exercise the real shim with a client which deliberately breaks refusal rules."""
from contextlib import redirect_stderr, redirect_stdout
from io import BytesIO, StringIO
import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import zipfile

import plan
import run_table
from run import calls, collect_trace, compare, exit_status, parse, prepare, run, share, table


def main(wrapper, build):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        fixture = root / 'fixture'
        fixture.mkdir()
        dest = root / 'candidate'
        dest.mkdir()
        git = dest / 'git'
        shutil.copy2(wrapper, git)
        (dest / 'git-version').symlink_to('git')
        (dest / 'git-upload-pack').symlink_to('git')
        (root / 'upstream').symlink_to(Path(build).resolve())
        mock = root / 'fori'
        mock.write_text('''#!/bin/sh
case "$MODE" in
    change) echo new >.hidden ;;
    replace) cp .hidden other && mv other .hidden ;;
    output) echo visible ;;
    ordered) echo before >&2; echo middle; echo after >&2; exit 1 ;;
    reply) echo small; exit 0 ;;
    term)
        trap 'echo received >.received; trap - TERM; kill -TERM $$' TERM
        echo held >index.lock
        kill -TERM "$PPID"
        while :; do read line || exit 42; done ;;
    late) echo 'fatal: not supported by fori yet: control' >&2; echo visible; exit 128 ;;
    fail) exit 1 ;;
    error) echo 'error: not supported by fori yet: control' >&2; exit 1 ;;
    server) exit 42 ;;
    wait) printf ready; read line; exit 0 ;;
    writer) printf ready; read line; echo done >.peer; exit 0 ;;
    peer) test -f .peer || exit 42; exit 0 ;;
esac
echo 'fatal: not supported by fori yet: control' >&2
exit 128
''')
        mock.chmod(0o755)
        env = dict(PATH=str(dest)+':'+os.environ['PATH'], HOME=str(fixture),
                   GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null', GIT_EXEC_PATH=str(dest))
        for args in [['commit', '-a'], ['fast-import'], ['merge', '--no-ff', '--edit', 'topic']]:
            with subprocess.Popen(['git', *args], env=dict(env, MODE='term'), cwd=fixture,
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
                try:
                    assert p.wait(timeout=5) == -signal.SIGTERM
                    assert (fixture/'.received').read_text() == 'received\n'
                finally:
                    if p.poll() is None:
                        p.kill()
            (fixture/'.received').unlink()
            assert (fixture/'index.lock').read_text() == 'held\n', 'wrapper hid a leaked lock'
            assert list(calls(root/'calls'))[-1][2] == 'signal'
            print(args[0], 'forwarded TERM, waited for client and preserved leaked lock')
        for mode, argv, reason, code in [
                ('clean', ['git', 'version'], 'unsupported', 0),
                ('error', ['git', 'version'], 'unsupported', 0),
                ('change', ['git', 'version'], 'changed', 128),
                ('replace', ['git', 'version'], 'changed', 128),
                ('output', ['git', 'version'], 'changed', 128),
                ('fail', ['git', 'version'], 'fori', 1),
                ('server', ['git-upload-pack', '-h'], 'server', 0),
                ('dashed', ['git-version'], 'unsupported', 0),
                ('alias', ['git', '-c', 'alias.v=version', 'v'], 'unsupported', 0)]:
            p = subprocess.run(argv, cwd=fixture, capture_output=True, env=dict(env, MODE=mode))
            last = list(calls(root / 'calls'))[-1]
            assert last[2] == reason and p.returncode == code, (mode, p, last)
            if code == 0 and mode != 'server':
                assert p.stdout.startswith(b'git version 2.98.0'), p
            print(mode, last[1], reason, p.returncode)

        for mode, reason, code, expected in [
                ('ordered', 'fori', 1, b'before\nmiddle\nafter\n'),
                ('clean', 'unsupported', 0, b'git version 2.98.0\n'),
                ('late', 'changed', 128, b'fatal: not supported by fori yet: control\nvisible\n'),
                ('output', 'changed', 128, b'visible\nfatal: not supported by fori yet: control\n')]:
            with (root / 'combined').open('w+b') as output:
                p = subprocess.run(['git', 'version'], cwd=fixture, env=dict(env, MODE=mode),
                                   stdout=output, stderr=subprocess.STDOUT)
                output.seek(0)
                actual = output.read()
            last = list(calls(root / 'calls'))[-1]
            assert (actual, last[2], p.returncode) == (expected, reason, code), (mode, actual, last)
        p = subprocess.run(['git', 'version'], cwd=fixture, env=dict(env, MODE='ordered'), capture_output=True)
        assert (p.stdout, p.stderr) == (b'middle\n', b'before\nafter\n'), p
        for mask in (-1, 0o277):
            p = subprocess.run(['git', 'version'], cwd=fixture, env=dict(env, MODE='ordered'),
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, umask=mask)
            assert p.stdout == b'before\nmiddle\nafter\n', p
        with (root / 'same').open('wb') as out, (root / 'same').open('wb') as err:
            subprocess.run(['git', 'version'], cwd=fixture, env=dict(env, MODE='ordered'), stdout=out, stderr=err)
            assert (out.tell(), err.tell()) == (len(b'middle\n'), len(b'before\nafter\n'))
        print('shared output preserves order; separate streams, refusal and stdout guard OK')

        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, 'wb') as pipe:
            p = subprocess.run(['git', 'version'], cwd=fixture, env=dict(env, MODE='reply'), stdout=pipe)
        assert p.returncode == -signal.SIGPIPE, p
        print('closed outer pipe delivers SIGPIPE, not exit 141, even for a small reply')

        clone = ['git', 'submodule--helper', 'clone']
        for writer, peer in [
                (clone, clone),
                (['git', 'fast-export', '--export-marks=marks'], ['git', 'fast-import', '--allow-unsafe-features']),
                (['git', 'fast-import', '--export-marks=marks'], ['git', 'fetch', 'origin', 'HEAD'])]:
            with subprocess.Popen(writer, cwd=fixture, env=dict(env, MODE='writer'),
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
                assert select.select([p.stdout], [], [], 5)[0] and p.stdout.read(5) == b'ready'
                with subprocess.Popen(peer, cwd=fixture, env=dict(env, MODE='peer'), stdout=subprocess.PIPE) as other:
                    try:
                        assert not select.select([other.stdout], [], [], 0.05)[0], 'overlapping guard windows'
                    finally:
                        p.communicate(b'finish\n', timeout=5)
                    assert other.wait(timeout=5) == 0
            (fixture / '.peer').unlink()
            p = subprocess.run(peer, cwd=fixture, env=dict(env, MODE='replace'), capture_output=True)
            assert p.returncode == 128 and list(calls(root / 'calls'))[-1][2] == 'changed'
        print('sibling clones and marks writers coordinated; replacement still blocks replay')

        with subprocess.Popen(['git', 'cat-file', '--batch'], cwd=fixture,
                              env=dict(env, MODE='wait', FORI_CASE='7'),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            try:
                assert select.select([p.stdout], [], [], 5)[0], 'missing partial batch reply'
                assert p.stdout.read(5) == b'ready'
            finally:
                p.kill()
                p.communicate(timeout=5)
        trace = root / 'control.calls'
        collect_trace(root, trace)
        pending = [row for row in calls(trace) if row[2] == 'interrupted']
        assert len(pending) == 1 and pending[0][:2] == ('7', 'cat-file'), pending
        assert '--batch' in pending[0][3]
        baseline = dict(cases=parse('not ok 1 - excluded\nok 2 # skip prereq\nok 7 - batch'))
        candidate = dict(cases={}, timeout=True)
        result = compare('probe', baseline, candidate, trace, {})
        assert result['failed'] == 1 and result['findings'][0]['category'] == 'time limit'
        assert result['commands']['cat-file']['failed'] == 1
        print('interrupted batch call recorded; only reference passes counted')


def formats(wrapper, build):
    # Probe what test-lib actually created, not just the variables sent to it.
    with tempfile.TemporaryDirectory(prefix='fo-', dir='/tmp') as tmp:
        root = Path(tmp).resolve()
        mock = root / 'refuse'
        mock.write_text('#!/bin/sh\necho "fatal: not supported by fori yet: probe" >&2\nexit 128\n')
        mock.chmod(0o755)
        scripts = sorted((Path(build) / 't').glob('t[0-9][0-9][0-9][0-9]-*.sh'))
        parts = [share(scripts, f'{k}/32') for k in range(1, 33)]
        assert all(parts) and sorted(s for part in parts for s in part) == scripts
        print(len(scripts), 'scripts covered exactly once in 32 shares')
        for scope in plan.SCOPES:
            jobs = plan.matrix(Path(build), scope)['include']
            for kind in plan.KINDS:
                selected = plan.scripts(Path(build), kind, scope)
                parts = [share(selected, f"{j['part']}/{j['parts']}", balanced=True)
                         for j in jobs if j['kind'] == kind]
                assert all(parts) and sorted(s for part in parts for s in part) == selected
                if parts:
                    costs = [sum(map(plan.weight, part)) for part in parts]
                    assert max(costs) - min(costs) <= max(map(plan.weight, selected))
                    print(scope, kind, 'estimated share costs:', *costs)
                if kind == 'sha1-files' or scope == 'full':
                    assert selected == [s.name for s in scripts]
                elif scope == 'focused':
                    assert 0 < len(selected) < len(scripts)
                    for prefix in ('t0001-', 't0610-', 't1400-', 't5332-'):
                        assert any(s.startswith(prefix) for s in selected)
                else:
                    assert not selected
            print(scope, len(jobs), 'shares: exact coverage, no duplicates')
        prepare(root, Path(build).resolve(), mock, wrapper)
        script = 't9999-format-probe.sh'
        for kind in ('sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable'):
            h, refs = kind.split('-')
            (root / 't' / script).write_text(f'''test_description="report actual repository kind"
. ./test-lib.sh
test_expect_success "{kind}" '
    test "$(git rev-parse --show-object-format)" = {h} &&
    test "$(git rev-parse --show-ref-storage-format)" = {refs} &&
    test "$(git --exec-path)" = "$GIT_EXEC_PATH" &&
    git -c alias.probe="!git version" probe
'
test_done
''')
            result = run(root, script, 'candidate', root, kind, 30)
            assert result['exit'] == 0 and result['cases']['1']['status'] == 'pass', result
            assert any(n == '1' and cmd == 'version' for n, cmd, *_ in calls(root / 'calls'))
            row = compare(script, result, result, root / 'calls', {})
            assert row['passed'] == 1 and row['passed_by_fori_alone'] == 0
            assert row['reasons']['probe'] > 0
            with redirect_stdout(StringIO()), redirect_stderr(StringIO()) as errors:
                assert exit_status([row]) == 2
            assert 'less than 25%' in errors.getvalue()
            print(kind, 'all-refusing client caught despite passing TAP')
            (root / 'calls').unlink()
            print(kind, 'actual repository and nested alias OK')


def run_table_control():
    script = 't0000-probe.sh'
    old = run_table.previous(f'|{script}|sha1-files|1|3|1|1 / 2 / 3|1,3,4|')
    row = dict(script=script, kind='sha1-files', passed=1, failed=2, passed_by_fori_alone=1,
               baseline=dict(cases=parse('ok 1 - old\nok 2 - new\nok 3 - pass'), timeout=False, plan=3),
               candidate=dict(cases=parse('not ok 1 - old\nnot ok 2 - new\nok 3 - pass'), timeout=False, plan=4),
               findings=[dict(case='1'), dict(case='2')], alerts={'2': [['add', 'changed', 'private detail']]},
               commands={'status': {'fori': 1, 'passed': 1}, 'add': {'changed': 1, 'failed': 1}})
    data = BytesIO()
    with zipfile.ZipFile(data, 'w') as z:
        z.writestr(script+'.json', json.dumps(row))
        z.writestr(script+'.calls', '2\tchanged\t"add"\tprivate detail\n3\tfori\t"status"\t"git"\n')
    job = dict(id=4, head_sha='abc', name='compare (sha1-files, 1, 2)', conclusion='failure')
    pending = dict(job, id=5, name='compare (sha1-files, 2, 2)', conclusion=None)
    part = dict(name='official-sha1-files-1', id=6, workflow_run=dict(id=3, head_sha='abc'))
    with redirect_stdout(StringIO()) as output:
        text = run_table.evaluate(3, [job, pending], [part], old, lambda _: data.getvalue())
    assert run_table.previous(text) == {(script, 'sha1-files'): {'1', '2'}}
    assert '2: new' in output.getvalue() and '1: old' not in output.getvalue()
    assert 'candidate: incomplete TAP' in text and '2: changed' in text and 'private detail' not in text
    assert '1 now pass on both clients, 1 no longer compared' in text
    assert '4: previous failure not compared' in text
    # An empty candidate plan loses both cases, but only the reference pass counts as a failure.
    empty = dict(row, baseline=dict(cases=parse('ok 1 - ran\nok 2 - skipped # SKIP'), timeout=False, plan=2),
                 candidate=dict(cases={}, timeout=False, plan=0), findings=[dict(case='1')],
                 passed=0, failed=1, passed_by_fori_alone=0, alerts={}, commands={})
    gap = BytesIO()
    with zipfile.ZipFile(gap, 'w') as z:
        z.writestr(script+'.json', json.dumps(empty))
        z.writestr(script+'.calls', '')
    with redirect_stdout(StringIO()):
        result = run_table.evaluate(3, [job], [part], {}, lambda _: gap.getvalue())
    assert 'candidate: missing cases 1,2' in result and 'new script/format (missing)' in result
    assert '2 missing candidate cases across all baseline statuses; 1 included in the failed total' in result
    assert run_table.previous(result) == {(script, 'sha1-files'): {'1'}}
    with tempfile.TemporaryDirectory() as tmp, redirect_stdout(StringIO()):
        cache = Path(tmp)
        (cache/'jobs.json').write_text(json.dumps(dict(total_count=2, jobs=[job])))
        try:
            run_table.listing(3, 'jobs', cache)
        except ValueError as exc:
            assert 'incomplete cached jobs' in str(exc)
        else:
            raise AssertionError('accepted a truncated job list')
        archive = cache / (part['name']+'.zip')
        archive.write_bytes(data.getvalue())
        assert run_table.evaluate(3, [job], [part], old, None, cache=cache) == text
        for invalid, message in [(dict(part, digest='sha256:'+'0'*64), 'digest mismatch'),
                                 (dict(part, workflow_run=dict(id=3, head_sha='def')), 'unexpected source')]:
            try:
                run_table.evaluate(3, [job], [invalid], old, None, cache=cache)
            except ValueError as exc:
                assert message in str(exc)
            else:
                raise AssertionError('accepted a different archive or revision')
        # Missing or misplaced calls and stale case numbers can leave the totals unchanged.
        for case, stored, message in [
                ('', row, 'count mismatch'), ('1', row, 'alert mismatch'),
                ('2', dict(row, passed_with_fallback=1), 'count mismatch'),
                ('2', dict(row, findings=[dict(case='1'), dict(case='3')]), 'failed case mismatch')]:
            with zipfile.ZipFile(archive, 'w') as z:
                z.writestr(script+'.json', json.dumps(stored))
                blocked = f'{case}\tchanged\t"add"\tprivate detail\n' if case else ''
                z.writestr(script+'.calls', blocked+'3\tfori\t"status"\t"git"\n')
            try:
                run_table.evaluate(3, [job], [part], old, None, cache=cache)
            except ValueError as exc:
                assert message in str(exc)
            else:
                raise AssertionError(f'accepted {message}')
    print('run table: pending part omitted, alerts shown, wrong revision, archive and incomplete trace rejected')


def metrics():
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp) / 'calls'
        trace.write_text('1\tfori\t"add"\targs\n1\tserver\t"upload-pack"\targs\n'
                         '2\tfori\t"add"\targs\n2\tunsupported\t"add"\targs\n'
                         '3\tserver\t"upload-pack"\targs\n4\tchanged\t"add"\targs\n')
        tap = dict(cases=parse('ok 1\nok 2\nok 3\nok 4\nok 5'), timeout=False, plan=5)
        row = compare('probe', tap, tap, trace, {})
        assert row['passed'] == 5 and row['passed_by_fori_alone'] == 1
        row['alerts'].clear()
        row['commands'] = {'add': {'fori': 1, 'unsupported': 3, 'passed': 5},
                           'difftool--helper': {'fori': 1000, 'interrupted': 3},
                           'web--browse': {'unsupported': 10}, 'sh-i18n--envsubst': {'fori': 42}}
        with redirect_stdout(StringIO()) as output:
            summary, raw = table([row])
        assert summary['excluded_helpers'] == 1055 and raw['web--browse']['unsupported'] == 10
        assert 'Calls: 1 by fori, 3 passed on (25.00%' in output.getvalue()
        assert '1 passed by fori alone' in output.getvalue()
        assert summary['passed_with_fallback'] == 1
        trace.write_text('1\tunsupported\t"add"\targs\n' * 2 + '2\tunsupported\t"add"\targs\n')
        failed = dict(tap, cases=parse('ok 1\nnot ok 2'))
        assert compare('probe', tap, failed, trace, {})['passed_with_fallback'] == 1
        print('one fallback per passing case; three recursive helpers excluded from coverage; raw counts retained')
        with redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            assert exit_status([row]) == 0
            skipped = dict(tap, cases=parse('ok 1 # SKIP'), plan=1)
            empty = dict(tap, cases={}, plan=0)
            # No reference failure or coverage change can explain these nonzero exits.
            for left, right in ((skipped, empty), (empty, skipped)):
                assert exit_status([dict(row, baseline=left, candidate=right)]) == 1
            hole = dict(tap, cases=parse('ok 2 # SKIP'), plan=1)
            assert exit_status([dict(row, baseline=hole, candidate=hole)]) == 1
            row['commands']['add']['unsupported'] = 4
            assert exit_status([row]) == 2
        print('mixed clients, server, blocked and empty cases; 25% accepted, 20% rejected')


if __name__ == '__main__':
    metrics()
    run_table_control()
    main(*sys.argv[1:])
    formats(*sys.argv[1:])
