"""Check path and collector stops with and without the errno interposer."""
from contextlib import ExitStack
import errno
import os
from pathlib import Path
import shutil
from tempfile import TemporaryDirectory

import io_errors
import module_retirement
import names_pairs
import writers
from commit_drafts import check_messages
from compaction_gate import check_compaction
from config_drafts import check_config_drafts
from draft_creation import check_drafts
from graft_retirement import check_grafts
from hook_indexes import check_hook_indexes
from index_preimages import check_indexes
from install_collisions import check_collisions
from journal_locks import check_journals
from lock_commits import check_lock_commits
from marker_reservations import check_reservations
from migration_drafts import check_migration_drafts
from migration_switch import check_switch
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from path_overlap import trial
from publication_drafts import check_publication_drafts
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


def object_retirement(base, trace, writer):
    clean = Repo(base/'clean', FORI, trace, False)
    cmd, data = prepare(clean, writer)
    result, events = io_errors.run(trace, clean.base, clean.root, argv(FORI, cmd), clean.env, data, None, writer)
    check(not result.returncode and not module_retirement.transactions(clean), result)
    writers.check_child(clean)
    writers.check_publication(clean, writer)
    if FORI == GIT:
        # Git publishes a loose blob without the native private transaction directory.
        check(not any(module_retirement.selected(writer, op, path) for op, _, path in events), events)
        print('PASS Git removal baseline', writer)
        return
    expected = clean.git('ls-files -s -z')
    sites = module_retirement.inventory(writer, events)
    for bad in (sites[:1], sites[1:], sites[::-1], sites*2):
        try:
            module_retirement.inventory(writer, bad)
        except RuntimeError:
            continue
        raise AssertionError(('accepted wrong object retirement plan', bad))
    for event in sites:
        for error in io_errors.ERRORS:
            site = (*event, error)
            r = Repo(base/f'{event[0]}-{error}', FORI, trace, False)
            cmd, data = prepare(r, writer)
            removal = module_retirement.Removal(r, writer, site)
            peer = r.dot/'info/exclude.lock'
            peer.parent.mkdir(exist_ok=True)
            with ExitStack() as stack:
                with peer.open('xb') as held:
                    held.write(b'peer')
                    held.flush()
                    result, _ = io_errors.run(trace, r.base, r.root, argv(FORI, cmd), r.env, data, site, writer)
                    check(os.path.samestat(os.fstat(held.fileno()), peer.lstat()) and peer.read_bytes() == b'peer', site)
                    peer.unlink()
                records = list(io_errors.records(r.base/'io.log', r.root))
                removal.failed(result, records, stack)
                if removal.directory and error == errno.EIO:
                    directory_controls(removal)
                retry = r.run(cmd, data, exe=FORI)
                removal.retried(retry)
                check(r.git('ls-files -s -z') == expected, ('different retry index', writer, site))
                print('injected', event[0], Path(event[2]).name, 'exit', result.returncode,
                      writer, errno.errorcode[error], 'peer preserved, retry', retry.returncode)


def directory_controls(removal):
    path, _ = removal.directory
    saved = removal.r.base/'saved-directory'
    def reject():
        try:
            removal.check_directory()
        except RuntimeError:
            return
        raise AssertionError('accepted damaged private directory receipt')
    (path/'unexpected').touch()
    reject()
    (path/'unexpected').unlink()
    path.chmod(0o755)
    reject()
    path.chmod(0o700)
    path.rename(saved)
    reject()
    path.mkdir(mode=0o700)
    reject()
    path.rmdir()
    path.symlink_to(saved)
    reject()
    path.unlink()
    saved.rename(path)
    removal.check_directory()
    print('PASS rejected damaged object directory receipts', removal.writer, 5)


def injections(base, trace):
    for writer in module_retirement.WRITERS:
        object_retirement(base/writer, trace, writer)
    for op, leaf in (('unlink', 'one'), ('rename', '.gitmodules')):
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
        check_drafts(base / 'drafts', trace)
        check_collisions(base / 'install-collisions', trace)
        check_publication_drafts(base / 'publication-drafts', trace)
        check_lock_commits(base / 'direct-commits', trace)
        check_config_drafts(base / 'config-drafts', trace)
        check_migration_drafts(base / 'migration-drafts', trace)
        check_switch(base / 'migration-switch', trace)
        check_messages(base / 'messages', trace)
        check_indexes(base / 'index', trace)
        check_hook_indexes(base / 'hook-indexes')
        check_grafts(base / 'grafts', trace)
        check_journals(base / 'journals', trace)
        check_reservations(base / 'markers', trace)
        for algorithm in ('sha1', 'sha256'):
            check_compaction(base / 'compaction' / algorithm, trace, algorithm)
