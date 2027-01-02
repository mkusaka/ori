import os
import re
import time

from . import seed, step


def init_branch(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/description', b'branch test\n').parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    yield step('init', '-qb', 'topic', 'testrepo')
    yield step('-C', 'testrepo', 'symbolic-ref', 'HEAD')
    yield step('init', '-qbother', 'attached')
    yield step('init', '-qb')


def tracking_config(r):
    seed(r)
    r.setup('branch', 'Topic')
    r.setup('config', 'branch.autoSetupRebase', 'always')
    r.setup('config', 'branch.Topic.description', 'keep')
    r.setup('config', 'branch.topic.remote', 'other')
    r.setup('config', 'branch.Topic.merge', 'refs/heads/old')
    r.setup('config', 'branch.Topic.remote', 'old')
    config = r.root / '.git/config'
    target = config.with_name('settings')
    config.rename(target)
    config.symlink_to(target.name)
    target.chmod(0o640)
    for duplicate in (False, True):
        if duplicate:
            for field in ('remote', 'merge', 'rebase'):
                for value in ('true', 'false'):
                    r.setup('config', '--add', 'branch.Topic.' + field, value)
        yield step('branch', '--set-upstream-to=main', 'Topic')
        yield step('config', '--local', '--get-regexp', '^branch[.]')
        yield step('branch', '--unset-upstream', 'Topic')
        yield step('config', '--local', '--get-regexp', '^branch[.]')
        assert config.is_symlink() and target.stat().st_mode & 0o777 == 0o640
        assert not target.with_name('settings.lock').exists()


def merged_tracking(r):
    seed(r)
    for branch, parent in [('base', 'main'), ('middle', 'base'), ('leaf', 'middle')]:
        r.setup('branch', '--track', branch, parent)
    r.setup('config', 'branch.middle.description', 'keep')
    r.setup('config', 'branch.leaf.deleteMerged', 'false')
    yield step('branch', '--delete-merged=*')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('rev-parse', 'middle', 'leaf')


def status_advice(r):
    r.env['GIT_ADVICE'] = 'false'
    yield step('status')
    r.write('untracked', b'new\n')
    yield step('status')
    seed(r)
    yield step('status', '-uno')
    yield step('-c', 'advice.statusHints=true', 'status')
    r.env['GIT_ADVICE'] = 'true'
    yield step('-c', 'advice.statusHints=false', 'status')
    yield step('status')


def status_layout(r):
    seed(r)
    r.write('a', b'changed\n')
    r.write('dir/other file', b'new\n')
    r.setup('config', 'status.short', 'true')
    r.setup('config', 'status.branch', 'true')
    for args in [('--porcelain=v2', '--short'), ('--long', '--porcelain'),
                 ('--porcelain', '--long'), ('--long', '--short'),
                 ('--porcelain=v2', '--no-porcelain'), ('--short', '--no-long'),
                 ('--porcelain', '--no-short'), ('--null',), ('-z', '--no-null'),
                 ('--long', '-z'), ('--long', '--no-long', '-z'),
                 ('--long', '--null', '--no-null'), ('-z', '--short', '--porcelain=v2')]:
        yield step('status', *args)
    for args in [('-sbz',), ('--short', '--null'), ('--null',), ('-z', '--porcelain=v2'),
                 ('--porcelain', '-s'), ('--short', '--porcelain')]:
        yield step('-C', 'dir', '-c', 'color.status=always', 'status', *args)


def status_stash_config(r):
    seed(r)
    yield step('status', '--show-stash')
    yield step('status', '--porcelain=v2', '--show-stash')
    r.setup('config', 'status.showStash', 'true')
    yield step('status', '--porcelain=v2', '-bz')
    for i in range(2):
        r.write('a', str(i).encode())
        r.setup('stash', 'push', '-q')
        yield step('status')
        yield step('status', '--porcelain=v2')
        yield step('status', '--porcelain=v2', '-bz')
    yield step('status', '--porcelain=v2', '--no-show-stash')
    yield step('status', '--porcelain')
    yield step('status', '-sb')
    yield step('-c', 'status.showStash=false', 'status', '--show-stash')
    yield step('-c', 'status.short=true', 'commit', '--dry-run')
    r.setup('stash', 'clear')
    yield step('status', '--porcelain=v2')


def status_config_preflight(r):
    seed(r)
    index = r.root / '.git/index'
    original = index.read_bytes()
    hook = r.write('monitor', b'#!/bin/sh\necho ran >.git/observed\nexit 1\n')
    hook.chmod(0o755)
    for key, flag in [('branch', '--no-branch'), ('short', '--porcelain'),
                      ('aheadBehind', '--no-ahead-behind'), ('relativePaths', '-z'),
                      ('showStash', '--no-show-stash')]:
        setting = 'status.' + key
        yield step('-c', 'core.fsmonitor=./monitor', '-c', setting + '=bad',
                   '-c', setting + '=true', 'status', flag)
        assert not (r.root / '.git/observed').exists() and index.read_bytes() == original
    yield step('--no-optional-locks', '-c', 'core.fsmonitor=./monitor', '-c', 'status.branch=true',
               'status', '--no-branch')
    assert (r.root / '.git/observed').read_bytes() == b'ran\n' and index.read_bytes() == original


def status_clusters(r):
    seed(r)
    r.write('a', b'changed\n')
    for path in ('-', '-sb', '--null', 'dir/child'):
        r.write(path, b'new\n')
    for flag in ('-zbsuall', '-ssbbu', '-svvbuall', '-vszuno', '-bsM', '-szbM=50%'):
        yield step('status', flag)
    yield step('status', '-sb', '-', '--null')
    yield step('status', '-s', '--end-of-options', '-sb', '--null')
    yield step('status', '-s', '--', '-', '-sb')
    yield step('status', '-su', 'dir')
    yield step('status', '-sM', 'dir')
    yield step('status', '-sub')


def status_modes(r):
    seed(r)
    r.write('dir/child', b'new\n')
    r.write('.git/info/exclude', b'ignored\n')
    r.write('ignored', b'excluded\n')
    for value in ('0x1', '010', '08', '1k', '0M', '-2', '2147483648', '=all'):
        yield step('status', '-su' + value)
    yield step('-c', 'status.showUntrackedFiles=0x1', 'status', '-s')
    yield step('-c', 'status.showUntrackedFiles=no', 'status', '-suall', '--no-untracked-files')
    yield step('-c', 'status.showUntrackedFiles=all', 'status', '-suno', '--no-untracked-files')
    yield step('status', '-suinvalid', '--untracked-files=all')
    yield step('status', '-suall', '--untracked-files=')
    yield step('status', '-s', '--ignored=invalid', '--ignored')
    yield step('status', '-s', '--ignored=matching', '--no-ignored')
    yield step('status', '-s', '--ignored=bad')
    yield step('status', '-suno', '--ignored=matching')
    yield step('status', '-s', '--ignore-submodules=bad')
    yield step('status', '-s', '--ignore-submodules=bad', '--no-ignore-submodules')


def status_ignored(r):
    seed(r)
    r.write('.git/info/exclude', b'*.tmp\n*.cache/\n')
    for path in ('only/a.tmp', 'only/deeper/b.tmp', 'mixed/file', 'mixed/file.tmp',
                 'mixed/sub/file.tmp', 'mixed/data.cache/file', 'hidden.cache/deep/a', 'root.tmp'):
        r.write(path, b'other\n')
    (r.root / 'empty.cache').mkdir()
    (r.root / 'empty').mkdir()
    (r.root / 'link.tmp').symlink_to('hidden.cache')
    r.write('local/.gitignore', b'*.dat\n!kept.dat\n')
    r.write('local/kept.dat', b'visible\n')
    r.write('local/other.dat', b'ignored\n')
    for mode in ('matching', 'traditional', 'no'):
        for listing in ('normal', 'all'):
            yield step('status', '--porcelain=v2', '--ignored=' + mode, '-u' + listing)
        yield step('-C', 'mixed', 'status', '-s', '--ignored=' + mode)
    yield step('status', '--ignored=matching', '--ignored=traditional')
    yield step('status', '--porcelain', '-z', '--ignored', '--ignored=matching')
    yield step('status', '--ignored=matching', '--no-ignored')
    # Rules inside an ignored directory must not be read, even during a full listing.
    (r.root / 'hidden.cache/.gitignore').mkdir()
    yield step('status', '-s', '--ignored=matching')
    yield step('status', '-suall', '--ignored')


def status_ignored_index(r):
    r.setup('config', 'core.ignorecase', 'false')
    # Keep the same-size edit outside Git's racy index timestamp window.
    for path in ('tracked.cache/keep', 'visible/keep', 'swap'):
        os.utime(r.write(path, b'tracked\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked')
    r.write('.git/info/exclude', b'*.cache/\n*.tmp\nswap/\n')
    yield step('status', '-s', '--ignored')
    (r.root / 'swap').unlink()
    r.write('swap/new', b'other\n')
    yield step('status', '-s', '--ignored')
    for path in ('tracked.cache/extra', 'tracked.cache/dir/a',
                 'tracked.cache/dir/b.tmp', 'visible/extra.tmp', 'visible/cache.tmp'):
        r.write(path, b'other\n')
    r.write('tracked.cache/keep', b'changed\n')
    for mode in ('matching', 'traditional'):
        for listing in ('normal', 'all'):
            yield step('status', '--porcelain=v2', '--ignored=' + mode, '-u' + listing)
    yield step('status', '--ignored=matching', '--', 'tracked.cache')
    yield step('ls-files', '-io', '--directory', '--exclude-standard')
    yield step('ls-files', '-io', '--directory', '--exclude-standard', '--no-empty-directory')
    yield step('ls-files', '-io', '--exclude-standard')
    yield step('ls-files', '-o', '--directory', '--', 'swap')
    r.write('.git/info/exclude', b'swap/new\n')
    yield step('ls-files', '-io', '--directory', '--exclude-standard', '--', 'swap')
    yield step('status', '-s', '--ignored=matching', '--', 'swap')
    r.write('.git/info/exclude', b'')
    yield step('status', '-s', '--', 'swap')
    yield step('status', '-s', '--', 'swap/new')
    yield step('status', '-suall', '--', 'swap')
    blob = r.setup('rev-parse', 'HEAD:swap').strip()
    r.setup('update-index', '--index-info', data=b'0 ' + b'0' * len(blob) + b'\tswap\n100644 ' + blob + b' 3\tswap\n')
    yield step('status', '-s', '--', 'swap')
    yield step('ls-files', '-o', '--directory', '--', 'swap')


def status_ignored_paths(r):
    seed(r)
    r.write('.git/info/exclude', b'*.tmp\n*.cache/\n')
    for path in ('mixed/a.tmp', 'mixed/other', 'mixed/sub/a.tmp', 'mixed/sub.cache/item',
                 'other.cache/file', 'hidden.cache/deep/file', 'hidden.cache/b.tmp', 'root.tmp'):
        r.write(path, b'other\n')
    for mode in ('traditional', 'matching'):
        for path in ('hidden.cache/deep/file', 'hidden.cache/missing', 'mixed/', 'mixed/a.tmp',
                     '*.tmp', 'mixed/*.tmp', ':(icase)HIDDEN.cache', ':(exclude)mixed/other',
                     ':(exclude)mixed/', ':(exclude)mixed/*', ':(exclude)hidden.cache'):
            yield step('status', '-s', '--ignored=' + mode, '--', path)
        yield step('-C', 'mixed', 'status', '--porcelain=v2', '--ignored=' + mode, '--', '.')
        yield step('status', '-suall', '--ignored=' + mode, '--', 'hidden.cache/deep/file')

    (r.root / 'hidden.cache' / 'nested').mkdir()
    r.setup('-C', 'hidden.cache/nested', 'init', '-q')
    for path in ('hidden.cache/ne', 'hidden.cache/nested', 'hidden.cache/nested/inside'):
        yield step('status', '-suall', '--ignored', '--', path)


def status_rename_score(r):
    r.write('original', b'1\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    (r.root / 'original').unlink()
    r.write('renamed', b'1\n2\n')
    r.setup('add', '.')
    for score in ('100%', '01%'):
        yield step('status', '-M=' + score)
        yield step('status', '--short', '--find-renames=' + score)
    yield step('status', '--short', '-M01%', '--no-renames')
    for score in ('.5', '.51', '50.01%', '0.500009', '100%tail', '1.0', '000001'):
        yield step('status', '-sbM' + score)
        yield step('status', '--porcelain=v2', '--find-renames=' + score)
    yield step('status', '-sMbad', '-M=100%')
    r.write('copy', b'1\n2\n')
    r.setup('add', 'copy')
    for flag in ('-M=01%', '--find-renames=01%', '-M'):
        yield step('-c', 'status.renames=copies', 'status', '--porcelain=v2', flag)


def status_conflict_child(r):
    r.write('outer', b'file\n')
    r.setup('add', 'outer')
    r.setup('commit', '-qm', 'outer')
    blob = r.setup('rev-parse', 'HEAD:outer').strip()
    r.setup('init', '-qb', 'main', '--object-format=' + r.algo, 'child')
    commits = []
    for value in ('base', 'ours', 'theirs'):
        r.write('child/a', value.encode() + b'\n')
        r.setup('-C', 'child', 'add', 'a')
        r.setup('-C', 'child', 'commit', '-qm', value)
        commits.append(r.setup('-C', 'child', 'rev-parse', 'HEAD').strip())
    r.setup('update-index', '--add', '--cacheinfo', '160000,' + commits[0].decode() + ',child')
    r.setup('commit', '-qm', 'track child')

    def stages(mask):
        rows = [b'0 ' + b'0' * len(blob) + b'\tchild\n']
        for stage, kind in enumerate(mask, 1):
            if kind != '-':
                item = b'160000 ' + commits[stage - 1] if kind == 's' else b'100644 ' + blob
                rows.append(item + b' %d\tchild\n' % stage)
        r.setup('update-index', '--index-info', data=b''.join(rows))

    for mask in ('s--', '-s-', '--s', 'ss-', 's-s', '-ss', 'sff', 'fsf', 'sss'):
        stages(mask)
        yield step('status', '--porcelain=v2')
    yield step('status', '--porcelain=v2', '--ignore-submodules=all')
    yield step('status', '--porcelain=v2', '--', 'outer')
    r.setup('-C', 'child', 'checkout', '-q', commits[1].decode())
    yield step('status', '--porcelain=v2', '-z')
    r.write('child/new', b'untracked\n')
    yield step('status', '--porcelain=v2')
    r.write('child/a', b'changed\n')
    for args in ((), ('-uno',), ('-uno', '--ignore-submodules=none'), ('--ignore-submodules=dirty',)):
        yield step('status', '--porcelain=v2', *args)
    yield step('status', '--short')
    yield step('status', '--porcelain=v2', '-sz', '--ignore-submodules=all', '--no-ignore-submodules')
    yield step('-c', 'diff.ignoreSubmodules=all', 'status', '--porcelain=v2',
               '--ignore-submodules=none', '--no-ignore-submodules')
    r.setup('-C', 'child', 'symbolic-ref', 'HEAD', 'refs/heads/unborn')
    yield step('status', '--porcelain=v2')
    yield step('status', '--porcelain=v2', '--ignore-submodules=dirty')
    (r.root / 'child').rename(r.base / 'saved-child')
    yield step('status', '--porcelain=v2')
    yield step('-c', 'diff.ignoreSubmodules=all', 'status', '--porcelain=v2')
    (r.root / 'child').mkdir()
    yield step('status', '--porcelain=v2')
    (r.root / 'child').rmdir()
    r.write('child', b'replacement\n')
    yield step('status', '--porcelain=v2')
    yield step('ls-files', '--unmerged')


def status_monitor_query(r):
    import json
    import tempfile
    from pathlib import Path
    seed(r)
    r.write('.git/watch', b'#!/bin/sh\nprintf "token\\0"\n').chmod(0o755)
    r.setup('config', 'core.fsmonitor', '.git/watch')
    r.setup('config', 'core.fsmonitorHookVersion', '2')
    r.setup('status', '--short')
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp).resolve() / 'trace'
        r.env['GIT_TRACE2_EVENT'] = str(trace)
        try:
            yield step('status', '--porcelain=v2')
        finally:
            del r.env['GIT_TRACE2_EVENT']
        events = [json.loads(line) for line in trace.read_bytes().splitlines()]
        assert [e['event'] for e in events if e.get('category') == 'fsm_hook' and e.get('label') == 'query'] == [
            'region_enter', 'region_leave']


def archive_formats(r):
    seed(r)
    marker = r.root/'unexpected'
    r.setup('config', 'tar.tar.command', 'echo wrong >unexpected; cat')
    r.setup('config', 'tar.gz.command', 'echo wrong >unexpected; cat')
    r.setup('config', 'tar.custom.remote', 'true')
    r.setup('config', 'tar.second.command', 'cat')
    r.setup('config', 'tar.custom.command', 'echo wrong >unexpected; cat')
    r.setup('config', '--add', 'tar.custom.command', 'cat')
    yield step('archive', '--list')
    yield step('archive', '--list', '-o', 'formats')
    assert (r.root/'formats').read_bytes() == b'tar\ntgz\ntar.gz\ntar\ngz\ncustom\nsecond\nzip\n'
    for args in [('--format=tar',), ('--output=out.tar',), ('--format=custom',),
                 ('--output=out.tar.gz', '-0'), ('--output=.tgz',),
                 ('--format=custom', '--output=forced.zip'), ('--format=tar', '-2')]:
        yield step('archive', *args, 'HEAD')
        assert not marker.exists(), args
    yield step('-c', 'tar.zip.command=cat', 'archive', '--format=zip', 'HEAD')
    yield step('-c', 'tar.builtin.command=git archive gzip', 'archive', '--format=builtin', '-0', 'HEAD')
    yield step('-c', 'tar.other.remote=bad', 'archive', '--list')
    yield step('archive', '--format=unknown', 'HEAD')


def archive_masks(r):
    r.write('dir/plain', b'plain\n')
    r.write('dir/tool', b'#!/bin/sh\n').chmod(0o755)
    (r.root/'link').symlink_to('dir/plain')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'modes')
    r.write('extra', b'untracked\n').chmod(0o755)
    for mask in ('0', '0022', '0077', '0x12', '0777', '08', '2147483648'):
        yield step('-c', 'tar.umask=' + mask, '-c', 'core.bigFileThreshold=1', 'archive',
                   '--prefix=tree/', '--add-file=extra', '--add-virtual-file=virtual:data', 'HEAD')
    for fmt in ('tgz', 'tar.gz', 'zip'):
        yield step('-c', 'tar.umask=0077', 'archive', '--format=' + fmt, '-0', 'HEAD')
    yield step('-c', 'tar.umask=0077', '-c', 'tar.copy.command=cat', 'archive', '--format=copy', 'HEAD')
    yield step('-c', 'tar.umask=0022', '-c', 'tar.umask=0', 'archive', 'HEAD')


def archive_arguments(r):
    r.write('dir/a', b'payload\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested')
    yield step('archive', '--', 'HEAD', 'dir')
    yield step('archive', '--end-of-options', 'HEAD')
    yield step('archive', '--mtime', '@1700000000', '-v', '--no-verbose', 'HEAD')
    yield step('archive', '--format=zip', '--no-format', '--prefix=old/', '--no-prefix', '--list', '--no-list', 'HEAD')
    yield step('archive', '--list', '--end-of-options', 'HEAD')
    yield step('archive', '--list', '--add-file=missing')
    yield step('archive', '--add-file=dir', 'HEAD')
    yield step('-C', 'dir', 'archive', '--add-file=missing', 'HEAD')
    yield step('-C', 'dir', 'archive', '--prefix=tree/', '--add-virtual-file="a:b":contents', 'HEAD')
    yield step('archive', '--add-file=missing', '--no-add-file', 'HEAD')
    (r.root/'extra-link').symlink_to('dir/a')
    yield step('archive', '--add-file=extra-link', 'HEAD')
    for malformed in ('missing', ':contents', '"unclosed', '"quoted"tail'):
        yield step('archive', '--add-virtual-file=' + malformed, '--no-add-file', 'HEAD')
    yield step('-c', 'core.maxTreeDepth=0', 'archive', 'HEAD')


def streaming_tar(r):
    r.write('.gitattributes', b'subst export-subst\nignored export-ignore\n')
    r.write('first', bytes(range(256)) * 5 + b'!')
    r.write('ignored', b'not in archive\n')
    r.write('middle/small', b'x')
    r.write('middle/stream', b'y' * 8192)
    r.write('subst', b'$Format:%H$\n')
    (r.root / 'link').symlink_to('middle/small')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    args = ('-c', 'core.bigFileThreshold=1', 'archive', '--format=tar')
    yield step(*args, '--prefix=tree/', 'HEAD')
    yield step(*args, '--add-virtual-file=last:done', 'HEAD', 'middle')
    yield step(*args, 'HEAD', 'first', 'missing')
    r.setup('repack', '-ad')
    yield step(*args, 'HEAD')


def sparse_status_base(r):
    for name in ('in/a', 'out/a', 'out/deep/b', 'outside/c', 'extra/d'):
        r.write(name, name.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'in')


def sparse_status_present(r):
    sparse_status_base(r)
    index = r.root / '.git/index'
    before = index.read_bytes()
    r.write('out/new', b'untracked\n')
    yield step('status', '--porcelain=v2')
    assert index.read_bytes() == before
    r.write('out/a', b'modified\n')
    yield step('-c', 'sparse.expectFilesOutsideOfPatterns=true', 'status')
    assert index.read_bytes() == before
    yield step('--no-optional-locks', 'status', '--porcelain=v2', '-z', '--', 'out')
    assert index.read_bytes() == before
    yield step('status')
    assert b'sdir' in index.read_bytes()
    yield step('ls-files', '--sparse', '-t')
    r.write('out/deep/b', b'out/deep/b\n')
    yield step('-c', 'advice.sparseIndexExpanded=false', 'status', '--short', '-uno')
    yield step('ls-files', '--sparse', '-t')
    assert not (r.root / 'extra').exists()


def sparse_status_monitor(r):
    import json
    import tempfile
    from pathlib import Path
    sparse_status_base(r)
    r.setup('config', 'core.fsmonitor', '.git/watch')
    r.setup('config', 'core.fsmonitorHookVersion', '2')
    index = r.root / '.git/index'
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp).resolve() / 'trace'
        for path, expand in (('in/a', False), ('out/', False), ('outside/c', True), ('out/missing', True)):
            r.write('.git/watch', b'#!/bin/sh\nprintf "token\\0' + path.encode() + b'\\0"\n').chmod(0o755)
            if not expand:
                r.setup('status', '--short')
                assert b'FSMN' in index.read_bytes()
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            try:
                yield step('status', '--porcelain=v2')
            finally:
                del r.env['GIT_TRACE2_EVENT']
            events = [json.loads(line) for line in trace.read_bytes().splitlines()]
            trace.unlink()
            for category, label, expected in [('fsm_hook', 'query', True), ('index', 'ensure_full_index', expand)]:
                regions = [e['event'] for e in events if e.get('category') == category and e.get('label') == label]
                assert bool(regions) == expected and regions.count('region_enter') == regions.count('region_leave')
            assert (b'FSMN' in index.read_bytes()) == (not expand)
            assert b'sdir' in index.read_bytes()


def split_status(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    tip = r.setup('rev-parse', 'HEAD').strip()
    parent = r.setup('rev-parse', 'HEAD^').strip()
    r.setup('checkout', '-q', '--detach')
    r.setup('reset', '--mixed', 'HEAD^')
    r.write('.git/rebase-merge/interactive', b'')
    r.write('.git/rebase-merge/git-rebase-todo', b'')
    r.write('.git/rebase-merge/done', b'edit ' + tip + b' second\n')
    for key, value in [('head-name', b'refs/heads/main'), ('onto', parent), ('orig-head', tip), ('amend', tip)]:
        r.write('.git/rebase-merge/' + key, value + b'\n')
    yield step('status')
    r.write('.git/rebase-merge/amend', parent + b'\n')
    yield step('status')
    r.setup('update-ref', 'ORIG_HEAD', parent.decode())
    yield step('status')
    r.setup('symbolic-ref', 'ORIG_HEAD', 'refs/heads/main')
    yield step('status')


def directory_patterns(r):
    r.write('.gitattributes', b'leaf selected\n')
    r.write('leaf', b'example\n')
    yield step('ls-files', '-o', '--directory', '--no-empty-directory', '--', ':(attr:selected)*')
    for directory in ('untracked_*', 'untracked_dir', 'untracked_other'):
        r.write(directory + '/file', b'example\n')
    (r.root / 'untracked_empty').mkdir()
    for pattern in ('untracked_*/', 'untracked_d?r/', 'untracked_dir/*', 'untracked_*/file', 'untracked_dir/'):
        yield step('ls-files', '-o', '--directory', '--', pattern)
    for pattern in ('untracked_*/', 'untracked_*/*', 'untracked_dir/'):
        yield step('ls-files', '-o', '--directory', '--no-empty-directory', '--', pattern)
    yield step('ls-files', '-o', '--directory', '--', 'untracked_*/', ':(exclude)untracked_other/')


def worktree_config(r):
    seed(r)
    yield step('config', '--worktree', 'demo.key', 'shared')
    r.setup('worktree', 'add', '-q', '--detach', '../linked')
    yield step('config', '--worktree', 'demo.key', 'wrong')
    yield step('-C', '../linked', 'config', 'get', '--worktree', 'demo.key')
    yield step('-c', 'extensions.worktreeConfig=true', 'config', 'set', '--worktree', 'demo.key', 'wrong')
    yield step('config', '--local', '--get', 'demo.key')
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.worktreeConfig', 'true')
    yield step('config', 'set', '--worktree', 'demo.key', 'main')
    yield step('-C', '../linked', '-c', 'extensions.worktreeConfig=false', 'config', '--worktree', 'demo.key', 'linked')
    yield step('config', 'get', '--worktree', '--show-scope', 'demo.key')
    yield step('-C', '../linked', 'config', '--worktree', '--show-scope', '--get', 'demo.key')
    yield step('config', '--local', '--get', 'demo.key')


def update_untracked(r):
    r.write('tracked', b'base\n')
    r.setup('add', 'tracked')
    r.write('tracked', b'changed\n')
    r.write('untracked', b'new\n')
    yield step('add', '-u', 'untracked', 'tracked')
    yield step('add', '-u', 'untracked', 'missing')
    yield step('diff', '--cached', '--name-only')


def trailer_synopsis(r):
    yield step('-C', '.', 'interpret-trailers', '-h')


def rule_sources(r):
    seed(r)
    r.write('pending', b'worktree edit\n')
    for key, leaf, content, args in [
            ('core.excludesFile', 'exclude', b'pending\n', ('check-ignore', '-v', 'pending')),
            ('core.attributesFile', 'attributes', b'a selected\n', ('check-attr', 'selected', '--', 'a'))]:
        r.write('.git/' + leaf, content)
        link = r.root / '.git/info' / leaf
        link.unlink(missing_ok=True)
        link.symlink_to('../' + leaf)
        yield step(*args)
        link.unlink()
        yield step('-c', key + '=.git/' + leaf, *args)
        yield step('-c', key + '=' + os.devnull, *args)
        link.symlink_to(os.devnull)
        yield step(*args)
        link.unlink()
        yield step('-c', key + '=.git/absent', *args)
    assert (r.root / 'pending').read_bytes() == b'worktree edit\n'


def mode_selection(r):
    for name in ('absent', 'plain', 'exec'):
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    (r.root / 'exec').chmod(0o755)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'modes')
    (r.root / 'absent').unlink()
    r.write('.git/info/attributes', b'plain selected\nexec selected\n')
    return (':(attr:selected)', ':(exclude,attr:builtin_objectmode=100755)')


def mixed_mode_listing(r):
    specs = mode_selection(r)
    r.write('plain', b'changed\n')
    r.write('exec', b'changed\n')
    for args in (specs, specs[::-1]):
        yield step('ls-files', '--error-unmatch', '--', *args)
        yield step('ls-files', '-m', '--', *args)
        yield step('status', '--short', '--', *args)
    yield step('status', '--porcelain=v2', '--', ':(attr:selected)plain', specs[1])
    assert not (r.root / 'absent').exists()


def mixed_mode_add(r, *opts):
    specs = mode_selection(r)
    r.write('plain', b'changed\n')
    r.write('exec', b'outside\n')
    yield step('add', *opts, '-n', '--', *specs)
    yield step('add', *opts, '--', *specs[::-1])
    assert r.setup('diff', '--cached', '--name-only') == b'plain\n'
    assert r.setup('show', ':exec') == r.setup('show', ':absent') == b'base\n'
    yield step('status', '--short')


