#!/usr/bin/env python3
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import subprocess
import time
import tempfile
import traceback

from state import normalize_trees, snapshot
from tables import parent_stack
from scenarios import Pipe, cases
from sequence_results import counted_total

KINDS = [f'{a}-{r}' for a in ('sha1','sha256') for r in ('files','reftable')]


def binary(path):
    path = Path(path).resolve()
    if path.is_dir():
        path = next((p for p in (path/'bin/git', path/'git') if p.is_file()), path/'git')
    if not os.access(path, os.X_OK) or not path.is_file():
        raise ValueError(f'not executable: {path}')
    return str(path)


class Repo:
    def __init__(self, base, git, kind):
        self.base, self.git = base, git
        self.held = {}
        self.root = self.cwd = base/'repo'
        self.root.mkdir(parents=True)
        self.algo, refs = kind.split('-')
        self.env = dict(HOME=str(base), PATH=str(Path(git).parent)+':'+os.environ['PATH'],
                        LC_ALL='C', TZ='UTC', GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_NOSYSTEM='1',
                        GIT_TERMINAL_PROMPT='0', GIT_EDITOR=':', GIT_PAGER='cat')
        for role in ('AUTHOR','COMMITTER'):
            for key, value in dict(NAME='Test', EMAIL='test@example.org', DATE='1700000000 +0000').items():
                self.env[f'GIT_{role}_{key}'] = value
        self.setup('init','-q','-b','main','--object-format='+self.algo,'--ref-format='+refs)
        self.setup('config','core.filemode','true')
        self.setup('config','core.autocrlf','false')
        self.setup('config','gc.auto','0')
        self.setup('config','maintenance.auto','false')

    def call(self, tool, args, data=b''):
        with subprocess.Popen([tool,*args], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, cwd=self.cwd, env=self.env,
                              start_new_session=True) as child:
            try:
                if isinstance(data,Pipe):
                    if data.bytewise:
                        # These tiny fixture packs fit in an empty pipe. A
                        # client may legitimately reject the command early.
                        if len(data.payload)>512:
                            raise ValueError('bytewise input exceeds minimum pipe capacity')
                        try:
                            for byte in data.payload:
                                os.write(child.stdin.fileno(),bytes([byte]))
                                time.sleep(.0005)
                        except BrokenPipeError:
                            pass
                        data = b''
                    elif data.stall:
                        # Wait for the first output before withholding reads.
                        child.stdin.close()
                        child.stdin = None
                        if select.select([child.stdout],[],[],5)[0]:
                            time.sleep(.05)
                        data = None
                out,err = child.communicate(data,timeout=60)
            except BaseException:
                try:
                    os.killpg(child.pid,signal.SIGKILL)
                except ProcessLookupError:
                    pass
                raise
        return child.returncode,out,err

    def setup(self, *args, data=b''):
        if rename_command(args):
            entries = []
            self.state(timestamps=entries)
            wait_for_rename(entries)
        code, out, err = self.call(self.git, args, data)
        if code:
            raise RuntimeError((args, code, out, err))
        return out

    def write(self, name, data):
        path = self.cwd/name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def state(self, raw=False, *, table_sizes=None, timestamps=None):
        # Trace requests concern the client, not the Git subprocesses observing it.
        env = {k: v for k, v in self.env.items() if not k.startswith('GIT_TRACE')}
        return snapshot(self.git, self.base, env, self.algo, raw, self.held, table_sizes=table_sizes,
                        timestamps=timestamps)

    def normalize(self, value):
        return tuple(v.replace(os.fsencode(self.base), b'<ROOT>') if isinstance(v,bytes) else v for v in value)


