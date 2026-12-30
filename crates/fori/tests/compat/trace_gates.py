"""Check path and collector stops with and without the errno interposer."""
import errno
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

import io_errors
import names_pairs
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from path_overlap import trial
from upkeep_linked import scenario
from writers import prepare


def rebase_receipts(base, trace, table, algorithm):
    # A real Git/Git run supplies the positive image. Damage one fact at a time
    # so that a clean status or a matching object ID cannot mask a lost peer.
    original = names_pairs.seed(base / 'seed', trace, table, algorithm)
    r = Repo(base / 'case', GIT, trace, table, seed=original)
    incoming = original.git('-C ../source rev-parse HEAD').decode()
    receipt = names_pairs.RebaseReceipt(r, 138, incoming)
    status = r.overlap('rebase change', 'after-create index.lock', 'pull -q --ff-only origin main',
                       held=['index.lock'], failed_peer=receipt.failed_peer, success=(True, False))
    check(not r.errors, r.errors)
    receipt.verify(status)
    saved = shutil.copytree(r.root, base / 'saved')
    cases = [
        ('HEAD', lambda: r.git('update-ref HEAD topic')),
        ('symbolic', lambda: r.git('symbolic-ref HEAD refs/heads/change')),
        ('ORIG_HEAD', lambda: r.git('update-ref ORIG_HEAD change')),
        ('ORIG_HEAD', lambda: r.git('symbolic-ref ORIG_HEAD refs/heads/topic')),
        ('index', lambda: r.git('update-index --force-remove picked')),
        ('worktree', lambda: (r.root / 'picked').write_bytes(b'edited\n')),
        ('refs', lambda: r.git('update-ref -d refs/remotes/origin/main')),
        ('HEAD log', lambda: r.git('reflog delete HEAD@{0}')),
        ('main log', lambda: r.git('reflog delete refs/heads/main@{0}')),
        ('tracking log', lambda: r.git('reflog delete refs/remotes/origin/main@{0}')),
        ('FETCH_HEAD', lambda: (r.dot / 'FETCH_HEAD').write_text(incoming + '\t\twrong source\n')),
        ('locks', lambda: (r.dot / 'index.lock').touch()),
        ('no journal', lambda: (r.dot / 'rebase-merge').mkdir()),
        ('status', lambda: None),
    ]
    for key, damage in cases:
        damage()
        try:
            receipt.verify((128, 1) if key == 'status' else status)
        except AssertionError as error:
            detail = error.args[0]
            check(detail[0] == 'rebase receipt' and key in detail[1], (key, detail))
        else:
            raise AssertionError(('accepted damaged rebase receipt', key))
        shutil.rmtree(r.root)
        shutil.copytree(saved, r.root)
    receipt.verify(status)
    print('PASS rejected damaged rebase receipts', algorithm, 'reftable' if table else 'files', len(cases))


def injections(base, trace):
    # The path driver uses unlinkat on child files and rmdir for staging directories.
    for op, leaf in (('unlink', 'one'), ('rmdir', 'tmp_objdir'), ('rename', '.gitmodules')):
        site = None
        for inject in (False, True):
            r = Repo(base / f'{op}-{inject}', FORI, trace, False)
            cmd, data = prepare(r, 'module-rm-populated')
            result, events = io_errors.run(trace, r.base, r.root, argv(FORI, cmd), dict(r.env, OV_IO_UNLINK='1'),
                                           data, site, 'module-rm-populated')
            if not inject:
                check(not result.returncode, result)
                matches = [e for e in events if e[0] == op and Path(e[2]).name == leaf]
                check(len(matches) == 1, (op, events))
                site = (*matches[0], errno.EIO)
            else:
                if op == 'rmdir':
                    # The retired temporary directory is best-effort cleanup.
                    check(not result.returncode and list((r.dot / 'objects').glob('tmp_objdir-*')), result)
                else:
                    check(result.returncode and b'Input/output error' in result.stderr, result)
                print('injected', op, leaf, 'exit', result.returncode)


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        seed = Repo(root / 'seed', GIT, {}, False)
        baseline = {}
        for errors in (False, True):
            base = root / str(errors)
            base.mkdir()
            trace = build_trace(base, io_errors=errors)
            for tool in (GIT, FORI):
                require_dynamic(tool, trace, base)
                for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
                    events = trial(base / tool.name / writer, trace, seed, writer, tool, False)
                    # Compare the ordered stops, not process-specific temporary names.
                    phases = [phase for phase, _ in events]
                    check({'rename-before', 'rename-after'} <= set(phases), events)
                    if writer.startswith('module-rm'):
                        check({'before', 'after', 'rmdir-before', 'rmdir-after'} <= set(phases), events)
                    if errors:
                        check(phases == baseline[tool, writer], (tool, writer, phases))
                    baseline[tool, writer] = phases
                    print('PASS', tool.name, writer, 'IO_ERRORS', errors)
            if not errors:
                for table, algorithm in ((False, 'sha1'), (True, 'sha256')):
                    rebase_receipts(base / 'rebase' / algorithm, trace, table, algorithm)
            for native in (False, True):
                scenario(base / f'linked-{native}', trace, 'sha1', False, 'prune', 'commit', native)
        injections(base, trace)
