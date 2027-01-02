#!/usr/bin/env python3
"""Compare a seeded mixed schedule with an all-upstream replay after each step."""
import argparse
from collections import Counter
from contextlib import ExitStack
import gzip
import json
import os
import time
from pathlib import Path
import re
import shutil
import sys
import tempfile

from mixed_checks import check, controls, Loss
from mixed_cuts import verify_graph
from mixed_steps import coverage, date_edit, fixture, request, series
import mixed_packs
from scenarios import _patch_payload, ordinary_options
from state import index as decode_index
from run import binary, difference, KINDS, Repo


def edit(root, action, n):
    op, name = action
    path = root/name
    if op == 'rename':
        if path.is_file():
            path.rename(root/f'moved {n}')
        return
    if op == 'mode' and path.is_file():
        path.chmod(path.stat().st_mode ^ 0o111)
        return
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.is_dir():
        shutil.rmtree(path)
    if op == 'delete':
        return
    if op == 'directory':
        path /= 'nested'
    path.parent.mkdir(exist_ok=True, parents=True)
    if op == 'link':
        path.symlink_to('a' if n%2 else '日本語')
    else:
        path.write_bytes({'ignore': b'*.tmp\n', 'attr': b'a text eol=lf\n',
                          'binary': b'\x00\xff'+bytes([n%256])}.get(op, f'edit {n}\n'.encode()))
        if op == 'mode':
            path.chmod(0o755)
    date_edit(path, n)


def pack_contents(r, data):
    # Compression, offsets and choice of deltas are not part of the contract.
    # Let upstream reconstruct and verify each object without publishing it.
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)/'output.pack'
        path.write_bytes(data)
        code, _, _ = r.call(r.git, ['index-pack', str(path)])
        if code:
            return 'invalid pack', data
        index = r.setup('show-index', data=path.with_suffix('.idx').read_bytes())
        return 'objects', tuple(sorted(line.split()[1] for line in index.splitlines()))


def state(r):
    result = r.state()
    mixed_packs.normalize(r, result)
    key = 'repo/.git/objects/info/packs'
    previous = getattr(r, 'complete_listing', None)
    r.complete_listing = None
    if key in result:
        # Pack names hash the encoding, not just the object IDs.
        mode, listing = result[key]
        if not isinstance(listing, bytes):
            return result
        packs = sorted((r.root/'.git/objects/pack').glob('pack-*.pack'))
        expected = [b'P '+p.name.encode()+b'\n' for p in packs]
        if (listing.endswith(b'\n\n') and sorted(listing[:-1].splitlines(True)) == expected
                and all(p.with_suffix('.idx').is_file() for p in packs)):
            result[key] = mode, 'all indexed packs'
            r.complete_listing = listing
        else:
            subset = mixed_packs.advertised_subset(r, listing, expected, previous)
            result[key] = mode, subset
            if isinstance(subset, tuple) and subset[0] == 'retained subset':
                r.complete_listing = listing
    return result


def index_times(r):
    # Evidence only: never compare wall clocks between independent fixtures.
    directory = r.root/'.git'
    if r.cwd != r.root:
        directory = directory/'worktrees'/r.cwd.name
    path = directory/'index'
    try:
        meta = path.stat()
    except FileNotFoundError:
        return None
    entries = []
    decode_index(path.read_bytes(), r.cwd, r.algo, timestamps=entries)
    return dict(ctime=divmod(meta.st_ctime_ns, 10**9), mtime=divmod(meta.st_mtime_ns, 10**9), entries=entries)


def pair_clock(repos, item):
    now = time.time_ns()
    second, fraction = divmod(now, 10**9)
    if (item['args'][:2] in (['stash', 'pop'], ['stash', 'push']) or
            item['args'][0] in ('revert', 'cherry-pick', 'merge-recursive-theirs', 'annotate', 'blame')):
        # A restored file and its new index can straddle a second on just
        # one side. Blame stamps uncommitted lines with the current second.
        # Start early; never alter the recorded stat or command output.
        if fraction > 250_000_000:
            time.sleep(1.01-fraction/10**9)
        return
    # A rename can retain the old stat within the source ctime second.
    # After rebase, commit -a can stage conflict markers. If only one side
    # stages them in their mtime second, a later add can differ in REUC.
    rename = item['args'][:2] == ['mv', 'a']
    # A status refresh in a's mtime second can make a later stage invalidate TREE.
    if not rename and item['args'][:2] != ['commit', '-am'] and item['args'][0] != 'status':
        return
    for repo in repos:
        try:
            source = (repo.base/item['tree']/'a').lstat()
        except FileNotFoundError:
            continue
        stamp = source.st_ctime_ns if rename else source.st_mtime_ns
        if stamp // 10**9 == second:
            time.sleep(((second+1)*10**9-now)/10**9 + .01)
            break