def difference(a,b,key=''):
    if a == b:
        return ''
    if isinstance(a,dict) and isinstance(b,dict):
        if 'objects' in a and 'objects' in b and 'references' in a and 'references' in b:
            b = normalize_trees(a, b)
            if a == b:
                return ''
        for k in sorted(a.keys() | b.keys(),key=repr):
            if k not in a or k not in b:
                return f'{key}/{k!r} '+('missing' if k in a else 'unexpected')
            if a[k] != b[k]:
                return difference(a[k],b[k],f'{key}/{k!r}')
    if isinstance(a,tuple) and isinstance(b,tuple) and len(a)==len(b):
        for i,(x,y) in enumerate(zip(a,b)):
            if x != y:
                return difference(x,y,f'{key}[{i}]')
    if isinstance(a,bytes) and isinstance(b,bytes):
        i = next((i for i,(x,y) in enumerate(zip(a,b)) if x!=y),min(len(a),len(b)))
        key += f' byte {i}'
        a,b = a[max(0,i-20):i+80],b[max(0,i-20):i+80]
    return f'{key}: {repr(a)[:300]} != {repr(b)[:300]}'


CHILD = re.compile(rb'\[\[compat-child:[^\n]*?\]\]\n')


def observable(args, output):
    code,out,err = output
    if args[1:] == ('-h',) or args[0]=='commit' or (args[0]=='add' and any(a in ('-v','--verbose') for a in args[1:])):
        out = bool(out)
    return code,out,(bool(err), CHILD.findall(err), bool(CHILD.sub(b'',err)))


def allow_error_temps(left, right, allowed, failed=False):
    # Retain the exception across later checks, without hiding a different
    # file or a candidate-only leak. Each list includes mode and bytes.
    for key in list(left):
        if not key.endswith('_<random>') or not isinstance(left[key],list):
            continue
        excess = Counter(left[key]) - Counter(right.get(key, []))
        if failed:
            allowed[key] = excess
        if excess and excess == allowed.get(key):
            remaining = sorted((Counter(left[key])-excess).elements())
            if remaining:
                left[key] = remaining
            else:
                del left[key]


def files_only_gap(kind, name):
    # These fixtures edit loose HEAD or inspect loose refs and packed-refs directly.
    return kind.endswith('-reftable') and name in ('checkout.null-head', 'names.pack-missing-tip')


def compare(base, git, candidate, kind, scenario, row=None):
    if row is None:
        row = {}
    row.update(steps=0, fsck={})
    # A one-byte difference in a clone URL can change reftable compaction.
    build = lambda: [Repo(base/side,git,kind) for side in ('client-a','client-b')]
    repos = build()
    top = base
    try:
        result, detail = run_steps(base, repos, candidate, scenario, row)
        for attempt in ('again', 'once-more'):
            if result != 'failed' or row['steps'] or not detail.startswith('fixture/'):
                break
            # Git made both sides and no client has run yet. Some hosts rarely
            # change a file time after it was indexed, and the path in a reflog
            # can decide whether reftable compacts. Build them at another path.
            row['rebuilt'] = detail
            for side in ('client-a','client-b'):
                shutil.rmtree(base/side)
            base = top/attempt
            base.mkdir()
            repos = build()
            result, detail = run_steps(base, repos, candidate, scenario, row)
    except Exception:
        # An assertion in a generator can fail after the client has already written.
        result, detail = 'failed', traceback.format_exc()
    checks = []
    for side, repo in zip(('upstream','candidate'), repos):
        try:
            check = repo.normalize(repo.call(git, ['fsck','--full','--strict']))
            (base/f'fsck.{side}').write_text(repr(check))
        except Exception:
            result = 'failed'
            detail += f'\n{side} fsck failed:\n' + traceback.format_exc()
            continue
        checks.append(check)
        code,out,err = check
        row['fsck'][side] = dict(exit=code, stdout=out.decode(errors='surrogateescape'),
                                 stderr=err.decode(errors='surrogateescape'))
        if code < 0:
            result = 'failed'
            detail += f'\n{side} fsck terminated by signal {-code}'
    if len(checks) == 2 and checks[0] != checks[1] and result != 'not supported':
        if result != 'failed':
            result = 'different'
        detail = (detail+'; ' if detail else '')+'fsck findings differ'
    return result,detail


def paired_states(repos, row, number, phase, *, timestamps=None):
    if number != 1 or row.get('scenario') != 'submodule.recursive-names' or not row['kind'].endswith('-reftable'):
        if timestamps is not None:
            return [r.state(timestamps=timestamps) for r in repos]
        return [r.state() for r in repos]
    # Capture the same bytes the comparison used, before fixture cleanup.
    states = []
    stacks = row.setdefault('parent_tables', {}).setdefault(phase, {})
    for side, repo in zip(('upstream', 'candidate'), repos):
        sizes = {}
        state = repo.state(table_sizes=sizes)
        stacks[side] = parent_stack(state, sizes)
        states.append(state)
    return states


