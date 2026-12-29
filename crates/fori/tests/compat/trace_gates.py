"""Check path and collector stops with and without the errno interposer."""
import errno
from pathlib import Path
from tempfile import TemporaryDirectory

import io_errors
from overlap import FORI, GIT, Repo, argv, build_trace, check, require_dynamic
from path_overlap import trial
from upkeep_linked import scenario
from writers import prepare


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
            for native in (False, True):
                scenario(base / f'linked-{native}', trace, 'sha1', False, 'prune', 'commit', native)
        injections(base, trace)
