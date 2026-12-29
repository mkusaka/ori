"""Disposable writer fixtures shared by deterministic overlaps and Linux kills."""

WRITERS = ('clone-local', 'module-add', 'module-absorb', 'module-deinit', 'module-update',
           'module-fetch', 'linked-move', 'linked-remove', 'linked-repair', 'sparse-set',
           'config-edit', 'config-rename', 'config-remove', 'bisect-start', 'am-apply',
           'notes-merge', 'refs-migrate', 'maintenance-pack', 'graph-expire', 'expire-midx',
           'split-index', 'store', 'rerere-record', 'import-checkpoint', 'clone-claimed')


def prepare(r, name):
    """Return command and stdin. All setup is done by upstream."""
    data = b''
    if name in ('clone-local', 'clone-claimed'):
        cmd = 'clone --local -q . ../copy'
        if name == 'clone-claimed':
            r.git('clone -q . ../source')
            r.git('-c protocol.file.allow=always submodule add ../source sub')
            r.git('commit -qm sub')
            cmd = ['-c', 'protocol.file.allow=always', 'clone', '--local', '--recurse-submodules',
                   '-q', str(r.root), '../copy']
        r.git('repack -ad')
    elif name.startswith('module-'):
        src = r.base / 'source'
        r.git('clone -q . ../source')
        r.git('config protocol.file.allow always')
        add = ['-c', 'protocol.file.allow=always', 'submodule', 'add', '../source', 'sub']
        if name == 'module-add':
            return add, data
        if name == 'module-absorb':
            r.git('clone -q ../source sub')
            (r.root / '.gitmodules').write_text('[submodule "sub"]\n path = sub\n url = ../source\n')
            r.git('add .gitmodules sub')
            cmd = 'submodule absorbgitdirs sub'
        else:
            r.git(add)
            r.git('commit -qm sub')
            if name == 'module-deinit':
                cmd = 'submodule deinit sub'
            elif name == 'module-update':
                r.git('-C sub checkout -q HEAD~')
                cmd = 'submodule update sub'
            else:
                r.git('commit --allow-empty -qm new', cwd=src)
                r.fetched = r.git('rev-parse HEAD', cwd=src)
                r.git(['remote', 'add', 'origin', str(src)])
                cmd = '-c protocol.file.allow=always fetch --recurse-submodules=yes origin'
    elif name.startswith('linked-'):
        r.git('worktree add -q --detach ../linked HEAD')
        cmd = 'worktree ' + name.split('-')[1] + ' ../linked'
        if name == 'linked-move':
            cmd += ' ../moved'
        elif name == 'linked-repair':
            (r.base / 'linked').rename(r.base / 'moved')
            cmd = 'worktree repair ../moved'
    elif name == 'sparse-set':
        (r.root / 'outside').mkdir()
        r.commit('outside/file')
        cmd = 'sparse-checkout set --cone inside'
    elif name.startswith('config-'):
        r.git('config start.value saved')
        if name == 'config-edit':
            r.env['GIT_EDITOR'] = 'sh -c \'printf "[edited]\\n value = saved\\n" >> "$1"\' editor'
            cmd = 'config --edit'
        else:
            cmd = 'config --rename-section start finish' if name == 'config-rename' else 'config --remove-section start'
    elif name == 'bisect-start':
        r.commit('three')
        cmd = 'bisect start --no-checkout HEAD HEAD~2'
    elif name == 'am-apply':
        data = r.git('format-patch -1 --stdout') + b'\n'
        r.git('reset --hard HEAD~')
        cmd = 'am'
    elif name == 'notes-merge':
        r.git('notes add -m first HEAD~')
        r.git('notes --ref=other add -m second HEAD')
        cmd = 'notes merge other'
    elif name == 'refs-migrate':
        cmd = 'refs migrate --ref-format=reftable'
    elif name == 'maintenance-pack':
        cmd = 'maintenance run --task=pack-refs'
    elif name == 'graph-expire':
        r.git('commit-graph write --reachable --split')
        r.commit('three')
        cmd = 'commit-graph write --reachable --split=replace --expire-time=now'
    elif name == 'expire-midx':
        r.git('pack-objects .git/objects/pack/pack', (r.oid(':one') + '\n').encode())
        small = next(r.packs.glob('*.pack'))
        r.git('repack -a')
        large = next(p for p in r.packs.glob('*.pack') if p != small)
        r.git('multi-pack-index write --preferred-pack=' + large.name)
        cmd = 'multi-pack-index expire'
    elif name == 'split-index':
        cmd = 'update-index --split-index'
    elif name == 'store':
        cmd = 'credential-store --file=../test-store store'
        data = b'protocol=https\nhost=fixture.invalid\nusername=example\npassword=fixture\n\n'
    elif name == 'rerere-record':
        r.git('switch -qc side HEAD~')
        (r.root / 'one').write_text('side\n')
        r.git('commit -qam side')
        r.git('switch -q main')
        (r.root / 'one').write_text('main\n')
        r.git('commit -qam main')
        if r.run('merge side').returncode != 1:
            raise AssertionError('expected conflict')
        r.git('config rerere.enabled true')
        cmd = 'rerere'
    elif name == 'import-checkpoint':
        cmd = 'fast-import --quiet --export-marks=../marks'
        data = (b'commit refs/heads/imported\nmark :1\ncommitter Test <test@example.org> 1750000000 +0000\n'
                b'data 4\ntext\n\ncheckpoint\ndone\n')
    else:
        raise ValueError(name)
    return cmd, data