DIFF_USAGE_CASES = ('patches.stream-render-errors', 'patches.stream-binary', 'patches.pair-arguments',
                    'patches.plumbing-usage', 'patches.plumbing-revisions')


def usage_output(output):
    code, out, err = output
    if code != 129:
        return dict(exit=code)
    return dict(exit=code, stdout_bytes=len(out), stderr_bytes=len(err), stderr_sha256=sha256(err).hexdigest())


PROGRESS_STEPS = {'sequence.todo-lock': 2, 'sequence.range-nil-reset': 1}
PROGRESS_ERROR = b'fatal: cannot verify the pending pick was committed: pick '


def progress_refusal(name, number, repos, args, a, b, before, candidate):
    if (PROGRESS_STEPS.get(name) != number or args != ('cherry-pick', '--continue')
            or a[0] != 0 or b[:2] != (128, b'') or not b[2].startswith(PROGRESS_ERROR)
            or candidate == repos[0].git):
        return False
    from scenarios import sequence
    verify = getattr(sequence, 'unverified_progress', None)
    return (verify is not None and verify(name, number, repos, args, a, b, before, candidate) is True
            and repos[1].state(raw=True) == before)


def rename_command(args):
    # Include global options (-C, -c, --no-advice), not a commit message or path named mv.
    if 'mv' not in args:
        return False
    i = 0
    while i < len(args) and args[i].startswith('-'):
        i += 2 if args[i] in ('-c', '-C', '--git-dir', '--work-tree', '--namespace', '--config-env') else 1
    return i < len(args) and args[i] == 'mv'


def wait_for_rename(entries):
    # Git can reuse a clean entry if rename stays in its cached ctime second.
    # Let both clients leave that second without changing the fixture or the comparison.
    second, fraction = divmod(time.time_ns(), 10**9)
    if any(e['cached'][0] == second and e['cached'][2] == e['disk'][2] for e in entries):
        time.sleep(1.01 - fraction / 10**9)