def pair_merge_files(root, before, n):
    # EOF at a delete/modify prompt can leave all four inputs behind. Give
    # the fresh quartet a common step suffix before later commands see it.
    created = set(root.iterdir()) - before
    roles = ('BACKUP', 'BASE', 'LOCAL', 'REMOTE')
    for path in created:
        match = re.fullmatch(r'a_BACKUP_([0-9]+)', path.name)
        if not match:
            continue
        files = [root/f'a_{role}_{match[1]}' for role in roles]
        paired = [root/f'a_{role}_step{n}' for role in roles]
        if set(files) == created and not (set(paired) & before):
            for src, dst in zip(files, paired):
                src.rename(dst)
            return


def drop_cruft_duplicates(r):
    # Unlike Git, Fori keeps the loose copy of an object it put in a cruft
    # pack: a cruft row cannot record that a writer used the object again.
    # Remove exactly those duplicates, so both sides store the same objects.
    objects = r.root/'.git/objects'
    for ages in (objects/'pack').glob('pack-*.mtimes'):
        for row in r.setup('show-index', data=ages.with_suffix('.idx').read_bytes()).splitlines():
            oid = row.split()[1].decode()
            (objects/oid[:2]/oid[2:]).unlink(missing_ok=True)


def perform(r, inputs, item, mixed, refused, stack):
    r.cwd = r.base/item['tree']
    n, args = item['n'], item['args']
    for role in ('AUTHOR', 'COMMITTER'):
        r.env[f'GIT_{role}_DATE'] = f'{1700000000+n} +0000'
    if item['edit']:
        edit(r.cwd, item['edit'], n)
    cmd = args[0]
    if cmd == 'merge-one-file' and args[2:3] == ['@ours']:
        args = [*args[:2], inputs['ours'], *args[3:]]
    # Cruft ages come from loose mtimes or a regular pack's mtime. Give
    # those sources distinct, paired input times. Never rewrite MTME ages.
    if cmd in ('gc', 'repack', 'maintenance'):
        objects = r.root/'.git/objects'
        for obj in objects.glob('[0-9a-f][0-9a-f]/*'):
            os.utime(obj, (r.object_time, r.object_time))
        for pack in (objects/'pack').glob('pack-*.pack'):
            if not pack.with_suffix('.mtimes').exists():
                os.utime(pack, (r.object_time+n, r.object_time+n))
    args, data = request(r, args, inputs, stack)
    r.index_before = index_times(r)
    merge_files = set(r.cwd.iterdir()) if cmd == 'mergetool' and args[-1] == 'a' else None
    if mixed and item['fori']:
        before = r.state(raw=True)
        code, out, err = r.call(mixed, args, data)
        if code > 0 and re.search(rb'^(?:fatal: |error: )?not supported by fori yet: ', err, re.M):
            delta = difference(before, r.state(raw=True))
            if out or delta:
                return {'refusal changed state': delta or repr(out[:100])}
            refused[cmd] += 1
            code, out, err = r.call(r.git, args, data)
    else:
        code, out, err = r.call(r.git, args, data)
    if mixed and item['fori'] and cmd in ('gc', 'repack', 'maintenance') and not code:
        drop_cruft_duplicates(r)
    if merge_files is not None and code == 1:
        pair_merge_files(r.cwd, merge_files, n)
    if cmd == 'unpack-file' and not code:
        # The command returns a temporary pathname. Compare the extracted bytes.
        path = r.cwd/out.rstrip(b'\n').decode()
        if path.parent != r.cwd or not path.name.startswith('.merge_file_'):
            raise ValueError(('unexpected unpack-file output', out))
        path.rename(r.cwd/f'extracted-{n}')
        out = b''
    if cmd == 'filter-branch' and not code:
        out = ordinary_options.elapsed_time(r, args, out)
    if cmd == 'pack-objects' and not code:
        out = pack_contents(r, out)
    if cmd in ('fsck', 'fsck-objects') and not code and re.fullmatch(
            rb'(?:dangling (?:blob|tree|commit|tag) (?:[0-9a-f]{40}|[0-9a-f]{64})\n)+', out):
        # Object traversal order depends on packing; retain multiplicity.
        out = b''.join(sorted(out.splitlines(keepends=True)))
    if cmd in ('help', 'version'):
        # Human manuals list different sets of installed commands.
        out = bool(out)
    elif cmd in ('commit', 'merge', 'cherry-pick', 'revert', 'stash', 'reset', 'pull'):
        out = b''  # human summaries
    code, out = r.normalize((code, out))
    return {'state': state(r), 'status': code, 'stdout': out}


