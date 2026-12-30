"""Compare isolated maintenance registration and interrupt config publication."""
import argparse
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, build_trace, check, require_dynamic
from upkeep_faults import private_stamp


REGISTER = 'maintenance register --config-file=.git/registry'
REMOVE = 'maintenance unregister --config-file=.git/registry'


def fixture(base, seed, tool, trace=None):
    r = Repo(base, tool, trace or {}, False, seed)
    r.env.update(GIT_CONFIG_COUNT='0', GIT_CONFIG_GLOBAL=str(base / 'global'))
    return r, r.dot / 'config', r.dot / 'registry'


def compare(base, seed, tool, case):
    r, local, registry = fixture(base, seed, tool)
    commands = [REGISTER]
    expected = [0]
    if case in ('duplicate', 'identical', 'strategies'):
        key = 'maintenance.strategy' if case == 'strategies' else 'maintenance.auto'
        values = ('gc', 'geometric') if case == 'strategies' else ('true', 'false' if case == 'duplicate' else 'true')
        for value in values:
            r.git(['config', '--add', key, value])
        if case != 'strategies':
            expected = [128]
    elif case in ('included', 'global'):
        path = base / 'global'
        if case == 'included':
            r.git('config include.path more')
            path = r.dot / 'more'
        path.write_text('[maintenance]\n auto = true\n strategy = gc\n')
    elif case == 'bare-keys':
        with local.open('ab') as f:
            f.write(b'[maintenance]\n auto\n strategy\n')
    elif case in ('local', 'alias'):
        name = 'config' if case == 'local' else '../.git/config'
        commands = [REGISTER.replace('registry', name)] * 2 + [REMOVE.replace('registry', name)]
        expected = [0, 0, 0]
    elif case == 'loaded':
        r.git(['config', 'maintenance.repo', str(r.root)])
        registry.mkdir()
    elif case == 'reset':
        commands = [REGISTER + ' --no-config-file', REMOVE + ' --no-config-file', REMOVE + ' -ff',
                    REMOVE + ' --force --no-force']
        expected = [0, 0, 0, 128]
    elif case == 'custom':
        registry.write_text('[maintenance]\n repo = other\n')
        commands = [REGISTER, REGISTER, REMOVE, REMOVE, REMOVE + ' -f']
        expected = [0, 0, 0, 128, 0]
    else:
        raise AssertionError(case)

    def image():
        return {p.name: private_stamp(p) for p in (local, registry, base / 'global', r.dot / 'more') if p.is_file()}

    rows = []
    for cmd, status in zip(commands, expected, strict=True):
        before = image()
        result = r.run(cmd, exe=tool)
        check(result.returncode == status and not result.stdout, (case, cmd, result.returncode))
        after = image()
        if status:
            check(before == after, (case, 'config changed on refusal'))
        rows.append({name: stamp[-1].replace(os.fsencode(r.root), b'<root>') for name, stamp in after.items()})
    check(not list(r.dot.glob('*.lock')) and not (base / 'global.lock').exists(), case)
    return rows


def preflight(base, seed):
    for case in ('invalid', 'directory', 'link', 'config.lock', 'registry.lock'):
        r, local, registry = fixture(base / case, seed, FORI)
        before = private_stamp(local)
        if case == 'invalid':
            registry.write_bytes(b'[broken\n')
        elif case == 'directory':
            registry.mkdir()
        elif case == 'link':
            registry.symlink_to('missing')
        else:
            (r.dot / case).write_bytes(b'peer')
        held = {p: private_stamp(p) for p in r.dot.glob('*.lock')}
        result = r.run(REGISTER, exe=FORI)
        check(result.returncode == 128 and not result.stdout, case)
        check(held == {p: private_stamp(p) for p in r.dot.glob('*.lock')}, case)
        if case == 'registry.lock':
            check(b'local maintenance settings updated' in result.stderr and not registry.exists(), case)
            check(r.git('config maintenance.auto') == b'false' and r.git('config maintenance.strategy') == b'incremental', case)
        else:
            check(before == private_stamp(local) and not (r.dot / 'missing').exists(), case)
        if case == 'link':
            check(os.readlink(registry) == 'missing', case)
        elif case == 'invalid':
            check(registry.read_bytes() == b'[broken\n', case)
        elif case == 'directory':
            check(registry.is_dir(), case)
        else:
            (r.dot / case).unlink()
            check(not r.run(REGISTER, exe=FORI).returncode, case)
            check(r.git('config --file=.git/registry --get-all maintenance.repo') == os.fsencode(r.root), case)