def run_steps(base, repos, candidate, scenario, row):
    left,right = repos
    git = left.git
    streams = [iter(scenario(repo)) for repo in repos]
    wording = []
    allowed = {}
    edited = None  # the rebase state before --edit-todo, while only Fori has counted it
    for number in range(1,10000):
        steps = [next(stream,None) for stream in streams]
        timestamps = [] if steps[0] and rename_command(steps[0][0]) else None
        initial = paired_states(repos, row, number, 'before', timestamps=timestamps)
        allow_error_temps(*initial,allowed)
        before = '' if edited is not None and counted_total(edited, *initial) else difference(*initial,'fixture')
        if before:
            return 'failed', before
        if steps[0] != steps[1]:
            # Absolute pathspecs must point into the corresponding fixture.
            if None in steps or steps[0][1] != steps[1][1]:
                return 'failed', 'different scenario instructions'
            paths = [r.normalize(map(os.fsencode, s[0])) for r, s in zip(repos, steps)]
            if paths[0] != paths[1]:
                return 'failed', 'different scenario instructions'
        if steps[0] is None:
            if number == 1:
                return 'not exercised', 'scenario yielded no commands'
            break
        args,data = steps[0]
        label = f'{number} {args}'
        original = right.state(raw=True)
        if timestamps:
            wait_for_rename(timestamps)
        outputs = [r.call(t, s[0], data) for r,t,s in zip(repos,(git,candidate),steps)]
        row['steps'] = number
        for side, output in zip(('upstream','candidate'),outputs):
            for field,value in zip(('exit','stdout','stderr'), output):
                (base/f'{number}.{side}.{field}').write_bytes(value if isinstance(value,bytes) else str(value).encode())
        code,out,err = outputs[1]
        if row.get('scenario') in ('tools.web-reader-lookup', 'tools.web-reader-search', 'tools.web-reader-later',
                                   'tools.web-unavailable', 'tools.web-status', 'tools.web-paths'):
            row.setdefault('reader_exits', []).append([output[0] for output in outputs])
        if row.get('scenario') == 'transfer.disconnect' and number == 5:
            row['disconnect_exits'] = [output[0] for output in outputs]
            if min(row['disconnect_exits']) >= 0 and row['disconnect_exits'] != [128, 128]:
                return 'different', f"{label} expected two exits 128, got {row['disconnect_exits']}"
        if row.get('scenario', '').startswith(('push.child-sign-', 'push.child-cap-')):
            row['child_push_exits'] = [output[0] for output in outputs]
        if row.get('scenario', '').startswith(('push.atomic-last-', 'push.atomic-urls-',
                                                'push.tracking-hook-', 'send-pack.tracking-hook-')):
            row['destination_exits'] = [output[0] for output in outputs]
        if row.get('scenario', '').startswith(('push.atomic-demand-', 'push.atomic-skip-')):
            row['atomic_push_exits'] = [output[0] for output in outputs]
        if row.get('scenario', '').startswith('push.includes-'):
            row.setdefault('includes_exits', []).append([output[0] for output in outputs])
        if row.get('scenario', '').startswith(('push.lease-series-', 'push.lease-source-')):
            row['lease_exits'] = [output[0] for output in outputs]
        if row.get('scenario', '').startswith(('push.group-includes-', 'push.group-sign-')):
            row['group_push_exits'] = [output[0] for output in outputs]
        if row.get('scenario', '').startswith(('push.flush-', 'send-pack.flush-')):
            row['flush_exits'] = [output[0] for output in outputs]
        if row.get('scenario') in DIFF_USAGE_CASES:
            row.setdefault('diff_usage', []).append(dict(
                step=number, upstream=usage_output(outputs[0]), candidate=usage_output(outputs[1])))
        if outputs[0][0] >= 0 and code > 0 and re.search(rb'^(?:fatal: |error: )?not supported by fori yet: ',err,re.M):
            delta = difference(original,right.state(raw=True),'unsupported changed')
            if delta:
                return 'different', label+' '+delta
            if out:
                return 'different', label+' unsupported wrote stdout'
            return 'not supported',label+' '+repr(err)
        # Keep raw artifacts and the unsupported-effects checks above intact.
        # Only explicitly opted-in successful steps may decode their payload.
        observe = getattr(scenario, 'observe', None)
        if observe is not None and all(result[0] == 0 for result in outputs):
            outputs = [(code, observe(r, s[0], stdout), stderr)
                       for r, s, (code, stdout, stderr) in zip(repos, steps, outputs)]
        a,b = [r.normalize(out) for r,out in zip(repos,outputs)]
        if row.get('scenario') == 'patches.am-hg-dates' and args == ('am', 'one', 'two'):
            row.setdefault('hg_date_errors', []).append(dict(
                step=number, exits=[a[0], b[0]], candidate_unchanged=right.state(raw=True) == original,
                upstream=a[2][:256].partition(b'\n')[0].decode(errors='replace'),
                candidate=b[2][:256].partition(b'\n')[0].decode(errors='replace')))
        deltas = [difference(x,y,key) for x,y,key in zip(observable(args,a),observable(args,b),
                                                         ('exit','stdout','stderr'))]
        if a != b:
            wording.append(label)
        states = paired_states(repos, row, number, 'after')
        allow_error_temps(*states,allowed,failed=a[0]>0 and a[0]==b[0])
        if args[-2:] == ('rebase', '--edit-todo') and not code and not outputs[0][0]:
            edited = initial[0]
        counted = edited is not None and counted_total(edited, *states)
        deltas.append('' if counted else difference(*states,'state'))
        for side, (status, _, _) in zip(('upstream', 'candidate'), outputs):
            if status < 0:
                deltas.append(f'{side} terminated by signal {-status}')
        if any(deltas):
            if progress_refusal(row.get('scenario'), number, repos, args, a, b, original, candidate):
                row['progress'] = dict(upstream=a[0], candidate=b[0], error=b[2].decode(errors='replace'))
                return 'unverified-progress', label + ' Git continued; fori refused without changing the repository'
            result = 'failed' if min(a[0], b[0]) < 0 else 'different'
            return result, label+' '+ '; '.join(filter(None,deltas))
    else:
        raise RuntimeError('scenario did not terminate')
    return ('equal, other wording','; '.join(wording)) if wording else ('equal','')