def object_evidence(r, oid):
    # A missing unreachable intermediate and a lost stash tip both first
    # differ in the object set. Record the roots before deleting the fixture.
    r.cwd = r.root
    kind = r.call(r.git, ['cat-file', '-t', oid])
    status, objects, _ = r.call(r.git, ['rev-list', '--objects', '--all', '--reflog', '--indexed-objects'])
    reachable = None if status else any(line.split(b' ', 1)[0] == oid.encode() for line in objects.splitlines())
    refs = r.call(r.git, ['show-ref', '--head'])[1]
    return dict(side=r.base.name, type=kind[1].strip().decode() if not kind[0] else None,
                reachable=reachable, refs=refs.decode(errors='replace').splitlines())


def ref_image(snapshot):
    # Preserve old as well as new reflog IDs (including refs/stash), unborn
    # HEADs and linked worktree logs. Reuse the exact observations compared.
    refs = {os.fsdecode(k): v for k, v in snapshot['references'].items()}
    records = {}
    for path, value in snapshot.items():
        if not isinstance(path, str) or '/.git/' not in path or not isinstance(value, tuple):
            continue
        rel = path.split('/.git/', 1)[1]
        if not re.search(r'(?:^|/)(?:HEAD|[A-Z_]+_HEAD|packed-refs|refs/.*|logs/.*|reftable/.*)$', rel):
            continue
        body = value[1]
        if isinstance(body, dict):
            body = [[key, v] for key, v in body.items()]
        records[path] = body
    return dict(refs=refs, records=records)


def record_step(history, item, states, repos, tips):
    row = dict(step=item, oracle=ref_image(states[0]), mixed=ref_image(states[1]))
    if tips:
        row['prune_tips'] = tips
    for repo in repos:
        row[repo.base.name]['index_times'] = dict(before=repo.index_before, after=index_times(repo))
    history.append(json.dumps(row, default=os.fsdecode, separators=(',', ':')).encode()+b'\n')


def save_history(path, history):
    target = path.with_suffix('.refs.jsonl.gz')
    tmp = target.with_suffix('.tmp')
    with gzip.open(tmp, 'wb', compresslevel=1) as stream:
        stream.writelines(history)
    tmp.replace(target)


def compare_bundles(repos, item, results, verified):
    # An earlier pack can affect even a later upstream bundle's compression.
    # Only inspect this recipe's named file after both commands succeeded.
    name = 'bundle'+str(item['n'])
    if (item['args'] == ['bundle', 'create', '../'+name, '--all']
            and all(result.get('status') == 0 for result in results)):
        images = [result['state'].get(name) for result in results]
        if images[0] != images[1] and all(isinstance(v, tuple) and isinstance(v[1], bytes) for v in images):
            values = [_patch_payload.observe(repo, ('bundle', 'create', '-', '--all'), image[1])
                      for repo, image in zip(repos, images)]
            if isinstance(values[0], tuple) and values[0] == values[1]:
                verified[name] = images
    # Later edits, deletion, mode changes and unsuccessful decoding must
    # remain observable. Do not alter the raw unsupported-refusal snapshots.
    for key, original in verified.items():
        if all(result.get('state', {}).get(key) == old for result, old in zip(results, original)):
            for result in results:
                mode, _ = result['state'][key]
                result['state'][key] = mode, 'verified bundle'


