"""Stop mixed collectors on both sides of each unlink, checking linked writer receipts."""
import argparse
from collections import Counter
import hashlib
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import time
import zlib

from overlap import FORI, GIT, Repo, TIMEOUT, argv, build_trace, check, require_dynamic


COLLECT = {
    'gc': 'gc --no-detach',
    'repack': 'repack -ad',
    'prune': 'prune --expire=2.weeks.ago',
    'maintenance': 'maintenance run --task=loose-objects --task=incremental-repack --no-detach',
}
WRITE = ('commit', 'stash', 'rebase', 'fetch', 'add')


def verify(repo, receipts, cwd=None):
    if not receipts:
        return
    ordered = sorted(receipts)
    data = b''.join(oid + b'\n' for oid in ordered)
    result = repo.run('cat-file --batch', data, cwd=cwd)
    check(not result.returncode, result.stderr)
    raw = result.stdout
    pos = 0
    for oid in ordered:
        end = raw.find(b'\n', pos)
        header = raw[pos:end]
        fields = header.split()
        check(end >= 0 and len(fields) == 3 and fields[0] == oid, ('missing receipt', oid, header))
        size = int(fields[2])
        pos = end + 1 + size
        check(size >= 0 and raw[pos:pos+1] == b'\n', ('bad receipt length', oid))
        digest = hashlib.new(repo.algorithm, fields[1] + b' ' + fields[2] + b'\0')
        digest.update(memoryview(raw)[end+1:pos])
        check(digest.hexdigest().encode() == oid, ('bad receipt', oid))
        pos += 1
    check(pos == len(raw), 'unexpected batch output')
    native = repo.run('cat-file --batch', data, exe=FORI, cwd=cwd)
    check(not native.returncode and native.stdout == raw, ('unreadable native receipts', cwd, native.stderr[:200]))


def publish(repo, writer, action, turn, receipts):
    linked = repo.base / 'linked'
    payload = f'{action}-{turn}\n'.encode()
    if action in ('add', 'stash'):
        (linked / 'one').write_bytes(payload)
    if action == 'rebase':
        blob = repo.git('hash-object -w --stdin', payload)
        tree = repo.git('mktree', b'100644 blob ' + blob + b'\tbase\n')
        repo.onto = repo.git('commit-tree ' + tree.decode() + ' -p ' + repo.onto, payload).decode()
        command = 'rebase ' + repo.onto
    elif action == 'fetch':
        remote = repo.base / 'remote'
        (remote / 'source').write_bytes(payload)
        repo.git('add source', cwd=remote)
        repo.git('commit -qm source', cwd=remote)
        command = 'fetch --no-tags ../remote main:refs/remotes/source/main'
    else:
        command = {'add': 'add one', 'commit': f'commit --allow-empty -qm linked-{turn}',
                   'stash': 'stash push -q -m linked'}[action]
    result = repo.run(command, exe=writer, cwd=linked)
    check(not result.returncode, (command, result.returncode, result.stderr[:400]))
    ref = {'add': ':one', 'stash': 'refs/stash', 'fetch': 'refs/remotes/source/main'}.get(action, 'HEAD')
    tip = repo.git('rev-parse --verify ' + ref, cwd=linked)
    check(tip not in receipts, ('writer did not advance', action, tip))
    if action == 'add':
        check(repo.git('show :one', cwd=linked) == payload.rstrip(), 'wrong staged contents')
        receipts.add(tip)
    else:
        if action == 'rebase':
            check(repo.git('rev-parse HEAD^', cwd=linked).decode() == repo.onto, 'wrong rebase parent')
        if action == 'fetch':
            check(repo.git('rev-parse HEAD', cwd=remote) == tip, 'wrong fetched tip')
        if action == 'stash':
            check(repo.git('show refs/stash:one') == payload.rstrip(), 'wrong stash contents')
        receipts.update(repo.git('rev-list --objects --no-object-names ' + tip.decode()).splitlines())


def check_stops(expected, stops):
    for path in expected | stops.keys():
        check(stops.get(path) == ['before', 'after'], ('missed object stop', path, stops.get(path)))


def check_contention(repo, peer, loose):
    # This lock belongs to a live collector paused before deleting the duplicate.
    lock = repo.dot / 'objects/maintenance.lock'

    def snapshot():
        files = {}
        for path in (lock, loose, *repo.packs.iterdir()):
            st = path.lstat()
            files[path] = st.st_dev, st.st_ino, st.st_ctime_ns, st.st_size
        return files, lock.read_bytes()

    before = snapshot()
    command = '-c maintenance.loose-objects.auto=-1 maintenance run --no-detach --task=loose-objects '
    for flags in ('--quiet', '--no-quiet', '--auto --no-quiet'):
        result = repo.run(command + flags, exe=peer, cwd=repo.base / 'linked')
        check(not result.returncode and not result.stdout, ('contending maintenance failed', flags, result.stderr))
        if flags == '--no-quiet':
            check(b'objects/maintenance' in result.stderr and b'skipping maintenance' in result.stderr,
                  ('missing lock warning', result.stderr))
        else:
            check(not result.stderr, ('unexpected lock warning', result.stderr))
        check(snapshot() == before, ('contender changed live collector state', flags))
    print('PASS live maintenance contention', peer.name, 'quiet, explicit, auto', flush=True)