def local_race(base, seed, trace, key):
    r, local, registry = fixture(base, seed, FORI, trace)
    registry.write_text('[other]\n key = keep\n')
    original = private_stamp(registry)
    saved = []
    value = 'true' if key == 'maintenance.auto' else 'gc'
    unrelated = key == 'other.key'
    status = r.overlap(REGISTER, 'open registry', ['config', key, value], pause_candidate=True,
                       receipt=lambda: saved.append(private_stamp(local)), success=(unrelated, True))
    check(not r.errors and status == (0 if unrelated else 128, 0), (key, status, r.errors))
    check(r.git(['config', '--get-all', key]) == value.encode(), key)
    if unrelated:
        check(r.git('config maintenance.auto') == b'false' and r.git('config maintenance.strategy') == b'incremental'
              and r.git('config --file=.git/registry maintenance.repo') == os.fsencode(r.root), key)
    else:
        check(saved == [private_stamp(local)] and original == private_stamp(registry)
              and b'config changed before updating' in r.gated_stderr, key)
    check(not list(r.dot.glob('*.lock')), key)


def registry_race(base, seed, trace, mode, change):
    r, local, registry = fixture(base, seed, FORI, trace)
    remove = mode == 'remove'
    peer = r.dot / 'peer'
    peer.write_text('[maintenance]\n repo = ' + str(r.root) + '\n')
    original = private_stamp(peer)
    if mode in ('existing', 'remove'):
        registry.write_bytes(peer.read_bytes())
    before = private_stamp(local)
    saved = []

    def switch():
        registry.unlink(missing_ok=True)
        if change in ('live', 'dangling'):
            registry.symlink_to('peer' if change == 'live' else 'missing')
        elif change != 'delete':
            registry.write_bytes(b'' if change == 'empty' else b'[other]\n key = new\n')
            saved.append(private_stamp(registry))

    gate = 'create registry.lock' if remove else 'rename /config'
    if mode == 'exclusive':
        gate = 'before-exclusive registry'
    status = r.overlap(REMOVE if remove else REGISTER, gate, 'rev-parse HEAD', pause_candidate=True,
                       receipt=switch, success=(False, True))
    check(not r.errors and status == (128, 0), (mode, change, status, r.errors))
    check(original == private_stamp(peer) and not (r.dot / 'missing').exists(), change)
    if change in ('live', 'dangling'):
        check(os.readlink(registry) == ('peer' if change == 'live' else 'missing'), change)
    elif change == 'delete':
        check(not os.path.lexists(registry), change)
    else:
        check(saved == [private_stamp(registry)], change)
    if remove:
        check(before == private_stamp(local), change)
    else:
        check(b'local maintenance settings updated; registry update failed' in r.gated_stderr, change)
        check(r.git('config maintenance.auto') == b'false' and r.git('config maintenance.strategy') == b'incremental', change)
    check(not list(r.dot.glob('*.lock')), (mode, change))


def run(base, kind, native):
    algorithm, backend = kind.split('-')
    seed = Repo(base / 'seed', GIT, {}, backend == 'reftable', algorithm=algorithm)
    count = 0
    for case in ('duplicate', 'identical', 'strategies', 'included', 'global', 'bare-keys', 'local', 'alias', 'loaded',
                 'reset', 'custom'):
        pair = base / 'pairs' / case
        expected = compare(pair / 'reference', seed, GIT, case)
        check(compare(pair / 'candidate', seed, FORI, case) == expected, (case, 'config bytes'))
        count += len(expected)
    print('PASS', kind, count, 'registration comparisons')
    if native:
        preflight(base / 'preflight', seed)
        print('PASS', kind, 'three preflight refusals and two lock retries')
        trace = build_trace(base)
        require_dynamic(FORI, trace, base)
        for key in ('maintenance.auto', 'maintenance.strategy', 'maintenance.repo', 'other.key'):
            local_race(base / key, seed, trace, key)
        print('PASS', kind, 'three guarded local keys and unrelated edit')
        count = 0
        for mode in ('existing', 'absent', 'exclusive', 'remove'):
            for change in ('live', 'dangling', 'empty', 'replace', 'delete'):
                if change == 'delete' and mode in ('absent', 'exclusive'):
                    continue
                registry_race(base / mode / change, seed, trace, mode, change)
                count += 1
        print('PASS', kind, count, 'registry publication races')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True)
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