def conflict_tips(repo):
    # Prune protects in-progress merges across the shared object store.
    # Make those roots explicit for both clients, including linked trees.
    tips = set()
    for tree in ('repo', 'linked', 'resolve'):
        args = ['-C', str(repo.base/tree), 'rev-parse', '--verify', '-q', 'AUTO_MERGE']
        code, out, err = repo.call(repo.git, args)
        if code == 0:
            tips.add(out.strip().decode('ascii'))
        elif code != 1 or out or err:
            raise Loss(('AUTO_MERGE lookup', tree, code, out, err))
    return sorted(tips)


def popped_commits(before, after):
    # Only the worktree commit and its private index/untracked parents are
    # disposable. The first parent is the original branch tip, never a cut.
    tip = before['references'].get(b'refs/stash')
    if not tip or tip == after['references'].get(b'refs/stash'):
        return ()
    oid = tip[1]
    kind, data = before['objects'][oid]
    parents = re.findall(rb'^parent ([0-9a-f]+)$', data.partition(b'\n\n')[0], re.M)
    if kind != b'commit' or len(parents) not in (2, 3):
        return ()
    return (oid, *parents[1:])


def replay(opts, steps, refused, history):
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        repos = [Repo(base/side, opts.upstream, opts.kind) for side in ('oracle', 'mixed')]
        object_time = int(time.time())-3600
        # The development binary is not installed alongside Git's templates.
        # Give both clone/init implementations the same installation input.
        templates = Path(opts.upstream).parent.parent/'share/git-core/templates'
        for r in repos:
            r.object_time = object_time
            if templates.is_dir():
                r.env['GIT_TEMPLATE_DIR'] = str(templates)
        inputs = [fixture(r, opts.kind) for r in repos]
        failure = None
        verified = {}
        dropped = set()
        previous = None
        for item in steps:
            pair_clock(repos, item)
            tips = []
            if item['args'] == ['prune', '-n']:
                tips = conflict_tips(repos[0])
                if tips != conflict_tips(repos[1]):
                    failure = item['n'], 'prune roots', 'different AUTO_MERGE tips'
                    break
            command = dict(item, args=item['args']+tips) if tips else item
            with ExitStack() as stack:
                left, right = [perform(r, data, command, i and opts.fori, refused, stack)
                               for i, (r, data) in enumerate(zip(repos, inputs))]
            compare_bundles(repos, item, (left, right), verified)
            record_step(history, item, [result['state'] if 'state' in result else state(repo)
                                        for repo, result in zip(repos, (left, right))], repos, tips)
            for field in ('refusal changed state', 'state', 'status', 'stdout'):
                delta = difference(left.get(field), right.get(field))
                if delta:
                    match = re.fullmatch(r"/'objects'/b'([0-9a-f]{40,64})' (?:missing|unexpected)", delta)
                    if match:
                        delta += ': ' + json.dumps([object_evidence(r, match[1]) for r in repos])
                    failure = item['n'], field, delta
                    break
            if failure:
                break
            if previous and item['args'] == ['stash', 'pop'] and left['status'] == 0:
                dropped.update(popped_commits(previous, left['state']))
            previous = left['state']
        for r in repos:
            r.cwd = r.root
        if dropped and not failure:
            try:
                # Only refresh a stale graph reproduced by the oracle. Both
                # fixtures must have exactly the same missing, popped IDs.
                repaired = [verify_graph(r, dropped) for r in repos]
                if repaired[0] != repaired[1]:
                    raise Loss(('graph members', repaired))
                if repaired[0]:
                    refreshed = [{'state': state(r)} for r in repos]
                    compare_bundles(repos, item, refreshed, verified)
                    delta = difference(*refreshed)
                    if delta:
                        raise Loss(('state after graph refresh', delta))
            except (RuntimeError, Loss) as exc:
                failure = item['n'], 'commit-graph', str(exc)
        for r in repos:
            try:
                check(r, {}, {})
                for other in r.base.iterdir():
                    if other != r.root and (other/'.git').is_dir():
                        r.setup('-C', str(other), 'fsck', '--full', '--strict')
            except (RuntimeError, Loss) as exc:
                failure = item['n'], 'fsck '+r.base.name, str(exc)
    return failure


