"""FORI_GIT=... FORI=... python3 sequence_stash.py [sha1-files]"""
import errno
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

import io_errors
import overlap
from run import Repo
from scenarios.sequence import divergence


def check(base, trace, kind, pull):
    r = Repo(base, overlap.GIT, kind)
    divergence(r, False)
    r.write('file', b'local edit\n')
    args = (['pull', '--rebase', '--autostash', '.', 'topic'] if pull else
            ['rebase', '--autostash', 'topic'])
    journal = r.root/'.git/rebase-merge'
    receipt = journal/'autostash'
    seed = shutil.copytree(r.root, base/'seed')

    def reset():
        shutil.rmtree(r.root)
        shutil.copytree(seed, r.root)
        if (base/'injected').exists():
            (base/'injected').rmdir()

    def trial(site=None):
        reset()
        return io_errors.run(trace, base, r.root, [overlap.FORI, *args], r.env, b'', site, 'rebase-auto')

    def advice(code, err):
        assert code and err.count(b'rebase-merge/autostash') == 1, err
        assert err.count(b'git stash apply') == 1, err
        assert r.setup('show', receipt.read_text().strip()+':file') == b'local edit\n'

    baseline, events = trial()
    assert not baseline.returncode and not journal.exists(), baseline.stderr
    writes = [e for e in events if e[0] == 'write']
    first = next(e for e in writes if e[2] == '.git/rebase-merge/autostash.lock')
    head = next(n for _, n, path in writes if n > first[1] and
                path in ('.git/logs/HEAD', '.git/reftable/tables.list.lock'))
    for change in ('replace', 'populate'):
        reset()
        hit, go, log = base/change, base/(change+'-go'), base/(change+'-log')
        log.touch()
        env = dict(r.env, **trace, OV_OP='after-create', OV_PATH='rebase-merge/autostash.lock',
                   OV_HIT=str(hit), OV_GO=str(go), OV_IO_LOG=str(log), OV_IO_HIT=str(base/'injected'),
                   OV_IO_NTH=str(first[1]), OV_IO_OP='write', OV_IO_ERR=str(errno.ENOSPC))
        with subprocess.Popen([overlap.FORI, *args], cwd=r.root, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as child:
            try:
                deadline = time.monotonic()+10
                while not hit.is_dir():
                    assert child.poll() is None and time.monotonic() < deadline, change
                    time.sleep(.01)
                if change == 'replace':
                    journal.rename(base/'moved')
                    journal.mkdir()
                else:
                    (journal/'foreign.lock').touch()
                identity = journal.stat()
            finally:
                go.touch()
            _, err = child.communicate(timeout=15)
        assert child.returncode == 128 and (base/'injected').is_dir(), err
        assert journal.stat().st_ino == identity.st_ino
        assert sorted(p.name for p in journal.iterdir()) == ([] if change == 'replace' else ['foreign.lock'])
        print(args[0], change, 'preserved')
    for site in writes[first[1]-1:]:
        p, _ = trial((*site, errno.EIO))
        if site == first:
            assert p.returncode and not journal.exists() and (r.root/'file').read_bytes() == b'local edit\n'
            retry, _, err = r.call(overlap.FORI, args)
            assert not retry and not journal.exists() and (r.root/'file').read_bytes() == b'local edit\n', err
            journal.mkdir()
            assert r.call(overlap.FORI, args)[0] and journal.is_dir()
            outcome = 'retry OK; existing retained'
        elif receipt.exists():
            advice(p.returncode, p.stderr)
            retry, _, err = r.call(overlap.FORI, args)
            advice(retry, err)
            outcome = 'receipt verified; advice once on failure and retry'
        else:
            assert site[1] < head or not p.returncode, (site, p.stderr)
            assert (r.root/'file').read_bytes() == b'local edit\n' and b'git stash apply' not in p.stderr, p.stderr
            outcome = 'edit present'
        print(args[0], site[1], site[2], p.returncode, outcome, flush=True)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        trace = overlap.build_trace(root, io_errors=True)
        overlap.require_dynamic(overlap.FORI, trace, root)
        for pull in (False, True):
            check(root/str(pull), trace, sys.argv[1] if len(sys.argv) > 1 else 'sha1-files', pull)