def mixed_mode_rm(r):
    specs = mode_selection(r)
    r.write('exec', b'leave this edit\n')
    yield step('rm', '-n', '-r', '--', *specs[::-1])
    yield step('rm', '-r', '--', *specs)
    assert r.setup('diff', '--cached', '--name-only') == b'plain\n'
    assert (r.root / 'exec').read_bytes() == b'leave this edit\n'
    assert not (r.root / 'plain').exists()
    yield step('status', '--short')


def mixed_mode_missing(r):
    _, negative = mode_selection(r)
    # Once the positive matches the missing path, mode lookup must still fail.
    for cmd in [('ls-files',), ('status', '--short'), ('add',), ('add', '-u'), ('rm', '-r')]:
        yield step(*cmd, '--', ':(attr:!selected)', negative)
        assert not r.setup('diff', '--cached', '--name-only')
    assert (r.root / 'plain').read_bytes() == (r.root / 'exec').read_bytes() == b'base\n'


def mixed_mode_unmatched(r):
    _, negative = mode_selection(r)
    for specs in [(':(attr:other)', negative), (negative, ':(attr:other)'),
                  ('plain', ':(attr:other)', negative), ('absent-name', negative)]:
        yield step('add', '-u', '--', *specs)
    yield step('rm', '-r', '--', ':(attr:other)', negative)
    yield step('add', '--', ':(attr:other)', negative)
    assert not r.setup('diff', '--cached', '--name-only')


def hook_synopsis(r):
    # Compare the terminating blank line as bytes, not just nonempty help.
    yield step('-C', '.', 'hook', '-h')


