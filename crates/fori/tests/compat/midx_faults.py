"""Check incremental MIDX publication and adoption under delayed close errors."""
from functools import partial
from pathlib import Path
import re
import shutil
import tempfile

import io_errors as io
import overlap
import writers


WRITE = 'multi-pack-index write --incremental --bitmap'
LAYERS = Path('multi-pack-index.d')
CHAIN = LAYERS/'multi-pack-index-chain'
PACK = '.git/objects/pack/'


def verify(r, revision):
    writers.check_locks(r)
    r.git('multi-pack-index verify')
    r.git('rev-list --test-bitmap ' + revision)
    r.git('fsck --strict --full')


def trial(opts, seed, case, cmd, exe, expected=None, peer=None, site=None):
    with tempfile.TemporaryDirectory() as td:
        r = overlap.Repo(Path(td).resolve(), exe, {}, False, seed=seed)
        r.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
        if peer:
            path, data = peer
            with (r.packs/path).open('xb') as f:
                f.write(data)
        prior = io.physical_tree(r.packs)
        old = prior[CHAIN][-1]
        result, events = io.run(opts.trace_env, r.base, r.root, overlap.argv(exe, cmd), r.env, b'', site, 'repack-rollup')
        if site:
            if result.returncode != 128 or result.stdout or b'fatal: cannot close ' not in result.stderr:
                raise RuntimeError(('ignored MIDX close or premature checksum', result.returncode, result.stdout, result.stderr))
            now = io.physical_tree(r.packs)
            if any(now.get(k) != v for k, v in prior.items()):
                raise RuntimeError('MIDX close failure changed the entry point, peer or source generation')
            # Unadvertised immutable outputs can survive, but never partial contents or private drafts.
            for name in now.keys() - prior.keys():
                if name not in expected[2] or now[name][-1] != expected[2][name]:
                    raise RuntimeError(('unexpected MIDX residue', name))
            verify(r, 'HEAD' if case == 'compact' else 'HEAD^')
            result = r.run(cmd, exe=exe)
        result.check_returncode()
        chain = (r.packs/CHAIN).read_bytes()
        prefix = b'' if case == 'compact' else old
        layer = result.stdout if case == 'detached' else chain.removeprefix(prefix)
        if (not re.fullmatch(rb'[a-f0-9]{%d}\n' % len(r.b), layer) or layer in old.splitlines(keepends=True)
                or chain != (old if case == 'detached' else prefix + layer)
                or result.stdout != (layer if case == 'detached' else b'')):
            raise RuntimeError(('unexpected MIDX chain or checksum', old, chain, result.stdout))
        after = io.physical_tree(r.packs)
        outputs = {LAYERS/f'multi-pack-index-{layer.strip().decode()}.{ext}' for ext in ('midx', 'rev', 'bitmap')}
        if (after.keys() - prior.keys() != outputs - prior.keys()
                or any(not after[name][-1] for name in outputs)
                or (peer and after[peer[0]] != prior[peer[0]])
                or (case == 'detached' and after[CHAIN] != prior[CHAIN])):
            raise RuntimeError('wrong MIDX output inventory or replaced peer')
        verify(r, 'HEAD^' if case == 'detached' else 'HEAD')
        if case == 'detached':
            # Exercise the detached bitmap without ever advertising it in the fault fixture.
            copy = shutil.copytree(r.root, r.base/'reader')
            (copy/'.git/objects/pack'/CHAIN).write_bytes(old + layer)
            r.git('multi-pack-index verify', cwd=copy)
            r.git('rev-list --test-bitmap HEAD', cwd=copy)
        image = chain, result.stdout, {name: after[name][-1] for name in outputs}
        if expected and image != expected:
            raise RuntimeError('MIDX retry differs from uninterrupted publication')
        return image, events


def closes(events, case, outputs, peer):
    # Temporary files share a normalized name. Bind each close to its sync and immutable destination.
    paths = {PACK + str(path) for path in outputs}
    if peer:
        paths.remove(PACK + str(peer[0]))
    tmp = PACK + str(LAYERS/'tmp')
    chain = PACK + str(CHAIN)
    guards = [PACK+'multi-pack-index.lock'] if case == 'compact' else []
    if case != 'detached':
        guards.append(chain+'.lock')
    sites = []
    for i, event in enumerate(events):
        op, _, path = event
        if op != 'close':
            continue
        if path == tmp:
            dest = events[i+1]
            if i == 0 or events[i-1][::2] != ('fsync', tmp) or dest[0] != 'link' or dest[2] not in paths:
                raise RuntimeError(('unbound MIDX close', event, dest))
            paths.remove(dest[2])
            sites.append((Path(dest[2]).suffix, event))
        elif path in guards:
            guards.remove(path)
            if path == chain+'.lock' and (paths or events[i-1][::2] != ('fsync', path)
                                         or events[i+1][::2] != ('rename', chain)):
                raise RuntimeError('misordered MIDX chain publication')
            sites.append((Path(path).name, event))
    if paths or guards:
        raise RuntimeError(('missing MIDX closes', paths, guards))
    return sites


def trials(opts, case):
    with tempfile.TemporaryDirectory() as td:
        seed = overlap.Repo(Path(td).resolve(), opts.upstream, {}, False, seed=opts.io_seed)
        seed.git('config core.fsync pack-metadata')
        seed.git('repack -adn')
        seed.git(WRITE)
        seed.commit('third')
        seed.git('repack -dn')
        chain = seed.packs/CHAIN
        first, = chain.read_text().splitlines()
        cmd = WRITE
        if case == 'detached':
            cmd += ' --no-write-chain-file --base=' + first
        elif case == 'compact':
            seed.git(WRITE)
            lower, upper = chain.read_text().splitlines()
            cmd = 'multi-pack-index compact --incremental --bitmap ' + lower + ' ' + upper
        oracle, _ = trial(opts, seed, case, cmd, opts.upstream)
        native, events = trial(opts, seed, case, cmd, opts.fori)
        if native[:2] != oracle[:2] or native[2].keys() != oracle[2].keys():
            raise RuntimeError(('MIDX disagrees with Git', case))
        if opts.fori == opts.upstream:
            return
        midx, = [(name, data) for name, data in native[2].items() if name.suffix == '.midx']
        for peer in (None, midx):
            run = partial(trial, opts, seed, case, cmd, opts.fori, native, peer)
            if peer:
                _, events = run()
            for purpose, event in closes(events, case, native[2], peer):
                for error in io.ERRORS:
                    site = (*event, error)
                    yield ('adopt' if peer else 'new', purpose, site), partial(run, site)