def comparison_part(kind, name, parts=2):
    from zlib import crc32
    if parts == 3:
        return 1 + crc32(name.encode()) % 3
    # Keep the two long campaigns apart. Only SHA-1 files runs 500 configuration seeds.
    if name == 'patches.algorithms':
        return 1
    if name == 'names.config-edits':
        return 2
    cutoff = 50 if kind == 'sha1-files' else 48
    return 1 if crc32(name.encode()) % 100 < cutoff else 2


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    parser.add_argument('--fori',required=True,type=binary)
    parser.add_argument('--kinds',default=','.join(KINDS))
    parser.add_argument('--jobs',type=int,default=2)
    parser.add_argument('--filter',default='')
    parser.add_argument('--part', type=int, choices=(0, 1, 2, 3), default=0)
    parser.add_argument('--parts', type=int, choices=(2, 3), default=2)
    parser.add_argument('--json',type=Path)
    parser.add_argument('--timings', action='store_true', help='record worker intervals for one JSON panel')
    parser.add_argument('--keep',action='store_true')
    opts = parser.parse_args()
    kinds = list(dict.fromkeys(opts.kinds.split(',')))
    if opts.timings and (not opts.json or len(kinds) != 1 or opts.keep):
        parser.error('--timings requires one kind, --json and normal fixture cleanup')
    tasks = [(k,name) for k in kinds for name in cases if re.search(opts.filter,name)]
    if opts.part:
        if opts.filter or not opts.timings:
            parser.error('--part requires an unfiltered timed panel')
        tasks = [task for task in tasks if comparison_part(*task, opts.parts) == opts.part]
        tasks.sort(key=lambda task: task[1] not in ('patches.algorithms', 'names.config-edits'))
    if not tasks or any(k not in KINDS for k,_ in tasks):
        parser.error('check --filter and --kinds: '+','.join(KINDS))

    keep = Path(tempfile.mkdtemp(prefix='compat-')).resolve() if opts.keep else None

    def run(task):
        if opts.timings:
            started = time.monotonic_ns()
        kind,name = task
        base = keep/kind/name if keep else Path(tempfile.mkdtemp(prefix='compat-')).resolve()
        row = dict(kind=kind, scenario=name)
        if opts.part:
            row['part'] = opts.part
        try:
            result,detail = compare(base,opts.upstream,opts.fori,kind,cases[name],row)
        except Exception:
            result,detail = 'failed',traceback.format_exc()
        if not opts.keep:
            shutil.rmtree(base)
        else:
            detail += f' {base}'
        if result == 'not exercised' and not files_only_gap(kind, name):
            result = 'failed'
        if result in ('different','failed','not exercised','unverified-progress'):
            summary = detail.splitlines()[-1].split(': ',1)[0][:120]
            print(kind,name,result,summary,flush=True)
        row.update(result=result, detail=detail)
        if opts.timings:
            row['timing'] = dict(workers=opts.jobs, start_ns=started - origin,
                                 elapsed_ns=time.monotonic_ns() - started)
        return row

    if opts.timings:
        origin = time.monotonic_ns()
    with ThreadPoolExecutor(opts.jobs) as pool:
        rows = list(pool.map(run,tasks))
    for kind in kinds:
        results = [row for row in rows if row['kind']==kind]
        counts = Counter(row['result'] for row in results)
        unsupported = [row['scenario'] for row in results if row['result']=='not supported']
        parts = [kind, str(dict(counts))]
        if unsupported:
            parts.append('not supported: '+', '.join(unsupported))
        if keep:
            parts.append(f'kept: {keep/kind}')
        print(' '.join(parts))
    if opts.json:
        opts.json.write_text(json.dumps(rows,indent=2)+'\n')
    return int(any(r['result'] in ('different','failed') for r in rows))


if __name__ == '__main__':
    raise SystemExit(main())