def collapsed_rules(r):
    r.write('in/visible.txt', b'visible\n')
    for directory in ('before', 'out'):
        r.write(directory + '/.gitattributes', b'*.txt parent=tree text eol=lf\ninner/ folder\n')
        r.write(directory + '/inner/.gitattributes', b'*.txt pick origin=nested\nb.txt -pick -text\n')
        r.write(directory + '/inner/a.txt', b'alpha\n')
        r.write(directory + '/inner/b.txt', b'beta\n')
        r.write(directory + '/other/c.txt', b'gamma\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'sparse rules')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'in')
    r.setup('config', 'advice.sparseIndexExpanded', 'false')
    assert r.setup('ls-files', '--sparse') == b'before/\nin/visible.txt\nout/\n'


def collapsed_rule_queries(r):
    collapsed_rules(r)
    index = (r.root / '.git/index').read_bytes()
    paths = ('out/inner/a.txt', 'out/other/c.txt', 'before/inner/b.txt', 'in/visible.txt',
             'out/inner/', 'out/inner', 'out/inner/new.txt', 'outside/inner/a.txt',
             'out/missing/a.txt', 'out/inner/a.txt')
    for flags in [(), ('--cached',), ('--source=HEAD',)]:
        yield step('check-attr', *flags, 'pick', 'origin', 'parent', 'folder', '--', *paths)
    yield step('check-attr', '--all', '-z', '--stdin', data=b'\0'.join(p.encode() for p in paths) + b'\0')
    yield step('-C', 'in', 'check-attr', 'pick', '--', '../before/inner/a.txt', '../out/inner/b.txt')
    assert (r.root / '.git/index').read_bytes() == index
    assert not (r.root / 'out').exists()


def collapsed_rule_listing(r):
    collapsed_rules(r)
    index = (r.root / '.git/index').read_bytes()
    yield step('ls-files', '--eol')
    yield step('ls-files', '--format=%(eolattr)|%(path)', '--', ':(attr:pick)')
    yield step('ls-files', '-sz', '--', ':(attr:-pick)')
    yield step('ls-files', '--', ':(attr:parent=tree)', ':(exclude,attr:pick)')
    yield step('ls-files', '--sparse', '--', ':(attr:pick)')
    yield step('ls-files', '--sparse', '-ts')
    assert (r.root / '.git/index').read_bytes() == index
    assert not (r.root / 'before').exists()


def collapsed_rule_overlay(r):
    collapsed_rules(r)
    r.write('out/.gitattributes', b'*.txt parent=live\n')
    r.write('.git/info/attributes', b'out/inner/b.txt origin=info\n')
    paths = ('before/inner/a.txt', 'out/inner/b.txt', 'out/inner/a.txt', 'out/other/c.txt')
    for flags in [(), ('--cached',), ('--source=HEAD',)]:
        yield step('check-attr', *flags, 'pick', 'origin', 'parent', '--', *paths)
    r.write('out/inner/.gitattributes', b'*.txt origin=live -pick\n')
    yield step('check-attr', 'pick', 'origin', 'parent', '--', *paths)
    yield step('check-attr', '--cached', 'pick', 'origin', 'parent', '--', *paths)
    assert not (r.root / 'out/inner/a.txt').exists()


def indexed_link_rules(r):
    r.write('a.txt', b'content\n')
    r.write('dir/a.txt', b'nested\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'files')
    # The indexed link is blob data, not a path to open.
    for stage, base, key in [(b'0', b'', b'root'), (b'2', b'dir/', b'child')]:
        target = b'*.txt ' + key + b'=index'
        r.write((base + target).decode(), b'*.txt wrong\n')
        oid = r.setup('hash-object', '-w', '--stdin', data=target).strip()
        r.setup('update-index', '--index-info', data=b'120000 ' + oid + b' ' + stage + b'\t' + base + b'.gitattributes\n')
    for flags in [(), ('--cached',)]:
        yield step('check-attr', *flags, 'root', 'child', 'wrong', '--', 'a.txt', 'dir/a.txt')
    yield step('ls-files', '--', ':(attr:child=index)')


def conflicted_rules(r, stages):
    r.write('a.txt', b'root\n')
    r.write('dir/a.txt', b'child\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'files')
    rows = []
    for path, key in [(b'.gitattributes', b'root'), (b'dir/.gitattributes', b'child')]:
        for stage in stages:
            data = b'*.txt ' + key + b'=' + stage + b' text eol=lf\n'
            oid = r.setup('hash-object', '-w', '--stdin', data=data).strip()
            rows.append(b'100644 ' + oid + b' ' + stage + b'\t' + path + b'\n')
    r.setup('update-index', '--index-info', data=b''.join(rows))
    index = (r.root / '.git/index').read_bytes()
    paths = ('a.txt', 'dir/a.txt', 'dir/new.txt')
    yield step('check-attr', 'root', 'child', '--', *paths)
    yield step('check-attr', '--cached', 'root', 'child', '--', *paths)
    yield step('ls-files', '--eol', '--', 'a.txt', 'dir/a.txt')
    yield step('ls-files', '--', ':(attr:child=2)')
    r.write('dir/.gitattributes', b'*.txt child=live\n')
    yield step('check-attr', 'root', 'child', '--', *paths)
    yield step('check-attr', '--cached', 'root', 'child', '--', *paths)
    assert (r.root / '.git/index').read_bytes() == index


def missing_rules(r):
    import shutil
    for name, data in [('.gitattributes', b'*.txt origin=root\n'),
                       ('gone/.gitattributes', b'*.txt pick origin=parent text eol=lf\ninner/ folder\n'),
                       ('gone/inner/.gitattributes', b'b.txt -pick origin=child\n'),
                       ('gone/inner/a.txt', b'a\n'), ('gone/inner/b.txt', b'b\n'),
                       ('gone/other/c.txt', b'c\n'), ('live/a.txt', b'live\n')]:
        os.utime(r.write(name, data), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested rules')
    shutil.rmtree(r.root / 'gone')


def missing_rule_queries(r):
    missing_rules(r)
    paths = ('gone/inner/a.txt', 'gone/inner/b.txt', 'gone/other/c.txt', 'live/a.txt',
             'gone/inner/', 'gone/inner', 'gone/inner/b.txt', 'gone/inner/new.txt')
    yield step('check-attr', 'pick', 'origin', 'folder', '--', *paths)
    yield step('check-attr', '--all', '-z', '--stdin', data=b'\0'.join(p.encode() for p in paths) + b'\0')
    yield step('-C', 'live', 'check-attr', 'origin', '--', '../gone/inner/b.txt', 'a.txt')
    assert not (r.root / 'gone').exists()


def missing_rule_sources(r):
    missing_rules(r)
    # Three different answers: committed rules, staged rules, and a live ancestor.
    r.write('gone/inner/.gitattributes', b'b.txt origin=staged\n')
    r.setup('add', 'gone/inner/.gitattributes')
    (r.root / 'gone/inner/.gitattributes').unlink()
    (r.root / 'gone/inner').rmdir()
    r.write('gone/.gitattributes', b'*.txt origin=live\n')
    paths = ('gone/inner/a.txt', 'gone/inner/b.txt', 'live/a.txt')
    for opts in [(), ('--cached',), ('--source=HEAD',)]:
        yield step('check-attr', *opts, 'origin', 'pick', '--', *paths)
    yield step('ls-files', '--', ':(attr:origin=staged)')
    yield step('status', '--short', '--', ':(attr:origin=live)')
    r.write('.git/info/attributes', b'gone/inner/b.txt origin=info\n')
    yield step('check-attr', 'origin', '--', *paths)
    assert not (r.root / 'gone/inner').exists()


def missing_rule_listing(r):
    missing_rules(r)
    yield step('ls-files', '-dz', '--', ':(attr:pick)')
    yield step('ls-files', '--error-unmatch', '--', ':(attr:-pick)gone/inner')
    yield step('ls-files', '--eol')
    yield step('ls-files', '--format=%(eolinfo:index)|%(eolinfo:worktree)|%(eolattr)|%(path)', '--', ':(attr:pick)')
    yield step('status', '--porcelain=v2', '--', ':(attr:pick)')
    yield step('status', '--short', '--', 'gone', ':(exclude,attr:pick)')
    assert not (r.root / 'gone').exists()


def missing_rule_update(r, *cmd):
    missing_rules(r)
    r.write('live/a.txt', b'outside edit\n')
    yield step(*cmd, '-n', '--', ':(attr:pick)')
    assert not r.setup('diff', '--cached', '--name-only')
    yield step(*cmd, '--', ':(attr:pick)')
    assert r.setup('diff', '--cached', '--name-only') == b'gone/inner/a.txt\ngone/other/c.txt\n'
    assert r.setup('show', ':gone/inner/b.txt') == b'b\n'
    assert (r.root / 'live/a.txt').read_bytes() == b'outside edit\n'
    assert not (r.root / 'gone').exists()
    yield step('status', '--short')


def missing_rule_failure(r):
    missing_rules(r)
    for cmd in [('add',), ('rm', '-r')]:
        yield step(*cmd, '--', ':(attr:pick)', 'absent')
        assert not r.setup('diff', '--cached', '--name-only')
    yield step('check-attr', 'builtin_objectmode', '--', 'gone/inner/a.txt')
    yield step('check-attr', '--cached', 'builtin_objectmode', '--', 'gone/inner/a.txt')
    # The root rules file was printed before stat failed on the missing child.
    yield step('ls-files', '--', ':(attr:builtin_objectmode=100644)')
    yield step('ls-files', '-sz', '--', ':(attr:builtin_objectmode=100644)')
    assert not (r.root / 'gone').exists()


def directory_endings(r):
    r.write('.gitattributes', b'outside/ text eol=lf\nother/ -text\n')
    r.write('inside/visible', b'visible\n')
    r.write('outside/hidden', b'hidden\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directories')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'inside')
    r.write('other/file', b'untracked\n')
    yield step('ls-files', '--sparse', '--eol')
    yield step('ls-files', '--sparse', '--format=%(eolattr)|%(path)')
    yield step('ls-files', '--others', '--directory', '--eol')
    assert not (r.root / 'outside').exists()


def required_tracked(r):
    missing_rules(r)
    for specs in [('gone', ':!gone'), (':^gone', 'gone/inner/a.txt'), (':!**',),
                  ('gone/inner', 'gone/inner/a.txt', ':!gone/inner/a.txt'),
                  ('gone', 'absent', ':!gone'), ('absent', ':!absent'),
                  (':(attr:pick)', ':(exclude,attr:pick)'),
                  ('gone/inner/b.txt', ':(exclude,attr:-pick)')]:
        yield step('ls-files', '--error-unmatch', '--', *specs)
    yield step('ls-files', '-u', '--error-unmatch', '--', 'gone', ':!gone')
    yield step('-C', 'live', 'ls-files', '--error-unmatch', '--', ':!a.txt')


def required_changes(r):
    missing_rules(r)
    for mode in ('-d', '-m'):
        yield step('ls-files', mode, '--error-unmatch', '--', 'gone', ':!gone')
        yield step('ls-files', mode, '--error-unmatch', '--', 'live', ':!live')
        yield step('ls-files', mode, '--error-unmatch', '--', ':(attr:pick)', ':(exclude,attr:pick)')
    r.write('live/a.txt', b'changed data\n')
    yield step('ls-files', '-m', '--error-unmatch', '--', 'live', ':!live')
    yield step('ls-files', '-d', '--error-unmatch', '--', 'live', ':!live')
    yield step('ls-files', '-cdm', '-z', '--error-unmatch', '--', 'gone', ':!gone/other')


def required_others(r):
    missing_rules(r)
    r.write('untracked', b'other\n')
    yield step('ls-files', '-o', '--error-unmatch', '--', 'untracked', ':!untracked')
    yield step('ls-files', '-o', '--error-unmatch', '--', ':!**')
    yield step('ls-files', '-o', '--error-unmatch', '--', 'untracked', ':!other')
    yield step('ls-files', '-co', '--error-unmatch', '--', 'untracked', 'live', ':!live')


def status_attributes(r):
    r.write('.gitattributes', b'*.sel pick lang=en\n*.bin -pick\n')
    r.write('nested/.gitattributes', b'local.sel lang=fr\n')
    for name in ('plain', 'a.sel', 'nested/local.sel', 'nested/data.bin', 'gone.sel'):
        os.utime(r.write(name, b'base\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attributes')
    r.write('nested/local.sel', b'staged\n')
    r.write('staged.sel', b'new\n')
    r.setup('add', 'nested/local.sel', 'staged.sel')
    for name in ('plain', 'a.sel', 'nested/local.sel', 'nested/data.bin', 'nested/new.sel'):
        r.write(name, b'worktree\n')
    (r.root / 'gone.sel').unlink()
    (r.root / 'nested/.gitattributes').unlink()
    for spec in ('pick', '-pick', '!pick', 'pick lang=fr', 'lang=en'):
        yield step('status', '--porcelain=v2', '-z', '--', ':(attr:' + spec + ')')
    yield step('status', '-s', '-uno', ':(attr:pick)', ':(exclude,attr:lang=fr)')
    yield step('status', '--', ':(attr:pick)*.sel')
    yield step('-C', 'nested', 'status', '-s', ':(attr:pick)')
    r.write('nested/.gitattributes', b'local.sel -pick\n')
    yield step('status', '-s', ':(attr:-pick)')


def status_filter_selection(r):
    r.write('.gitattributes', b'filtered filter=probe\nselected pick\n')
    for name in ('filtered', 'selected'):
        os.utime(r.write(name, b'old\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'selection')
    r.setup('config', 'filter.probe.clean', 'echo clean >>.git/filter-calls; cat')
    r.write('filtered', b'new\n')
    r.write('selected', b'changed\n')
    calls = r.write('.git/filter-calls', b'')
    for spec in ('selected', ':(attr:pick)', ':(exclude)filtered', ':(attr:builtin_objectmode=100755)'):
        yield step('status', '-s', '--', spec)
        assert calls.read_bytes() == b''
    yield step('status', '-s', ':(attr:!pick)filtered')
    assert calls.read_bytes() == b'clean\n'


def attribute_directories(r):
    r.write('.gitattributes', b'*.sel pick\nallowed pick\nother/ pick\n')
    r.write('indexed/keep', b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directories')
    for directory in ('indexed', 'allowed', 'other', 'blocked', 'allowed/deep'):
        r.write(directory + '/a.sel', b'new\n')
        r.write(directory + '/plain', b'new\n')
    for spec in (':(attr:pick)', ':(attr:!pick)', ':(attr:pick)*.sel', ':(attr:pick)blocked/a.sel',
                 ':(attr:pick)allowed/a.sel', ':(exclude,attr:pick)', ':(attr:builtin_objectmode=100644)'):
        yield step('status', '-s', '--', spec)
        yield step('status', '-suall', '--', spec)
        yield step('ls-files', '-o', '--', spec)


def attribute_modes(r):
    seed(r)
    exe = r.write('mode_exec_file', b'pending\n')
    yield step('status', '-s', ':(attr:builtin_objectmode=100644)mode_exec_*')
    r.setup('add', 'mode_exec_file')
    exe.chmod(0o755)
    yield step('status', '-s', ':(attr:builtin_objectmode=100755)mode_exec_*')
    r.write('mode_1_regular', b'regular\n')
    r.write('mode_1_exec', b'executable\n').chmod(0o755)
    (r.root / 'mode_link').symlink_to('mode_exec_file')
    for mode in ('100644', '100755'):
        yield step('status', '-s', ':(exclude,attr:builtin_objectmode=' + mode + ')', 'mode_1_*')
    yield step('status', '--porcelain=v2', '-z', ':(attr:builtin_objectmode=120000)')
    yield step('ls-files', '--error-unmatch', ':(attr:builtin_objectmode=100755)')
    yield step('ls-files', '-o', ':(attr:builtin_objectmode=120000)')
    yield step('check-attr', 'builtin_objectmode', '--', 'mode_exec_file', 'mode_link')
    yield step('check-attr', '--cached', 'builtin_objectmode', '--', 'mode_exec_file', 'mode_link')
    exe.unlink()
    yield step('status', '-s', 'mode_1_*', ':(exclude,attr:builtin_objectmode=100755)')
    yield step('status', '-s', ':(attr:builtin_objectmode=100755)')


def attribute_gitlinks(r):
    seed(r)
    r.setup('init', '-qb', 'main', '--object-format=' + r.algo, 'child')
    r.setup('-C', 'child', 'commit', '-qm', 'first', '--allow-empty')
    spec = ':(attr:builtin_objectmode=160000)'
    yield step('status', '-s', spec)
    yield step('ls-files', '-o', spec)
    r.setup('add', 'child')
    r.setup('-C', 'child', 'commit', '-qm', 'second', '--allow-empty')
    yield step('status', '-s', spec)
    yield step('ls-files', spec)
    yield step('add', '-u', '-n', spec)


def update_modes(r):
    for name in ('exe', 'plain'):
        os.utime(r.write(name, b'base\n'), (1600000000, 1600000000))
    (r.root / 'link').symlink_to('plain')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'modes')
    r.write('exe', b'executable\n').chmod(0o755)
    r.write('plain', b'changed\n')
    (r.root / 'link').unlink()
    (r.root / 'link').symlink_to('exe')
    yield step('add', '-u', '-n', ':(attr:builtin_objectmode=100755)')
    index = r.root / '.git/index'
    before = index.read_bytes()
    yield step('add', '-u', ':(attr:!builtin_objectmode)')
    assert index.read_bytes() == before
    yield step('add', '-u', ':(exclude,attr:builtin_objectmode=100755)')
    yield step('ls-files', '--stage')
    yield step('add', '-u', ':(attr:builtin_objectmode=100755)')
    yield step('ls-files', '--stage')
    (r.root / 'plain').unlink()
    yield step('add', '-u', ':(attr:builtin_objectmode=100644)')


def removal_tree(r):
    r.write('.gitattributes', b'*.sel pick kind=text\n*.bin -pick\n')
    r.write('sub/.gitattributes', b'local.sel kind=local\n')
    for name in ('top.sel', 'keep.bin', 'sub/plain', 'sub/local.sel', 'sub/new.sel', 'sub/nested/a.sel'):
        os.utime(r.write(name, b'base\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'removal input')


def stash_operands(r):
    for name in ('a', 'b', '-', '-u', 'sub/nest/c'):
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('a', b'worktree edit\n')


def stash_clusters(r):
    stash_operands(r)
    r.write('extra', b'untracked\n')
    yield step('stash', '-qumfirst')
    assert r.setup('show', 'refs/stash^3:extra') == b'untracked\n'
    r.write('a', b'staged changes\n')
    r.setup('add', 'a')
    r.write('b', b'outside\n')
    yield step('stash', 'push', '-qSm', '-u')
    assert (r.root / 'b').read_bytes() == b'outside\n'
    yield step('stash', 'push', 'b', '-qm=literal')
    yield step('stash', 'list')


def stash_negations(r):
    stash_operands(r)
    r.write('extra', b'untracked\n')
    r.write('.git/info/exclude', b'ignored\n')
    r.write('ignored', b'ignored\n')
    yield step('stash', 'push', '-qaS', '--no-staged', '--no-include-untracked', '--no-quiet', '-mold', '--no-message')
    assert (r.root / 'extra').is_file() and (r.root / 'ignored').is_file()
    r.write('a', b'second edit\n')
    yield step('stash', 'push', '-pqu', '--no-all', '--no-patch', '--no-auto-advance', '--auto-advance')
    assert (r.root / 'extra').is_file()
    yield step('stash', 'push', '-qaumthird')
    assert not (r.root / 'extra').exists() and (r.root / 'ignored').is_file()
    yield step('stash', 'list')


def stash_short_names(r):
    stash_operands(r)
    r.write('extra', b'untracked\n')
    yield step('stash', 'push', '--q', '--inc', '--mess=first')
    assert r.setup('show', 'refs/stash^3:extra') == b'untracked\n'
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('b', b'unstaged\n')
    yield step('stash', 'push', '--sta', '--qu', '--m', '--help')
    assert (r.root / 'b').read_bytes() == b'unstaged\n'
    yield step('stash', '--qui', '--me=last', '--', 'b')
    yield step('stash', 'list')


def stash_short_negations(r):
    stash_operands(r)
    r.write('extra', b'untracked\n')
    r.write('.git/info/exclude', b'ignored\n')
    r.write('ignored', b'ignored\n')
    yield step('stash', 'push', '--q', '--no-q', '--al', '--no-i', '--me=old', '--no-m')
    assert (r.root / 'extra').is_file() and (r.root / 'ignored').is_file()
    r.write('a', b'again\n')
    yield step('stash', '--q', '--st', '--no-st', '--no-au', '--au', '--incl', '--no-al')
    assert (r.root / 'extra').is_file()
    yield step('stash', 'push', '--al', '--q', '--me=all')
    assert r.setup('show', 'refs/stash^3:ignored') == b'ignored\n'
    yield step('stash', 'list')


def stash_short_keep(r):
    stash_operands(r)
    r.setup('add', 'a')
    r.write('b', b'outside\n')
    yield step('stash', 'push', '--ke', '--q', '--mes', '-h')
    assert r.setup('show', ':a') == b'worktree edit\n'
    assert (r.root / 'b').read_bytes() == b'base\n'
    yield step('stash', 'push', '--k', '--no-k', '--q', '--m=-q')
    assert r.setup('show', ':a') == b'base\n'
    yield step('stash', 'list')


def stash_short_save(r):
    stash_operands(r)
    yield step('stash', 'save', 'first', '--pa', '--no-p', '--qu', 'message', '--m=ignored')
    r.write('a', b'second\n')
    yield step('stash', 'save', '--m', '--no-q', '--qu')
    r.write('b', b'third\n')
    yield step('stash', 'save', '--q', '--end-of-options', '--i', '--help')
    yield step('stash', 'list')


def stash_short_paths(r):
    stash_operands(r)
    r.write('b', b'second\n')
    r.write('-u', b'third\n')
    yield step('stash', 'push', '--pathspec-fr=-', '--no-pathspec-fr', '--pathspec-fi', '--q', data=b'a\0-u\0')
    assert (r.root / 'b').read_bytes() == b'second\n'
    assert (r.root / '-u').read_bytes() == b'base\n'
    r.write('a', b'unselected\n')
    r.write('-h', b'"b"\n')
    yield step('stash', 'push', '--pathspec-fi', '--no-pathspec-fi', '--pathspec-fro', '-h', '--q')
    assert (r.root / 'a').read_bytes() == b'unselected\n'
    yield step('stash', 'push', '--mes=only a', '--q', '--', 'a')
    yield step('stash', 'list')


def stash_short_conflicts(r):
    stash_operands(r)
    for args in (('--sta',), ('--patch',), ('a',), ('--', 'a')):
        yield step('stash', 'push', '--pathspec-fr=missing', *args)
    yield step('stash', 'push', '--pathspec-fi')
    yield step('stash', 'push', '--pathspec-fr=-', data=b'"bad\\q"\n')
    yield step('stash', 'push', '--pathspec-fr=-', '--pathspec-fi', data=b'\0')
    assert not r.setup('stash', 'list')
    assert (r.root / 'a').read_bytes() == b'worktree edit\n'


def stash_short_ambiguous(r):
    stash_operands(r)
    for flag in ('--a', '--i', '--p', '--pat', '--pathspec-f', '--no-a', '--no-p', '--n', '--no', '--no-',
                 '--pat=x', '--unknown=value', '--no-u', '--no-inter-hunk-context'):
        yield step('stash', 'push', flag)
    for flag in ('--n', '--a', '--i', '--pathspec-fr=-'):
        yield step('stash', 'save', 'message', flag)
    yield step('stash', '--q', '--a')
    assert not r.setup('stash', 'list')


def stash_short_values(r):
    stash_operands(r)
    for flag in ('--m', '--un', '--int', '--pathspec-fr', '--qu=1', '--no-me=1', '--no-i=1',
                 '--no-pathspec-fr=1', '--pathspec-fi=1', '--s=1', '--un=bad', '--int=', '--un=2',
                 '--int=3', '--no-au'):
        yield step('stash', 'push', flag)
    assert not r.setup('stash', 'list')


def stash_short_help(r):
    stash_operands(r)
    for args in (('push', '--q', '--help'), ('save', 'message', '-qh'), ('push', 'a', '--help-all'),
                 ('push', '--pathspec-fr=missing', '-h'), ('push', '--m', '-h', '--help'),
                 ('save', '--q', '--no-pa', '--help'), ('-qh',), ('--q', '--help-all')):
        yield step('stash', *args)
    assert not r.setup('stash', 'list')


def stash_short_patch(r):
    stash_operands(r)
    yield step('stash', 'push', '--patch', '--un=2', '--int', '1', '--au', '--', 'a', data=b'y\n')
    assert r.setup('show', 'refs/stash:a') == b'worktree edit\n'
    r.write('a', b'another edit\n')
    yield step('stash', 'save', '--pa', '--uni=1', '--inter=0', 'skip', data=b'n\n')
    assert (r.root / 'a').read_bytes() == b'another edit\n'
    yield step('stash', 'list')


def stash_short_boundaries(r):
    stash_operands(r)
    r.write('b', b'second\n')
    yield step('stash', 'push', 'a', '--q', '--me', '--')
    assert (r.root / 'b').read_bytes() == b'second\n'
    yield step('stash', 'push', '--qu', '--me', '--pathspec-fr=missing', '--', 'b')
    r.write('-u', b'literal\n')
    yield step('stash', 'push', '--q', '--me=last', '--end-of-options', '-u')
    assert (r.root / '-u').read_bytes() == b'base\n'
    yield step('stash', 'list')


def stash_short_strict(r):
    stash_operands(r)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    for flag in ('--q', '--no-q', '--mess=note', '--a', '--pathspec-fr=-', '--no-i', '--unknown=value'):
        yield step('stash', 'push', flag)
    assert not r.setup('stash', 'list')
    yield step('stash', 'push', '--quiet', '--no-keep-index', '--message=exact')
    yield step('stash', 'list')


def stash_save_options(r):
    stash_operands(r)
    r.write('extra', b'untracked\n')
    yield step('stash', 'save', 'one', '-qu', 'two', '-mignored')
    assert r.setup('show', 'refs/stash^3:extra') == b'untracked\n'
    r.write('a', b'next edit\n')
    yield step('stash', 'save', '-q', '--', 'literal', '-u')
    r.write('a', b'final edit\n')
    yield step('stash', 'save', 'words', '-q', '--end-of-options', '-S')
    yield step('stash', 'list')


def stash_save_rejections(r):
    stash_operands(r)
    yield step('stash', 'save', '-h')
    yield step('stash', 'push', '-h')
    yield step('stash', 'push', '-qz')
    yield step('stash', 'save', 'words', '--unknown')
    yield step('stash', 'save', 'words', '-m')
    yield step('stash', 'save', 'words', '-S')
    yield step('stash', 'push', '-qSu')
    yield step('stash', 'save', 'words', '-pu')
    yield step('stash', '-Su')
    yield step('stash', '-S')
    assert not r.setup('stash', 'list')
    assert r.setup('show', ':a') == b'base\n' and (r.root / 'a').read_bytes() == b'worktree edit\n'


def stash_dash_paths(r):
    stash_operands(r)
    for name in ('-', '-u'):
        r.write(name, b'dash edit\n')
    yield step('stash', 'push', '-qmfirst', '-')
    yield step('stash', 'push', '--end-of-options', '-u')
    assert (r.root / 'a').read_bytes() == b'worktree edit\n'
    yield step('stash', 'push', 'a', '--')
    yield step('stash', '-q', '--end-of-options', 'a')
    assert (r.root / 'a').read_bytes() == b'worktree edit\n'
    yield step('stash', '-qmfinal', '--', 'a')
    yield step('stash', 'list')


def stash_missing_paths(r):
    stash_operands(r)
    yield step('stash', 'push', '--', 'absent', './missing', 'absent', ':^skip')
    yield step('stash', '--', 'a', 'missing', ':!skip')
    yield step('stash', 'push', '--', ':(glob)no*', ':/absent', ':(exclude,icase)sub')
    yield step('-C', 'sub/nest', 'stash', 'push', '--', '../missing', './none', '../../other')
    yield step('--literal-pathspecs', 'stash', 'push', '--', ':!a')
    yield step('stash', 'push', '--', ':^a')
    assert not r.setup('stash', 'list') and (r.root / 'a').read_bytes() == b'worktree edit\n'


def stash_option_values(r):
    stash_operands(r)
    for args in [('-qm',), ('--message',), ('--pathspec-from-file',), ('-qU',), ('-Ubad',),
                 ('--inter-hunk-context=',), ('-qU2',), ('--no-auto-advance', '-p', '--no-patch'),
                 ('-S', '--pathspec-from-file=absent'), ('-pS', '--pathspec-from-file=absent')]:
        yield step('stash', 'push', *args)
    assert not r.setup('stash', 'list') and (r.root / 'a').read_bytes() == b'worktree edit\n'
    r.write('b', b'outside\n')
    yield step('stash', 'push', '-qSU-1', '--no-staged', '--pathspec-from-file=-', '--no-pathspec-from-file',
               '--pathspec-file-nul', data=b'a\0')
    assert (r.root / 'b').read_bytes() == b'outside\n'
    yield step('stash', 'list')


def stash_patch_options(r):
    stash_operands(r)
    yield step('stash', 'push', '-SpU2', '--inter-hunk-context=1', '--', 'a', data=b'y\n')
    assert r.setup('show', 'refs/stash:a') == b'worktree edit\n'
    assert (r.root / 'a').read_bytes() == b'base\n'
    r.write('a', b'another edit\n')
    yield step('stash', 'save', 'skip', '-p', data=b'n\n')
    yield step('stash', '-p', data=b'n\n')
    assert (r.root / 'a').read_bytes() == b'another edit\n'
    yield step('stash', 'list')


def stash_quiet_patch(r):
    stash_operands(r)
    r.write('b', b'leave\n')
    yield step('stash', 'push', '-pqmselected', data=b'y\nn\n')
    assert r.setup('show', 'stash:a') == b'worktree edit\n'
    assert (r.root / 'a').read_bytes() == b'base\n'
    assert (r.root / 'b').read_bytes() == b'leave\n'
    yield step('stash', 'save', '--quiet', '--patch', 'rest', data=b'y\n')
    yield step('stash', 'push', '-pq')
    yield step('stash', 'list')


def stash_quiet_skip(r):
    stash_operands(r)
    yield step('stash', 'push', '-pq', data=b'n\n')
    yield step('stash', 'save', '-qp', data=b'q\n')
    yield step('stash', '-pq', data=b'')
    yield step('stash', 'push', '-pq', '--no-quiet', data=b'n\n')
    assert not r.setup('stash', 'list')
    assert (r.root / 'a').read_bytes() == b'worktree edit\n'


def stash_manual_refresh(r):
    stash_operands(r)
    os.utime(r.write('a', b'base\n'), (1650000000,) * 2)
    yield step('stash', 'push', '-pq', '--no-auto-advance')
    assert b'mtime: 1650000000:0' in r.setup('ls-files', '--debug', 'a')
    assert not r.setup('stash', 'list')
    os.utime(r.write('b', b'base\n'), (1650000001,) * 2)
    r.write('a', b'new work\n')
    yield step('stash', 'push', '-p', '--no-auto-advance', data=b'n\nq\n')
    assert b'mtime: 1650000001:0' in r.setup('ls-files', '--debug', 'b')
    assert (r.root / 'a').read_bytes() == b'new work\n'
    assert not r.setup('stash', 'list')


def stash_manual_single(r):
    stash_operands(r)
    yield step('stash', 'push', '-p', '--no-auto-advance', data=b'y\nn\nq\n')
    assert not r.setup('stash', 'list')
    yield step('stash', 'push', '-p', '--no-auto-advance', data=b'>\n<\nn\ny\nq\n')
    assert r.setup('show', 'stash:a') == b'worktree edit\n'
    yield step('stash', 'list')


def stash_manual_revisit(r):
    stash_operands(r)
    r.write('b', b'second\n')
    yield step('stash', 'save', '--no-auto-advance', '-p', 'revised', data=b'y\n>\ny\n<\nn\nq\n')
    assert r.setup('show', 'stash:a') == b'base\n'
    assert r.setup('show', 'stash:b') == b'second\n'
    assert (r.root / 'a').read_bytes() == b'worktree edit\n'
    assert (r.root / 'b').read_bytes() == b'base\n'
    yield step('stash', 'list')


def stash_manual_wrap(r):
    stash_operands(r)
    r.write('b', b'second\n')
    r.write('sub/nest/c', b'third\n')
    yield step('stash', '-pq', '--no-auto-advance', data=b'<\ny\n>\nY\nQ\n')
    assert r.setup('show', 'stash:a') == b'worktree edit\n'
    assert r.setup('show', 'stash:sub/nest/c') == b'third\n'
    assert (r.root / 'b').read_bytes() == b'second\n'
    yield step('stash', 'show', '--name-status')


def stash_manual_scope(r):
    stash_operands(r)
    r.write('b', b'outside\n')
    yield step('stash', 'push', '-p', '--no-auto-advance', '--', 'a', data=b'y\n')
    assert (r.root / 'b').read_bytes() == b'outside\n'
    yield step('stash', 'push', '-pq', '--no-auto-advance', '--auto-advance', data=b'y\n')
    yield step('stash', 'list')


def stash_manual_index(r):
    stash_operands(r)
    r.setup('add', 'a')
    r.write('a', b'new work\n')
    r.write('b', b'other work\n')
    yield step('stash', 'push', '-pq', '--no-auto-advance', '--no-keep-index', data=b'n\n>\nn\n<\ny\nq\n')
    assert r.setup('show', 'stash^2:a') == b'worktree edit\n'
    assert r.setup('show', 'stash:a') == b'new work\n'
    assert r.setup('show', ':a') == b'base\n'
    assert (r.root / 'b').read_bytes() == b'other work\n'
    yield step('status', '--porcelain=v2', '-z')


def manual_hunks(r):
    before = b''.join(b'%02d\n' % n for n in range(24))
    r.write('a', before)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('a', before.replace(b'03', b'first').replace(b'19', b'second'))
    return before


def stash_manual_hunks(r):
    before = manual_hunks(r)
    yield step('stash', 'push', '-p', '--no-auto-advance', data=b'y\ny\nn\nq\n')
    assert r.setup('show', 'stash:a') == before.replace(b'19', b'second')
    assert (r.root / 'a').read_bytes() == before.replace(b'03', b'first')
    yield step('stash', 'show', '-p')


def stash_manual_bulk(r):
    before = manual_hunks(r)
    yield step('stash', 'push', '-p', '--no-auto-advance', data=b'n\nK\na\nq\n')
    assert r.setup('show', 'stash:a') == before.replace(b'19', b'second')
    assert (r.root / 'a').read_bytes() == before.replace(b'03', b'first')
    yield step('stash', '-pq', '--no-auto-advance', data=b'y\nd\nq\n')
    assert (r.root / 'a').read_bytes() == before


def manual_help(r, command):
    stash_operands(r)
    r.write('b', b'other\n')
    yield step(command, '-p', '--no-auto-advance', data=b'?\nn\n?\n>\ny\n?\nq\n')
    yield step('status', '--porcelain=v2', '-z')


def add_manual_revisit(r):
    stash_operands(r)
    r.write('b', b'other\n')
    yield step('add', '-p', '--no-auto-advance', data=b'y\n>\nn\n<\nn\n>\ny\nq\n')
    assert r.setup('show', ':a') == b'base\n'
    assert r.setup('show', ':b') == b'other\n'
    yield step('diff', '--cached')


def stash_cleanup_order(r):
    seed(r)
    for name in ('flat', 'dir/mid', 'sub/dir/deep'):
        os.utime(r.write(name, b'tracked\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested files')
    for name in ('flat', 'dir/mid', 'sub/dir/deep'):
        r.write(name, b'edit\n')
        r.write(name + '.new', b'untracked\n')
    yield step('stash', 'push', '-q', '-u', '-m', 'mixed depths')
    yield step('ls-tree', '-r', 'stash^3')
    for name in ('flat', 'dir/mid', 'sub/dir/deep'):
        assert (r.root / name).read_bytes() == b'tracked\n'
        assert not (r.root / (name + '.new')).exists()
        r.write(name, b'staged\n')
    r.setup('add', '.')
    r.setup('rm', '-q', 'a')
    yield step('stash', 'push', '--staged', '-m', 'nested staged')
    yield step('ls-tree', '-r', 'stash^2')
    yield step('status', '--porcelain=v2')


def rm_attributes(r):
    removal_tree(r)
    (r.root / 'sub/.gitattributes').unlink()
    r.write('sub/local.sel', b'keep dirty\n')
    yield step('rm', '-n', '-r', ':(attr:pick)', ':(exclude,attr:kind=local)')
    yield step('rm', '-r', ':(attr:pick kind=text)')
    assert (r.root / 'sub/local.sel').read_bytes() == b'keep dirty\n'
    yield step('ls-files', '--stage')
    yield step('diff', '--cached', '--name-status', '-z')
    yield step('rm', '--cached', ':(attr:-pick)keep.bin')
    assert (r.root / 'keep.bin').read_bytes() == b'base\n'
    yield step('status', '--porcelain=v2', '-z')


def rm_exclusions(r):
    removal_tree(r)
    yield step('rm', '-n', 'top.sel', ':(exclude)top.sel')
    yield step('rm', '-n', 'top.sel', ':(exclude)absent')
    yield step('rm', '-n', 'sub/*', ':(exclude)sub/nested')
    yield step('rm', '-n', ':(glob)sub/*.sel', ':!sub/local.sel')
    yield step('rm', '-n', '-r', ':(exclude,attr:pick)')
    yield step('-C', 'sub', 'rm', '-rn', ':(exclude,top)sub/local.sel')
    yield step('-C', 'sub', 'rm', '-r', '--', ':(exclude,attr:pick)')
    assert (r.root / 'keep.bin').read_bytes() == b'base\n'
    yield step('ls-files', '-z')
    yield step('status', '--porcelain=v2', '-z')


def rm_attribute_errors(r):
    removal_tree(r)
    before = (r.root / '.git/index').read_bytes()
    for args in ((':(attr:pick)',), (':(attr:pick)sub/',), (':(exclude)top.sel',),
                 ('sub', ':(exclude)sub'), (':(attr:pick)keep.bin',), ('top.sel', ':(attr:missing)'),
                 (':(exclude)absent', 'missing'), ('missing', 'sub'), ('sub', 'missing'),
                 ('--ignore-unmatch', ':(attr:pick)sub'), ('top.sel/', ':(exclude)keep.bin')):
        yield step('rm', '-f', *args)
        assert (r.root / '.git/index').read_bytes() == before
        assert (r.root / 'top.sel').read_bytes() == b'base\n'
    yield step('rm', '--ignore-unmatch', ':(attr:missing)', ':(attr:pick)top.sel')
    yield step('ls-files', '-z')


def rm_attribute_files(r):
    removal_tree(r)
    yield step('rm', '-n', '--pathspec-from-file=-', data=b':(attr:pick)sub/*\n:(exclude)sub/new.sel\n')
    yield step('rm', '--cached', '--pathspec-from-file=-', '--pathspec-file-nul',
               data=b':(attr:pick)sub/*\0:(exclude,attr:kind=local)\0')
    yield step('ls-files', '--stage')
    yield step('status', '--porcelain=v2', '-uall')
    yield step('-C', 'sub', 'rm', '-r', ':(top,attr:pick)', ':!local.sel')
    yield step('ls-files', '-z')


def rm_attribute_modes(r):
    r.write('plain', b'normal\n')
    r.write('exe', b'executable\n').chmod(0o755)
    (r.root / 'link').symlink_to('plain')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'modes')
    yield step('rm', '-rn', ':(attr:builtin_objectmode=100755)')
    yield step('rm', '-r', ':(exclude,attr:builtin_objectmode=100644)')
    yield step('ls-files', '--stage')
    assert (r.root / 'plain').read_bytes() == b'normal\n'


def rm_attribute_gitlink(r):
    seed(r)
    r.setup('init', '-qb', 'main', '--object-format=' + r.algo, 'child')
    r.setup('-C', 'child', 'commit', '-qm', 'first', '--allow-empty')
    r.setup('add', 'child')
    yield step('rm', '--cached', '-rn', '.', ':(exclude)child/')
    yield step('rm', '--cached', '-f', 'child/', ':(exclude,attr:builtin_objectmode=160000)')
    before = (r.root / '.git/index').read_bytes()
    yield step('rm', '--cached', ':(attr:builtin_objectmode=160000)child/')
    assert (r.root / '.git/index').read_bytes() == before
    yield step('ls-files', '--stage')
    r.setup('commit', '-qm', 'record child')
    yield step('rm', '--cached', ':(attr:builtin_objectmode=160000)child/')
    yield step('ls-files', '--stage')
    yield step('-C', 'child', 'rev-parse', 'HEAD')


def rm_cwd_replacement(r):
    r.write('sub', b'file\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'tracked file')
    (r.root / 'sub').unlink()
    r.write('sub/untracked', b'keep\n')
    index = r.root / '.git/index'
    before = index.read_bytes()
    for arg in ('.', ':(exclude)foo', ':(attr:!pick)'):
        yield step('-C', 'sub', 'rm', '--cached', '-r', arg)
        assert index.read_bytes() == before
    yield step('-C', 'sub', 'rm', '--cached', ':(top,attr:!pick)sub')
    assert (r.root / 'sub/untracked').read_bytes() == b'keep\n'
    yield step('ls-files', '--stage')


def rm_attribute_dirty(r):
    removal_tree(r)
    r.write('top.sel', b'local edit\n')
    r.write('sub/local.sel', b'staged edit\n')
    r.setup('add', 'sub/local.sel')
    index = r.root / '.git/index'
    before = index.read_bytes()
    yield step('rm', '-r', ':(attr:pick)')
    assert index.read_bytes() == before
    assert (r.root / 'top.sel').read_bytes() == b'local edit\n'
    assert (r.root / 'sub/new.sel').read_bytes() == b'base\n'
    yield step('rm', '-r', ':(attr:pick)', ':!top.sel', ':(exclude,attr:kind=local)')
    yield step('ls-files', '--stage')
    yield step('status', '--porcelain=v2')


def rm_recursive_match(r):
    for name in ('x*/file', 'plain', 'other/y'):
        r.write(name, b'input\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'recursive match')
    for arg in ('x*', ':(glob)x*', ':(literal)x*'):
        yield step('rm', '-f', arg)
        assert (r.root / 'x*/file').read_bytes() == b'input\n'
    yield step('rm', '-n', 'other/*')
    yield step('rm', '-r', 'x*')
    yield step('ls-files', '-z')


def add_patch_link(r, action):
    child = 'child tree'
    r.setup('init', '-qb', 'main', '--object-format=' + r.algo, child)
    r.setup('-C', child, 'commit', '-qm', 'first', '--allow-empty')
    r.write('a', b'base\n')
    r.setup('add', 'a', child)
    r.setup('commit', '-qm', 'parent')
    old = r.setup('rev-parse', 'HEAD:' + child)
    r.setup('-C', child, 'commit', '-qm', 'second', '--allow-empty')
    tip = r.setup('-C', child, 'rev-parse', 'HEAD')
    dirty = r.write(child + '/untracked', b'keep\n')
    if action == 'automatic':
        yield step('-c', 'core.abbrev=12', 'add', '-p', data=b'p\nn\n')
        assert r.setup('rev-parse', ':' + child) == old
        yield step('stage', '-p', data=b'y\n')
    elif action == 'mixed':
        r.write('a', b'changed\n')
        yield step('add', '-p', '--no-auto-advance', data=b'n\n>\ny\n<\ny\nq\n')
        assert r.setup('show', ':a') == b'changed\n'
    else:
        yield step('add', '-p', '--no-auto-advance', data=b'y\nn\nq\n')
        assert r.setup('rev-parse', ':' + child) == old
        yield step('add', '-p', '--no-auto-advance', data=b'n\ny\nq\n')
    assert r.setup('rev-parse', ':' + child) == tip != old
    assert r.setup('ls-files', '--stage', child).startswith(b'160000 ')
    assert dirty.read_bytes() == b'keep\n'
    yield step('ls-files', '--stage', '-z')
    yield step('diff', '--cached', '--raw', '-z')


def add_patch_empty(r, manual):
    gone = r.write('gone', b'')
    r.setup('add', 'gone')
    r.setup('commit', '-qm', 'empty')
    gone.unlink()
    r.write('new', b'')
    r.setup('add', '-N', 'new')
    if manual:
        yield step('stage', '-p', '--no-auto-advance', data=b'y\nn\n>\nn\ny\nq\n')
        assert r.setup('ls-files') == b'gone\nnew\n'
        yield step('add', '-p', '--no-auto-advance', data=b'y\nq\n')
    else:
        yield step('add', '-p', data=b'n\n')
        assert r.setup('diff', '--cached', '--name-only') == b''
        yield step('add', '-p', data=b'p\ny\ny\n')
    assert r.setup('ls-files') == b'new\n'
    assert r.setup('diff', '--cached', '--name-only', '--no-renames') == b'gone\nnew\n'
    yield step('ls-files', '--stage')


def add_patch_binary_mode(r):
    f = r.write('binary', b'a\0b')
    r.setup('add', 'binary')
    r.setup('commit', '-qm', 'plain')
    f.chmod(0o755)
    yield step('add', '-p', data=b'y\n')
    assert r.setup('ls-files', '--stage').startswith(b'100755 ')
    f.chmod(0o644)
    yield step('add', '-p', '--no-auto-advance', data=b'y\nq\n')
    assert r.setup('ls-files', '--stage').startswith(b'100644 ')
    f.write_bytes(b'changed\0content')
    yield step('add', '-p', data=b'y\n')
    assert r.setup('show', ':binary') == b'a\0b'


def add_patch_mode(r, manual):
    f = r.write('script', b'original\n')
    r.setup('add', 'script')
    r.setup('commit', '-qm', 'plain')
    f.chmod(0o755)
    if manual:
        yield step('add', '-p', '--no-auto-advance', data=b'y\nn\nq\n')
        assert r.setup('ls-files', '--stage').startswith(b'100644 ')
        yield step('stage', '-p', '--no-auto-advance', data=b'y\nq\n')
    else:
        yield step('add', '-p', data=b'p\ny\n')
    assert r.setup('ls-files', '--stage').startswith(b'100755 ')
    assert r.setup('show', ':script') == b'original\n'
    f.chmod(0o644)
    f.write_bytes(b'changed\n')
    yield step('add', '-p', data=b'n\ny\n')
    assert r.setup('ls-files', '--stage').startswith(b'100755 ')
    assert r.setup('show', ':script') == b'changed\n'
    yield step('diff', '--cached', '--raw')


def add_patch_labels(r):
    names = ('a space', 'b \nline', 'c\ttab', 'd"quote', 'e\\slash', 'f-é')
    for name in names:
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in names:
        r.write(name, b'changed\n')
    yield step('add', '-p', data=b'n\n' * len(names))
    yield step('-c', 'core.quotePath=false', 'stage', '-p', data=b'y\n' * len(names))
    for name in names:
        assert r.setup('show', ':' + name) == b'changed\n'
    yield step('diff', '--cached', '--name-only', '-z')


def add_patch_null_labels(r):
    old, new = 'gone \nline', 'new \tname'
    os.utime(r.write(old, b'old\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    (r.root / old).unlink()
    r.write(new, b'new\n')
    r.setup('add', '-N', new)
    yield step('add', '-p', data=b'p\ny\ny\n')
    assert r.setup('ls-files', '-z') == new.encode() + b'\0'
    yield step('diff', '--cached', '--name-status', '-z')


def menu_update(r):
    stash_operands(r)
    r.write('b', b'other edit\n')
    yield step('add', '-i', data=b'up\n1\n\nst\nu\n*\ns\nqu\n')
    assert r.setup('show', ':a') == b'worktree edit\n'
    assert r.setup('show', ':b') == b'other edit\n'
    yield step('ls-files', '--stage')


def menu_revert(r):
    stash_operands(r)
    r.setup('add', 'a')
    r.write('a', b'newer\n')
    yield step('stage', '--interact', data=b'r\na\n\ns\nu\n*\nq\n')
    assert r.setup('show', ':a') == b'newer\n'
    yield step('diff', '--cached')


def menu_add(r):
    stash_operands(r)
    for name in ('fresh', 'friend', 'other'):
        r.write(name, name.encode() + b'\n')
    yield step('add', '-i', data=b'a\n2-\n-3\n\ns\nr\n*\ns\na\n1-2\n\nq\n')
    assert r.setup('ls-files', 'fresh', 'friend', 'other') == b'fresh\nfriend\n'
    yield step('diff', '--cached', '--name-only')


def menu_prefixes(r):
    stash_operands(r)
    for name in ('-dash', '1digit', 'alpha', 'alphabet', 'alps', 'else', 'elsewhere', 'new one'):
        r.write(name, b'new\n')
    yield step('add', '-i', data=b'a\nal\nalps,new\n-8\n1,2\n\nq\n')
    assert r.setup('ls-files', '--', '-dash', '1digit', 'alps', 'new one') == b'-dash\n1digit\nalps\n'
    yield step('diff', '--cached', '--name-only')


def menu_patch_context(r):
    before = manual_hunks(r)
    yield step('add', '-iU1', '--no-auto-advance', data=b'p\n1\n\ny\nq\ns\nd\n1\nq\n')
    assert r.setup('show', ':a') == before.replace(b'03', b'first')
    yield step('diff', '--cached')
    yield step('diff')


def menu_patch_joined(r):
    manual_hunks(r)
    yield step('stage', '-i', '--unified=2', '--inter-hunk-context=16', data=b'p\n*\ny\nd\n*\nq\n')
    assert r.setup('show', ':a') == (r.root / 'a').read_bytes()
    yield step('ls-files', '-s')


def menu_patch_revisit(r):
    stash_operands(r)
    r.write('b', b'other edit\n')
    yield step('add', '-i', '--no-auto-advance', data=b'p\n*\ny\n>\ny\n<\nn\nq\ns\nq\n')
    assert r.setup('show', ':a') == b'base\n'
    assert r.setup('show', ':b') == b'other edit\n'
    yield step('diff', '--cached', '--name-only')


def menu_patch_then_update(r):
    before = manual_hunks(r)
    yield step('add', '-i', data=b'p\na\n\ny\nn\ns\nu\n*\ns\nq\n')
    assert r.setup('show', ':a') == before.replace(b'03', b'first').replace(b'19', b'second')
    yield step('diff', '--cached')


def menu_help(r):
    stash_operands(r)
    yield step('add', '-i', data=b'?\n\nh\nu\n?\nwrong\n\np\n\nq\n')
    assert not r.setup('diff', '--cached', '--name-only')


def menu_empty(r):
    stash_operands(r)
    r.setup('restore', 'a')
    yield step('add', '--interactive', data=b'a\nu\np\nr\nd\ns\nq\n')
    r.write('a', b'\0binary')
    yield step('add', '-i', data=b'p\nq\n')
    assert not r.setup('diff', '--cached', '--name-only')


def menu_eof(r):
    stash_operands(r)
    yield step('add', '-i', data=b'u\n1\n')
    assert r.setup('show', ':a') == b'worktree edit\n'
    yield step('add', '-i', data=b'r\n')
    assert r.setup('show', ':a') == b'worktree edit\n'


def menu_literal(r):
    for name in ('dir/[ab]', 'dir/a', 'dir/b'):
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    for name in ('dir/[ab]', 'dir/a', 'dir/b'):
        r.write(name, b'modified\n')
    yield step('--literal-pathspecs', '-C', 'dir', 'add', '-iU1', '.', data=b'p\n1\n\ny\nq\n')
    assert r.setup('diff', '--cached', '--name-only') == b'dir/[ab]\n'
    yield step('diff', '--cached')


def add_clusters(r):
    stash_operands(r)
    (r.root / 'b').unlink()
    r.write('extra', b'new\n')
    yield step('add', '-nvu')
    yield step('stage', 'extra', '-vnA')
    assert not r.setup('diff', '--cached', '--name-only')
    yield step('add', '-vu')
    assert r.setup('diff', '--cached', '--name-status') == b'M\ta\nD\tb\n'
    yield step('stage', '-vA')
    yield step('ls-files', '--stage', '-z')


def add_long_prefixes(r):
    stash_operands(r)
    r.write('other', b'new\n')
    yield step('add', '--dry', '--ver', '--upd')
    yield step('stage', 'a', '--verbose', '--no-ver', '--up')
    assert r.setup('show', ':a') == b'worktree edit\n'
    yield step('add', '--al', '--no-al', '--no-ignore-rem', '--dry', 'other')
    yield step('add', '--upd', '--no-u', '--al', 'other')
    yield step('diff', '--cached', '--name-status')


def add_negations(r):
    stash_operands(r)
    r.write('extra', b'new\n')
    yield step('add', '-nv', '--no-dry-run', '--no-verbose', 'a')
    assert r.setup('show', ':a') == b'worktree edit\n'
    yield step('add', '-N', '--no-intent-to-add', '--renormalize', '--no-renormalize',
               '--refresh', '--no-refresh', '--sparse', '--no-sparse', 'extra')
    assert r.setup('show', ':extra') == b'new\n'
    r.write('b', b'edit\n')
    yield step('add', '-pie', '--no-patch', '--no-edit', '--no-interactive', '-nv', 'b')
    assert r.setup('show', ':b') == b'base\n'
    yield step('add', '--resolved', '--no-resolved', '--ignore-missing', '--no-ignore-missing', 'b')
    yield step('diff', '--cached', '--name-only')


def add_removal_order(r):
    stash_operands(r)
    (r.root / 'b').unlink()
    yield step('add', '-A', '--ignore-removal', 'a', 'b')
    assert r.setup('show', ':b') == b'base\n'
    yield step('add', '--no-all', '--no-ignore-removal', '-n')
    yield step('stage', '-u', '--no-all')
    yield step('diff', '--cached', '--name-status')


def add_force_order(r):
    seed(r)
    r.write('.git/info/exclude', b'*.tmp\n')
    r.write('file.tmp', b'ignored\n')
    yield step('add', '-fnv', 'file.tmp')
    yield step('add', '-f', '--no-fo', '--dry', '--ignore-miss', 'file.tmp')
    assert not r.setup('ls-files', 'file.tmp')
    yield step('stage', '--no-force', '-fv', 'file.tmp')
    assert r.setup('show', ':file.tmp') == b'ignored\n'


def add_chmod_order(r):
    seed(r)
    r.write('a', b'edit\n')
    yield step('add', '--chmod=invalid', '--no-chmod', 'a')
    yield step('add', '--chmod', '+x', 'a')
    assert r.setup('ls-files', '-s', 'a').startswith(b'100755 ')
    yield step('stage', '--ch=+x', '--ch', '-x', 'a')
    assert r.setup('ls-files', '-s', 'a').startswith(b'100644 ')
    yield step('add', '--ch=bad', '--chmod=+x', 'a')
    yield step('ls-files', '--stage')


def add_dash_operands(r):
    stash_operands(r)
    for name in ('-', '-u', '--help', '--no-dry-run', '--'):
        r.write(name, b'literal\n')
    yield step('add', '-vn', '-', '--', '-u', '--no-dry-run')
    assert not r.setup('diff', '--cached', '--name-only')
    yield step('add', '-', '--end-of-options', '-u', '--help', '--no-dry-run', '--')
    assert r.setup('show', ':a') == b'base\n'
    yield step('diff', '--cached', '--name-only', '-z')


def add_path_aliases(r):
    stash_operands(r)
    r.write('b', b'second\n')
    r.write('line\nname', b'newline\n')
    yield step('add', '--pathspec-fr=-', '--no-pathspec-fr', '--pathspec-fi', data=b'a\0line\nname\0')
    assert r.setup('show', ':b') == b'base\n'
    assert r.setup('show', ':line\nname') == b'newline\n'
    r.write('-n', b'"b"\n')
    yield step('stage', '--pathspec-from-file=absent', '--pathspec-fro', '-n', '--pathspec-fi', '--no-pathspec-fi')
    assert r.setup('show', ':b') == b'second\n'
    yield step('ls-files', '-z')


def add_option_values(r):
    stash_operands(r)
    for flag in ('--chmod', '--unified', '--inter-hunk-context', '--pathspec-fr', '-nvU', '--chmod=bad',
                 '--chmod=', '--no-chmod=+x', '--no-pathspec-fr=-', '--no-verbose=0', '--dry=1', '--force=1',
                 '--pathspec-fi=1', '--no-ignore-rem=bad', '--refresh=1', '--ignore-errors=1'):
        yield step('add', flag)
    assert not r.setup('diff', '--cached', '--name-only')


def add_option_conflicts(r):
    stash_operands(r)
    for args in (('-uA',), ('-u', '--no-ignore-removal'), ('-nA', '--resolved'), ('--upd', '--res'),
                 ('-uA', '--resolved'), ('-pn',), ('-ni',), ('--patch', '--dry-run', '--pathspec-fr=absent'),
                 ('--pathspec-fr=absent', '-uA'), ('--pathspec-fr=absent', '--chmod=x'),
                 ('--pathspec-fr=absent', '--ignore-missing'), ('--pathspec-fr=-', 'a'), ('--pathspec-fi',)):
        yield step('add', *args)
    assert not r.setup('diff', '--cached', '--name-only')


def add_option_context(r):
    stash_operands(r)
    for flag in ('-nU', '-nUoops', '-nU-2', '--un=', '--un=0x10', '--inter-h=2k', '--inter-h=-2',
                 '--no-auto-advance', '--un=0'):
        yield step('add', flag)
    yield step('add', '-nU-2', '-U-1', '--inter-h=-1', 'a')
    yield step('add', '-pU1', '--inter-h=0', '--', 'a', data=b'y\n')
    assert r.setup('show', ':a') == b'worktree edit\n'


def add_option_ambiguity(r):
    stash_operands(r)
    for flag in ('--i', '--in', '--inter', '--no-in', '--no-a', '--u', '--no-un', '--re', '--pathspec-f',
                 '--p=1', '--n', '--no-', '-nvz', '--unknown=bad'):
        yield step('add', flag)
    assert not r.setup('diff', '--cached', '--name-only')


def add_option_help(r):
    stash_operands(r)
    yield step('add', 'a', '-vh')
    yield step('stage', '--dry', '--help')
    yield step('add', '--chmod=bad', '--help-all')
    yield step('add', '--chmod', '--help', 'a')
    yield step('add', '-vU', '--help', 'a')
    assert not r.setup('diff', '--cached', '--name-only')


def add_help_options(repo, args, stdout):
    # Compare the synopsis and supported switches, not translated descriptions or column widths.
    synopsis, options = stdout.split(b'\n\n', 1)
    for name in (b'dry-run', b'verbose', b'interactive', b'patch', b'auto-advance', b'edit', b'force', b'update',
                 b'renormalize', b'resolved', b'intent-to-add', b'all', b'ignore-removal', b'refresh', b'ignore-errors',
                 b'ignore-missing', b'sparse', b'chmod', b'pathspec-from-file', b'pathspec-file-nul'):
        assert b'--[no-]' + name in options or (b'--' + name in options and b'--no-' + name in options), name
    for flag in (b'--unified', b'--inter-hunk-context', b'-U', b'-A', b'-N'):
        assert flag in options, flag
    if '--help-all' in args:
        assert b'warn-embedded-repo' in options
    return synopsis


add_option_help.observe = add_help_options


def add_option_strict(r):
    stash_operands(r)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    for flag in ('--dry', '--upd', '--no-u', '--pathspec-fr=-', '--ch=+x', '--inte', '--no-a'):
        yield step('add', flag)
    assert not r.setup('diff', '--cached', '--name-only')
    yield step('stage', '--no-verbose', '--update', '--', 'a')
    yield step('diff', '--cached', '--name-only')


def resolution_inputs(r, *names):
    os.utime(r.write('ordinary', b'base\n'), (1600000000,) * 2)
    r.setup('add', 'ordinary')
    r.setup('commit', '-qm', 'base')
    r.write('ordinary', b'leave unstaged\n')
    r.write('untracked', b'leave alone\n')
    ids = [r.setup('hash-object', '-w', '--stdin', data=data).strip()
           for data in (b'base\n', b'left\n', b'right\n')]
    rows = [b'100644 %s %d\t%s\n' % (oid, stage, name.encode())
            for name in names for stage, oid in enumerate(ids, 1)]
    r.setup('update-index', '--index-info', data=b''.join(rows))
    return r.setup('ls-files', '-u')


def add_resolved_batch(r):
    before = resolution_inputs(r, 'a', 'b', 'c', 'gone')
    r.write('a', b'answer\n')
    r.write('b', b'left\n=======\nright\n')
    r.write('c', b'other\n>>>>>>> branch\n')
    yield step('add', '-v', '--resolved')
    assert r.setup('ls-files', '-u') == before
    assert not r.setup('ls-files', '--resolve-undo')
    r.write('b', b'left\n')
    r.write('c', b'combined\n')
    yield step('add', '-n', '--resolved')
    assert r.setup('ls-files', '-u') == before
    yield step('stage', '-v', '--reso')
    assert r.setup('ls-files', '--resolve-undo') == before
    assert not r.setup('ls-files', '-u') and not r.setup('ls-files', 'gone', 'untracked')
    assert r.setup('show', ':ordinary') == b'base\n'
    yield step('ls-files', '--stage', '--resolve-undo', '-z')
    yield step('add', '--resolved')


def add_resolved_merge(r):
    for name in ('modify', 'delete', 'outside'):
        os.utime(r.write(name, b'base\n'), (1600000000,) * 2)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'side')
    r.setup('rm', '-q', 'delete')
    for name in ('modify', 'new'):
        r.write(name, b'side\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'side')
    r.setup('checkout', '-q', 'main')
    for name in ('modify', 'new', 'delete'):
        r.write(name, b'main\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'main')
    assert r.call(r.git, ('merge', '--no-edit', 'side'))[0] == 1
    before = r.setup('ls-files', '-u')
    assert before.count(b'\n') == 7
    r.write('outside', b'unstaged\n')
    (r.root / 'delete').unlink()
    yield step('add', '--resolved')
    assert r.setup('ls-files', '-u') == before
    for name in ('modify', 'new'):
        r.write(name, b'merged\n')
    yield step('add', '--resolved')
    assert r.setup('ls-files', '--resolve-undo') == before
    assert r.setup('show', ':outside') == b'base\n'
    yield step('status', '--porcelain=v2', '-z')
    yield step('write-tree')


def add_resolved_scope(r):
    resolution_inputs(r, 'one/a', 'one/b', 'two/c')
    r.write('one/a', b'answer\n')
    r.write('one/b', b'<<<<<<< ours\n')
    r.write('two/c', b'other\n')
    yield step('-C', 'one', 'add', '--resolved', '.', ':(exclude)b')
    assert r.setup('show', ':one/a') == b'answer\n'
    yield step('add', '--resolved', '--pathspec-from-file=-', '--pathspec-file-nul', data=b'two/*\0')
    assert r.setup('ls-files', '-u').count(b'\n') == 3
    yield step('add', '--resolved', 'one/b')
    yield step('ls-files', '--resolve-undo')


def add_resolved_empty(r):
    resolution_inputs(r)
    yield step('add', '--resolved')
    yield step('add', '--resolved', 'ordinary')
    yield step('add', '--resolved', 'untracked')
    yield step('add', '--resolved', 'missing')
    assert not r.setup('diff', '--cached', '--name-only')
    yield step('status', '--short')


def add_resolved_markers(r):
    before = resolution_inputs(r, 'pick')
    for line in (b'<<<<<<< HEAD\n', b'>>>>>>> side', b'||||||| base\r\n', b'=======\n', b'=======\tmore',
                 b'<<<<<<< label\0binary\n'):
        r.write('pick', b'prefix\n' + line)
        yield step('add', '--resolved', 'pick')
        assert r.setup('ls-files', '-u') == before
    r.write('pick', b'<<<<<<<\n>>>>>>>\tlabel\n========\n =======\n|||||| short\n=======')
    yield step('add', '--resolved')
    assert not r.setup('ls-files', '-u')
    yield step('ls-files', '--resolve-undo')


def add_resolved_attributes(r):
    before = resolution_inputs(r, 'short', 'long', 'def')
    r.write('.gitattributes', b'short conflict-marker-size=3\nlong conflict-marker-size=9\ndef conflict-marker-size=0\n')
    r.write('short', b'<<< ours\n')
    r.write('long', b'||||||||| base\n')
    r.write('def', b'=======\n')
    for name in ('short', 'long', 'def'):
        yield step('add', '--resolved', name)
        assert r.setup('ls-files', '-u') == before
    for name in ('short', 'long'):
        r.write(name, b'<<<<<<< data\n')
    yield step('add', '--resolved', 'short', 'long')
    assert r.setup('ls-files', '-u') == r.setup('ls-files', '-u', 'def')
    yield step('ls-files', '--stage')


def add_resolved_selection(r):
    resolution_inputs(r, 'a', 'b')
    r.write('.gitattributes', b'a pick\n')
    r.write('a', b'answer\n')
    r.write('b', b'<<<<<<< other\n')
    yield step('add', '--resolved', ':(attr:pick)ordinary')
    yield step('add', '--resolved', ':(attr:pick)untracked')
    yield step('add', '--resolved', ':(attr:pick)')
    assert r.setup('show', ':a') == b'answer\n'
    assert r.setup('ls-files', '-u') == r.setup('ls-files', '-u', 'b')
    yield step('ls-files', '--stage')


def add_resolved_binary(r):
    resolution_inputs(r, 'binary', 'link', 'exec')
    r.write('binary', b'binary\0line\n=======\n')
    (r.root / 'link').symlink_to('<<<<<<< target')
    r.write('exec', b'resolved\n').chmod(0o755)
    yield step('add', '--resolved')
    assert r.setup('ls-files', '-s', 'exec').startswith(b'100755 ')
    assert r.setup('ls-files', '-s', 'link').startswith(b'120000 ')
    assert not r.setup('ls-files', '-u')
    yield step('ls-files', '--resolve-undo', '-z')


def add_resolved_filter(r):
    before = resolution_inputs(r, 'a', 'b')
    r.write('.gitattributes', b'a filter=upper\nb filter=upper\n')
    r.setup('config', 'filter.upper.clean', 'echo run >>calls; tr a-z A-Z')
    r.write('a', b'answer\n')
    r.write('b', b'<<<<<<< label\n')
    yield step('add', '--resolved')
    assert not (r.root / 'calls').exists() and r.setup('ls-files', '-u') == before
    r.write('b', b'other\n')
    yield step('add', '--resolved')
    assert (r.root / 'calls').read_bytes() == b'run\nrun\n'
    assert r.setup('show', ':a') == b'ANSWER\n'
    yield step('ls-files', '--stage')


def add_attributes(r):
    r.write('.gitattributes', b'*.sel pick kind=text\n*.bin -pick\n')
    r.write('sub/.gitattributes', b'local.sel kind=local\n')
    for name in ('gone.sel', 'kept.bin', 'sub/old.sel', 'sub/plain'):
        os.utime(r.write(name, b'base\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attribute input')
    (r.root / 'gone.sel').unlink()
    (r.root / 'sub/.gitattributes').unlink()
    for name in ('kept.bin', 'sub/old.sel', 'sub/plain', 'sub/local.sel', 'sub/new.sel', 'file.sel', 'new.bin'):
        r.write(name, b'changed\n')
    yield step('add', '-n', '--all', ':(attr:pick)', ':(exclude,attr:kind=local)')
    yield step('add', '--all', ':(attr:pick kind=text)')
    yield step('diff', '--cached', '--name-status', '-z')
    yield step('-C', 'sub', 'add', '.', ':(exclude,attr:kind=local)')
    yield step('ls-files', '--stage')
    yield step('add', '--pathspec-from-file=-', '--pathspec-file-nul', data=b':(attr:-pick)\0:(attr:kind=local)\0')
    yield step('status', '--porcelain=v2', '-z')


def add_attribute_directories(r):
    r.write('.gitattributes', b'*.sel pick\nparent pick\nchild/ pick\n')
    r.write('tracked/base', b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directory gates')
    for directory in ('parent', 'parent/child', 'parent/other', 'other', 'tracked'):
        for name in ('a.sel', 'b'):
            r.write(directory + '/' + name, b'new\n')
    yield step('add', '-n', ':(attr:pick)other/a.sel')
    yield step('add', '-n', ':(attr:pick)other/*.sel')
    yield step('add', ':(attr:pick)other/a.sel', 'other/b')
    yield step('ls-files', '-z')
    yield step('add', '-n', ':(attr:pick)')
    yield step('add', '-A', ':(attr:pick)')
    yield step('ls-files', '--stage')
    yield step('status', '--porcelain=v2', '-uall')


def add_attribute_exclusions(r):
    r.write('.gitattributes', b'a* first\nb* second\n')
    for name in ('a', 'b', 'sub/a', 'sub/b'):
        os.utime(r.write(name, b'tracked\n'), (1600000000, 1600000000))
    r.setup('add', '.')
    r.setup('commit', '-qm', 'negative selection')
    for name in ('a', 'b', 'sub/a', 'sub/b', 'sub/another', 'sub/blocked'):
        r.write(name, b'modified\n')
    yield step('add', '-n', ':(exclude,attr:second)sub/*')
    yield step('-C', 'sub', 'add', '-n', ':(exclude,attr:second)')
    yield step('add', '--all', '--pathspec-from-file=-', data=b':(exclude,attr:second)\n')
    yield step('diff', '--cached', '--name-only', '-z')
    yield step('status', '--porcelain=v2')


def add_attribute_ignored(r):
    r.write('.gitattributes', b'*.sel pick\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'selection')
    r.write('.git/info/exclude', b'hide*\n')
    for path in ('a.sel', 'hide.sel', 'hide.txt', 'hide-dir/file.sel', 'other'):
        r.write(path, b'new\n')
    yield step('add', '-n', ':(attr:pick)hide.txt')
    yield step('add', '-n', ':(attr:pick)hide-dir/file.sel')
    yield step('add', '-n', ':(attr:pick)hide*')
    yield step('add', '-n', ':(attr:pick)*', ':(exclude)hide.txt')
    yield step('add', '-n', ':(attr:pick)', ':(exclude)hide-dir/*', ':(exclude)hide.txt*')
    yield step('add', '-n', ':(attr:pick)', ':(exclude)absent/file')
    yield step('add', ':(attr:pick)hide.sel', 'a.sel')
    yield step('ls-files', '--stage')
    yield step('add', '-f', ':(attr:pick)')
    yield step('ls-files', '--stage')


def add_attribute_missing(r):
    seed(r)
    r.write('.git/info/attributes', b'*.sel pick\n')
    r.write('new.sel', b'new\n')
    index = r.root / '.git/index'
    before = index.read_bytes()
    for spec in (':(attr:missing)', ':(attr:pick)a', ':(attr:missing)new.sel', ':(attr:pick)missing',
                 ':(glob,attr:missing)new.sel', ':(icase,attr:missing)new.sel'):
        yield step('add', '--', spec)
        assert index.read_bytes() == before
    yield step('add', '-u', ':(attr:pick)new.sel')
    yield step('add', '-u', '--ignore-errors', ':(attr:pick)new.sel')
    yield step('add', '-u', ':(attr:pick)new.sel', 'missing')
    yield step('add', ':(attr:pick)', 'missing')
    assert index.read_bytes() == before


def add_attribute_modes(r):
    seed(r)
    r.write('plain', b'normal\n')
    r.write('exe', b'executable\n').chmod(0o755)
    (r.root / 'link').symlink_to('plain')
    yield step('add', '-n', ':(attr:builtin_objectmode=100755)')
    yield step('add', '-A', ':(exclude,attr:builtin_objectmode=100644)')
    yield step('ls-files', '--stage')
    yield step('add', ':(attr:builtin_objectmode=100644)')
    yield step('ls-files', '--stage')


def add_attribute_filter(r):
    seed(r)
    r.write('.git/info/attributes', b'a.sel pick filter=probe\nb.sel pick\nc.sel -pick filter=reject\n')
    r.setup('config', 'filter.probe.clean', 'echo invoked >>.git/calls; echo "b.sel -pick" >>.git/info/attributes; cat')
    r.setup('config', 'filter.reject.clean', 'echo rejected >>.git/calls; exit 1')
    r.setup('config', 'filter.reject.required', 'true')
    for name in ('a.sel', 'b.sel', 'c.sel'):
        r.write(name, b'input\n')
    yield step('add', ':(attr:pick)', 'missing')
    assert not (r.root / '.git/calls').exists()
    yield step('add', ':(attr:pick)')
    assert (r.root / '.git/calls').read_bytes() == b'invoked\n'
    yield step('ls-files', '--stage')


def update_attributes(r):
    r.write('.gitattributes', b'*.txt pick lang=en\n*.bin -pick\n')
    r.write('dir/.gitattributes', b'local.txt lang=fr\n')
    paths = ('one.txt', 'dir/two.txt', 'dir/local.txt', 'other.bin', 'plain')
    for path in paths:
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attribute selection')
    for path in paths:
        r.write(path, b'changed\n')
    r.write('new.txt', b'untracked\n')
    (r.root / 'dir/.gitattributes').unlink()
    (r.root / 'dir/two.txt').unlink()
    yield step('add', '-u', ':(attr:pick)', ':(attr:missing)absent')
    yield step('add', '-u', '-n', ':(exclude,attr:pick)')
    assert not r.setup('diff', '--cached', '--name-only')
    yield step('-C', 'dir', 'add', '-u', ':(attr:pick lang=en)')
    assert r.setup('diff', '--cached', '--name-only') == b'dir/two.txt\n'
    yield step('add', '-u', ':(attr:pick)', ':(exclude,attr:lang=fr)')
    yield step('add', '-u', '--pathspec-from-file=-', data=b':(attr:-pick)\n:(attr:!pick)plain\n')
    assert r.setup('diff', '--cached', '--name-only') == b'dir/two.txt\none.txt\nother.bin\nplain\n'
    yield step('diff', '--cached', '--name-status', '-z')
    yield step('status', '--porcelain=v2', '-z')


def interactive_path_file(r):
    for mode in ('--interactive', '--patch', '--edit'):
        yield step('add', '--pathspec-from-file=-', mode, data=b'file\n')


def filesystem_paths(r):
    for side in ('left', 'right'):
        for name in ('a', 'sub/b.txt', 'sub/c', ':/a', ':(attr:pick)a'):
            r.write(f'{side}/{name}', f'{side} {name}\n'.encode())


def no_repo_magic(r):
    filesystem_paths(r)
    for pattern in (':/a', ':^/a', ':/!:a', ':(exclude,top)a', ':(attr)a', ':(attr:pick)a',
                    ':(attr:-pick,top)a', r':(attr:key=one\,top)a', r':(attr:key=one\,two,top)a',
                    ':(top)../a', ':(top)/a', ':(top,attr:pick)../a'):
        yield step('diff', '--no-index', '--name-only', 'left', 'right', pattern)
    # Check the first bad element in argv order, not the first absolute argument.
    yield step('diff', '--no-index', '--name-only', 'left', 'right', 'a', ':/a', '/')


def no_repo_outside(r):
    prior = r.env.get('GIT_CEILING_DIRECTORIES')
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.resolve())
    r.cwd = r.base / 'outside'
    filesystem_paths(r)
    for pattern in ('../a', 'sub/../../a', ':(icase)../a', ':(attr:pick)../a', ':!:/a',
                    ':(literal)sub/../a', 'sub/../a', ':(icase)A', ':(glob)sub/*.txt', ':!sub',
                    ':(prefix:0)sub/../a', ':(prefix:0)../a', ':(prefix:0)/a', ':(prefix:1)a'):
        yield step('diff', '--no-index', '--name-only', 'left', 'right', pattern)
    yield step('diff', '--no-index', '--name-only', 'left', 'right', ':(glob)sub/*', ':^sub/c')
    r.cwd = r.root
    if prior is None:
        r.env.pop('GIT_CEILING_DIRECTORIES')
    else:
        r.env['GIT_CEILING_DIRECTORIES'] = prior


def no_repo_literal(r):
    filesystem_paths(r)
    for pattern in (':/a', ':(attr:pick)a'):
        yield step('--literal-pathspecs', 'diff', '--no-index', '--name-only', 'left', 'right', pattern)
        yield step('diff', '--no-index', '--name-only', 'left', 'right', ':(literal)' + pattern)
    yield step('--noglob-pathspecs', 'diff', '--no-index', '--name-only', 'left', 'right', ':(glob)sub/*')
    yield step('--icase-pathspecs', 'diff', '--no-index', '--name-only', 'left', 'right', 'SUB/B.TXT')
    r.env['GIT_LITERAL_PATHSPECS'] = '1'
    yield step('diff', '--no-index', '--name-only', 'left', 'right', ':/a')
    yield step('--no-literal-pathspecs', 'diff', '--no-index', '--name-only', 'left', 'right', ':/a')


def path_magic_errors(r):
    seed(r)
    filesystem_paths(r)
    for pattern in ('', ':@a', ':(unknown)a', ':(unknown', ':(top', ':(prefix:no)a',
                    ':(literal,glob)a', ':(top,literal,glob)a', ':(attr:)a', ':(attr:bad!)a',
                    ':(attr:foo=abc.x)a', ':(attr:a,attr:b)a', ':(attr: ,attr:b)a'):
        yield step('diff', '--no-index', '--name-only', 'left', 'right', pattern)
        yield step('ls-files', '--', pattern)
    yield step('ls-files', '--', ':/a')
    yield step('ls-files', '--', ':(attr:!pick)a')
    r.write('a', b'not staged\n')
    yield step('add', '--', 'a', ':(bad)a')
    yield step('rm', '-f', '--', 'a', ':(literal,glob)a')
    assert r.setup('show', ':a') == b'first\n' and (r.root / 'a').read_bytes() == b'not staged\n'


def global_paths(r):
    for path in ('dir/a', 'dir/sub/a', 'dir/B', 'dir/[a]'):
        r.write(path, b'needle\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'paths')
    yield step('--literal-pathspecs', 'log', '--format=%s', '--', 'dir/[a]')
    yield step('--literal-pathspecs', 'ls-tree', '-r', 'HEAD', '--', 'dir/[a]')
    yield step('--literal-pathspecs', 'last-modified', '--', 'dir/[a]')
    yield step('--icase-pathspecs', 'last-modified', '--', 'dir/b')
    yield step('--glob-pathspecs', 'fast-export', 'HEAD', '--', 'dir/*')
    yield step('--noglob-pathspecs', 'rm', '-n', '--', 'dir/[a]')
    yield step('--glob-pathspecs', 'grep', 'needle', '--', 'dir/*')
    yield step('--noglob-pathspecs', 'grep', 'needle', '--', ':(glob)dir/*')
    r.write('dir/B', b'changed\n')
    yield step('--icase-pathspecs', 'add', '--', 'DIR/b')
    yield step('--icase-pathspecs', 'diff', '--cached', '--name-only', '--', 'dir/b')
    r.write('dir/B', b'changed again\n')
    yield step('--icase-pathspecs', 'update-index', '--again', 'DIR/b')
    yield step('--icase-pathspecs', 'commit', '-qm', 'case', '--', 'DIR/b')
    r.env['GIT_LITERAL_PATHSPECS'] = '1'
    yield step('grep', 'needle', '--', 'dir/[a]')
    yield step('--no-literal-pathspecs', 'grep', 'needle', '--', 'dir/[a]')


def ignored_listing(r):
    r.write('d/tracked', b'tracked\n')
    r.setup('add', 'd/tracked')
    r.write('.gitignore', b'd/\n*.tmp\n')
    r.write('d/other', b'ignored\n')
    r.write('visible/name.tmp', b'ignored\n')
    (r.cwd / 'd/empty').mkdir()
    (r.cwd / 'empty').mkdir()
    for flags in ('-ic', '-io', '-o'):
        yield step('ls-files', flags, '--exclude-standard')
        yield step('ls-files', flags, '--exclude-standard', '--directory')
    yield step('ls-files', '-io', '--exclude=d', '--directory', '--no-empty-directory')


def next_stat_second(path):
    # Both clients compare whole seconds by default. Require a real refresh on both sides.
    deadline = path.stat().st_ctime_ns // 10**9 + 1
    time.sleep(max(0, deadline - time.time() + .01))


def conflict_tools(r):
    r.write('file', b'initial\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'initial')
    r.write('file', b'edited\n')
    rows = []
    for stage, data in enumerate((b'base', b'ours\r\n', b'theirs\n'), 1):
        oid = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
        rows.append(f'100644 {oid} {stage}\tconflict\n')
    r.setup('update-index', '--index-info', data=''.join(rows).encode())
    r.write('conflict', b'unresolved\n')
    yield step('ls-files', '--eol', '-s')
    yield step('add', '-p', 'file', data=b'y\n')
    yield step('ls-files', '--stage')
    next_stat_second(r.cwd / 'file')
    r.write('file', b'edited\n')
    yield step('stash', 'create')
    next_stat_second(r.cwd / 'file')
    r.write('file', b'edited\n')
    r.setup('config', 'merge.tool', 'probe')
    r.setup('config', 'mergetool.probe.cmd', 'false')
    r.setup('config', 'mergetool.probe.trustExitCode', 'true')
    yield step('mergetool', '--no-prompt', '--', 'file')


def collapsed_move(r):
    for name in ('inside/f', 'outside/nest/a', 'outside/nest/sub/b', 'outside/sibling', 'other/keep'):
        r.write(name, name.encode() + b'\n')
    (r.root / 'outside/nest/a').chmod(0o755)
    (r.root / 'outside/nest/link').symlink_to('sub/b')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    yield step('mv', 'outside/nest', 'inside')
    assert not (r.root / 'inside/nest').exists()
    yield step('mv', '--sparse', 'outside/nest', 'inside')
    assert (r.root / 'inside/nest/a').read_bytes() == b'outside/nest/a\n'
    assert os.access(r.root / 'inside/nest/a', os.X_OK)
    assert os.readlink(r.root / 'inside/nest/link') == 'sub/b'
    assert (r.root / 'inside/nest/sub/b').read_bytes() == b'outside/nest/sub/b\n'
    assert not (r.root / 'outside').exists()
    yield step('ls-files', '--sparse', '-ts')
    r.env['GIT_ADVICE'] = 'false'
    yield step('mv', '--sparse', 'outside/sibling', 'inside/renamed')
    del r.env['GIT_ADVICE']
    assert (r.root / 'inside/renamed').read_bytes() == b'outside/sibling\n'
    assert not (r.root / 'other').exists()
    yield step('ls-files', '--sparse', '-ts')
    yield step('write-tree')
    yield step('status', '--porcelain')


def collapsed_root_move(r):
    for name in ('inside/f', 'outside/nest/a', 'outside/nest/b', 'other/keep'):
        r.write(name, name.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('update-index', '--index-version=4')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'inside')
    r.setup('config', 'advice.sparseIndexExpanded', 'false')
    yield step('mv', '--sparse', 'outside/nest', 'inside/new')
    assert not (r.root / 'inside/new').exists()
    yield step('mv', '--sparse', 'outside', 'inside')
    assert (r.root / 'inside/outside/nest/b').read_bytes() == b'outside/nest/b\n'
    yield step('ls-files', '--sparse', '-ts')
    yield step('mv', '--sparse', 'other/keep', 'inside/f')
    assert (r.root / 'inside/f').read_bytes() == b'inside/f\n'
    yield step('mv', '--sparse', 'other/keep', 'inside')
    assert (r.root / 'inside/keep').read_bytes() == b'other/keep\n'
    yield step('ls-files', '--sparse', '-ts')
    yield step('commit', '-qm', 'move')
    yield step('status', '--porcelain')


def sparse_ignored(r):
    for name in ('in/keep', 'out/hidden.tmp', 'out/other'):
        r.write(name, b'tracked\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'in')
    r.write('.gitignore', b'*.tmp\n')
    yield step('ls-files', '-ic', '--exclude-standard')
    yield step('ls-files', '--sparse', '-ic', '--exclude=out/')
    yield step('ls-files', '-io', '--exclude-standard')
    yield step('ls-files', '--sparse')


def directory_options(r):
    for path in ('one/f', 'one/g', 'two/h', 'file', 'out/keep'):
        r.write(path, path.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    r.write('one/f', b'staged\n')
    r.setup('add', 'one/f')
    r.write('one/f', b'local\n')
    yield step('mv', '-n', 'one', 'out')
    yield step('mv', '-nv', 'one', 'file', 'two', 'out')
    next_stat_second(r.cwd / 'file')
    yield step('mv', '-vf', 'one', 'file', 'two', 'out')
    yield step('mv', '-vf', 'out/one', 'moved')
    yield step('status', '--find-renames=75%', '--short')
    yield step('ls-files', '--stage')


def interactive_subdir(r):
    lines = b''.join(f'line {n}\n'.encode() for n in range(24))
    r.write('dir/file', lines)
    r.write('.gitattributes', b'dir/file text eol=lf\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.cwd /= 'dir'
    r.write('file', lines.replace(b'line 2\n', b'first\n').replace(b'line 20\n', b'last\n'))
    yield step('ls-files', '--format=%(eolinfo:index) %(eolinfo:worktree) %(eolattr) %(path)')
    yield step('ls-files', '--format=%(objectname:short)')
    yield step('add', '-p', 'file', data=b'?\ne\nn\n')
    yield step('stash', 'push', '-p', '--', 'file', data=b'q\n')
    yield step('stash', 'push', '-p', '--', 'file', data=b'n\ny\n')
    yield step('diff', '--cached')


def batch_options(r):
    for name in ('a', 'b', 'out/a'):
        r.write(name, name.encode() + b'\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    # Force a refresh of the clean source even if rename stays in the cached ctime second.
    os.utime(r.cwd / 'a', (1700000000,) * 2)
    r.write('b', b'local edit\n')
    yield step('mv', '-nf', 'a', 'b', 'out')
    next_stat_second(r.cwd / 'a')
    yield step('mv', '-vf', 'a', 'b', 'out')
    yield step('ls-files', '--stage')
    yield step('diff', '--name-only')


def batch_move(r):
    # Keep the same-size edit out of Git's racy index window and force a clean refresh for b.
    for name in ('a', 'b'):
        os.utime(r.write(name, b'staged\n'), (1600000000,) * 2)
    r.setup('add', 'a', 'b')
    os.utime(r.write('a', b'edited\n'), (1700000000,) * 2)
    os.utime(r.cwd / 'b', (1700000000,) * 2)
    (r.cwd / 'out').mkdir()
    yield step('mv', 'a', 'missing', 'out')
    yield step('mv', '-k', 'a', 'missing', 'b', 'out')
    yield step('ls-files', '--stage')
    yield step('diff', '--name-only')


def absolute_move(r):
    r.write('sub/file', b'base\n')
    r.setup('add', 'sub/file')
    yield step('mv', 'sub', str(r.cwd.parent / 'outside'))
    yield step('mv', 'sub', str(r.cwd / 'inside'))
    yield step('ls-files', '--stage')


def attached_switch(r):
    seed(r)
    yield step('switch', '--create=topic')
    yield step('switch', '--force-create=topic')
    yield step('switch', '--orphan=empty')
    yield step('symbolic-ref', 'HEAD')


def switch_large_packed(r):
    seed(r)
    r.write('large-a', b'a' * (9 << 20))
    r.write('middle', b'old\n')
    r.write('z-large', b'x' * (10 << 20))
    r.setup('add', 'large-a', 'middle', 'z-large')
    r.setup('commit', '-qm', 'old files')
    r.setup('branch', 'previous')
    r.write('large-a', b'b' * (9 << 20))
    r.write('middle', b'new\n')
    r.write('z-large', b'y' * (10 << 20))
    r.setup('commit', '-qam', 'new files')
    r.setup('repack', '-ad')
    yield step('switch', 'previous')
    assert (r.cwd / 'large-a').read_bytes() == b'a' * (9 << 20)
    assert (r.cwd / 'middle').read_bytes() == b'old\n'
    assert (r.cwd / 'z-large').read_bytes() == b'x' * (10 << 20)
    yield step('status', '--porcelain')


def attached_tag(r):
    seed(r)
    yield step('tag', '-mrelease', 'v1')
    yield step('tag', '-famnew = message', '-msecond', 'v1')
    yield step('cat-file', '-p', 'refs/tags/v1')
    r.write('notes', b'from file\n')
    yield step('tag', '-aFnotes', 'v2')
    yield step('tag', '-am', 'separate', 'v3')
    yield step('tag', '-m=literal', 'v4')


def directory_listing(r):
    seed(r)
    r.write('tracked/file', b'tracked\n')
    r.write('.gitignore', b'*.ignore\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'dirs')
    (r.root/'empty').mkdir()
    r.write('ignored/a.ignore', b'ignored\n')
    opts = ('ls-files', '--others', '--directory', '--no-empty-directory', '--exclude-standard')
    yield step(*opts, '--error-unmatch', '--', ':/*')
    r.write('new/sub/file', b'untracked\n')
    r.write('tracked/extra', b'other\n')
    yield step(*opts, '-z')
    yield step(*opts, '--error-unmatch', '--', ':/*')
    yield step('-C', 'tracked', *opts, '--error-unmatch', '--', ':/*')
    yield step(*opts, '--modified', '--', '?*')


def shortlog_groups(r):
    r.setup('commit', '--allow-empty', '-qm', 'one\n\nAcked-by: Test <test@example.org>\nKey: a b\nKey: a\n  b')
    yield step('shortlog', '-nse', '--group=author', '--group=trailer:acked-by', 'HEAD')
    yield step('shortlog', '-ns', '--group=trailer:key', '--output=summary', 'HEAD')
    yield step('shortlog', '-s', '--group=committer', '--no-group', '--group=%an', '--group=%cn', 'HEAD')
    yield step('shortlog', '-s', '--date=format:%Y', '--group=format:%cN (%cd)', 'HEAD')
    yield step('shortlog', '--default')
    yield step('shortlog', '-n', '--no-such-option')


def describe_frontier(r):
    seed(r)
    r.setup('tag', '-a', 'root', '-m', 'release')
    r.setup('branch', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'main start')
    r.setup('tag', 'main-light')
    r.setup('commit', '--allow-empty', '-qm', 'main tip')
    r.setup('checkout', '-q', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'other start')
    r.setup('commit', '--allow-empty', '-qm', 'other middle')
    r.setup('tag', '-a', 'other-release', '-m', 'release')
    r.setup('commit', '--allow-empty', '-qm', 'other tip')
    r.setup('checkout', '-q', 'main')
    r.setup('merge', '--no-ff', '-qm', 'join', 'other')
    for flags in ((), ('--tags',), ('--tags', '--candidates=1'), ('--tags', '--candidates=2'),
                  ('--tags', '--first-parent')):
        yield step('describe', *flags, 'HEAD', 'HEAD^', 'HEAD^2')
    yield step('log', '-3', '--format=%(describe:tags)')


def describe_options(r):
    seed(r)
    r.setup('tag', '-a', 'v1', '-m', 'release')
    yield step('name-rev', '--tags', '--all')
    yield step('name-rev', '--stdin', data=r.setup('rev-parse', 'HEAD'))
    yield step('describe', '--long', '--match=v*', '--exclude=other')
    yield step('describe', '--long', '--no-long', '--dirty')
    r.write('untracked', b'not dirty\n')
    yield step('describe', '--broken')
    r.write('a', b'changed\n')
    yield step('describe', '--dirty=.modified')
    r.setup('add', 'a')
    yield step('describe', '--broken=oops')
    yield step('describe', '--dirty', 'HEAD')
    r.setup('commit', '-qm', 'next')
    r.setup('tag', '-a', 'v2', '-m', 'second')
    yield step('describe', '--contains')
    yield step('describe', '--contains', '--match=v*', '--exclude=v1', 'HEAD^')
    yield step('describe', '--contains', '--all', '--match=main', 'HEAD^')
    yield step('describe', '--contains', '--match=none', '--no-match', 'v1')
    yield step('describe', 'HEAD:a')
    yield step('describe', 'HEAD^:a')
    yield step('tag', 'tagged-file', 'v1:a')
    yield step('describe', 'tagged-file')
    yield step('tag', 'tagged-object', '-amnote', 'v1:a')
    yield step('describe', 'tagged-object')
    r.setup('tag', 'blob', 'HEAD:a')
    yield step('describe', 'blob')
    yield step('describe', 'HEAD^{tree}')


def unborn(r):
    r.write('tracked', b'staged\n')
    r.write('sub/file', b'in a directory\n')
    r.setup('add', '.')
    r.write('tracked', b'changed\n')
    r.write('untracked', b'preserve\n')
    yield step('reset', 'HEAD')
    yield step('reset', '--hard')
    yield step('ls-files', '--stage')
    yield step('symbolic-ref', 'HEAD')


def operation(action, multi):
    def test(r):
        seed(r)
        r.write('a', b'second\n')
        r.setup('commit', '-qam', 'second')
        r.write('a', b'third\n')
        r.setup('commit', '-qam', 'third')
        r.setup('tag', 'third')
        r.setup('checkout', '-q', '-b', 'topic', 'HEAD~2')
        r.write('a', b'conflicting\n')
        r.setup('commit', '-qam', 'conflict')
        args = ['third'] if not multi else ['third', 'third^']
        yield step(action, '--no-edit', *args)
        yield step('reset', '--merge')
        yield step('ls-files', '--stage')
        if multi:
            yield step(action, '--abort')
    return test


def clone_reference(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    args = ('clone', '--template=', '--ref-format=' + refs, '-q')
    r.setup(*args, '.', '../alternate')
    yield step(*args, '--reference', '../alternate', '.', '../normal')
    yield step(*args, '--shared', '--reference=../alternate', '--reference', '.',
               '--reference=../alternate', '.', '../borrowed')
    yield step(*args, '../borrowed', '../inherited')
    yield step('-C', '../inherited', 'cat-file', '-p', 'HEAD:a')
    yield step(*args, '--reference-if-able', '../absent', '.', '../optional')


def interactive_clean(r):
    seed(r)
    for path in ('bar', 'foo', 'keep.txt', 'dir/drop', 'dir/save.txt'):
        r.write(path, b'untracked\n')
    yield step('clean', '--interactive', data=b'')
    yield step('clean', '-id', data=b'q\n')
    yield step('clean', '-nd', '-e', '*.txt')
    yield step('clean', '-nde*.txt', '--exclude=f?o')
    yield step('clean', '-ind', data=b's\n1-2\n\na\ny\nn\n')
    yield step('clean', '-i', data=b'f\n*.txt\n\nc\n')
    yield step('clean', '-id', '-e', '*.txt', data=b'c\n')
    assert (r.root/'keep.txt').exists() and (r.root/'dir/save.txt').exists()
    assert not (r.root/'dir/drop').exists()


def clean_directory_name(r):
    seed(r)
    r.write('dir', b'a file, not a directory\n')
    r.write('tree/drop', b'untracked\n')
    yield step('clean', '-fd', 'dir/')
    yield step('clean', '-fdx', '--', str(r.root/'dir') + '/')
    assert (r.root/'dir').exists()
    yield step('clean', '-f', 'dir/', 'tree/')
    assert (r.root/'dir').exists() and not (r.root/'tree').exists()
    yield step('clean', '-f', 'dir/', 'dir')


def clean_mixed_pathspecs(r):
    seed(r)
    r.write('tree/drop.tmp', b'drop\n')
    r.write('tree/keep.tmp', b'keep\n')
    r.write('other/drop', b'drop\n')
    yield step('clean', '-f', '--', ':(glob)tree/*.tmp', ':(exclude)tree/keep.tmp', 'other/drop')
    assert (r.root/'tree/keep.tmp').is_file() and (r.root/'other').is_dir()
    assert not (r.root/'tree/drop.tmp').exists() and not (r.root/'other/drop').exists()
    r.write('untouched/file', b'drop\n')
    yield step('clean', '-fd', '--', '.', '*.tmp')
    assert (r.root/'untouched').is_dir() and not (r.root/'untouched/file').exists()
    r.write('.gitignore', b'ignored/\n')
    r.write('ignored/leaf', b'drop\n')
    yield step('clean', '-fX', '--', 'ignored/leaf')
    assert not (r.root/'ignored').exists()
    r.write('.gitignore', b'ignored/\nignored-file\n')
    r.write('ignored/leaf', b'drop\n')
    r.write('ignored-file', b'drop\n')
    yield step('clean', '-fX', '--', 'ignored-file')
    assert not (r.root/'ignored').exists() and not (r.root/'ignored-file').exists()


def clean_retains_cwd(r):
    seed(r)
    r.write('directory/child', b'child\n')
    r.write('before/child', b'child\n')
    r.write('later/child', b'child\n')
    r.cwd = r.root/'directory'
    yield step('clean', '-nd', '--', ':/')
    yield step('clean', '-qnd', '--', '.')
    yield step('clean', '-fd', '--', '.')
    assert r.cwd.is_dir() and not (r.cwd/'child').exists()
    r.cwd = r.root


def add_requires_directory(r):
    seed(r)
    r.write('a', b'modified\n')
    r.write('new', b'new\n')
    yield step('add', '--', 'new', 'a/')
    yield step('add', '--pathspec-from-file=-', '--pathspec-file-nul', data=b'new\0a/\0')
    yield step('commit', '--only', '-qm', 'only', '--', 'a/')
    yield step('commit', '--include', '-qm', 'include', '--', 'a/')
    yield step('stash', 'push', '-qu', '--', 'a/')
    yield step('rm', '-r', '--cached', '--', 'a/')
    yield step('restore', '--staged', '--worktree', '--', 'a/')
    yield step('checkout', '--', 'a/')
    yield step('reset', '-q', '--', 'a/')
    yield step('ls-files', '--', 'a/')
    yield step('status', '--porcelain', '--', 'a/')
    yield step('diff', '--name-status', '--', 'a/')
    assert (r.root/'a').read_bytes() == b'modified\n'
    assert r.setup('ls-files') == b'a\n'


def add_gitlink_directory(r):
    seed(r)
    r.setup('init', '-q', '--object-format=' + r.setup('rev-parse', '--show-object-format').strip().decode(), 'nested')
    r.setup('-C', 'nested', 'commit', '--allow-empty', '-qm', 'nested')
    r.write('present.log', b'log\n')
    r.setup('add', 'present.log')
    yield step('add', '--', 'nested', '*.log')
    assert b'nested\n' not in r.setup('ls-files')
    r.setup('add', 'nested')
    r.setup('commit', '-qm', 'add link')
    yield step('ls-files', '--', ':(glob)nested/')
    yield step('ls-files', '-o', '--', 'nested/*')
    yield step('add', '--', 'nested/')
    yield step('restore', '--', 'nested/')
    yield step('checkout', '--', ':(literal)nested/')
    yield step('rm', '-n', '--cached', '--', 'nested/')


def mv_rejects_incomplete_directory(r):
    seed(r)
    r.write('tree/one', b'one\n')
    r.write('tree/two', b'two\n')
    r.setup('add', 'tree')
    (r.root/'tree/one').unlink()
    yield step('mv', '--', 'tree/', 'next')
    yield step('mv', '--', 'a', 'next/.')
    assert (r.root/'tree/two').exists() and (r.root/'a').exists() and not (r.root/'next').exists()
    r.setup('commit', '-qm', 'add tree')
    r.setup('sparse-checkout', 'set', '--cone', '--sparse-index', 'included')
    yield step('mv', '--', 'tree/', 'next/')
    assert not (r.root/'next').exists()


def clean_directory_spelling(r):
    seed(r)
    r.write('Upper/file', b'file\n')
    yield step('ls-files', '-o', '--', 'upper/')
    yield step('clean', '-nf', '--', 'upper/')
    yield step('add', '-n', '--', 'upper/')
    yield step('add', '--', 'upper/')
    r.write('Tracked/file', b'tracked\n')
    r.setup('add', 'Tracked/file')
    yield step('ls-files', '-o', '--', 'tracked/')
    yield step('clean', '-nf', '--', 'tracked/')
    directory = r.root/'Tracked'
    if (r.root/'tracked').is_dir():
        oid = r.setup('rev-parse', ':Tracked/file').strip().decode()
        r.setup('update-index', '--force-remove', 'Tracked/file')
        r.setup('update-index', '--add', '--cacheinfo', f'100644,{oid},TRacked/file')
        (directory/'file').unlink()
        yield step('clean', '-fdx', '--', 'tracked/')
        assert directory.is_dir()


def listed_stashes(r):
    seed(r)
    for n, message in enumerate(('first', 'other', 'last')):
        r.env['GIT_COMMITTER_DATE'] = f'{1700000000 + 60 * n} +0000'
        r.write('a', b'edit ' + message.encode() + b'\n')
        r.setup('stash', 'push', '-q', '-m', message)
    assert r.setup('stash', 'list', '--format=%gd') == b'stash@{0}\nstash@{1}\nstash@{2}\n'


def stash_config_guard(r):
    stash_show_changes(r)
    tip = r.setup('rev-parse', 'refs/stash').strip().decode()
    r.write('a', b'pending\n')
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho invoked >unexpected\n').chmod(0o755)
    for key, args in [('showStat', ('clear',)), ('showPatch', ('push', '-q')),
                      ('showIncludeUntracked', ('store', '-m', 'unexpected', tip)), ('index', ('drop', '-q'))]:
        yield step('-c', f'stash.{key}=invalid', '-c', f'stash.{key}=false', 'stash', *args)
    assert not (r.root/'unexpected').exists()
    assert r.setup('rev-parse', 'refs/stash').strip().decode() == tip
    assert (r.root/'a').read_bytes() == b'pending\n'
    yield step('stash', 'list', '--format=%H %gs')
    yield step('status', '--short')


def stash_config_order(r):
    stash_show_changes(r)
    r.setup('config', '--add', 'stash.showPatch', 'yes')
    r.setup('config', '--add', 'stash.showPatch', 'false')
    yield step('-c', 'stash.showStat=0', '-c', 'stash.showPatch', 'stash', 'show')
    yield step('-c', 'stash.showIncludeUntracked=on', 'stash', 'show', '--name-only')
    yield step('-c', 'stash.index=bad', '-c', 'stash.showstat=wrong', 'stash', 'list')
    yield step('-c', 'stash.showStat=bad', '-c', 'stash.index=wrong', 'stash', 'show', '-p')
    yield step('-c', 'stash.showPatch=bad', 'stash', 'push', '-h')
    r.setup('config', '--add', 'stash.showIncludeUntracked', 'invalid')
    r.setup('config', '--add', 'stash.showIncludeUntracked', 'yes')
    yield step('stash', 'list', '-h')
    yield step('stash', 'show', '--no-include-untracked')
    yield step('stash', 'create')


def stash_list_targets(r):
    listed_stashes(r)
    for args in [('HEAD',), ('--', 'HEAD'), ('-1', '--', 'HEAD'), ('--end-of-options', 'HEAD'),
                 ('--', 'main'), ('--', '-1', 'HEAD'), ('--', '--format=%gd %gs', 'HEAD'),
                 ('--', '--', 'a'), ('--', '--'), ('--end-of-options', '-1'), ('--end-of-options', '--', 'a'),
                 ('--', 'a'), ('--', 'absent'), ('--', '0'), ('--', 'HEAD', '--', 'a'),
                 ('--', '@'), ('--format=%gd %gD', '-1', '@'), ('--grep-reflog', '@')]:
        yield step('stash', 'list', *args)


def stash_list_separator(r):
    listed_stashes(r)
    for args in [('--',), ('--', '-p'), ('--', '--name-only'), ('--', '--stat', '-1'),
                 ('--format=%H', '--', '--skip=1', '-1'), ('--', '--reverse'), ('--end-of-options',),
                 ('--grep-reflog', '--reverse'), ('--grep-reflog', '--first-parent'), ('--grep-reflog',)]:
        yield step('stash', 'list', *args)


def stash_display_help(r):
    seed(r)
    for verb in ('show', 'list'):
        for args in [('--help',), ('--help-all',), ('-p', '-h'), ('-hq',), ('--help', '0', '1')]:
            yield step('stash', verb, *args)
    yield step('stash', 'show', '--include-untracked=bad', '0', '1')
    yield step('stash', 'show', '0', '1', '2')
    yield step('stash', 'list', '--', '-p')


def stash_show_walk(r):
    stash_show_changes(r)
    for args in [('-1',), ('-n0',), ('--skip=2',), ('--max-count=0',), ('--merges',), ('--no-merges',),
                 ('--first-parent',), ('--reverse',), ('--no-walk',), ('--no-walk=unsorted',),
                 ('--no-walk=sorted', '--name-status'), ('--max-count=bad',), ('--no-walk=bad',),
                 ('--max-count',), ('-n',), ('--end-of-options', '0'), ('--end-of-options', '-u'),
                 ('--end-of-options', '--'), ('--end-of-options', '--', '-p')]:
        yield step('stash', 'show', *args)


def stash_show_formats(r):
    stash_show_changes(r)
    r.setup('config', 'pretty.custom', 'format:%h')
    for args in [('--pretty',), ('--pretty=oneline',), ('--format=%h',), ('--format=custom',),
                 ('--format=missing',), ('--oneline', '--raw'), ('--abbrev-commit',), ('--no-abbrev-commit',),
                 ('-c', '--raw'), ('--cc',), ('--cc', '--stat'), ('--only-untracked', '--cc'),
                 ('--no-patch', '--cc'), ('--first-parent', '-u', '--exit-code')]:
        yield step('stash', 'show', *args)


def stash_show_invalid_values(r):
    stash_show_changes(r)
    for flag in ('--diff-filter=Z', '--stat-width=invalid', '--stat-count=x', '--unified=bad', '-U-1',
                 '--color=unknown', '--output-indicator-old=foo', '--diff-algorithm=none', '--stat=a'):
        yield step('stash', 'show', flag)
    yield step('stash', 'show', '--check', '--name-status')
    yield step('stash', 'show', '--name-only', '--name-status')
    yield step('stash', 'show', '--no-patch', '--name-only')
    yield step('stash', 'show', '--name-only', '-s')


def stash_show_prefix(r):
    stash_show_changes(r)
    for flags in [('-p',), ('--stat', '-p'), ('--raw', '-p'), ('--name-status',), ('--numstat',),
                  ('--check', '--exit-code'), ('--quiet',), ('--only-untracked', '-p')]:
        yield step('stash', 'show', '-u', '--line-prefix=row: ', *flags)
    yield step('stash', 'show', '--line-prefix=before', '--line-prefix=after', '--name-only')
    yield step('stash', 'show', '--line-prefix=before', '--line-prefix=', '--name-only', '-z')
    yield step('stash', 'show', '--line-prefix', '--exit-code', '--name-only')


def stash_prefix_changes(r):
    seed(r)
    r.write('old\nname', b'moved\n')
    r.setup('add', 'old\nname')
    r.setup('commit', '-qm', 'source')
    r.setup('mv', 'old\nname', 'new\nname')
    r.write('a', b'changed\n')
    r.write('extra\nrow', b'untracked\n')
    r.setup('stash', 'push', '-uq', '-m', 'records')


def stash_prefix_names(r):
    stash_prefix_changes(r)
    for flag in ('--name-only', '--name-status', '--raw'):
        yield step('stash', 'show', '-uz', '--line-prefix=row: ', flag)
        yield step('stash', 'show', '-zR', flag, '--line-prefix=>')
        yield step('stash', 'show', '-z', '--line-prefix=|', '--no-renames', flag)
    yield step('stash', 'show', '-z', '--line-prefix=ignored', '--line-prefix=final', '--raw', '--abbrev=5')


def stash_prefix_numbers(r):
    stash_prefix_changes(r)
    for flags in ((), ('--raw',), ('--stat',), ('--shortstat',), ('--summary',), ('--raw', '--summary'),
                  ('--no-renames',), ('--abbrev=12', '--raw', '--stat=36')):
        yield step('stash', 'show', '-u', '-z', '--line-prefix=| ', '--numstat', *flags)
    yield step('stash', 'show', '--only-untracked', '-z', '--numstat', '--line-prefix=prefix\n')


def stash_prefix_patch(r):
    stash_prefix_changes(r)
    for flags in (('--raw',), ('--numstat',), ('--raw', '--numstat'), ('--shortstat',), ('--stat',),
                  ('--raw', '--stat', '--numstat'), ('--summary', '--numstat')):
        yield step('stash', 'show', '-upz', '--line-prefix=::', *flags)
    yield step('stash', 'show', '-zp', '--line-prefix=first', '--line-prefix=', '--raw')
    yield step('stash', 'show', '-zp', '--line-prefix=one\ntwo', '--raw')


def stash_prefix_filters(r):
    stash_prefix_changes(r)
    for flags in (('--diff-filter=R',), ('--diff-filter=M',), ('--diff-filter=A',), ('--diff-filter=D',),
                  ('--quiet',), ('--no-patch',), ('--exit-code', '--no-patch'), ('--only-untracked',)):
        yield step('stash', 'show', '-uz', '--line-prefix=|', '--raw', '--numstat', '--exit-code', *flags)
    yield step('stash', 'show', '--line-prefix', '--quiet', '--name-status', '-z')
    yield step('stash', 'show', '-z', '--line-prefix=-z', '--name-only')


def stash_prefix_check(r):
    seed(r)
    r.write('bad\nname', b'<<<<<<< side\nspace \n\n')
    r.setup('stash', 'push', '-uq')
    for flags in ((), ('-z',), ('-z', '--raw'), ('--exit-code', '-z'), ('-z', '--numstat'),
                  ('--only-untracked', '-z'), ('--quiet', '-z')):
        yield step('stash', 'show', '-u', '--line-prefix=here: ', '--check', *flags)


def stash_prefix_copies(r):
    seed(r)
    r.setup('mv', 'a', 'source\npath')
    r.setup('commit', '-qm', 'source')
    r.write('source\npath', b'new\n')
    r.write('copy\tname', b'first\n')
    r.setup('stash', 'push', '-uq')
    for flags in (('--name-status',), ('--raw', '--numstat', '-p'), ('--summary',),
                  ('--numstat', '--diff-filter=C'), ('--name-only', '--diff-filter=M')):
        yield step('stash', 'show', '-uz', '-C', '--line-prefix=@', *flags)


def stash_prefix_width(r):
    seed(r)
    r.write('directory/' + 'x' * 72, b'added\n' * 18)
    r.setup('stash', 'push', '-uq')
    for flags in (('--stat',), ('--stat=48',), ('--stat-width=50',), ('--numstat', '--stat'),
                  ('--stat', '--stat-graph-width=8'), ('--stat=60,32', '--summary')):
        yield step('stash', 'show', '-uz', '--line-prefix=record: ', *flags)
    yield step('stash', 'show', '-u', '--line-prefix=record: ', '--stat')


def stash_prefix_empty(r):
    stash_show_changes(r)
    for flags in (('--name-only',), ('--name-status',), ('--raw', '--numstat', '-p'), ('--stat', '-p'),
                  ('--check',), ('--quiet',)):
        yield step('stash', 'show', '--line-prefix=never', '-z', '--diff-filter=D', *flags)
    yield step('stash', 'show', '-uz', '--line-prefix=never', '-s')


def stash_prefix_binary(r):
    seed(r)
    r.write('a', b'prefix\0inside\nsecond line\n')
    r.write('bin\nfile', b'\0binary\n')
    r.setup('stash', 'push', '-uq')
    for flags in (('--numstat',), ('--raw', '--numstat', '-p'), ('--numstat', '--stat'),
                  ('--text', '-p'), ('--raw', '--text', '-p')):
        yield step('stash', 'show', '-uz', '--line-prefix=B:', *flags)


def stash_output_values(r):
    stash_show_changes(r)
    for name in ('name-only', 'name-status', 'raw', 'numstat', 'shortstat', 'summary', 'check', 'patch',
                 'no-patch', 'patch-with-stat', 'patch-with-raw', 'quiet', 'no-quiet', 'exit-code',
                 'no-exit-code', 'compact-summary', 'full-index', 'binary'):
        yield step('stash', 'show', '-z', '--line-prefix=|', '--' + name + '=1')
    yield step('stash', 'show', '--line-prefix', '--name-status=1', '-z', '--name-only')


def stash_output_negations(r):
    stash_show_changes(r)
    for name in ('name-only', 'name-status', 'raw', 'numstat', 'stat', 'shortstat', 'summary', 'check',
                 'patch-with-stat', 'patch-with-raw', 'line-prefix', 'binary', 'dirstat'):
        yield step('stash', 'show', '--line-prefix=a', '-z', '--no-' + name)
    yield step('stash', 'show', '--line-prefix', '--no-line-prefix', '-z', '--name-only')


def stash_show_missing_values(r):
    stash_show_changes(r)
    for flag in ('--stat-width', '--stat-count', '--line-prefix', '--diff-filter', '--src-prefix',
                 '--dst-prefix', '--inter-hunk-context', '-S', '-G', '-I', '-O'):
        yield step('stash', 'show', flag)
    yield step('stash', 'show', '--diff-filter', '--')
    yield step('stash', 'show', '--line-prefix', '--reverse', '--name-only')


def stash_list_formats(r):
    listed_stashes(r)
    yield step('stash', 'list', '--format=%gd %gD %gs %gn <%ge> %h %s')
    yield step('stash', 'list', '--format=%H %T %P %an %ct', '-1')
    yield step('stash', 'list', '--abbrev=10', '--oneline')
    yield step('stash', 'list', '--pretty=oneline')
    yield step('stash', 'list', '--pretty=medium', '-n1')
    yield step('stash', 'list', '--format=short', '-1')
    yield step('stash', 'list', '--format=%gd', '--pretty=%H', '--format=%gs')
    r.setup('config', 'pretty.receipt', 'format:%gd%x09%H')
    yield step('stash', 'list', '--pretty=receipt')
    yield step('stash', 'list', '--format=receipt', '-z')
    yield step('stash', 'list', '--pretty', '-1')


def stash_list_records(r):
    listed_stashes(r)
    yield step('stash', 'list', '-z')
    yield step('stash', 'list', '--format=%gd%x00%gs', '-z')
    yield step('stash', 'list', '--format=format:%h %gd', '-z')
    yield step('stash', 'list', '--pretty=format:%gd', '--format=tformat:%gd')
    yield step('stash', 'list', '--pretty=tformat:%H', '--format=format:%gs')
    yield step('stash', 'list', '-z', '--pretty=short')
    yield step('stash', 'list', '-z', '--oneline')
    yield step('stash', 'list', '--format=')
    yield step('stash', 'list', '--format=%b', '-z')
    yield step('stash', 'list', '--format=format:')
    yield step('log', '-g', '--format=format:%gd%x09%gD', '-z', 'refs/stash')
    yield step('reflog', 'show', '-z', '--format=tformat:%gd:%gs', 'refs/stash')


def stash_list_selection(r):
    listed_stashes(r)
    yield step('stash', 'list', '--skip=1', '-n', '1')
    yield step('stash', 'list', '--grep-reflog=first', '--format=%gd %gs')
    yield step('stash', 'list', '--grep-reflog', 'OTHER', '-i')
    yield step('stash', 'list', '--grep=last', '--format=%H')
    yield step('stash', 'list', '--since=@1700000060', '--date=unix')
    yield step('stash', 'list', '--until=@1700000060', '--date=iso-strict', '--format=%gd %gD')
    yield step('stash', 'list', '--no-merges')
    yield step('stash', 'list', '--merges', '--max-count', '1')
    yield step('stash', 'list', '--first-parent', '--')
    yield step('stash', 'list', '--reverse')


def stash_list_patches(r):
    listed_stashes(r)
    r.write('new', b'extra\n')
    r.setup('stash', 'push', '-u', '-q', '-m', 'untracked')
    r.write('a', b'index\n')
    r.setup('add', 'a')
    r.setup('stash', 'push', '-q', '-m', 'staged')
    yield step('stash', 'list', '-p')
    yield step('stash', 'list', '--format=%gd', '--cc')
    yield step('stash', 'list', '--format=%gd', '--cc', '-1')
    yield step('stash', 'list', '-z', '-p', '--format=tformat:%gd')
    yield step('stash', 'list', '-z', '--cc', '--pretty=tformat:%gd')


def stash_diff_entries(r):
    listed_stashes(r)
    r.write('nested/a\tb', b'new\n')
    r.write('binary', b'\0bytes\n')
    r.setup('add', 'nested', 'binary')
    r.setup('stash', 'push', '-q', '-m', 'staged additions')
    r.write('extra', b'untracked only\n')
    r.setup('stash', 'push', '-uq', '-m', 'extra')


def stash_list_stats(r):
    stash_diff_entries(r)
    yield step('stash', 'list', '--stat')
    yield step('stash', 'list', '--shortstat', '--format=%gd')
    yield step('stash', 'list', '--numstat', '--stat', '-3')
    yield step('stash', 'list', '--summary', '--format=%gd %gs')
    yield step('stash', 'list', '--numstat', '-z', '--format=%h%x00%gs')
    yield step('stash', 'list', '--stat', '--pretty=medium', '-2')


def stash_list_files(r):
    stash_diff_entries(r)
    yield step('stash', 'list', '--name-only')
    yield step('stash', 'list', '--name-status', '-z')
    yield step('stash', 'list', '--raw', '--format=%gd', '--abbrev=10')
    yield step('stash', 'list', '--raw', '-z', '--format=', '-3')
    yield step('stash', 'list', '--name-only', '--oneline', '-z')
    yield step('stash', 'list', '--name-status', '--pretty=format:%gd', '-z')


def stash_list_patch_formats(r):
    stash_diff_entries(r)
    yield step('stash', 'list', '--patch', '--format=%gd %gD %gs %h %s')
    yield step('stash', 'list', '-p', '--format=format:%gd', '-z')
    yield step('stash', 'list', '-p', '--format=', '-3')
    yield step('stash', 'list', '-p', '--stat', '--format=%gs', '-3')
    yield step('stash', 'list', '--oneline', '-p', '-2')
    yield step('stash', 'list', '-p', '--format=%gd%n', '--skip=2', '-1')


def stash_list_patch_selection(r):
    listed_stashes(r)
    yield step('stash', 'list', '--skip=1', '-n', '1', '-p')
    yield step('stash', 'list', '--grep-reflog=first', '--stat', '--date=short')
    yield step('stash', 'list', '--grep=other', '--name-status')
    yield step('stash', 'list', '--first-parent', '--no-merges', '-p')
    yield step('stash', 'list', '--merges', '--numstat', '--format=%gd %P', '-n1')
    yield step('stash', 'list', '--since=@1700000060', '-p', '--format=%gd')
    yield step('stash', 'list', '--grep-reflog', '--stat', '-p')


def stash_list_combined(r):
    stash_diff_entries(r)
    yield step('stash', 'list', '--cc', '--format=%gd: %gs')
    yield step('stash', 'list', '--cc', '--format=', '-3')
    yield step('stash', 'list', '--cc', '--format=format:%gd', '--skip=2', '-2')
    yield step('stash', 'list', '--cc', '--oneline', '-z', '--skip=2', '-1')
    yield step('stash', 'list', '--cc', '-p', '--grep-reflog=other')


def stash_list_diff_order(r):
    listed_stashes(r)
    yield step('stash', 'list', '--stat', '--no-patch')
    yield step('stash', 'list', '-s', '--stat')
    yield step('stash', 'list', '--stat', '-s', '-p', '-1')
    yield step('stash', 'list', '-p', '--no-patch', '--format=%gd')
    yield step('stash', 'list', '--name-only', '--name-status')
    yield step('stash', 'list', '-s', '--name-only')
    yield step('stash', 'list', '--name-only', '-s')
    yield step('stash', 'list', '--cc', '--no-patch')
    yield step('stash', 'list', '-s', '--stat', '--name-only')
    yield step('stash', 'list', '-s', '--name-only', '-p')


def stash_list_combined_files(r):
    stash_diff_entries(r)
    # The staged additions contribute to first-parent stats, not combined names.
    yield step('stash', 'list', '--cc', '--stat')
    yield step('stash', 'list', '--cc', '--numstat', '-z')
    yield step('stash', 'list', '--cc', '--name-only')
    yield step('stash', 'list', '--cc', '--name-status', '-z', '--format=%gd')
    yield step('stash', 'list', '--cc', '--raw', '--abbrev=11')
    yield step('stash', 'list', '--cc', '--summary', '--format=')


def stash_list_abbrev(r):
    listed_stashes(r)
    yield step('stash', 'list', '--raw', '--no-abbrev', '--format=%h')
    yield step('stash', 'list', '--raw', '--no-abbrev-commit', '--format=%h')
    yield step('stash', 'list', '--oneline', '--raw', '--no-abbrev', '--abbrev=9')
    yield step('stash', 'list', '--raw', '--abbrev=12', '--abbrev')
    yield step('stash', 'list', '--cc', '--format=%h', '--abbrev=11', '-1')
    yield step('stash', 'list', '--patch', '--format=%h', '--no-abbrev', '-1')
    yield step('stash', 'list', '--patch', '--raw', '--abbrev=12', '-1')


def stash_mixed_entries(r):
    seed(r)
    r.setup('config', 'core.abbrev', '10')
    r.write('a', b'index\n')
    r.write('two', b'second file\n')
    r.write('nested/long filename', b'only staged\n')
    r.setup('add', 'a', 'two', 'nested')
    r.write('a', b'work\n')
    r.write('two', b'changed again\n')
    r.setup('stash', 'push', '-qm', 'two changed paths')


def stash_list_mixed_widths(r):
    stash_mixed_entries(r)
    for flag in ('--no-abbrev', '--abbrev=11', '--abbrev', '--abbrev=4294967304', '--abbrev=40'):
        yield step('stash', 'list', '--format=%gd:%h', '--raw', '-p', flag)
        yield step('stash', 'list', '--cc', '--raw', '-p', flag, '-z')
    yield step('stash', 'list', '--raw', '-p', '--abbrev=5', '--no-abbrev', '-z')
    yield step('stash', 'list', '--cc', '--raw', '-p', '--no-abbrev', '--abbrev=5')


def stash_show_mixed_widths(r):
    stash_show_changes(r)
    r.setup('config', 'core.abbrev', '10')
    for source in ((), ('-u',), ('--only-untracked',)):
        yield step('stash', 'show', *source, '--raw', '-p', '--no-abbrev', '-z')
        yield step('stash', 'show', *source, '--patch-with-raw', '--abbrev=11')
        yield step('stash', 'show', *source, '--patch-with-raw', '--no-abbrev', '--abbrev')
        yield step('stash', 'show', *source, '--raw', '-p', '--full-index', '--abbrev=6')


def stash_list_sections(r):
    stash_mixed_entries(r)
    for flags in (('--stat', '-p'), ('--stat', '--raw'), ('--numstat', '--raw', '-p'),
                  ('--summary', '-p'), ('--raw', '--stat', '-p'), ('--shortstat', '-p')):
        yield step('stash', 'list', '--cc', *flags)
        yield step('stash', 'list', '--cc', '-z', '--format=%gd', *flags)
    yield step('stash', 'list', '--cc', '--stat', '-p', '--format=')
    yield step('stash', 'list', '--cc', '--stat', '-p', '--format=format:%gd')


def stash_list_empty_sections(r):
    stash_diff_entries(r)
    # A stash with only staged changes has first-parent stats but no combined patch.
    for flags in (('--stat', '-p'), ('--numstat', '--raw', '-p'), ('--summary', '-p')):
        yield step('stash', 'list', '--cc', '-3', *flags)
        yield step('stash', 'list', '--cc', '-3', '-z', '--format=format:%gd', *flags)
    yield step('stash', 'list', '--cc', '--name-only', '-p', '-3')
    yield step('stash', 'list', '--cc', '--name-status', '--stat', '-p', '-z', '-3')


def stash_list_patch_aliases(r):
    stash_mixed_entries(r)
    for mode in ((), ('--cc',), ('-c',)):
        yield step('stash', 'list', *mode, '--patch-with-raw', '--no-abbrev')
        yield step('stash', 'list', *mode, '--patch-with-stat', '-z')
        yield step('stash', 'list', *mode, '--full-index', '--abbrev=6', '--raw', '-p')
        yield step('stash', 'list', *mode, '--full-index')
    yield step('stash', 'list', '-u', '--format=%gd')
    yield step('stash', 'list', '-s', '--patch-with-raw')
    yield step('stash', 'list', '--patch-with-stat', '-s', '--full-index')


def stash_list_merge_modes(r):
    stash_mixed_entries(r)
    for mode in ('c', 'combined', 'cc', 'dense-combined', 'first-parent', '1', 'off', 'none'):
        yield step('stash', 'list', '--diff-merges=' + mode)
        yield step('stash', 'list', '--diff-merges=' + mode, '--raw', '-p', '--abbrev=8')
    yield step('stash', 'list', '--dd', '--stat')
    yield step('stash', 'list', '--dd')
    yield step('stash', 'list', '--no-diff-merges', '--stat', '-p')


def stash_list_merge_order(r):
    stash_mixed_entries(r)
    for flags in (('-c', '--cc'), ('--cc', '-c'), ('--cc', '--diff-merges=first-parent'),
                  ('--cc', '--diff-merges=off'), ('--no-diff-merges', '--cc'),
                  ('--cc', '--first-parent'), ('--cc', '--dd', '--raw'), ('--dd', '--cc', '--raw'),
                  ('-s', '--cc'), ('--cc', '-s', '--raw'), ('--cc', '-s', '--name-only'),
                  ('--cc', '--name-only', '-s'), ('--cc', '-s', '--stat', '--name-only')):
        yield step('stash', 'list', *flags)


def stash_list_stat_sizes(r):
    stash_mixed_entries(r)
    for mode in ((), ('--cc',)):
        yield step('stash', 'list', *mode, '--stat=32,12,2')
        yield step('stash', 'list', *mode, '--stat-count=1', '-p')
        yield step('stash', 'list', *mode, '--stat-count', '1', '-s', '--stat')
        yield step('stash', 'list', *mode, '--stat-width=30', '--stat-name-width=12')
        yield step('stash', 'list', *mode, '--stat-graph-width=4', '--stat', '--raw', '-z')
        yield step('stash', 'list', *mode, '--compact-summary', '-p')


def reflog_mixed_widths(r):
    stash_mixed_entries(r)
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    for cmd in (('reflog', 'show'), ('log', '-g')):
        for flags in (('--raw', '-p', '--no-abbrev'), ('--cc', '--stat', '-p', '-z'),
                      ('--cc', '--raw', '-p', '--abbrev=11')):
            yield step(*cmd, *flags)
            yield step(*cmd, *flags, 'refs/stash')


def reflog_mixed_formats(r):
    seed(r)
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    for fmt in ('--format=%gd %h', '--format=format:%gd', '--format=', '--oneline'):
        yield step('reflog', 'show', fmt, '--raw', '-p', '--no-abbrev', '-z')
        yield step('log', '-g', fmt, '--patch-with-stat', '-z')
        yield step('log', '-g', fmt, '--summary')
    yield step('reflog', 'show', '-p', '--', 'a')
    yield step('reflog', 'show', '-p', '--', 'missing')


def reflog_merge_selection(r):
    stash_mixed_entries(r)
    for flags in (('--raw', '-p'), ('--first-parent', '--raw'), ('--dd', '--stat'),
                  ('--cc', '--stat', '-p', '-z'), ('-c', '--patch-with-raw'),
                  ('--diff-merges=cc',), ('--diff-merges=first-parent',), ('--no-diff-merges', '-p')):
        yield step('reflog', 'show', *flags, 'refs/stash')
        yield step('log', '-g', *flags, '-1', 'HEAD')
    # Both limit the walk to one parent, but only log defaults to showing its diff.
    for cmd in (('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '--first-parent', '--raw', 'refs/stash')
        yield step(*cmd, '--first-parent', '--raw', 'refs/stash', '--', 'nested')
        yield step(*cmd, '--cc', '-p', 'refs/stash', '--', 'nested')
        yield step(*cmd, '--cc', '--raw', 'refs/stash', '--', 'a')
        yield step(*cmd, '--dd', '--raw', 'refs/stash', '--', 'a')


def reflog_patch_widths(r):
    seed(r)
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    yield step('log', '-g', '-p', '-1', '--abbrev=12', '--no-abbrev')
    yield step('log', '-g', '-p', '-1', '--no-abbrev', '--abbrev-commit')
    yield step('log', '-g', '-p', '-1', '--abbrev=12', '--abbrev')
    yield step('log', '-g', '-p', '-1', '--no-abbrev-commit', '--abbrev=10')
    yield step('log', '-g', '-p', '-1', '--no-abbrev', '--abbrev=10', '--abbrev-commit')
    yield step('log', '-g', '--format=%gd %h', '--no-abbrev')
    yield step('reflog', 'show', '--format=%gd %h', '--abbrev=9', '--no-abbrev')


def stash_list_names(r):
    seed(r)
    yield step('stash', 'list', '-h')
    yield step('stash', 'list', '--unknown')
    r.write('a', b'saved\n')
    r.setup('stash', 'push', '-q', '-m', 'saved')
    r.setup('branch', 'stash')
    r.setup('tag', 'stash')
    yield step('stash', 'list', '--format=%gd %gD %H')
    r.setup('update-ref', 'stash', 'HEAD')
    yield step('stash', 'list')
    yield step('stash', 'list', '--format=%gd %gD %H')
    yield step('log', '-g', '--format=%gd %gD %H', 'refs/stash')
    yield step('stash', 'list', '--format=%gd', '-p')


def stash_transfer(r):
    listed_stashes(r)
    r.setup('mktree')
    r.setup('stash', 'export', '--to-ref', 'refs/heads/transfer')


def stash_exchange_help(r):
    seed(r)
    for verb in ('export', 'import'):
        for flag in ('-h', '--help', '--help-all', '-hq', '--unknown', '-q'):
            yield step('stash', verb, flag)
        yield step('stash', verb, 'absent', '-h')
        yield step('stash', verb)
    yield step('stash', 'import', 'one', 'two')
    yield step('stash', 'import', '--', 'HEAD')


def stash_export_options(r):
    stash_transfer(r)
    target = 'refs/heads/result'
    yield step('stash', 'export', '--print', '--print')
    yield step('stash', 'export', '1', '--pr', '0')
    yield step('stash', 'export', '--print', '--end-of-options', '1')
    yield step('stash', 'export', '--to-ref=refs/heads/unused', '--to-r', target, '0')
    yield step('rev-parse', target)
    yield step('stash', 'export', '2', '--to-ref=' + target)
    yield step('stash', 'export', '--print', '--to-ref=' + target, '--no-to-ref', '0', '2')
    yield step('stash', 'export', '--to-ref=refs/bad..name', '--no-to', '--print', '1')
    yield step('reflog', 'show', '--format=%H %gs', target)


def stash_export_errors(r):
    stash_transfer(r)
    for args in [('bad',), ('--print', '--to-ref', 'refs/heads/transfer'), ('--no-print',),
                 ('--print=yes',), ('--to-ref',), ('--no-to-ref=x',), ('--to-ref=x', '--no-to-ref'),
                 ('--print', '--'), ('--print', '--', '1'), ('--print', '-'), ('--print', 'not-found'),
                 ('--print', '12'), ('--print', 'HEAD'), ('--print', 'HEAD:a'), ('--print', 'HEAD^{tree}'),
                 ('--to-ref', 'refs/heads/transfer', '1', 'HEAD'), ('--print', 'HEAD', 'missing'),
                 ('--to-ref=refs/bad..name',), ('--to-ref=',), ('--pr=1',), ('--no-to=1',)]:
        yield step('stash', 'export', *args)
    yield step('rev-parse', 'transfer')


def stash_export_selectors(r):
    stash_transfer(r)
    r.setup('tag', '-am', 'named', 'named', 'stash@{1}')
    for args in [('named',), ('refs/stash',), ('stash',), ('0', '1', '0'), ('2', '0'),
                 ('stash@{1}', 'refs/stash@{0}'), ('1', 'named'), ('transfer^2',)]:
        yield step('stash', 'export', '--print', *args)
    yield step('stash', 'export', '--to-ref=refs/heads/result', 'named', '0')
    yield step('rev-parse', 'result^2', 'result^^2')


def stash_import_options(r):
    stash_transfer(r)
    r.setup('tag', '-am', 'portable', 'portable', 'transfer')
    r.setup('stash', 'clear')
    yield step('stash', 'import', '--end-of-options', 'portable')
    yield step('stash', 'list', '--format=%H %gs')
    yield step('stash', 'import', 'transfer^')
    yield step('stash', 'list', '--format=%H %gs')
    yield step('stash', 'import', 'transfer~3')
    yield step('stash', 'list', '--format=%H %gs')


def stash_import_errors(r):
    stash_transfer(r)
    for arg in ('--', 'missing', 'HEAD', 'HEAD:a', 'HEAD^{tree}', 'transfer^2'):
        yield step('stash', 'import', arg)
    yield step('stash', 'list', '--format=%H %gs')


def stash_import_chain_guard(r):
    stash_transfer(r)
    tree = r.setup('mktree').strip().decode()
    bad_root = r.setup('commit-tree', tree, data=b'wrong identity\n').strip().decode()
    for previous, item, message in [(bad_root, 'refs/stash', b'git stash: valid tip\n'),
                                    ('transfer', 'HEAD', b'git stash: wrong parent\n'),
                                    ('transfer', 'refs/stash', b'wrong prefix\n')]:
        node = r.setup('commit-tree', tree, '-p', previous, '-p', item, data=message).strip().decode()
        yield step('stash', 'import', node)
    yield step('stash', 'list', '--format=%H %gs')


def stash_exchange_hooks(r):
    stash_transfer(r)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >&2\ncat >&2\n').chmod(0o755)
    yield step('stash', 'export', '--to-ref', 'refs/heads/outgoing', '0')
    yield step('stash', 'export', '--to-ref', 'refs/heads/outgoing', '2', '0')
    yield step('stash', 'import', 'outgoing')
    yield step('stash', 'list', '--format=%H %gs')


def stash_store_ids(r):
    seed(r)
    r.write('a', b'one\n')
    first = r.setup('stash', 'create', 'first').strip().decode()
    r.write('a', b'two\n')
    second = r.setup('stash', 'create', 'second').strip().decode()
    return first, second


def stash_store_options(r):
    first, second = stash_store_ids(r)
    yield step('stash', 'store', '-q', first)
    yield step('stash', 'store', second, '--message=after', '--quiet')
    yield step('stash', 'store', '-qqmcluster', first)
    yield step('stash', 'store', '-mold', second, '--message', 'last')
    yield step('stash', 'store', '-qm', 'before', '--no-message', first)
    yield step('stash', 'store', '--message=', '--', second)
    yield step('stash', 'store', '-m', '--', first)
    yield step('stash', 'store', '--quiet', '--no-quiet', '-m=attached', second)
    yield step('stash', 'list', '--format=%gd %H %gs')
    yield step('status', '--porcelain=v2')


def stash_store_errors(r):
    first, second = stash_store_ids(r)
    r.setup('stash', 'store', '-m', 'original', first)
    for args in ((), ('-q',), ('--quiet', '--no-quiet'), ('bad-ref',), ('-q', 'bad-ref'),
                 ('-q', '--no-quiet', 'bad-ref'), ('--bad', second), ('-qz', second),
                 ('-zq', second), ('--mes=text', second), ('--', second, '-q'), (first, second),
                 ('-qm',), ('--message',), ('--no-message=value', second), ('--quiet=x', second),
                 ('HEAD',), ('-q', 'HEAD'), ('HEAD:a',), ('HEAD^{tree}',)):
        yield step('stash', 'store', *args)
    yield step('stash', 'list', '--format=%gd %H %gs')


def stash_clear_options(r):
    first, second = stash_store_ids(r)
    r.setup('stash', 'store', first)
    for args in (('unexpected',), ('--', 'unexpected'), ('-q',), ('--quiet',), ('-',), ('-qq',)):
        yield step('stash', 'clear', *args)
    yield step('stash', 'list', '--format=%gd %H %gs')
    yield step('stash', 'clear', '--')
    yield step('stash', 'list')
    yield step('stash', 'store', '--', second)
    yield step('stash', 'clear', '--end-of-options')
    yield step('stash', 'clear')
    yield step('status', '--porcelain=v2')


def stash_store_help(r):
    seed(r)
    for verb in ('store', 'clear'):
        yield step('-C', '.', 'stash', verb, '-h')
        yield step('stash', verb, '--help')
        yield step('stash', verb, '--help-all')
    yield step('stash', 'store', '-qh')
    yield step('stash', 'clear', '-hq')


def stash_store_hooks(r):
    first, second = stash_store_ids(r)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >&2\ncat >&2\n')
    (r.root/'.git/hooks/reference-transaction').chmod(0o755)
    yield step('stash', 'store', first)
    yield step('stash', 'store', '-qmsecond', second)
    yield step('stash', 'store', '--message=again', first)
    yield step('stash', 'list', '--format=%H %gs')
    yield step('stash', 'clear')


def stash_show_changes(r):
    seed(r)
    r.write('a', b'changed \n')
    r.write('extra', b'untracked \n')
    r.setup('stash', 'push', '-uq', '-m', 'both')


def stash_bare_drop(r):
    listed_stashes(r)
    for name in ('stash', 'refs/stash'):
        yield step('stash', 'drop', name)
        yield step('stash', 'drop', '-q', name)
        yield step('stash', 'list', '--format=%gd %H')
    yield step('stash', 'drop', '0001')
    yield step('stash', 'drop', 'stash@{00}')
    yield step('stash', 'list', '--format=%gd %H')


def stash_bare_replay(r):
    listed_stashes(r)
    for action, name in (('pop', 'stash'), ('pop', 'refs/stash'), ('apply', 'stash')):
        yield step('stash', action, '-q', name)
        yield step('stash', 'list', '--format=%gd %H')
        r.setup('reset', '--hard', '-q')
    yield step('stash', 'branch', 'restored', 'refs/stash')
    yield step('stash', 'list', '--format=%gd %H')


def stash_ambiguous_branch(r):
    listed_stashes(r)
    r.setup('branch', 'stash')
    for name in ('stash', 'stash@{0}', 'stash@{1}'):
        for action in ('show', 'apply', 'drop', 'pop'):
            yield step('stash', action, name)
    yield step('stash', 'show', '--name-only', '0')
    yield step('stash', 'show', '--name-only', 'refs/stash')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'stash', 'show', 'stash')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'stash', 'drop', 'stash@{0}')
    yield step('stash', 'list', '--format=%gd %H')


def stash_ambiguous_tag(r):
    listed_stashes(r)
    r.setup('tag', 'stash', 'HEAD')
    for name in ('stash', 'stash@{0}', 'stash@{now}'):
        yield step('stash', 'show', name)
        yield step('stash', 'drop', '-q', name)
        yield step('stash', 'pop', '-q', name)
    yield step('stash', 'drop', 'refs/stash@{1}')
    yield step('stash', 'list', '--format=%gd %H')


def stash_ambiguous_full(r):
    listed_stashes(r)
    r.setup('branch', 'refs/stash')
    for args in ((), ('0',), ('refs/stash',), ('refs/stash@{1}',)):
        yield step('stash', 'show', *args)
        yield step('stash', 'drop', *args)
    yield step('stash', 'show', '--name-only', 'stash')
    yield step('stash', 'drop', 'stash@{0}')


def stash_literal_shadow(r):
    listed_stashes(r)
    r.setup('update-ref', '--create-reflog', 'stash', 'refs/stash@{1}')
    for name in ('stash', 'stash@{0}'):
        for args in (('show', '-p'), ('pop', '-q'), ('drop',)):
            yield step('-c', 'core.warnAmbiguousRefs=false', 'stash', *args, name)
    yield step('stash', 'list', '--format=%gd %H')


def stash_other_reference(r):
    listed_stashes(r)
    tip = r.setup('rev-parse', 'refs/stash').strip().decode()
    r.setup('branch', 'stash', tip)
    r.setup('stash', 'clear')
    for name in ('stash', 'stash@{0}', tip, 'refs/heads/stash'):
        yield step('stash', 'show', '--name-only', name)
        yield step('stash', 'drop', name)
        yield step('stash', 'pop', name)
    yield step('stash', 'show')
    yield step('rev-parse', 'refs/heads/stash')


def stash_time_selectors(r):
    listed_stashes(r)
    r.env['GIT_TEST_DATE_NOW'] = '1700000500'
    for name in ('1700000000', '1700000059', '1700000060', '1700000999', 'refs/stash@{1700000060}',
                 'stash@{1700000120}', 'stash@{now}'):
        yield step('stash', 'show', '-p', name)
    yield step('stash', 'apply', '-q', '1700000060')
    r.setup('reset', '--hard', '-q')
    yield step('stash', 'drop', 'stash@{now}')
    yield step('stash', 'pop', '-q', 'refs/stash@{now}')
    yield step('stash', 'list', '--format=%gd %H')


def tagged_stash(r):
    stash_show_changes(r)
    r.setup('tag', '-am', 'entry', 'entry', 'refs/stash')
    r.setup('tag', '-am', 'nested', 'nested', 'entry')
    r.setup('tag', '-am', 'other', 'other', 'HEAD')


def stash_show_tags(r):
    tagged_stash(r)
    for name in ('entry', 'nested', 'nested^{}', 'refs/tags/entry'):
        yield step('stash', 'show', '--name-only', '-u', name)
        yield step('stash', 'show', '--only-untracked', '-p', name)
    yield step('stash', 'show', '--stat', 'other')


def stash_store_tags(r):
    tagged_stash(r)
    for name in ('entry', 'nested', 'other'):
        yield step('stash', 'store', '-m', 'tagged', name)
        yield step('rev-parse', 'refs/stash')
        yield step('stash', 'show', '--name-status', '-u')
    yield step('stash', 'drop')
    yield step('rev-parse', 'refs/stash')


def stash_drop_tags(r):
    tagged_stash(r)
    r.setup('stash', 'store', 'entry')
    r.setup('stash', 'store', 'nested')
    yield step('stash', 'drop', '2')
    yield step('rev-parse', 'refs/stash')
    r.setup('stash', 'store', 'entry^{}')
    yield step('stash', 'drop', '1')
    yield step('rev-parse', 'refs/stash')
    yield step('stash', 'drop')
    yield step('rev-parse', 'refs/stash')
    yield step('stash', 'show', '-u', '--name-only')
    yield step('stash', 'drop')
    yield step('stash', 'list', '--format=%gd %H')


def stash_list_tags(r):
    tagged_stash(r)
    r.setup('stash', 'store', 'entry')
    yield step('stash', 'list')
    yield step('stash', 'list', '--format=%gd %H', 'HEAD')
    yield step('stash', 'list', '--max-count=0')
    r.setup('stash', 'store', '-m', 'direct', 'entry^{}')
    yield step('stash', 'list', '--format=%gd %H %gs')
    yield step('stash', 'list', '--skip=1', '-1', '--format=%gD %s')
    yield step('stash', 'show', '1', '--name-status', '-u')


def stash_apply_tags(r):
    tagged_stash(r)
    yield step('stash', 'apply', '-q', 'nested')
    r.setup('reset', '--hard', '-q')
    r.setup('clean', '-fdq')
    r.setup('stash', 'store', 'entry')
    yield step('stash', 'pop', '-q')
    yield step('rev-parse', 'refs/stash')


def stash_show_invalid(r):
    stash_show_changes(r)
    blob = r.setup('rev-parse', 'HEAD:a').strip().decode()
    for name in ('HEAD', '@', 'HEAD^{tree}', 'HEAD:a', blob, 'stash^2', 'stash^3',
                 'refs/stash@{0}^1', 'not-found', '', '9', 'stash@{9}'):
        yield step('stash', 'show', name)
    for action in ('apply', 'drop', 'pop'):
        yield step('stash', action, 'HEAD')


def stash_show_without_log(r):
    stash_show_changes(r)
    item = r.setup('rev-parse', 'refs/stash').strip().decode()
    r.setup('stash', 'clear')
    r.setup('update-ref', 'refs/stash', item)
    for args in ((), ('0',), ('1',), ('refs/stash@{0}',), ('stash',), ('refs/stash',)):
        yield step('stash', 'show', '-u', '--name-only', *args)
    yield step('stash', 'list')


def stash_show_status(r):
    stash_show_changes(r)
    for flags in [('--exit-code',), ('--quiet',), ('--check',), ('--check', '--exit-code'),
                  ('--quiet', '--check'), ('--summary', '--exit-code'), ('--name-only', '--exit-code'),
                  ('--stat', '--quiet'), ('--stat', '--exit-code', '--diff-filter=A'),
                  ('--exit-code', '--diff-filter=M', '--name-status', '-z')]:
        yield step('stash', 'show', *flags)


def stash_show_untracked_status(r):
    stash_show_changes(r)
    for source in ('--include-untracked', '--only-untracked'):
        yield step('stash', 'show', source, '--check')
        yield step('stash', 'show', source, '--check', '--exit-code')
        yield step('stash', 'show', source, '--quiet')
        yield step('stash', 'show', source, '--name-status', '-z', '--exit-code')
        yield step('stash', 'show', source, '--diff-filter=M', '--exit-code', '--stat')
    r.write('a', b'clean\n')
    r.setup('stash', 'push', '-q')
    yield step('stash', 'show', '--only-untracked', '--quiet')
    yield step('stash', 'show', '--only-untracked', '--check', '--exit-code')
    yield step('stash', 'show', '-u', '--check', '--exit-code')
    yield step('stash', 'show', '1', '--only-untracked', '--check', '--exit-code')


def stash_show_empty(r):
    seed(r)
    r.write('new', b'untracked\n')
    r.setup('stash', 'push', '-uq')
    yield step('stash', 'show', '--quiet')
    yield step('stash', 'show', '--exit-code', '--stat')
    yield step('stash', 'show', '-u', '--exit-code', '--stat')
    yield step('stash', 'show', '--only-untracked', '--quiet')
    r.write('a', b'only tracked\n')
    r.setup('stash', 'push', '-uq')
    yield step('stash', 'show', '-u', '--exit-code', '--name-only')
    yield step('stash', 'show', '--only-untracked', '--quiet')
    yield step('stash', 'show', '--include-untracked', '--check')


def stash_show_order(r):
    stash_show_changes(r)
    for flags in [('-s',), ('--no-patch', '--exit-code'), ('--stat', '-s'), ('-s', '--stat'),
                  ('--check', '-s'), ('-s', '--check'), ('--no-patch', '-p'),
                  ('--name-only', '-s'), ('-s', '--name-only'), ('--quiet', '--no-quiet'),
                  ('--quiet', '--no-exit-code'), ('--exit-code', '--no-quiet'),
                  ('--exit-code', '--no-exit-code', '--stat'), ('-u', '--quiet', '--no-quiet', '--exit-code')]:
        yield step('stash', 'show', *flags)


def stash_show_clusters(r):
    stash_show_changes(r)
    # A leading -u belongs to stash. A later -u is a unified diff switch.
    for flag in ('-up', '-pu', '-uz', '-zu', '-uu', '-upz', '-puz', '-us', '-su'):
        yield step('stash', 'show', flag)
    yield step('stash', 'show', '--only-untracked', '-up')
    yield step('stash', 'show', '-up', '--no-include-untracked')
    yield step('stash', 'show', '-S', '--quiet', '--exit-code')
    yield step('stash', 'show', '--src-prefix', '--quiet', '--name-only')


def stash_show_usage(r):
    seed(r)
    yield step('-C', '.', 'stash', 'show', '-h')
    yield step('stash', 'show', '-uh')
    yield step('stash', 'show', '--only-untracked=value')
    yield step('stash', 'show', '--no-include-untracked=value')
    yield step('stash', 'show', '-q')
    r.write('a', b'edit\n')
    r.setup('stash', 'push', '-q')
    yield step('stash', 'show', '-q')
    yield step('stash', 'show', '-')
    yield step('stash', 'show', '--no-only-untracked')
    yield step('stash', 'show', '--include-untracked=value')


def stash_show_widths(r):
    stash_show_changes(r)
    r.setup('config', 'core.abbrev', '10')
    for flag in ('--abbrev=11', '--abbrev=bad', '--abbrev=7more', '--abbrev=4294967304',
                 '--abbrev=-4294967288', '--no-abbrev', '--abbrev'):
        yield step('stash', 'show', '--raw', '-u', flag)
        yield step('stash', 'show', '-p', '--only-untracked', flag)
    yield step('stash', 'show', '--raw', '-p', '-z', '--abbrev=11')
    yield step('stash', 'show', '-u', '--raw', '-p', '--no-abbrev')
    yield step('stash', 'show', '--raw', '--abbrev=8', '--abbrev')
    yield step('stash', 'show', '--raw', '--abbrev=999')


def reflog_numeric_widths(r):
    listed_stashes(r)
    for flag in ('--abbrev=bad', '--abbrev=+11tail', '--abbrev=4294967304', '--abbrev=-4294967288'):
        yield step('stash', 'list', '-1', '--raw', '--format=%h', flag)
        yield step('stash', 'list', '-1', '-p', '--format=%h', flag)
        yield step('log', '-g', '-1', '-p', '--abbrev-commit', flag)
        yield step('reflog', 'show', '-1', '--format=%gd %h', flag)


def stash_show(r):
    seed(r)
    r.write('a', b'tracked change\n')
    r.write('0', b'untracked\n')
    r.write('sub/untracked', b'another\n')
    r.setup('stash', 'push', '-u', '-m', 'with untracked')
    yield step('stash', 'list', '-1')
    yield step('stash', 'show', '--include-untracked')
    yield step('stash', 'show', '-u', '-p')
    yield step('stash', 'show', '--only-untracked', '--stat')
    yield step('stash', 'show', '--only-untracked', '--no-include-untracked')
    yield step('stash', 'show', '--src-prefix=foo/', '--dst-prefix=bar/')
    yield step('-c', 'stash.showIncludeUntracked=true', 'stash', 'show', '0', '-p')
    yield step('-c', 'stash.showStat=false', '-c', 'stash.showPatch=true', 'stash', 'show')
    r.setup('stash', 'clear')
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    r.write('a', b'working\n')
    r.setup('stash', 'push')
    yield step('stash', 'list', '--format=%gd', '-p')
    yield step('stash', 'list', '--format=%gd', '-p', '--cc')
    yield step('stash', 'list', '--max-count=1')


def redundant(r):
    seed(r)
    cmd = ('pack-redundant', '--i-still-use-this')
    yield step('pack-redundant')
    yield step(*cmd, '--all')
    blob = r.setup('rev-parse', 'HEAD:a')
    small = r.setup('pack-objects', '.git/objects/pack/pack', data=blob).strip().decode()
    yield step(*cmd, '--all')
    yield step(*cmd, '--all', data=blob)
    large = r.setup('pack-objects', '--all', '.git/objects/pack/pack').strip().decode()
    yield step(*cmd, '--all', '--verbose')
    yield step(*cmd, small, large)
    r.setup('clone', '-qs', '.', '../shared')
    r.setup('-C', '../shared', 'pack-objects', '.git/objects/pack/pack', data=blob)
    yield step('-C', '../shared', *cmd, '--all', '--alt-odb')


def quilt(r):
    seed(r)
    yield step('quiltimport', '-n')
    r.write('stack/series', b'# name and level\nmissing\na.patch -p1\n')
    r.write('stack/a.patch', b'From: Author <author@example.org>\n'
            b'Date: Thu, 7 Apr 2005 22:13:13 +0200\nSubject: [PATCH] [extra] update a\n\n'
            b'body\n\n---\ndiff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-first\n+second\n')
    yield step('quiltimport', '--dry-run', '--patches=stack', '--series', 'stack/series')
    yield step('quiltimport', '--patches', 'stack', '--keep-non-patch')
    yield step('cat-file', 'commit', 'HEAD')


def dirty_filter_branch(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('branch', 'other')
    cmd = ('filter-branch', '--prune-empty', '--', 'other')
    r.write('a', b'edited\n')
    yield step(*cmd)
    r.setup('add', 'a')
    yield step(*cmd)
    # Both layers differ even though the worktree now matches HEAD.
    r.write('a', b'first\n')
    yield step(*cmd)
    yield step('rev-parse', 'HEAD', 'other')


def resolved_filter_branch(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('checkout', '-qb', 'other')
    r.write('a', b'other\n')
    r.setup('commit', '-qam', 'other')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'main\n')
    r.setup('commit', '-qam', 'main')
    assert r.call(r.git, ('merge', '--no-edit', 'other'))[0] == 1
    cmd = ('filter-branch', '--prune-empty', '--', 'other')
    yield step(*cmd)
    r.write('a', b'resolved\n')
    r.setup('commit', '-qam', 'resolved')
    assert r.setup('ls-files', '--resolve-undo')
    yield step('ls-files', '--resolve-undo')
    yield step('ls-files', '-tz', '--abbrev=6', '--resolve-undo', '--', 'a')
    yield step('ls-files', '-s', '--resolve-undo')
    yield step(*cmd)
    yield step('ls-files', '--resolve-undo')
    # Reverting a staged edit can leave the root cache-tree invalid.
    r.write('a', b'temporary\n')
    r.setup('add', 'a')
    r.write('a', b'resolved\n')
    r.setup('add', 'a')
    yield step(*cmd)


def shell_filter(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    yield step('filter-branch', '-d', '../scratch', '--index-filter',
               'cp "$HOME/scratch/backup-refs" "$HOME/listing"', 'HEAD')
    yield step('filter-branch', '--env-filter', 'GIT_AUTHOR_NAME=Changed',
               '--parent-filter', 'cat', '--msg-filter', 'cat; echo rewritten',
               '--commit-filter', 'git commit-tree "$@"', 'HEAD')
    yield step('filter-branch', '-f', '--tree-filter', 'echo extra >added',
               '--index-filter', 'git rm -q --cached added', 'HEAD')
    yield step('log', '-1', '--format=%an %B')


def mixed_notes(r):
    seed(r)
    head = r.setup('rev-parse', 'HEAD').strip()
    r.setup('fast-import', '--quiet', data=(
        b'commit refs/notes/commits\ncommitter Test <t@example.org> 1234567800 +0000\ndata 4\nbase\n'
        b'M 100644 inline ' + head + b'\ndata 4\nold\n\n'
        b'M 100755 inline de/adbeef\ndata 3\nrun\nM 120000 inline other/link\ndata 4\nfile\n'
        b'M 100644 inline deadbeef\ndata 3\nraw\n\ndone\n'))
    yield step('notes', 'add', '-f', '-m', 'new')
    yield step('ls-tree', '-r', 'refs/notes/commits')


def convert_grafts(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    tip = r.setup('rev-parse', 'HEAD')
    r.write('.git/info/grafts', b'# root\n\n' + tip)
    yield step('status')
    yield step('replace', '--convert-graft-file')
    yield step('rev-list', 'HEAD')
    r.write('.git/info/grafts', r.setup('rev-parse', 'HEAD:a'))
    yield step('replace', '--convert-graft-file')


def ref_columns(r):
    seed(r)
    for name in ['one', 'second', 'three']:
        r.setup('tag', name)
        r.setup('branch', name)
    yield step('tag', '--list', '--sort=notvalid')
    yield step('-c', 'tag.sort=v:notvalid', 'tag', '--list')
    for command in ('tag', 'branch'):
        for colour in ('--color', '--no-color'):
            yield step(command, '--list', colour, '--column=row', '--sort=-refname',
                       '--format=%(color:red)%(refname:strip=2)')


def replacement_submodule(r):
    seed(r)
    r.setup('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', './', 'sub')
    r.setup('commit', '-qm', 'module')
    def child(*args):
        return r.setup('-C', 'sub', *args).strip().decode()
    r.write('sub/d/file', b'original\n')
    child('add', '.')
    child('commit', '-qm', 'topic')
    child('branch', 'topic')
    before = child('rev-parse', 'HEAD:d')
    r.write('sub/d/file', b'new\n')
    child('add', '.')
    after = child('write-tree', '--prefix=d/')
    child('reset', '--hard', 'HEAD~')
    child('replace', before, after)
    yield step('-C', 'sub', 'checkout', 'topic')
    yield step('-C', 'sub', 'write-tree')
    yield step('-C', 'sub', 'ls-files', '--stage')


def replacement_tree(r):
    r.write('dir/file', b'original\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    r.write('dir/file', b'replaced\n')
    r.setup('add', '.')
    other = r.setup('write-tree').strip().decode()
    r.setup('reset', '--hard', 'HEAD')
    r.setup('replace', tree, other)
    yield step('reset', '--mixed', 'HEAD')
    yield step('reset', '--hard', 'HEAD')
    yield step('ls-files', '--stage')
    yield step('archive', 'HEAD')
    yield step('-c', 'core.useReplaceRefs=false', 'read-tree', 'HEAD')
    yield step('restore', '--source=HEAD', '--staged', '--worktree', '.')
    yield step('read-tree', 'HEAD')


def replacement_child(r):
    r.write('dir/file', b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.write('dir/file', b'original\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('branch', 'topic')
    child = r.setup('rev-parse', 'topic:dir').strip().decode()
    r.write('dir/file', b'replaced\n')
    r.setup('add', '.')
    other = r.setup('write-tree', '--prefix=dir/').strip().decode()
    r.setup('reset', '--hard', 'HEAD~')
    r.write('dir/file', b'original\n')
    r.setup('stash', 'push', '-q')
    r.setup('replace', child, other)
    yield step('stash', 'apply')
    yield step('reset', '--hard', 'HEAD')
    yield step('switch', 'topic')
    yield step('checkout', '-')
    yield step('merge', '--ff-only', 'topic')


def edit_replacement(r):
    seed(r)
    r.env['GIT_EDITOR'] = 'f() { echo revised >>"$1"; }; f'
    yield step('replace', '--edit', 'HEAD')
    yield step('cat-file', 'commit', 'HEAD')
    yield step('replace', '-d', 'HEAD')
    yield step('notes', 'HEAD^^')


def filter_all(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    r.write('new', b'new\n')
    r.setup('add', 'new')
    replacement = r.setup('write-tree').strip().decode()
    r.setup('replace', tree, replacement)
    r.setup('tag', '-a', '-m', 'tree', 'tree-tag', replacement)
    r.setup('reset', '--hard', 'HEAD')
    yield step('filter-branch', '-f', '--', '--all')
    yield step('show-ref')


def filter_refs(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.write('part/data', b'one\n')
    r.setup('add', 'part')
    r.setup('commit', '-qm', 'part')
    r.setup('branch', 'side')
    r.setup('tag', '-m', 'note', 'label')
    yield step('filter-branch', '--tag-name-filter', 'sed s/label/renamed/', 'HEAD')
    yield step('cat-file', 'tag', 'renamed')
    r.setup('branch', 'ancestor')
    yield step('filter-branch', '-f', 'ancestor', '--', ':^part/data')
    yield step('rev-parse', 'ancestor')
    yield step('filter-branch', '-f', '--subdirectory-filter', 'part', 'side', 'main')
    yield step('rev-parse', 'side', 'main', 'refs/original/refs/heads/side')
    yield step('filter-branch', '-f', '--state-branch', 'refs/state', '--msg-filter', 'cat', 'main')
    yield step('show', 'refs/state:filter.map')
    yield step('filter-branch', '-f', '--state-branch', 'refs/state', '--msg-filter', 'exit 1', 'main')


def prune_empty(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('branch', 'side')
    # A valid TREE does not make read-tree -u -m HEAD a no-op. Keep the
    # old inode alive so an immediately reused inode cannot hide a rewrite.
    index = r.root / '.git' / 'index'
    with index.open('rb') as previous:
        yield step('filter-branch', 'side')
        assert not os.path.samestat(index.stat(), os.fstat(previous.fileno()))
    r.setup('commit', '-qm', 'empty', '--allow-empty')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'after')
    yield step('filter-branch', '--prune-empty', '--', 'HEAD')
    yield step('rev-parse', 'HEAD', 'refs/original/refs/heads/main')
    yield step('filter-branch', '-f', '--prune-empty', 'HEAD')


def tree_depth(r):
    seed(r)
    for path in ('sub/file', 'sub/nested/file', 'sub/nested/more/file'):
        r.write(path, b'text\n')
    r.setup('add', 'sub')
    r.setup('commit', '-qm', 'subtrees')
    yield step('diff-tree', '--max-depth=0', 'HEAD^', 'HEAD')
    yield step('diff-tree', '--max-depth=1', '--name-status', 'HEAD', 'HEAD^')
    for roots in [('sub/nested', 'sub'), ('sub', 'sub/nested')]:
        yield step('diff-tree', '--max-depth=2', '-z', '--name-only', 'HEAD^', 'HEAD', '--', *roots)
    yield step('diff', '--max-depth', '1', '--name-only', 'HEAD^', 'HEAD')
    yield step('diff-tree', '--max-depth=-1', '--name-only', 'HEAD^', 'HEAD', '--', 'sub/*')


def revision_groups(r):
    seed(r)
    r.setup('branch', 'topic/one')
    r.setup('commit', '--allow-empty', '--cleanup=verbatim', '-qm', '\n\ttopic  \n\nbody\n')
    r.setup('branch', 'topic/two')
    yield step('rev-parse', '--symbolic', '--exclude=topic/t*', '--branches=topic', '--branches=topic')
    yield step('rev-parse', '--glob=heads/topic')
    yield step('rev-list', '--glob', 'refs/heads/topic/*')
    yield step('rev-list', '--bisect', 'HEAD', '^topic/one')
    yield step('rev-list', '--bisect-vars', 'HEAD')
    yield step('rev-list', '--bisect-all', '--first-parent', 'HEAD')
    yield step('rev-list', '--glob', '-0', 'HEAD')
    yield step('rev-list', '--stdin', 'main', data=b'--not\n')
    yield step('rev-list', '--stdin', '--no-walk', '--', ':!other', data=b'topic/one\ntopic/two\n')
    yield step('rev-list', '--no-walk', 'topic/two', '--', 'a')
    yield step('rev-list', '--stdin', data=b'--glob=heads/topic/*\n--\na\n')
    yield step('log', '--stdin', '--format=%s', '--name-only', 'main', '--', 'other', data=b'--\na\n')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    yield step('rev-list', '--ignore-missing', '0' * len(tip), tip)
    yield step('rev-list', '--parents', '--header', '--max-count=1', 'HEAD', '--')
    yield step('rev-list', '--header', '--skip=1', 'HEAD', '--')
    yield step('-c', 'transfer.hideRefs=refs/heads/topic/two', 'rev-list',
               '--exclude-hidden=receive', '--glob=refs/heads/topic/*')


def elapsed_time(r, args, data):
    # The position and ETA are sampled together. A slower run can repeat
    # the last sample on later commits. Compare every oid, total and result.
    sample = rb'\((\d+)/(\d+)\) \(\d+ seconds passed, remaining \d+ predicted\)'
    readings = re.findall(sample, data)
    previous = 0
    for position, (count, total) in enumerate(readings, 1):
        assert max(previous, 1) <= int(count) <= position
        assert int(total) == len(readings)
        previous = int(count)
    return re.sub(sample, rb'(sample/\2) (elapsed)', data)


filter_refs.observe = shell_filter.observe = prune_empty.observe = elapsed_time
resolved_filter_branch.observe = elapsed_time


def suppress_patch(r):
    seed(r)
    r.write('a', b'changed\n')
    for args in [('-s',), ('-s', '--exit-code'), ('--stat', '-s', '-p'),
                 ('--no-patch', '--stat'), ('--patch-with-raw', '--no-patch'),
                 ('--no-patch', '--name-only'), ('--name-only', '-s')]:
        yield step('diff', *args)
        yield step('diff-files', *args)
    yield step('diff-tree', '--root', '-s', 'HEAD')


def sourced_blobs(r):
    seed(r)
    r.write('sub/.gitattributes', b'*.java -diff\n')
    r.write('sub/A.java', b'old\n')
    r.write('sub/B.java', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'binary')
    r.write('sub/.gitattributes', b'*.java diff=java\n')
    r.setup('commit', '-qam', 'text')
    for rev in ['HEAD^', 'HEAD']:
        yield step('--attr-source=' + rev, 'diff', '--exit-code', 'HEAD:sub/A.java', 'HEAD:sub/B.java')


def path_file_errors(r):
    seed(r)
    r.write('a', b'pending\n')
    r.write('paths', b'a\r\n"unterminated\r\n')
    for cmd in (('stash', 'push'), ('add',), ('rm', '-n'), ('reset', 'HEAD'), ('commit', '-m', 'message')):
        yield step(*cmd, '--pathspec-from-file=-', data=b'a\n"bad\\q"\n')
        yield step(*cmd, '--pathspec-from-file=paths')
        yield step(*cmd, '--pathspec-from-file=-', data=b'a\n""\n')
        yield step(*cmd, '--pathspec-from-file=-', '--pathspec-file-nul', data=b'a\0\0')
    yield step('status', '--short')


def file_selection(r):
    seed(r)
    for path in ('a', 'tab\tname', 'other'):
        r.write(path, b'base\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    for path in ('a', 'tab\tname', 'other'):
        r.write(path, b'changed\n')
    r.setup('add', '.')
    r.write('list', b'"tab\\tname"\r\na')
    for cmd in [('reset',), ('stash', 'push')]:
        yield step(*cmd, '--pathspec-from-file=-', '--patch')
        yield step(*cmd, '--pathspec-from-file=list', '--', 'a')
        yield step(*cmd, '--pathspec-file-nul')
    yield step('reset', 'HEAD', '--pathspec-from-file', 'list')
    yield step('diff', '--cached', '--name-only')
    yield step('stash', 'push', '--pathspec-from-file=-', '--pathspec-file-nul', data=b'tab\tname\0a\0')
    yield step('stash', 'show', '--name-status')
    yield step('status', '--porcelain')


def end_of_options(r):
    seed(r)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'second')
    yield step('merge-base', '--end-of-options', 'HEAD^', 'HEAD')
    yield step('cat-file', '--end-of-options', 'commit', 'HEAD')
    yield step('diff-tree', '-r', '--name-status', '--end-of-options', 'HEAD^', 'HEAD')
    args = ('diff', '--name-only', '--no-renames', '-z', '--merge-base', '--end-of-options')
    yield step(*args, 'HEAD^', 'HEAD')
    yield step(*args, '--output=protected', 'HEAD^', 'HEAD')
    assert not (r.root / 'protected').exists()


def history_output(r):
    seed(r)
    r.write('a', b'second \n')
    r.setup('commit', '-qam', 'second')
    for cmd in ('log', 'show'):
        yield step(cmd, '-n', '2', '--check', '-s', '--oneline')
        yield step(cmd, '-n', '2', '-s', '--check', '--oneline')
        yield step(cmd, '-n', '2', '--no-patch', '--oneline', '--children')
        yield step(cmd, '-n', '2', '--no-patch', '--pretty=oneline', '--children')
    yield step('log', '-n', '2', '--check', '--cc')
    yield step('format-patch', '--stdout', '--no-word-diff', '-1')


def revision_walk_options(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    tip = r.setup('rev-parse', 'HEAD')
    r.write('.git/custom-shallow', tip)
    yield step('--shallow-file', '.git/custom-shallow', 'rev-list', '--count', 'HEAD')
    yield step('--shallow-file', '.git/custom-shallow', 'rev-list', '--objects', '--stdin', '--quiet',
               '--alternate-refs', data=tip)
    r.env['GIT_PROGRESS_DELAY'] = '0'
    yield step('rev-list', '--objects', '--stdin', '--quiet', '--progress=Walk', data=tip)
    yield step('rev-list', '--objects', '--stdin', '--not', '--all', '--quiet', '--alternate-refs',
               '--progress=Walk', data=tip)


def dirty_rebase(r):
    seed(r)
    r.write('staged', b'new\n')
    r.setup('add', 'staged')
    r.write('a', b'changed\n')
    yield step('rebase', '-q', 'HEAD')


def describe_no_match(r):
    seed(r)
    for pattern in ('%(describe)', '%(describe:tags)'):
        yield step('log', '--pretty=%h ' + pattern + '|')
    yield step('describe')
    r.setup('tag', 'v1')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    yield step('describe')
    yield step('describe', '--tags', '--exact-match')


def receive_verbose(r):
    seed(r)
    common = b''.join(f'content {i:04}\n'.encode() for i in range(1000))
    for tail in (b'before\n', b'after\n'):
        r.write('a', common + tail)
        r.setup('commit', '-qam', 'change')
    pack = r.setup('pack-objects', '--stdout', '--revs', '--delta-base-offset', data=b'HEAD\n')
    yield step('index-pack', '--stdin', '-v', '--fix-thin', '--keep=receive', data=pack)


def detached_pack_filter(r):
    seed(r)
    yield step('pack-objects', '--revs', '--stdout', '--thin', '--quiet', '--filter', 'blob:none', '--non-empty')


def script_diagnostics(r):
    r.cwd = r.base
    yield step('rev-parse', '--show-toplevel')
    yield step('hash-object', '-w', '--stdin', data=b'sample\n')
    yield step('grep', 'needle')
    yield step('apply', '--index', 'missing.patch')
    r.cwd = r.root
    yield step('show', 'HEAD')
    yield step('archive', '--format=tar', 'HEAD')
    seed(r)
    yield step('log', 'absent-ref')
    yield step('rev-list', '--count', 'absent-ref')
    yield step('merge-base', 'HEAD', 'absent-ref')
    yield step('merge-base', '--fork-point', 'main', 'absent-ref')
    yield step('cat-file', 'commit', 'absent-ref')
    r.setup('branch', 'a')
    yield step('diff', '--name-only', 'a')
    yield step('diff', '--name-only', 'a', '--')
    yield step('diff', '--name-only', '--', 'a')


def external_object_listing(r):
    seed(r)
    r.write('a', b'oid sha256:sample\n')
    r.setup('commit', '-qam', 'Object pointer')
    tip = r.setup('rev-parse', 'HEAD')
    yield step('rev-list', '--objects', '--ignore-missing', '--not', '--remotes=origin', '--stdin', '--',
               data=b'1' * (len(tip)-1) + b'\n' + tip)
    yield step('log', '--branches', '--tags', '--not', '--remotes=origin', '--no-ext-diff', '--no-textconv',
               '--color=never', '-G', 'oid sha256:', '-p', '-U12', '--format=object: %H %P')


def encoded_index_diff(r):
    seed(r)
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    yield step('diff-index', '--encoding=UTF-8', '--textconv', '--patch-with-stat', '--stat=100', '-C',
               '--cached', '--diff-filter=ACDMRTXB', '--word-diff=none', 'HEAD', '--')


def external_clone_options(r):
    seed(r)
    (r.base/'existing').mkdir()
    (r.base/'not-initialized').mkdir()
    (r.base/'empty-template').mkdir()
    yield step('--git-dir=../not-initialized', 'ls-remote', '-q', '--end-of-options', r.root.as_uri(), 'HEAD')
    yield step('clone', '-q', '--template=../empty-template', r.root.as_uri(), '../existing', '--recurse-submodules')
    yield step('-C', '../existing', 'ls-files', '--stage')


def refresh_then_update(r):
    seed(r)
    r.write('other', b'original\n')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'other')
    r.write('a', b'stage this\n')
    r.write('other', b'leave unstaged\n')
    yield step('update-index', '-q', '--refresh', '--stdin', data=b'a\n')
    yield step('diff', '--cached', '--name-only')
    yield step('diff', '--name-only')


def replay_without_operation(r):
    seed(r)
    for command in ('revert', 'cherry-pick'):
        for control in ('--continue', '--skip', '--abort'):
            yield step(command, control)


def sparse_reapply_after_invalid_cone(r):
    seed(r)
    yield step('sparse-checkout', 'set', '--cone', 'a')
    yield step('sparse-checkout', 'reapply')
    yield step('sparse-checkout', 'disable')


def rm_missing_leaf(r):
    a = r.write('dir/a', b'first\n')
    b = r.write('kept/b', b'second\n')
    r.write('kept/untracked', b'keep\n')
    r.setup('add', 'dir/a', 'kept/b')
    r.setup('commit', '-qm', 'two directories')
    a.unlink()
    b.unlink()
    yield step('rm', '-f', '--', 'dir/a', 'kept/b')
    assert not a.parent.exists()
    assert (b.parent/'untracked').read_bytes() == b'keep\n'


def switch_after_squash_conflict(r, foreign=False):
    seed(r)
    main = r.setup('symbolic-ref', '--short', 'HEAD').strip().decode()
    r.setup('switch', '-qc', 'topic')
    r.write('a', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('switch', '-q', main)
    r.write('a', b'main\n')
    r.setup('commit', '-qam', 'main')
    yield step('merge', '--squash', 'topic')
    if foreign:
        r.setup('update-ref', 'CHERRY_PICK_HEAD', 'topic')
    yield step('switch', '-f', 'topic')
    if foreign:
        assert r.setup('rev-parse', 'CHERRY_PICK_HEAD') == r.setup('rev-parse', 'topic')


def rebase_ignores_attribute_symlink(r):
    seed(r)
    r.setup('tag', 'base')
    r.setup('switch', '-qc', 'topic')
    r.write('a', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('switch', '-qc', 'destination', 'base')
    r.write('a', b'destination\n')
    r.setup('commit', '-qam', 'destination')
    r.setup('switch', '-q', 'topic')
    (r.root/'.gitattributes').symlink_to('a')
    yield step('rebase', '--onto', 'destination', 'base')
    yield step('rebase', '--skip')


def reword_then_fast_forward(r):
    seed(r)
    r.setup('tag', 'base')
    for contents in (b'next\n', b'last\n'):
        r.write('a', contents)
        r.setup('commit', '-qam', contents.strip().decode())
    editor = r.write('../todo', b'#!/bin/sh\nsed "1s/^pick /reword /" "$1" > "$1.tmp" && mv "$1.tmp" "$1"\n')
    editor.chmod(0o700)
    r.env['GIT_SEQUENCE_EDITOR'] = str(editor)
    yield step('rebase', '-i', 'base')


def submodule_from_relative_bare(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    r.setup('init', '-qb', 'main', '--bare', '--object-format='+r.algo, '--ref-format='+refs, '../remote.git')
    r.setup('remote', 'add', 'origin', '../remote.git')
    r.setup('push', '-q', 'origin', 'HEAD:refs/heads/main')
    (r.base/'template').mkdir()
    r.env['GIT_TEMPLATE_DIR'] = str(r.base/'template')
    yield step('-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../remote.git', 'sub')
    assert (r.root/'sub/a').read_bytes() == b'first\n'


def detached_checkout_merge_labels(r):
    seed(r)
    start = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('switch', '-qc', 'topic')
    r.write('a', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('checkout', '-q', '--detach', start)
    r.write('b', b'detached\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'detached')
    r.write('a', b'local\n')
    yield step('checkout', '-m', 'topic')


def replay_merge_without_mainline(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('commit', '-qm', 'main', '--allow-empty')
    main = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('switch', '-q', 'side')
    r.setup('commit', '-qm', 'side', '--allow-empty')
    r.setup('merge', '-q', '--no-edit', '-s', 'ours', main)
    yield step('revert', '--no-edit', 'HEAD')


def commit_removes_attributes_before_conversion(r):
    seed(r)
    attrs = r.write('.gitattributes', b'a filter=casing\n')
    r.setup('config', 'filter.casing.clean', 'tr A-Z a-z')
    r.setup('add', '.gitattributes')
    r.setup('commit', '-qm', 'attributes')
    attrs.unlink()
    r.write('a', b'UPPERCASE\n')
    yield step('commit', '-qam', 'remove attributes')
    assert r.setup('show', 'HEAD:a') == b'UPPERCASE\n'


def restore_attributes_keeps_smudged_edit(r):
    seed(r)
    base = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('switch', '-qc', 'topic')
    r.write('a', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('checkout', '-q', '--detach', base)
    r.setup('config', 'filter.casing.clean', 'tr A-Z a-z')
    r.setup('config', 'filter.casing.smudge', 'tr a-z A-Z')
    r.write('.gitattributes', b'a filter=casing\n')
    r.setup('add', '.gitattributes')
    r.setup('commit', '-qm', 'attributes')
    a = r.root/'a'
    a.unlink()
    yield step('restore', 'a')
    # Put the previous index at the first tick of the checkout's second.
    # Wait for a new tick so the next index cannot accidentally remain racy.
    tick = a.stat().st_mtime_ns // 1_000_000_000
    index = r.root/'.git/index'
    os.utime(index, ns=(index.stat().st_atime_ns, tick * 1_000_000_000))
    time.sleep(max(0, tick + 1.01 - time.time()))
    yield step('restore', '--source', base, '--staged', '--worktree', '.gitattributes')
    yield step('switch', '-m', 'topic')
    assert r.setup('show', 'stash:a') == b'FIRST\n'


def path_reset_keeps_intent(r):
    seed(r)
    added = r.write('intent', b'unstaged\n')
    yield step('add', '-N', '--', 'intent')
    yield step('reset', 'HEAD', '--', 'a')
    yield step('diff', '--cached', '--name-only')
    yield step('checkout', '--detach', 'HEAD')
    added.unlink()
    yield step('reset', 'HEAD', '--', 'a')
    yield step('diff', '--cached', '--name-only')


def magic_operands(r):
    seed(r)
    r.write('k', b'base\n')
    r.write('d/x', b'base\n')
    r.setup('add', 'k', 'd/x')
    r.setup('commit', '-qm', 'k')
    r.write('k', b'edit\n')
    r.write('d/x', b'edit\n')
    operands = (':!*.md', ':!k', ':^k', ':!', ':!absent', ':(exclude)k', ':(glob)d', ':/d', ':/', ':/k')
    for command in (['diff'], ['diff', 'HEAD'], ['diff-index', 'HEAD'], ['log', '--format=%s'],
                    ['show', '--name-only', '--format=%s'], ['rev-list', '--count', 'HEAD'], ['grep', 'base', 'HEAD']):
        for operand in operands:
            yield step(*command, operand)


def read_tree_unsafe_names(r):
    seed(r)
    blob = r.setup('hash-object', '-w', '--stdin', data=b'target').strip()
    r.setup('config', 'core.protectNTFS', 'true')
    for name in (b'.gitmodules', b'.GITMODULES', b'GITMOD~1'):
        tree = r.setup('mktree', data=b'120000 blob ' + blob + b'\t' + name + b'\n').strip().decode()
        yield step('read-tree', tree)
        yield step('read-tree', '--reset', tree)
        yield step('ls-files', '--stage')



def big_file_threshold(r):
    """A configured threshold does not stop index writes."""
    seed(r)
    r.setup('config', 'core.bigFileThreshold', '4')
    r.write('a', b'second\n')
    yield step('add', 'a')
    yield step('commit', '-qm', 'second')
    yield step('status', '--porcelain=v2', '-z')


def ls_files_unknown_option(r):
    seed(r)
    yield step('ls-files', '--nonsense')



def stash_file_to_directory(r):
    """A deleted file replaced by a directory of untracked files is stashed whole."""
    seed(r)
    r.setup('rm', '-q', 'a')
    r.write('a/file', b'contents\n')
    yield step('stash', 'push', '-q', '--include-untracked')
    yield step('stash', 'apply', '-q', '--index')



def unknown_stash_and_signoff(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'subject', '-m', 'Myfooter: x\nSome Trash')
    r.setup('config', 'trailer.Myfooter.ifexists', 'add')
    yield step('format-patch', '--stdout', '--signoff', '-1')
    r.write('a', b'third\n')
    r.setup('stash', '-q')
    yield step('stash', 'show', '-p', '--invalid')



def attributes_only_in_index(r):
    """Rules of a deleted .gitattributes are still read from the index."""
    r.write('.gitattributes', b'*.txt text eol=crlf\n')
    r.write('a.txt', b'one\r\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'one')
    (r.root/'.gitattributes').unlink()
    yield step('mv', 'a.txt', 'c.txt')
    yield step('read-tree', '--reset', 'HEAD')
    r.write('new', b'new\n')
    yield step('update-index', '--add', 'new')


cases = {'options.end-of-options': end_of_options,
         'options.read-tree-unsafe-names': read_tree_unsafe_names,
         'options.magic-operands': magic_operands,
         'options.path-reset-keeps-intent': path_reset_keeps_intent,
         'options.switch-after-squash-conflict': switch_after_squash_conflict,
         'options.switch-with-foreign-marker': lambda r: switch_after_squash_conflict(r, True),
         'options.rebase-attribute-symlink': rebase_ignores_attribute_symlink,
         'options.reword-then-fast-forward': reword_then_fast_forward,
         'options.submodule-from-relative-bare': submodule_from_relative_bare,
         'options.detached-checkout-merge-labels': detached_checkout_merge_labels,
         'options.replay-merge-without-mainline': replay_merge_without_mainline,
         'options.commit-removes-attributes': commit_removes_attributes_before_conversion,
         'options.restore-attributes-keeps-edit': restore_attributes_keeps_smudged_edit,
         'options.rm-missing-leaf': rm_missing_leaf,
         'options.sparse-reapply-after-invalid-cone': sparse_reapply_after_invalid_cone,
         'options.replay-without-operation': replay_without_operation,
         'options.refresh-then-update': refresh_then_update,
         'options.external-clone-options': external_clone_options,
         'options.external-object-listing': external_object_listing,
         'options.encoded-index-diff': encoded_index_diff,
         'options.script-diagnostics': script_diagnostics,
         'options.detached-pack-filter': detached_pack_filter,
         'options.receive-verbose': receive_verbose,
         'options.history-output': history_output,
         'options.revision-walk': revision_walk_options,
         'options.dirty-rebase': dirty_rebase,
         'options.describe-no-match': describe_no_match,
         'ordinary.suppress-patch': suppress_patch,
         'ordinary.sourced-blobs': sourced_blobs,
         'ordinary.file-selection': file_selection,
         'ordinary.path-file-errors': path_file_errors,
         'ordinary.tree-depth': tree_depth,
         'ordinary.revision-groups': revision_groups,
         'ordinary.resolved-filter-branch': resolved_filter_branch,
         'ordinary.dirty-filter-branch': dirty_filter_branch,
         'ordinary.filter-branch': prune_empty,
         'ordinary.shell-filter': shell_filter,
         'ordinary.filter-refs': filter_refs,
         'ordinary.init-branch': init_branch,
         'ordinary.attached-switch': attached_switch,
         'ordinary.switch-large-packed': switch_large_packed,
         'ordinary.update-untracked': update_untracked,
         'ordinary.tracking-config': tracking_config,
         'ordinary.merged-tracking': merged_tracking,
         'ordinary.status-advice': status_advice,
         'ordinary.status-layout': status_layout,
         'ordinary.status-stash-config': status_stash_config,
         'ordinary.status-config-preflight': status_config_preflight,
         'ordinary.status-clusters': status_clusters,
         'ordinary.status-modes': status_modes,
         'ordinary.status-ignored': status_ignored,
         'ordinary.status-ignored-index': status_ignored_index,
         'ordinary.status-ignored-paths': status_ignored_paths,
         'ordinary.status-rename-score': status_rename_score,
         'ordinary.status-conflict-child': status_conflict_child,
         'ordinary.status-monitor-query': status_monitor_query,
         'ordinary.archive-formats': archive_formats,
         'ordinary.archive-masks': archive_masks,
         'ordinary.archive-arguments': archive_arguments,
         'ordinary.streaming-tar': streaming_tar,
         'ordinary.sparse-status-present': sparse_status_present,
         'ordinary.sparse-status-monitor': sparse_status_monitor,
         'ordinary.split-status': split_status,
         'ordinary.directory-patterns': directory_patterns,
         'ordinary.worktree-config': worktree_config,
         'ordinary.trailer-synopsis': trailer_synopsis,
         'ordinary.rule-sources': rule_sources,
         'ordinary.mixed-mode-listing': mixed_mode_listing,
         'ordinary.mixed-mode-add': mixed_mode_add,
         'ordinary.mixed-mode-update': lambda r: mixed_mode_add(r, '-u'),
         'ordinary.mixed-mode-rm': mixed_mode_rm,
         'ordinary.mixed-mode-missing': mixed_mode_missing,
         'ordinary.mixed-mode-unmatched': mixed_mode_unmatched,
         'ordinary.hook-synopsis': hook_synopsis,
         'ordinary.collapsed-rule-queries': collapsed_rule_queries,
         'ordinary.collapsed-rule-listing': collapsed_rule_listing,
         'ordinary.collapsed-rule-overlay': collapsed_rule_overlay,
         'ordinary.indexed-link-rules': indexed_link_rules,
         'ordinary.conflicted-rules': lambda r: conflicted_rules(r, (b'1', b'2', b'3')),
         'ordinary.conflicted-rules-deleted': lambda r: conflicted_rules(r, (b'1', b'3')),
         'ordinary.missing-rule-queries': missing_rule_queries,
         'ordinary.missing-rule-sources': missing_rule_sources,
         'ordinary.missing-rule-listing': missing_rule_listing,
         'ordinary.missing-rule-add': lambda r: missing_rule_update(r, 'add'),
         'ordinary.missing-rule-update': lambda r: missing_rule_update(r, 'add', '-u'),
         'ordinary.missing-rule-rm': lambda r: missing_rule_update(r, 'rm', '-r'),
         'ordinary.missing-rule-failure': missing_rule_failure,
         'ordinary.directory-endings': directory_endings,
         'ordinary.required-tracked': required_tracked,
         'ordinary.required-changes': required_changes,
         'ordinary.required-others': required_others,
         'ordinary.status-attributes': status_attributes,
         'ordinary.status-filter-selection': status_filter_selection,
         'ordinary.attribute-directories': attribute_directories,
         'ordinary.attribute-modes': attribute_modes,
         'ordinary.attribute-gitlinks': attribute_gitlinks,
         'ordinary.update-modes': update_modes,
         'ordinary.rm-attributes': rm_attributes,
         'ordinary.rm-exclusions': rm_exclusions,
         'ordinary.rm-attribute-errors': rm_attribute_errors,
         'ordinary.rm-attribute-files': rm_attribute_files,
         'ordinary.rm-attribute-modes': rm_attribute_modes,
         'ordinary.rm-attribute-gitlink': rm_attribute_gitlink,
         'ordinary.rm-recursive-match': rm_recursive_match,
         'ordinary.rm-cwd-replacement': rm_cwd_replacement,
         'ordinary.rm-attribute-dirty': rm_attribute_dirty,
         'ordinary.add-patch-link': lambda r: add_patch_link(r, 'automatic'),
         'ordinary.add-manual-link': lambda r: add_patch_link(r, 'manual'),
         'ordinary.add-manual-mixed': lambda r: add_patch_link(r, 'mixed'),
         'ordinary.add-patch-empty': lambda r: add_patch_empty(r, False),
         'ordinary.add-manual-empty': lambda r: add_patch_empty(r, True),
         'ordinary.add-patch-mode': lambda r: add_patch_mode(r, False),
         'ordinary.add-patch-binary-mode': add_patch_binary_mode,
         'ordinary.add-manual-mode': lambda r: add_patch_mode(r, True),
         'ordinary.add-patch-labels': add_patch_labels,
         'ordinary.add-patch-null-labels': add_patch_null_labels,
         'ordinary.menu-update': menu_update,
         'ordinary.menu-revert': menu_revert,
         'ordinary.menu-add': menu_add,
         'ordinary.menu-prefixes': menu_prefixes,
         'ordinary.menu-patch-context': menu_patch_context,
         'ordinary.menu-patch-joined': menu_patch_joined,
         'ordinary.menu-patch-revisit': menu_patch_revisit,
         'ordinary.menu-patch-then-update': menu_patch_then_update,
         'ordinary.menu-help': menu_help,
         'ordinary.menu-empty': menu_empty,
         'ordinary.menu-eof': menu_eof,
         'ordinary.menu-literal': menu_literal,
         'ordinary.add-clusters': add_clusters,
         'ordinary.add-long-prefixes': add_long_prefixes,
         'ordinary.add-negations': add_negations,
         'ordinary.add-removal-order': add_removal_order,
         'ordinary.add-force-order': add_force_order,
         'ordinary.add-chmod-order': add_chmod_order,
         'ordinary.add-dash-operands': add_dash_operands,
         'ordinary.add-path-aliases': add_path_aliases,
         'ordinary.add-option-values': add_option_values,
         'ordinary.add-option-conflicts': add_option_conflicts,
         'ordinary.add-option-context': add_option_context,
         'ordinary.add-option-ambiguity': add_option_ambiguity,
         'ordinary.add-option-help': add_option_help,
         'ordinary.add-option-strict': add_option_strict,
         'ordinary.add-resolved-batch': add_resolved_batch,
         'ordinary.add-resolved-merge': add_resolved_merge,
         'ordinary.add-resolved-scope': add_resolved_scope,
         'ordinary.add-resolved-empty': add_resolved_empty,
         'ordinary.add-resolved-markers': add_resolved_markers,
         'ordinary.add-resolved-attributes': add_resolved_attributes,
         'ordinary.add-resolved-selection': add_resolved_selection,
         'ordinary.add-resolved-binary': add_resolved_binary,
         'ordinary.add-resolved-filter': add_resolved_filter,
         'ordinary.add-attributes': add_attributes,
         'ordinary.add-attribute-directories': add_attribute_directories,
         'ordinary.add-attribute-exclusions': add_attribute_exclusions,
         'ordinary.add-attribute-ignored': add_attribute_ignored,
         'ordinary.add-attribute-missing': add_attribute_missing,
         'ordinary.add-attribute-modes': add_attribute_modes,
         'ordinary.add-attribute-filter': add_attribute_filter,
         'ordinary.update-attributes': update_attributes,
         'ordinary.interactive-path-file': interactive_path_file,
         'ordinary.collapsed-move': collapsed_move,
         'ordinary.collapsed-root-move': collapsed_root_move,
         'ordinary.absolute-move': absolute_move,
         'ordinary.batch-move': batch_move,
         'ordinary.batch-options': batch_options,
         'ordinary.directory-options': directory_options,
         'ordinary.interactive-subdir': interactive_subdir,
         'ordinary.sparse-ignored': sparse_ignored,
         'ordinary.conflict-tools': conflict_tools,
         'ordinary.no-repo-magic': no_repo_magic,
         'ordinary.no-repo-outside': no_repo_outside,
         'ordinary.no-repo-literal': no_repo_literal,
         'ordinary.path-magic-errors': path_magic_errors,
         'ordinary.global-paths': global_paths,
         'ordinary.ignored-listing': ignored_listing,
         'ordinary.filter-all': filter_all,
         'ordinary.mixed-notes': mixed_notes,
         'ordinary.convert-grafts': convert_grafts,
         'ordinary.ref-columns': ref_columns,
         'ordinary.replacement-submodule': replacement_submodule,
         'ordinary.replacement-tree': replacement_tree,
         'ordinary.replacement-child': replacement_child,
         'ordinary.edit-replacement': edit_replacement,
         'ordinary.quilt': quilt, 'ordinary.pack-redundant': redundant,
         'ordinary.stash-list-formats': stash_list_formats,
         'ordinary.stash-config-guard': stash_config_guard,
         'ordinary.stash-config-order': stash_config_order,
         'ordinary.stash-list-targets': stash_list_targets,
         'ordinary.stash-list-separator': stash_list_separator,
         'ordinary.stash-display-help': stash_display_help,
         'ordinary.stash-show-walk': stash_show_walk,
         'ordinary.stash-show-formats': stash_show_formats,
         'ordinary.stash-show-missing-values': stash_show_missing_values,
         'ordinary.stash-show-invalid-values': stash_show_invalid_values,
         'ordinary.stash-show-prefix': stash_show_prefix,
         'ordinary.stash-prefix-names': stash_prefix_names,
         'ordinary.stash-prefix-numbers': stash_prefix_numbers,
         'ordinary.stash-prefix-patch': stash_prefix_patch,
         'ordinary.stash-prefix-filters': stash_prefix_filters,
         'ordinary.stash-prefix-check': stash_prefix_check,
         'ordinary.stash-prefix-binary': stash_prefix_binary,
         'ordinary.stash-prefix-width': stash_prefix_width,
         'ordinary.stash-prefix-copies': stash_prefix_copies,
         'ordinary.stash-prefix-empty': stash_prefix_empty,
         'ordinary.stash-output-values': stash_output_values,
         'ordinary.stash-output-negations': stash_output_negations,
         'ordinary.stash-list-records': stash_list_records,
         'ordinary.stash-list-selection': stash_list_selection,
         'ordinary.stash-list-names': stash_list_names,
         'ordinary.stash-list-patches': stash_list_patches,
         'ordinary.stash-list-stats': stash_list_stats,
         'ordinary.stash-list-files': stash_list_files,
         'ordinary.stash-list-patch-formats': stash_list_patch_formats,
         'ordinary.stash-list-patch-selection': stash_list_patch_selection,
         'ordinary.stash-list-combined': stash_list_combined,
         'ordinary.stash-list-diff-order': stash_list_diff_order,
         'ordinary.stash-list-combined-files': stash_list_combined_files,
         'ordinary.stash-list-abbrev': stash_list_abbrev,
         'ordinary.stash-list-mixed-widths': stash_list_mixed_widths,
         'ordinary.stash-show-mixed-widths': stash_show_mixed_widths,
         'ordinary.stash-list-sections': stash_list_sections,
         'ordinary.stash-list-empty-sections': stash_list_empty_sections,
         'ordinary.stash-list-patch-aliases': stash_list_patch_aliases,
         'ordinary.stash-list-merge-modes': stash_list_merge_modes,
         'ordinary.stash-list-merge-order': stash_list_merge_order,
         'ordinary.stash-list-stat-sizes': stash_list_stat_sizes,
         'ordinary.reflog-mixed-widths': reflog_mixed_widths,
         'ordinary.reflog-mixed-formats': reflog_mixed_formats,
         'ordinary.reflog-merge-selection': reflog_merge_selection,
         'ordinary.reflog-patch-widths': reflog_patch_widths,
         'ordinary.stash-clusters': stash_clusters,
         'ordinary.stash-negations': stash_negations,
         'ordinary.stash-short-names': stash_short_names,
         'ordinary.stash-short-negations': stash_short_negations,
         'ordinary.stash-short-keep': stash_short_keep,
         'ordinary.stash-short-save': stash_short_save,
         'ordinary.stash-short-paths': stash_short_paths,
         'ordinary.stash-short-conflicts': stash_short_conflicts,
         'ordinary.stash-short-ambiguous': stash_short_ambiguous,
         'ordinary.stash-short-values': stash_short_values,
         'ordinary.stash-short-help': stash_short_help,
         'ordinary.stash-short-strict': stash_short_strict,
         'ordinary.stash-short-patch': stash_short_patch,
         'ordinary.stash-short-boundaries': stash_short_boundaries,
         'ordinary.stash-save-options': stash_save_options,
         'ordinary.stash-save-rejections': stash_save_rejections,
         'ordinary.stash-dash-paths': stash_dash_paths,
         'ordinary.stash-missing-paths': stash_missing_paths,
         'ordinary.stash-option-values': stash_option_values,
         'ordinary.stash-patch-options': stash_patch_options,
         'ordinary.stash-quiet-patch': stash_quiet_patch,
         'ordinary.stash-quiet-skip': stash_quiet_skip,
         'ordinary.stash-manual-single': stash_manual_single,
         'ordinary.stash-manual-refresh': stash_manual_refresh,
         'ordinary.stash-manual-revisit': stash_manual_revisit,
         'ordinary.stash-manual-wrap': stash_manual_wrap,
         'ordinary.stash-manual-scope': stash_manual_scope,
         'ordinary.stash-manual-index': stash_manual_index,
         'ordinary.stash-manual-hunks': stash_manual_hunks,
         'ordinary.stash-manual-bulk': stash_manual_bulk,
         'ordinary.stash-manual-help': lambda r: manual_help(r, 'stash'),
         'ordinary.add-manual-help': lambda r: manual_help(r, 'add'),
         'ordinary.add-manual-revisit': add_manual_revisit,
         'ordinary.stash-cleanup-order': stash_cleanup_order,
         'ordinary.stash-bare-drop': stash_bare_drop,
         'ordinary.stash-bare-replay': stash_bare_replay,
         'ordinary.stash-ambiguous-branch': stash_ambiguous_branch,
         'ordinary.stash-ambiguous-tag': stash_ambiguous_tag,
         'ordinary.stash-ambiguous-full': stash_ambiguous_full,
         'ordinary.stash-literal-shadow': stash_literal_shadow,
         'ordinary.stash-other-reference': stash_other_reference,
         'ordinary.stash-time-selectors': stash_time_selectors,
         'ordinary.stash-show-tags': stash_show_tags,
         'ordinary.stash-store-tags': stash_store_tags,
         'ordinary.stash-list-tags': stash_list_tags,
         'ordinary.stash-drop-tags': stash_drop_tags,
         'ordinary.stash-apply-tags': stash_apply_tags,
         'ordinary.stash-show-invalid': stash_show_invalid,
         'ordinary.stash-show-without-log': stash_show_without_log,
         'ordinary.stash-exchange-help': stash_exchange_help,
         'ordinary.stash-export-options': stash_export_options,
         'ordinary.stash-export-errors': stash_export_errors,
         'ordinary.stash-export-selectors': stash_export_selectors,
         'ordinary.stash-import-options': stash_import_options,
         'ordinary.stash-import-errors': stash_import_errors,
         'ordinary.stash-exchange-hooks': stash_exchange_hooks,
         'ordinary.stash-import-chain-guard': stash_import_chain_guard,
         'ordinary.stash-store-options': stash_store_options,
         'ordinary.stash-store-errors': stash_store_errors,
         'ordinary.stash-clear-options': stash_clear_options,
         'ordinary.stash-store-help': stash_store_help,
         'ordinary.stash-store-hooks': stash_store_hooks,
         'ordinary.stash-show-status': stash_show_status,
         'ordinary.stash-show-untracked-status': stash_show_untracked_status,
         'ordinary.stash-show-empty': stash_show_empty,
         'ordinary.stash-show-order': stash_show_order,
         'ordinary.stash-show-clusters': stash_show_clusters,
         'ordinary.stash-show-usage': stash_show_usage,
         'ordinary.stash-show-widths': stash_show_widths,
         'ordinary.reflog-numeric-widths': reflog_numeric_widths,
         'ordinary.stash-show': stash_show, 'ordinary.clean': interactive_clean,
         'ordinary.clean-directory-name': clean_directory_name,
         'ordinary.clean-mixed-pathspecs': clean_mixed_pathspecs,
         'ordinary.clean-retains-cwd': clean_retains_cwd,
         'ordinary.clean-directory-spelling': clean_directory_spelling,
         'ordinary.add-requires-directory': add_requires_directory,
         'ordinary.add-gitlink-directory': add_gitlink_directory,
         'ordinary.mv-incomplete-directory': mv_rejects_incomplete_directory,
         'ordinary.clone-reference': clone_reference, 'ordinary.reset-unborn': unborn,
         'ordinary.big-file-threshold': big_file_threshold,
         'ordinary.ls-files-unknown': ls_files_unknown_option,
         'ordinary.stash-file-to-directory': stash_file_to_directory,
         'ordinary.stash-unknown-and-signoff': unknown_stash_and_signoff,
         'ordinary.index-attributes': attributes_only_in_index,
         'ordinary.reset-pick': operation('cherry-pick', False),
         'ordinary.reset-revert': operation('revert', False),
         'ordinary.reset-sequence': operation('cherry-pick', True),
         'ordinary.attached-tag': attached_tag, 'ordinary.directory': directory_listing,
         'ordinary.shortlog-groups': shortlog_groups,
         'ordinary.describe': describe_options,
         'ordinary.describe-frontier': describe_frontier}