def signature(failure):
    n, field, delta = failure
    if field in ('state', 'refusal changed state'):
        # Dropping an earlier edit can change object IDs and extension offsets,
        # but losing a stage is not a witness for losing an unrelated ref.
        key = re.split(r' byte \d+|: ', delta, maxsplit=1)[0]
        key = re.sub(r'[0-9a-f]{40,64}', '<oid>', key)
        key = re.sub(r"'extension', \d+,", "'extension',", key)
        if key.startswith("/'objects'/b'<oid>' ") and ': ' in delta:
            # A missing stash tip must not shrink into an unrelated dangling
            # object just because both differences appear in the object set.
            evidence = json.loads(delta.split(': ', 1)[1])
            return n, field, key, tuple((s['type'], s['reachable']) for s in evidence)
        return n, field, key
    if field == 'status':
        return n, field, delta
    return n, field


def minimize(opts, steps, failure, save):
    # Try short suffixes first: most discrepancies need only one command or
    # one conflict sequence. Keep the failing invocation and original dates.
    tried = set()

    def reproduces(candidate):
        nonlocal steps, failure
        key = tuple(item['n'] for item in candidate)
        if key in tried:
            return False
        tried.add(key)
        history = []
        result = replay(opts, candidate, Counter(), history)
        if not result or signature(result) != signature(failure):
            return False
        steps, failure = candidate, result
        save(steps, failure, history)
        return True

    for length in (1, 2, 3, 5):
        if length >= len(steps) or reproduces(steps[-length:]):
            break
    size = len(steps)-1
    while size:
        for i in range(0, len(steps)-1, size):
            if reproduces(steps[:i]+steps[min(i+size, len(steps)-1):]):
                size = min(size, len(steps)-1)
                break
        else:
            size //= 2
    return steps, failure


def main():
    p = argparse.ArgumentParser()
    p.add_argument('--upstream', required=True, type=binary)
    p.add_argument('--fori', required=True, type=binary)
    p.add_argument('--kind', choices=KINDS, default=KINDS[0])
    p.add_argument('--seed', type=int, default=41)
    p.add_argument('--steps', type=int, default=100)
    p.add_argument('--count', type=int, default=1)
    p.add_argument('--artifacts', type=Path, help='output directory (default mixed-failures; opt-in for --replay)')
    p.add_argument('--replay', type=Path)
    p.add_argument('--controls', action='store_true')
    opts = p.parse_args()
    if opts.controls:
        coverage()
        controls(opts, check, difference)
        return
    if min(opts.count, opts.steps) < 1:
        p.error('count and steps must be positive')
    failures = 0
    for seed in range(opts.seed, opts.seed+opts.count):
        if opts.replay:
            saved = json.loads(opts.replay.read_text())
            opts.kind, steps, seed = saved['kind'], saved['steps'], saved['seed']
        else:
            steps = series(seed, opts.steps)
        refused = Counter()
        history = []
        started = time.monotonic()
        failure = replay(opts, steps, refused, history)
        elapsed = time.monotonic() - started
        print(opts.kind, seed, 'refused', dict(refused), failure or 'equal', flush=True)
        print(f'series {opts.kind} seed {seed}: {len(history)} steps in {elapsed:.2f}s', flush=True)
        directory = opts.artifacts or Path('mixed-failures')
        path = directory/f'{opts.kind}-{seed}.json'
        if not opts.replay or opts.artifacts:
            directory.mkdir(parents=True, exist_ok=True)
            save_history(path.with_suffix('.full.json'), history)
        if opts.replay:
            return bool(failure)
        if not failure:
            continue
        failures += 1
        steps = steps[:failure[0]]

        def save(candidate, result, images, dest=path):
            if dest == path:
                save_history(dest, images)
            record = dict(kind=opts.kind, seed=seed, steps=candidate, failure=result)
            tmp = dest.with_suffix('.tmp')
            tmp.write_text(json.dumps(record, indent=2, ensure_ascii=False)+'\n')
            tmp.replace(dest)

        save(steps, failure, history, path.with_suffix('.full.json'))
        save(steps, failure, history)
        command = steps[-1]['args'][0]
        print(f'reducing {command} step {failure[0]} ({failure[1]}); checkpoint: {path}', flush=True)
        started = time.monotonic()
        reduced, _ = minimize(opts, steps, failure, save)
        elapsed = time.monotonic() - started
        print(f'reduced {len(steps)} to {len(reduced)} steps in {elapsed:.2f}s; replay with --replay {path}',
              flush=True)
    return bool(failures)


if __name__ == '__main__':
    if sys.argv[1:2] == ['--writes']:
        from sequence_writes import main as writes
        raise SystemExit(writes(sys.argv[2:]))
    raise SystemExit(main())
