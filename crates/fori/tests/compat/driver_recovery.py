"""Check recovery from each full-disk driver interruption, separately from equality."""
import argparse
import errno
import os
import shlex
import shutil
import stat
import sys
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
import late_retry
import retry_tables as tables
import state
import writers
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic

WRITER = 'merge-driver'
INDEX = 'repo/.git/index'
OUTPUT = 'repo/two'
REFUSAL = (b'error: Your local changes to the following files would be overwritten by merge:\n\ttwo\n'
           b'Please commit your changes or stash them before you merge.\nAborting\nMerge with strategy ort failed.\n')


def schedule(native, git):
    phase = tables.final_compaction(WRITER, native)
    plan = late_retry.plan(WRITER, native, git, phase)
    pairs = [(site, plan[site]) for site, _, full in io_errors.replays(WRITER, native) if full and site in phase]
    lock = '.git/reftable/tables.list.lock'
    check(pairs == [(('write', 17, '.git/reftable/tmp'),
                     ('write', 16, '.git/reftable/0x000000000001-0x00000000000b-#.temp')),
                    (('write', 18, lock), ('write', 19, lock)),
                    (('write', 19, lock), ('write', 19, lock))], ('unexpected driver schedule', pairs))
    return [(site + (errno.ENOSPC,), peer + (errno.ENOSPC,)) for site, peer in pairs]


@contextmanager
def peer_lock(root):
    lock = root/'.git/info/exclude.lock'
    with lock.open('xb') as held:
        held.write(b'held')
        held.flush()
        yield
        current = lock.lstat()
        check(os.path.samestat(os.fstat(held.fileno()), current) and current.st_nlink == 1 and lock.read_bytes() == b'held',
              'driver foreign lock changed')
    lock.unlink()


def index(r, root):
    return (root/'.git/index').read_bytes(), r.git('ls-files --stage --debug', cwd=root)


def blob(r, name):
    p = r.run('cat-file blob ' + name)
    p.check_returncode()
    return p.stdout


def exact(actual, expected, label):
    if actual != expected:
        raise RuntimeError((label, sorted(k for k in actual.keys() | expected.keys()
                                          if k not in actual or k not in expected or actual[k] != expected[k])))


def interrupted(r, algo, initial, clean, tip, original, events):
    check(index(r, r.root) == original and r.oid() == tip and r.oid('ORIG_HEAD') == tip
          and r.oid('keep-tip') == tip and r.git('symbolic-ref HEAD') == b'refs/heads/main', 'driver input changed')
    check(blob(r, ':two') == blob(r, 'HEAD:two') == b'main\n' and blob(r, 'AUTO_MERGE:two') == b'resolved\n'
          and r.git('diff-files --name-only') == b'two', 'unexpected driver resolution')
    split = tables.merge_stack(r, initial, clean, tip, r.oid('AUTO_MERGE'), True)
    required = tables.failed_merge_files(initial, clean)
    required[INDEX] = initial[INDEX][0], state.index(original[0], r.root, algo)
    # The persistent injector denies every subsequent write, including any attempted rewrite.
    if events[-1][::2] == ('write', 'two'):
        required[OUTPUT] = initial[OUTPUT][0], b''
    check_output(r.root)
    before = writers.retry_state(r, algo)
    if r.exe == FORI:
        check(before[OUTPUT][1] == b'resolved\n', 'driver output not preserved')
    compacted = tables.members(required)
    exact(before, {k: v for k, v in required.items() if k not in compacted} | split, 'driver interruption')
    first = late_retry.state(r, algo)
    source = io_errors.physical_tree(r.root)
    for exe in (GIT, FORI):
        tables.maintenance_copy(r, algo, before, split, compacted, exe, source=source)
    return first, before, source


def check_output(root):
    info = (root/'two').lstat()
    check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, 'non-private driver output')


