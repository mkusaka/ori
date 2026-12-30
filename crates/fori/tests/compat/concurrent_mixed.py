#!/usr/bin/env python3
"""Parallel writers with independently predictable, persistent receipts."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from copy import copy
import json
import os
from pathlib import Path
import random
import re
import sys
import tempfile
import threading
import time

import mixed_cuts
import pack_race
from mixed_checks import check, check_head, controls, Loss
from run import binary, KINDS, Repo
from scenarios import seed


def oid(r, name):
    return r.setup('rev-parse', '--verify', name).strip()


def worktree(repo, name):
    r = copy(repo)
    r.cwd = repo.base/name
    repo.setup('worktree', 'add', '-q', '-b', name, str(r.cwd), 'main')
    return r


def nested_tag(repo):
    repo.setup('tag', '-a', 'inner', '-m', 'inner', 'HEAD')
    repo.setup('tag', '-a', 'outer', '-m', 'outer', 'inner')
    inner, outer = oid(repo, 'refs/tags/inner'), oid(repo, 'refs/tags/outer')
    repo.setup('tag', '-d', 'inner')  # Only the outer tag now protects the inner object.
    return inner, outer


def receipt_controls(repo):
    seed(repo)
    shelf = worktree(repo, 'shelf')
    inner, outer = nested_tag(repo)
    shelf.write('a', b'1\n')
    shelf.setup('stash', 'push', '-m', '1')
    tip = oid(repo, 'refs/stash')
    log = {tip: b'1\n'}
    refs = {'refs/tags/outer': outer}
    check_head(shelf, 'shelf')
    mixed_cuts.check_stash_log(repo, log)
    check(repo, refs, {}, [inner, outer])
    shelf.setup('update-ref', '--no-deref', 'HEAD', 'HEAD')
    repo.setup('update-ref', '-d', 'refs/stash')
    repo.setup('update-ref', '--create-reflog', '-m', 'wrong', 'refs/stash', tip.decode())
    repo.setup('update-ref', 'refs/tags/outer', inner.decode())
    repo.setup('fsck', '--full', '--strict')
    for reason, verify, args in [('HEAD', check_head, (shelf, 'shelf')),
                                 ('stash reflog', mixed_cuts.check_stash_log, (repo, log)),
                                 ('reference', check, (repo, refs, {}, [inner, outer]))]:
        try:
            verify(*args)
        except Loss as exc:
            if exc.args[0][0] != reason:
                raise
        else:
            raise AssertionError(('missed', reason))
    print('caught detached linked HEAD, wrong stash message and shortened tag chain with clean fsck')


def stash_tip(repo, tree, head, ident, token):
    # Both index and worktree contain the same staged edit in this fixture.
    prefix = b'tree '+tree+b'\nparent '+head+b'\n'
    identity = b'author '+ident+b'\ncommitter '+ident+b'\n\n'
    short = repo.setup('rev-parse', '--short', 'HEAD').strip()
    index = prefix+identity+b'index on shelf: '+short+b' first\n'
    parent = repo.setup('hash-object', '-t', 'commit', '--stdin', data=index).strip()
    work = prefix+b'parent '+parent+b'\n'+identity+b'On shelf: '+token.encode()
    return repo.setup('hash-object', '-t', 'commit', '--stdin', data=work).strip(), parent


def stopped_stash(opts, base, log, shared):
    """Replay the epoch-three pack contents and require both publication gates."""
    import overlap

    trace = overlap.build_trace(base)
    overlap.require_dynamic(opts.fori, trace, base)
    seed(shared)
    shelf = worktree(shared, 'shelf')
    git = shared.setup
    head = oid(shared, 'HEAD')
    for epoch in (1, 2, 3):
        shared.write('a', f'{epoch}\n'.encode())
        git('add', 'a')
        tree = git('write-tree').strip()
        if epoch == 3:
            git('pack-objects', '.git/objects/pack/pack', data=oid(shared, ':a') + b'\n')
        git('commit', '-qm', str(epoch))
        if epoch < 3:
            git('repack', '-ad')
    shelf.write('a', b'3\n')
    shelf.setup('add', 'a')
    git('hash-object', '-w', '--stdin', data=b'cruft 3\n')
    shared.write('entry-3-1', b'entry-3-1\n')
    git('add', 'entry-3-1')
    tip, parent = stash_tip(shelf, tree, head, git('var', 'GIT_AUTHOR_IDENT').strip(), '3')
    objects = shared.root / '.git/objects'
    loose = objects / parent[:2].decode() / parent[2:].decode()
    record = oid(shared, 'HEAD')
    live = objects / record[:2].decode() / record[2:].decode()
    writer = overlap.Repo(base/'writer', opts.fori, trace, None, existing=shared)
    collector = overlap.Repo(base/'collector', opts.fori, trace, None, existing=shared)

    def receipt(stage, **fields):
        print(json.dumps(dict(stage=stage, parent=parent.decode(), tip=tip.decode(), **fields)), file=log, flush=True)

    def collect():
        overlap.check(loose.is_file(), 'missing loose index parent at link')
        receipt('parent-linked')
        writer.run('maintenance run --no-detach --task=loose-objects', exe=opts.fori).check_returncode()
        pack, = (objects/'pack').glob('loose-*.pack')
        rows = git('verify-pack', '-v', str(pack)).splitlines()
        ids = {row.split()[0] for row in rows if row}
        overlap.check({record, parent} <= ids and tip not in ids and live.is_file(), 'wrong maintenance batch')

        def pruned():
            overlap.check(pack.exists() and loose.is_file(), 'prune consumed the pending parent')
            overlap.check(not live.exists(), 'prune did not remove the live duplicate')
            receipt('pruned-before-retirement', pack=pack.name, size=pack.stat().st_size)

        collector.overlap('repack -ad', 'rename .idx', 'prune-packed', receipt=pruned)
        overlap.check(not collector.errors, collector.errors)
        overlap.check(not pack.exists() and loose.is_file(), 'retirement did not leave the loose parent')
        git('cat-file', '-e', parent)
        receipt('retired')

    writer.overlap('-C ../shelf stash push -m 3', 'after-link ' + parent[2:].decode(),
                   'rev-parse HEAD', pause_candidate=True, receipt=collect)
    overlap.check(not writer.errors, writer.errors)
    overlap.check(oid(shared, 'refs/stash') == tip and oid(shared, 'refs/stash^2') == parent, 'wrong stash')
    for rev in ('refs/stash^{tree}', 'refs/stash^2^{tree}'):
        overlap.check(oid(shared, rev) == tree, rev)
    git('fsck', '--full')
    receipt('verified')
    print('PASS stopped stash: live duplicate pruned, pending parent survived retirement, both trees and fsck verified')


def shallow_race(opts, base, log):
    source = Repo(base/'depth-source', opts.upstream, opts.kind)
    client = Repo(base/'depth-client', opts.upstream, opts.kind)
    seed(client)
    for i in range(3):
        source.write('file', f'{i}\n'.encode())
        source.setup('add', 'file')
        source.setup('commit', '-qm', str(i))
    tip = oid(source, 'HEAD')
    ref = 'refs/remotes/depth/main'
    with ThreadPoolExecutor(2) as pool:
        for option, count in (('--depth=1', 1), ('--deepen=1', 2), ('--unshallow', 3)):
            parent = oid(client, 'HEAD')
            client.write('a', option.encode()+b'\n')
            client.setup('add', 'a')
            tree = oid(client, ':a')
            gate = threading.Barrier(2, timeout=30)

            def race(tool, *args):
                gate.wait()
                start = time.monotonic_ns()
                code, _, err = client.call(tool, args)
                return dict(command=args[0], start=start, end=time.monotonic_ns(), code=code, err=err.decode(errors='replace'))

            writer = pool.submit(race, opts.upstream, 'commit', '-qm', option)
            fetch = race(opts.fori, 'fetch', option, str(source.root), 'main:'+ref)
            commit = writer.result()
            print(json.dumps(dict(shallow=option, tip=tip.decode(), fetch=fetch, commit=commit)), file=log, flush=True)
            if fetch['code'] or commit['code'] or oid(client, ref) != tip:
                raise Loss((option, fetch, commit))
            if oid(client, 'HEAD^') != parent or oid(client, 'HEAD:a') != tree:
                raise Loss(('concurrent commit', option))
            if int(client.setup('rev-list', '--count', ref)) != count or (client.root/'.git/shallow').exists() != (count < 3):
                raise Loss(('shallow boundary', option))
            client.setup('--no-lazy-fetch', 'fsck', '--full', '--strict')
    print('PASS depth, deepen, unshallow with concurrent commits and strict fsck', flush=True)


def exercise(opts, base, log, shared, peer):
    shallow_race(opts, base, log)
    rng = random.Random(opts.seed)
    for r in (shared, peer):
        seed(r)
    log_lock = threading.Lock()
    record, shelf, restore = [worktree(shared, name) for name in ('record', 'shelf', 'restore')]
    if opts.pack_race:
        pack_race.prepare(shared)
    initial = oid(shared, 'HEAD')
    refs = {'refs/heads/'+name: initial for name in ('main', 'record', 'shelf', 'restore')}
    cuts = mixed_cuts.Cuts(shared, restore, refs)
    staged = {'a': oid(shared, ':a')}
    inner, outer = nested_tag(shared)
    refs['refs/tags/outer'] = outer
    fetched, objects = {}, {inner, outer}
    shared_files = {'a': b'first\n'}
    peer_index = {'a': oid(peer, ':a')}
    counts = {}
    planned, succeeded = set(), set()
    delays = 0
    first_start = None
    elapsed = 0
    epoch = 0
    while epoch < (4 if opts.pack_race else 1) or elapsed < opts.seconds:
        epoch += 1
        token = str(epoch)
        jobs = []

        def job(repo, *args, receipt=None):
            tool = opts.fori if (len(jobs)+epoch)%2 else opts.upstream
            jobs.append((repo, tool, args, receipt))

        for i in range(2):
            name = f'entry-{epoch}-{i}'
            content = name.encode()+b'\n'
            shared.write(name, content)
            shared_files[name] = content  # Even a rejected add must preserve the user's file.
            blob = shared.setup('hash-object', '--stdin', data=content).strip()
            job(shared, 'add', '--', name, receipt=('stage', name, blob))
        # Force a clean-but-stat-dirty refresh against the same index as both adds.
        os.utime(shared.root/'a', (1000000000+epoch,)*2)
        job(shared, 'status', '--porcelain=v2', '-z')
        for r in (record, shelf):
            r.write('a', token.encode()+b'\n')
            r.setup('add', 'a')
        tree = record.setup('write-tree').strip()
        parent = refs['refs/heads/record']
        # Freeze the prior tip for the fetch, which races the next commit.
        # A new peer tip ensures even later pushes really transfer objects.
        source = 'refs/heads/export'+token
        shared.setup('update-ref', source, parent.decode())
        refs[source] = parent
        remote_data = b'from peer '+token.encode()
        peer.write('remote', remote_data)
        peer.setup('add', 'remote')
        peer.setup('commit', '-qm', 'peer '+token)
        peer_index['remote'] = oid(peer, ':remote')
        remote = oid(peer, 'HEAD')
        fetched['refs/heads/main'] = remote
        # Compute the expected hash without writing the commit to the shared ODB.
        ident = record.setup('var', 'GIT_AUTHOR_IDENT').strip()
        data = (b'tree '+tree+b'\nparent '+parent+b'\nauthor '+ident+b'\ncommitter '+ident+
                b'\n\n'+token.encode()+b'\n')
        commit = record.setup('hash-object', '-t', 'commit', '--stdin', data=data).strip()
        job(record, 'commit', '-m', token, receipt=('ref', 'refs/heads/record', commit))
        tip, index_tip = stash_tip(shelf, tree, initial, ident, token)
        job(shelf, 'stash', 'push', '-m', token, receipt=('stash', 'refs/stash', tip))
        job(shared, 'branch', 'b'+token, 'main', receipt=('ref', 'refs/heads/b'+token, initial))
        destination = 'refs/heads/in'+token
        job(peer, 'push', str(shared.root), 'main:'+destination, receipt=('ref', destination, remote))
        destination = 'refs/heads/out'+token
        job(peer, 'fetch', str(shared.root), source+':'+destination,
            receipt=('fetch', destination, parent))
        job(shared, 'pack-refs', '--all')
        job(shared, 'reflog', 'expire', '--expire=now', 'refs/heads/main')
        jobs.extend(pack_race.collectors(shared, opts, epoch))
        if opts.pack_race and epoch % 4 == 0:
            for trace in base.glob('collector-*.trace'):
                trace.unlink()
        cuts.schedule(jobs, opts, epoch, refs)
        before = pack_race.inventory(shared)
        gate = threading.Barrier(len(jobs))
        rng.shuffle(jobs)
        # A first write can hold the index lock. A close after a write
        # widens the window before publication. Not all tools use renameat.
        pause = rng.choice(['openat', 'write', 'close', 'renameat', 'linkat', 'unlinkat'])
        when = rng.choice(['enter', 'exit'])

        def run(task):
            i, (r, tool, args, receipt) = task
            command = [tool, *args]
            trace = None
            if opts.pack_race and args[0] in pack_race.COLLECTORS:
                command = pack_race.trace_collector(base, i, command, epoch)
            elif sys.platform.startswith('linux') and (args[0] == 'add' or i < 2):
                trace = base/f'trace-{i}'
                call = 'write' if args[0] == 'add' else pause
                command = ['strace', '-qq', '-o', str(trace), '-e', 'trace='+call, '-e',
                           f'inject={call}:delay_{when}=20000:when=1', *command]
            gate.wait(timeout=60)
            start = time.monotonic_ns()
            code, out, err = r.call(command[0], command[1:])
            result = dict(epoch=epoch, start=start, end=time.monotonic_ns(), command=command,
                          cwd=str(r.cwd.relative_to(base)), code=code, out=out.decode(errors='replace'),
                          err=err.decode(errors='replace'), receipt=None)
            if trace and trace.exists():
                result['delay_reached'] = any(line.startswith(call+'(') for line in
                                              trace.read_text(errors='replace').splitlines())
            if receipt:
                result['expected'] = [*receipt[:2], receipt[2].decode()]
                if not code:
                    result['receipt'] = result['expected'].copy()
                    if receipt[0] in ('drop', 'pop'):
                        result['receipt'][2] = mixed_cuts.dropped(result['out'])
            if args[0] in pack_race.COLLECTORS:
                result['packs_before'] = before
                result['packs_at_exit'] = pack_race.inventory(shared)
            # Preserve every completed job even when a sibling times out.
            with log_lock:
                print(json.dumps(result), file=log, flush=True)
            return result

        with ThreadPoolExecutor(len(jobs)) as pool:
            results = list(pool.map(run, enumerate(jobs)))
        if first_start is None:
            first_start = min(result['start'] for result in results)
        elapsed = (max(result['end'] for result in results)-first_start)/1e9
        content = token.encode()+b'\n'
        shelf_contents = (content,)
        saved = None
        for result, (_, tool, args, receipt) in zip(results, jobs):
            code = result['code']
            delays += int(result.get('delay_reached', False))
            label = ' '.join(args[:2]) if args[0] in ('reflog', 'stash') else args[0]
            key = (Path(tool).name, label, code)
            counts[key] = counts.get(key, 0)+1
            planned.add(key[:2])
            if code:
                if code < 0 or 'strace:' in result['err'] or 'panicked' in result['err']:
                    raise RuntimeError(result)
                # A disappearing pack during maintenance may have been replaced.
                # Record whether upstream can still find the ID after all jobs.
                for missing in re.findall(r'object ([a-f0-9]{40,64}) is missing', result['err']):
                    observed = shared.setup('cat-file', '--batch-check', data=missing.encode()+b'\n')
                    print('epoch', epoch, key, 'after barrier:', observed.strip(), flush=True)
                # A stash can acknowledge publication, then fail its reset.
                # Require the exact new commit and all prior reflog entries;
                # do not credit the failed command as a successful execution.
                if label != 'stash push' or result['out'] != f'Saved working directory and index state On shelf: {token}\n':
                    continue
                print('epoch', epoch, 'stash acknowledged before failure', tip.decode(), flush=True)
            else:
                succeeded.add(key[:2])
            if not receipt:
                continue
            kind, name, value = receipt
            if kind in ('delete', 'append', 'drop', 'pop'):
                continue
            if kind == 'stash':
                saved = value, content
                shelf_contents = (b'first\n', content) if code else (b'first\n',)
            else:
                {'stage': staged, 'fetch': fetched}.get(kind, refs)[name] = value
            objects.add(value)
        cuts.verify(epoch, results, refs, objects, saved, index_tip)
        if saved and tip in objects:
            if oid(shared, tip.decode()+'^{tree}') != tree or oid(shared, tip.decode()+'^2^{tree}') != tree:
                raise Loss(('stash trees', token, tree))
        mixed_cuts.verify_graph(shared, cuts.removed)
        check(shared, refs, staged, sorted(objects), shared_files)
        check(peer, fetched, peer_index, worktree={'a': b'first\n', 'remote': remote_data})
        for r in (record, shelf, restore):
            check_head(r, r.cwd.name)
        for r, allowed in ((record, (content,)), (shelf, shelf_contents)):
            indexed = r.setup('show', ':a')
            if indexed not in allowed or (r.cwd/'a').read_bytes() != indexed:
                raise Loss(('linked index or worktree', r.cwd.name, epoch))
    if sys.platform.startswith('linux') and not delays:
        raise RuntimeError('no delayed system call reached')
    if epoch >= 4 and planned-succeeded:
        raise RuntimeError(('no successful execution', sorted(planned-succeeded)))
    print('epochs', epoch, 'seconds', elapsed, 'delays reached', delays,
          'results', sorted(counts.items()), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser()
    p.add_argument('--upstream', type=binary, required=True)
    p.add_argument('--fori', type=binary, required=True)
    p.add_argument('--kind', choices=KINDS, default=KINDS[0])
    p.add_argument('--seed', type=int, default=42)
    p.add_argument('--seconds', type=int, default=30)
    p.add_argument('--log', type=Path, required=True)
    p.add_argument('--controls', action='store_true')
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--stopped-stash', action='store_true', help='force stash publication across pack retirement')
    mode.add_argument('--pack-race', action='store_true', help='overlap both collectors with writers and packed sources')
    opts = p.parse_args()
    if opts.controls and opts.stopped_stash:
        p.error('--stopped-stash requires a live run without --controls')
    if opts.controls:
        mixed_cuts.controls()
        controls(opts, check)
        with tempfile.TemporaryDirectory() as tmp:
            receipt_controls(Repo(Path(tmp).resolve(), opts.upstream, opts.kind))
    else:
        with tempfile.TemporaryDirectory() as tmp, opts.log.open('w') as log:
            base = Path(tmp).resolve()
            repos = [Repo(base/side, opts.upstream, opts.kind) for side in ('shared', 'peer')]
            try:
                if opts.stopped_stash:
                    stopped_stash(opts, base, log, repos[0])
                else:
                    exercise(opts, base, log, *repos)
            except Exception:
                try:
                    pack_race.failure_evidence(opts.log.with_suffix('.failure'), repos)
                except Exception as exc:
                    print('secondary error collecting evidence:', exc, file=sys.stderr)
                raise
        if not opts.stopped_stash:
            print('verified', opts.kind, 'seed', opts.seed, 'pack-race', opts.pack_race, flush=True)
