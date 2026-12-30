"""Check backup log policies separately from ordinary loose filter-branch sites."""
from contextlib import ExitStack, redirect_stdout
import errno
from io import StringIO
import os
from pathlib import Path
from tempfile import TemporaryDirectory

import filter_files as files
import io_errors
import overlap
import writers


def reject(check, *args):
    try:
        check(*args)
    except RuntimeError:
        return
    raise AssertionError(('accepted damaged loose filter receipt', check.__name__))


def fixture(seed, base, policy):
    r = overlap.Repo(base, overlap.FORI, {}, False, seed=seed)
    cmd, _ = writers.prepare(r, 'filter-branch')
    r.git('branch keep-tip')
    if policy == 'always':
        r.git('config core.logAllRefUpdates always')
    elif policy == 'existing':
        backup_log = r.dot/'logs'/files.BACKUP
        backup_log.parent.mkdir(parents=True)
        backup_log.write_bytes((r.dot/'logs'/files.TOPIC).read_bytes())
    elif policy == 'packed':
        r.git('pack-refs --all')
    return r, cmd


def oracle(seed, base, policy, algorithm):
    # Compare the two successful ref updates from Git's filter script, not its index refresh.
    r, _ = fixture(seed, base, policy)
    with ExitStack() as stack:
        rewrite = files.Rewrite(r, algorithm, stack, policy)
        old = r.oid(files.TOPIC)
        r.git(f'update-ref -m "filter-branch: rewrite" {files.TOPIC} HEAD {old}')
        r.git(f'update-ref -m "filter-branch: backup" {files.BACKUP} {old}')
        rewrite.check(True)
        return rewrite.clean


def damage(seed, base, algorithm):
    r, _ = fixture(seed, base, 'normal')
    with ExitStack() as stack:
        rewrite = files.Rewrite(r, algorithm, stack)
        rewrite.check(False)
        original = r.dot/'refs/original'
        original.mkdir()
        reject(rewrite.check, False)
        original.rmdir()
        topic = r.dot/files.TOPIC
        alias = base.parent/'alias'
        os.link(topic, alias)
        reject(rewrite.check, False)
        alias.unlink()
        rewrite.check(False)
        replacement = r.dot/'new'
        replacement.write_bytes(topic.read_bytes())
        replacement.chmod(topic.stat().st_mode)
        replacement.replace(topic)
        reject(rewrite.check, False)
    print('rejected directory residue, unlisted alias and identical topic substitution', algorithm)


def controls(seed, base, policy, algorithm, trace):
    expected = oracle(seed, base/'git', policy, algorithm)
    if overlap.FORI == overlap.GIT:
        print('verified Git filter updates', algorithm, policy)
        return
    r, cmd = fixture(seed, base/'clean', policy)
    args = overlap.argv(r.exe, cmd)
    with ExitStack() as stack:
        rewrite = files.Rewrite(r, algorithm, stack, policy)
        result, events = io_errors.run(trace, r.base, r.root, args, r.env, b'', None, 'filter-branch')
        files.inventory(events, policy)
        rewrite.success(result)
        if rewrite.clean != expected:
            raise RuntimeError(('clean loose filter differs from Git updates', policy))
        for i, (op, n, path) in enumerate(events):
            for replacement in ([], [events[i]]*2, [(op, n+1, path)], [('rename', n, '.git/' + files.BACKUP)]):
                reject(files.inventory, events[:i] + replacement + events[i+1:], policy)
        # A visible tip does not prove the ordered logs or the backup bytes.
        log = r.dot/'logs'/files.TOPIC
        log.write_bytes(log.read_bytes() + log.read_bytes().splitlines(keepends=True)[-1])
        reject(rewrite.check, True)

    # The first six draft operations are covered by the ordinary fixture. Exercise
    # every additional log operation, both publication points and persistent writes.
    count = 0
    for event in events[6:]:
        for error, full in [(errno.EIO, False), (errno.ENOSPC, event[0] == 'write')]:
            site = *event, error
            r, cmd = fixture(seed, base/str(count), policy)
            with ExitStack() as stack:
                rewrite = files.Rewrite(r, algorithm, stack, policy)
                result, observed = io_errors.run(trace, r.base, r.root, args, r.env, b'', site, 'filter-branch', full=full)
                writers.check_locks(r)
                with redirect_stdout(StringIO()):
                    rewrite.failed(result, site, observed)
                reject(files.interrupted, observed[:-1], site, policy)
                reject(files.interrupted, observed + [event], site, policy)
                retry = r.run(cmd, exe=r.exe)
                rewrite.success(retry)
                writers.check_locks(r)
                r.git('fsck --full --strict')
                if rewrite.clean != expected:
                    raise RuntimeError(('loose retry differs from Git updates', policy, site))
            count += 1
    print('verified loose filter recovery', algorithm, policy, count, flush=True)


if __name__ == '__main__':
    with TemporaryDirectory() as td:
        root = Path(td).resolve()
        trace = overlap.build_trace(root, io_errors=True)
        for algorithm in ('sha1', 'sha256'):
            seed = overlap.Repo(root/algorithm/'seed', overlap.GIT, {}, False, algorithm=algorithm)
            damage(seed, root/algorithm/'damage', algorithm)
            for policy in ('normal', 'always', 'existing', 'packed'):
                controls(seed, root/algorithm/policy, policy, algorithm, trace)
