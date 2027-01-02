"""Stop private blob workers and their serial publisher on disposable copies."""
import argparse
import errno
import os
from pathlib import Path
import signal
import subprocess as sp
import tempfile

import overlap


COMMANDS = ('add -A', 'commit -qam batch', 'stash push -q -m batch')


def receipt(repo):
    repo.git('fsck --full --strict')
    refs = repo.git('show-ref')
    stash = b' refs/stash' in refs
    edits = [f'change {i % 127}'.encode() for i in range(128)]
    for tree in (['', 'HEAD', 'refs/stash'] if stash else ['', 'HEAD']):
        names = ''.join(f'{tree}:p{i:03}\n' for i in range(128))
        rows = repo.git('cat-file --batch', names.encode()).splitlines()
        assert len(rows[::3]) == 128 and all(row.split()[1] == b'blob' for row in rows[::3])
        assert rows[1::3] == edits or (tree != 'refs/stash' and rows[1::3] == [b'original'] * 128)
    if not stash:
        assert all((repo.root/f'p{i:03}').read_bytes() == data+b'\n' for i, data in enumerate(edits))
    return repo.git('ls-files -s'), refs, repo.git('status --porcelain=v2 -z')


def worker_slots(seed, command, trace):
    """The threads that create objects, from a trace of the uninterrupted command."""
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        repo = overlap.Repo(base, overlap.FORI, trace, False, seed)
        log = base/'events'
        log.touch()
        env = dict(repo.env, **trace, OV_IO_LOG=str(log), OV_IO_CREATE='1', OV_IO_SLOTS='1', OV_IO_WORKER='0',
                   OV_IO_OP='create', OV_IO_NTH=str(1 << 30), OV_IO_HIT=str(base/'hit'))
        sp.run(overlap.argv(repo.exe, command), env=env, cwd=repo.root, capture_output=True, timeout=60, check=True)
        rows = log.read_bytes()
    slots = {int(rows[i:i+1024].rstrip(b'\0').split()[-1]) for i in range(0, len(rows), 1024)}
    assert slots == set(range(1, len(slots)+1)) and slots, (command, slots)
    return len(slots)


def trial(seed, command, site, trace, volume):
    with tempfile.TemporaryDirectory(dir=volume) as tmp:
        base = Path(tmp).resolve()
        repo = overlap.Repo(base, overlap.FORI, trace, False, seed)
        args = overlap.argv(repo.exe, command)
        if site == 'volume':
            import full_volume
            full_volume.run_full(base, repo.root, args, repo.env, b'')
        elif site in ('gc', 'gc-first', 'gc-private'):
            # Stop before the first or last new link, with and without an
            # unreachable loose hit. Earlier links face immediate pruning.
            ids = repo.git('hash-object ' + ' '.join(f'p{i:03}' for i in range(128))).splitlines()
            old = repo.git('hash-object -w p000') if site != 'gc-private' else None
            select = min if site == 'gc-first' else max
            leaf = select(set(ids) - {old})[2:].decode()
            # Prune compares whole seconds. Do not let equal timestamps hide the race.
            repo.upstream = Path('sh')
            code, _ = repo.overlap(command, 'before-exclusive ' + leaf, ['-c', 'sleep 2; exec "$0" gc --prune=now', overlap.GIT],
                                   pause_candidate=True, success=(None, True))
            print('writer/collector exits', repo.detail)
            assert not repo.errors, repo.errors
            if code:
                assert repo.git('ls-files -s') == seed.git('ls-files -s') and repo.oid() == seed.oid()
                assert repo.run('rev-parse --verify refs/stash').returncode
            else:
                oracle = overlap.Repo(base/'oracle', overlap.GIT, {}, False, seed)
                oracle.run(command).check_returncode()
                assert receipt(repo) == receipt(oracle)
                return
        elif site == 'duplicate':
            repo.run(command, exe=repo.exe).check_returncode()
            seed.run(command).check_returncode()
            assert receipt(seed) == receipt(repo)
            return
        else:
            op, worker, mode = site
            hit, log = base/'hit', base/'events'
            log.touch()
            env = dict(repo.env, **trace, OV_IO_LOG=str(log), OV_IO_CREATE='1', OV_IO_REDACT='1', OV_IO_HIT=str(hit),
                       OV_IO_ERR=str(errno.ENOSPC if mode == 'full' else errno.EIO), OV_IO_OP=op, OV_IO_NTH='1')
            if op == 'object':
                # One known blob from each input chunk. Only the publisher renames it into place.
                env['OV_IO_OP'] = 'rename'
                env['OV_IO_LEAF'] = repo.git(f'hash-object p{worker:03}')[2:].decode()
            elif op == 'rename':
                env['OV_IO_LEAF'] = str(repo.dot / worker)
            else:
                env['OV_IO_WORKER'] = str(worker)
            if mode == 'kill':
                env['OV_IO_KILL'] = '1'
            if mode == 'full':
                env['OV_IO_FULL'] = '1'
            result = sp.run(args, env=env, cwd=repo.root, capture_output=True, timeout=60)
            assert hit.is_dir() and log.stat().st_size, (command, site, result.stderr[:200])
            assert (result.returncode == -signal.SIGKILL if mode == 'kill' else result.returncode in (1, 128)), (
                command, site, result.returncode, result.stderr[:200])
        receipt(repo)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--volume', type=Path)
    parser.add_argument('--only', choices=['add', 'commit', 'stash'])
    parser.add_argument('--site', help='single site, e.g. write:2:kill or gc')
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        trace = overlap.build_trace(root, io_errors=True)
        overlap.require_dynamic(overlap.FORI, trace, root)
        for command in COMMANDS:
            if opts.only and not command.startswith(opts.only):
                continue
            seed = overlap.Repo(root/command.split()[0], overlap.FORI, {}, False, algorithm='sha1')
            for i in range(128):
                (seed.root/f'p{i:03}').write_text('original\n')
            seed.git('add -A')
            seed.git('commit -qm seed')
            for i in range(128):
                (seed.root/f'p{i:03}').write_text(f'change {i % 127}\n')
            workers = min(4, len(os.sched_getaffinity(0)) if hasattr(os, 'sched_getaffinity') else os.cpu_count())
            assert workers >= 2
            chunk = (128 + workers - 1) // workers
            sites = [(op, n, mode) for mode in ('error', 'kill')
                     for n in range(1, worker_slots(seed, command, trace) + 1)
                     for op in ('create', 'write', 'close')]
            sites.extend(('object', i+1, mode) for mode in ('error', 'kill') for i in range(0, 128, chunk))
            targets = {'add': ['index'], 'commit': ['refs/heads/main', 'index'], 'stash': ['refs/stash', 'index']}
            sites.extend(('rename', target, mode) for target in targets[command.split()[0]] for mode in ('error', 'kill'))
            sites.extend([('write', 0, 'full'), 'gc-first', 'gc', 'gc-private', 'duplicate'])
            if opts.volume:
                sites.insert(0, 'volume')
            passed = 0
            for site in sites:
                name = site if isinstance(site, str) else ':'.join(map(str, site))
                if not opts.site or name == opts.site:
                    trial(seed, command, site, trace, opts.volume)
                    print('PASS', command.split()[0], name, flush=True)
                    passed += 1
            assert passed


if __name__ == '__main__':
    main()