def saved_objects(r, source, before):
    # merge.c:save_state creates an unreferenced stash even if the strategy
    # refuses. Derive the exact objects without touching either retry input.
    with TemporaryDirectory() as td:
        root = shutil.copytree(r.root, Path(td).resolve()/'repo', symlinks=True)
        io_errors.check_recovery_copy(source, io_errors.physical_tree(root), 'driver')
        exact(io_errors.physical_tree(r.root), source, 'changed save-state source')
        stash = r.git('stash create', cwd=root)
        objects = state.objects(GIT, root, r.env)
        check(stash and stash in objects and objects[stash][0] == b'commit'
              and before['objects'].items() <= objects.items(), 'invalid driver save-state control')
        tree = r.git('rev-parse '+stash.decode()+'^{tree}', cwd=root)
        output = r.run('cat-file blob '+tree.decode()+':two', cwd=root)
        check(not output.returncode and output.stdout == before[OUTPUT][1]
              and r.git('diff-tree --name-only -r HEAD '+tree.decode(), cwd=root) == b'two',
              'wrong saved driver tree')
        exact(io_errors.physical_tree(r.root), source, 'changed save-state source')
        return objects, tree


def refreshed_index(start, after):
    # The clean entry is refreshed, the dirty one loses its stat data and
    # the cache tree is invalidated. No stage, flags or extension may drift.
    old = start[INDEX][1]
    current = after[INDEX][1]
    tree, = [key for key in old if isinstance(key, tuple) and key[2] == b'TREE']
    check(old['checksum'] and old[0]['path'] == b'one' and old[1]['path'] == b'two', 'wrong driver index input')
    expected = old.copy()
    expected[0] = old[0] | {'stat': ('match',)*8}
    # Zero owner and size can match the real values on disk.
    expected[1] = old[1] | {'metadata': (0, 0, 0), 'stat': ('zero',)*4 + ('match',) + current[1]['stat'][5:]}
    expected[tree] = (((b'', -1, 0, ''),), b'\0-1 0\n')
    check(current == expected, 'wrong driver retry index')


def refused(p, start, after, first, end, compacted, saved):
    check(p.returncode == 2 and not p.stdout and p.stderr == REFUSAL, ('driver refusal', p.returncode, p.stderr[:240]))
    auto = b'AUTO_MERGE'
    check(first.logs == end.logs and end.refs == first.refs | {auto: end.refs[auto]}, 'driver retry moved other refs')
    objects, tree = saved
    check(start['objects'].items() <= after['objects'].items(), 'driver retry lost objects')
    check(end.refs[auto] == (b'', tree, b''), 'wrong driver retry tree')
    refreshed_index(start, after)
    if start[OUTPUT][1] == b'resolved\n':
        check(first == end, 'driver retry changed published resolution')
    else:
        table, = tables.parts(compacted)
        update = {'range': (1, 12), ('ref', auto): (11, 1, (end.refs[auto][1].decode(),))}
        check(end.layers == tables.assemble(compacted, [table | update]), 'unexpected driver retry publication')
    expected = {k: v for k, v in start.items() if k not in first.layers}
    expected.update(end.layers)
    expected.update(objects=objects, references=end.refs)
    expected[INDEX] = start[INDEX][0], after[INDEX][1]
    exact(after, expected, 'unrelated retry change')