def scenario(base, trace, algorithm, table, collector, action, native):
    tool, writer = (FORI, GIT) if native else (GIT, FORI)
    repo = Repo(base, tool, trace, table, algorithm=algorithm)
    repo.algorithm = algorithm
    repo.git('repack -ad')
    repo.onto = repo.b
    repo.git('worktree add -q -b linked ../linked')
    if action == 'rebase':
        (base / 'linked/topic').write_bytes(b'topic')
        repo.git('-C ../linked add topic')
        repo.git('-C ../linked commit -qm topic')
    if action == 'fetch':
        repo.git('clone -q --no-local . ../remote')
    # Retire a real old pack and a reachable duplicate, not just temporary files.
    repo.commit('three')
    oid = repo.oid('HEAD:one')
    loose = repo.dot / 'objects' / oid[:2] / oid[2:]
    loose.parent.mkdir(exist_ok=True)
    loose.write_bytes(zlib.compress(b'blob 4\0one\n'))
    if collector == 'prune':
        dead = repo.git('hash-object -w --stdin', b'expire').decode()
        os.utime(repo.dot / 'objects' / dead[:2] / dead[2:], (1000000000, 1000000000))
    objects = repo.dot / 'objects'
    expected = [loose]
    if collector == 'prune':
        expected.append(objects / dead[:2] / dead[2:])
    if collector in ('gc', 'repack'):
        expected = list(objects.glob('??/*')) + list(repo.packs.glob('pack-*'))
    expected = {str(p.relative_to(objects)) for p in expected}
    stops = {}
    gates = base / 'gates'
    gates.mkdir()
    env = dict(repo.env, **trace, OV_DELETE_DIR=str(gates))
    receipts = set(repo.git('rev-list --objects --all --no-object-names').splitlines())
    events = Counter()
    turns = 0
    with subprocess.Popen(argv(tool, COLLECT[collector]), cwd=repo.root, env=env, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, start_new_session=True) as process:
        try:
            deadline = time.monotonic() + TIMEOUT * 3
            while process.poll() is None:
                check(time.monotonic() < deadline, ('collector timeout', events))
                for marker in gates.iterdir():
                    phase = marker.name.split('-')[0]
                    # fori unlinks an unreachable object under the name it moved it aside to.
                    path = os.readlink(marker).replace('tmp_obj_fori_gone_', '')
                    kind = Path(path).suffix if re.search(r'pack/[^/]+\.(pack|idx|rev|bitmap|mtimes)$', path) else None
                    if re.search(r'(^|/)[0-9a-f]{2}/(?:[0-9a-f]{38}|[0-9a-f]{62})$', path):
                        kind = 'loose'
                    events[phase, kind or 'other'] += 1
                    verify(repo, receipts)
                    # Audit receipts at housekeeping unlinks too, but do not
                    # start a writer partway through a ref lock transaction.
                    if kind:
                        key = str(Path(*Path(path).parts[-2:]))
                        stops.setdefault(key, []).append(phase)
                        if collector == 'maintenance' and action == 'add' and phase == 'before' and key in expected:
                            check_contention(repo, writer, loose)
                        turns += 1
                        publish(repo, writer, action, turns, receipts)
                        verify(repo, receipts)
                    marker.unlink()
                time.sleep(.002)
            out, err = process.communicate(timeout=TIMEOUT)
            verify(repo, receipts)
            check(not process.returncode, (collector, process.returncode, out[:200], err[:400], events))
        finally:
            if process.poll() is None:
                os.killpg(process.pid, 9)
    check_stops(expected, stops)
    if collector == 'maintenance':
        check(not os.path.lexists(repo.dot / 'objects/maintenance.lock'), 'collector left a lock')
    check(events['after', 'loose'] and not loose.exists(), ('missed duplicate', events))
    for (phase, kind), count in events.items():
        if phase == 'before':
            check(events['after', kind] == count, ('unpaired deletion', events))
    if collector == 'prune':
        check(not (repo.dot / 'objects' / dead[:2] / dead[2:]).exists(), 'missed expiry')
    if collector in ('gc', 'repack'):
        check(events['after', '.pack'] and events['after', '.idx'], ('missed retirement', events))
    verify(repo, receipts)
    repo.git('fsck --full --strict --no-dangling')
    print('PASS', 'fori/git' if native else 'git/fori', collector, action, 'receipts', len(receipts),
          'before+after', {k: n for (p, k), n in events.items() if p == 'after'}, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--collector', choices=COLLECT)
    parser.add_argument('--writer', choices=WRITE)
    parser.add_argument('--kind', default='sha1-files', choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--role', choices=['collector', 'writer'])
    args = parser.parse_args()
    algorithm, refs = args.kind.split('-')
    with TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        trace = build_trace(base)
        for exe in (GIT, FORI):
            require_dynamic(exe, trace, base)
        for phases in (None, ['before'], ['after']):
            try:
                stops = {'one': ['before', 'after']}
                if phases:
                    stops['two'] = phases
                check_stops({'one', 'two'}, stops)
            except AssertionError as error:
                check('missed object stop' in str(error), error)
            else:
                raise AssertionError('missing stop went undetected')
        print('PASS negative: detected missed before, after and both stops', flush=True)
        control = Repo(base / 'control', FORI, trace, refs == 'reftable', algorithm=algorithm)
        missing = control.git('hash-object --stdin', b'not installed')
        try:
            verify(control, {missing})
        except AssertionError as error:
            check('missing receipt' in str(error), error)
            print('PASS negative: detected missing acknowledged object', flush=True)
        else:
            raise AssertionError('missing object went undetected')
        for collector in ([args.collector] if args.collector else COLLECT):
            for writer in ([args.writer] if args.writer else WRITE):
                for native in ([args.role == 'collector'] if args.role else [True, False]):
                    scenario(base / f'{collector}-{writer}-{native}', trace, algorithm, refs == 'reftable', collector, writer, native)


if __name__ == '__main__':
    main()