def recover(r, algo, command, data, original, before, first, compacted, source):
    saved = saved_objects(r, source, before)

    def retry(root, exe):
        check(index(r, root) == original and (root/'two').read_bytes() == before[OUTPUT][1], 'changed retry input')
        check(late_retry.state(r, algo, root.parent) == first, 'changed retry stack')
        start = writers.retry_state(r, algo, root.parent)
        expected = before | {INDEX: (before[INDEX][0], state.index(original[0], root, algo))}
        exact(start, expected, 'copied retry input')
        stages = r.git('ls-files --stage', cwd=root)
        if root != r.root:
            io_errors.check_recovery_copy(source, io_errors.physical_tree(root), 'driver')
        exact(io_errors.physical_tree(r.root), source, 'changed driver source')
        with peer_lock(root):
            p = r.run(command, data, exe=exe, cwd=root)
        check_output(root)
        end = late_retry.state(r, algo, root.parent)
        after = writers.retry_state(r, algo, root.parent)
        refused(p, start, after, first, end, compacted, saved)
        tree = r.run('cat-file blob AUTO_MERGE:two', cwd=root)
        check(not tree.returncode and tree.stdout == start[OUTPUT][1]
              and r.git('diff-tree --name-only -r HEAD AUTO_MERGE', cwd=root) == b'two'
              and r.git('ls-files --stage', cwd=root) == stages, 'retry tree or stage mismatch')
        return end, after

    outcomes = []
    for exe in (GIT, FORI):
        with TemporaryDirectory() as td:
            root = shutil.copytree(r.root, Path(td).resolve()/'repo', symlinks=True)
            outcomes.append(retry(root, exe))
            exact(io_errors.physical_tree(r.root), source, 'changed driver source')
    exact(writers.retry_state(r, algo), before, 'original before retry')
    actual = retry(r.root, r.exe)
    check(outcomes[0] == outcomes[1] == actual, 'different same-input driver retries')


def run(base, algo):
    trace = build_trace(base, io_errors=True)
    for exe in (GIT, FORI):
        require_dynamic(exe, trace, base)
    editor = io_errors.build_control(base)
    tool = shlex.join(['env', *(f'{k}={v}' for k, v in trace.items()), str(editor)])
    seed = Repo(base/'seed', GIT, {}, True, algorithm=algo)

    def trial(exe, site=None):
        with TemporaryDirectory() as td:
            r = Repo(Path(td).resolve(), exe, {}, True, seed=seed)
            command, data = writers.prepare(r, WRITER)
            for name in ('one', 'two'):
                os.utime(r.root/name, (1000000000,)*2)
            r.git('update-index --refresh')
            r.git('branch keep-tip')
            r.git(['config', 'merge.mixed.driver', writers.DRIVER_CHECK + tool + ' resolve %A'])
            if sys.platform == 'darwin' and exe != GIT:
                r.env['OV_PARENT_ONLY'] = '1'
            tip = r.oid()
            original = index(r, r.root)
            initial = writers.retry_state(r, algo)
            check(initial[OUTPUT][1] == blob(r, 'HEAD:two') == blob(r, ':two') == b'main\n'
                  and not r.git('diff-index --name-only HEAD') and not r.git('ls-files --others --exclude-standard'),
                  'dirty driver seed')
            with peer_lock(r.root):
                p, events = io_errors.run(trace, r.base, r.root, argv(exe, command), r.env, data, site, WRITER,
                                         full=bool(site))
            if not site:
                p.check_returncode()
                writers.check_publication(r, WRITER)
                return events, writers.retry_state(r, algo)
            check(p.returncode == 128, ('driver interruption status', site, p.returncode))
            if exe != GIT:
                tables.compaction_diagnostic(p, WRITER, site)
            first, before, source = interrupted(r, algo, initial, clean, tip, original, events)
            recover(r, algo, command, data, original, before, first, tables.members(clean), source)
            return first

    git, clean = trial(GIT)
    if FORI == GIT:
        return
    native, baseline = trial(FORI)
    exact(baseline, clean, 'driver baseline')
    pairs = schedule(native, git)
    for site, peer in pairs:
        check(trial(GIT, peer) == trial(FORI, site), 'driver first refs, ordered logs or layers differ')
        print('Driver recovery preserved output', site, 'Git', peer, 'full True', flush=True)
    print('Driver recovery counts preserved', len(pairs), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('kind', choices=('sha1-reftable', 'sha256-reftable'))
    with TemporaryDirectory() as temp:
        run(Path(temp).resolve(), parser.parse_args().kind.split('-')[0])
