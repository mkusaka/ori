"""Revision expressions and history reads compared with upstream."""
from contextlib import contextmanager

from . import seed, step
from .ordinary_options import elapsed_time


def parse_prefix(r):
    seed(r)
    r.write('dir/file', b'inner\n')
    r.setup('add', 'dir/file')
    r.setup('commit', '-qm', 'nested')
    yield step('rev-parse', '--prefix', 'dir/', 'HEAD:./file', 'HEAD:../a', 'file')
    yield step('rev-parse', '--prefix', 'dir/', '--', '../a', 'file')


def parse_filters(r):
    seed(r)
    args = ('-n', '2', '--stat', '--max-count=2', '--pretty', '--pretty=oneline',
            '-4', '--topo-order', '--since=@1234567890', 'HEAD', '^main', '--', 'a', '-b')
    for mode in ('--revs-only', '--no-revs', '--flags', '--no-flags'):
        yield step('rev-parse', mode, *args)
    for revisions in ('--revs-only', '--no-revs'):
        for flags in ('--flags', '--no-flags'):
            yield step('rev-parse', revisions, flags, *args)
    yield step('rev-parse', '--stat', '--revs-only', '-n3', 'HEAD', '--no-flags', '--unknown', 'a')
    yield step('rev-parse', '--revs-only', 'HEAD:missing', 'HEAD')
    yield step('rev-parse', '--flags', 'HEAD', 'missing', '--stat')
    yield step('rev-parse', '--no-revs', '--no-flags', '--end-of-options', 'main', '--', '-n')
    yield step('rev-parse', '--no-revs', '--show-prefix', '--git-dir', 'main', '--', 'a')
    yield step('rev-parse', 'HEAD', '-n')


def parse_quoted(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    prefix = r.setup('rev-parse', 'HEAD').strip().decode()[:12]
    words = ("one'two!", 'a b', 'line\nbreak', '', '--', '^file')
    yield step('rev-parse', '--sq', '--', *words)
    yield step('rev-parse', '--sq-quote', *words)
    yield step('rev-parse', '--sq', '--prefix', 'dir/', '--', '../a', "one'two!")
    yield step('rev-parse', '--sq', '--git-dir', '--symbolic', 'HEAD^!', 'HEAD^@', '--not', 'main')
    yield step('rev-parse', '--sq', '--not', '--disambiguate=' + prefix)
    yield step('rev-parse', '--sq', '--not', '--short', 'HEAD')
    yield step('rev-parse', '--sq', '-n', '2', '--before=@1234567890', 'HEAD', '--', '-p')
    yield step('rev-parse', '--sq', '--default', 'main', '--', 'a')


def parse_selection(r):
    seed(r)
    yield step('rev-parse', '--verify', '--unknown', 'HEAD', '--not')
    yield step('rev-parse', '--verify', 'HEAD', '--symbolic')
    yield step('rev-parse', '--verify', '--default', 'HEAD', '--end-of-options', 'main')
    yield step('rev-parse', '--quiet', '--verify', '--default', 'HEAD', '--', 'a')
    yield step('rev-parse', '--default', 'HEAD', '--branches=absent')
    yield step('rev-parse', '--sq', '--end-of-options', '--unknown')
    yield step('rev-parse', '--no-revs', '--verify', 'HEAD')
    yield step('rev-parse', '--output-object-format=storage', 'HEAD')
    yield step('rev-parse', '--output-object-format=invalid', 'HEAD')


def parse_ref_names(r):
    seed(r)
    r.setup('tag', 'shared')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'shared')
    r.setup('update-ref', 'refs/other/custom', 'HEAD')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    for mode in ('--abbrev-ref=strict', '--abbrev-ref=loose', '--symbolic-full-name'):
        yield step('rev-parse', mode, 'refs/heads/shared', 'refs/tags/shared', 'refs/other/custom')
        yield step('rev-parse', mode, '--remotes', '--branches', '--tags')
        yield step('rev-parse', mode, 'HEAD^!', 'HEAD^@', 'main...HEAD^')
    yield step('rev-parse', '--abbrev-ref=unknown', 'HEAD')


def verify_late(r):
    seed(r)
    for name in ('HEAD', '^main', 'HEAD:a', ':a', 'HEAD^{tree}'):
        yield step('rev-parse', '--verify', name, '--symbolic-full-name')
        yield step('rev-parse', '--verify', name, '--short', '--not', '--sq')
        yield step('rev-parse', '--verify', name, '--abbrev-ref', '--symbolic')
    yield step('rev-parse', '--verify', 'HEAD', '--short=6', '--short=9')
    yield step('rev-parse', '--verify', 'HEAD', 'main', '--git-dir', '-q')
    yield step('rev-parse', '--verify', '--default', 'main', 'HEAD', '--')
    yield step('rev-parse', '--verify', 'HEAD', '--default', 'main')


def verify_expansions(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield step('rev-parse', '--verify', 'base..main')
    yield step('rev-parse', '--verify', 'base...HEAD', 'main', '--symbolic')
    yield step('rev-parse', '--verify', 'HEAD^@', 'HEAD')
    yield step('rev-parse', '--verify', '--symbolic', 'HEAD^!', '--git-dir')
    yield step('rev-parse', '--verify', '--abbrev-ref', 'HEAD^-')
    yield step('rev-parse', '--verify', '--quiet', 'HEAD^-2')
    yield step('rev-parse', '--verify', '--quiet', 'missing..main')
    yield step('rev-parse', '--verify', '--no-revs', '--default', 'base', 'HEAD^@')
    yield step('rev-parse', '--verify', '--symbolic-full-name', '--default', 'base', 'HEAD^@')
    prefix = r.setup('rev-parse', 'HEAD').strip().decode()[:12]
    for arg in ('--branches', '--disambiguate=' + prefix, '--'):
        yield step('rev-parse', '--verify', '--no-revs', '--default', 'base', arg)


def verify_short(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    prefix = r.setup('rev-parse', 'HEAD').strip().decode()[:12]
    for width in ('', 'bad', '9more', ' +8', '-1', '100', '99999999999999999999999'):
        yield step('rev-parse', '--short=' + width, 'HEAD')
    yield step('rev-parse', '--short=8', '--branches')
    yield step('rev-parse', '--short=8', '--disambiguate=' + prefix)
    yield step('rev-parse', '--short=8', 'base...main', 'HEAD^!', 'HEAD')


def prefix_objects(r):
    # Fixed blob fixtures from t1512 share a short spelling under both hashes.
    seed(r)
    ids = [r.setup('hash-object', '-w', '--stdin', data=data) for data in (b'brocdnra\n', b'brigddsv\n')]
    assert all(oid.startswith(b'dead') for oid in ids)
    r.setup('pack-objects', '.git/objects/pack/pack', data=b''.join(ids))
    yield step('rev-parse', '--disambiguate=DeAd', '--disambiguate=dea', '--disambiguate=deadg')
    yield step('rev-parse', '--disambiguate=DE')
    yield step('rev-parse', '--short=4', '--sq', '--not', '--disambiguate=dea', 'HEAD')
    yield step('rev-parse', '--short', '--disambiguate=dead')
    yield step('rev-parse', '--verify', '-q', 'dea')
    yield step('rev-parse', '--verify', 'DEAD')
    yield step('-c', 'advice.objectNameWarning=false', 'rev-parse', '--verify', 'dead')
    r.setup('prune-packed')
    yield step('rev-parse', '--sq', '--not', '--disambiguate=dead')
    r.setup('branch', 'dead')
    yield step('rev-parse', '--verify', 'dead')
    yield step('rev-parse', '--symbolic-full-name', 'dead')
    r.setup('clone', '-q', '--shared', '.', '../alternate')
    yield step('-C', '../alternate', 'rev-parse', '--disambiguate=DEAD', '--disambiguate=Dea')


def prefix_peel(r):
    if r.algo == 'sha1':
        # t1512's blob, tree, commit and annotated tag share the first ten digits.
        r.env.update(GIT_AUTHOR_NAME='A U Thor', GIT_AUTHOR_EMAIL='author@example.com',
                     GIT_COMMITTER_NAME='C O Mitter', GIT_COMMITTER_EMAIL='committer@example.com',
                     GIT_AUTHOR_DATE='1112911993 -0700', GIT_COMMITTER_DATE='1112911993 -0700')
        r.write('a0blgqsjc', b'0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n\nb1rwzyc3\n')
        r.setup('add', 'a0blgqsjc')
        r.setup('commit', '-qm', 'a2onsxbvj')
        r.setup('tag', '-a', '-m', 'j7cp83um', 'v1.0.0')
        prefix = '000000000'
        assert len(r.setup('rev-parse', '--disambiguate=' + prefix).splitlines()) == 4
        for suffix in ('', '^{tag}', '^{blob}', '^{commit}', '^{tree}', ':a0blgqsjc'):
            yield step('rev-parse', '--verify', prefix + suffix)
        yield step('rev-parse', '--verify', '-q', prefix + '^{tag}')
        yield step('rev-parse', '--verify', '-q', prefix + '^0')
        yield step('-c', 'core.disambiguate=blob', 'rev-parse', prefix + ':a0blgqsjc')
        yield step('-c', 'core.disambiguate=BlOb', 'rev-parse', '--verify', prefix + '^{blob}')
        r.setup('repack', '-ad')
        yield step('-c', 'core.abbrev=no', 'rev-parse', '--verify', prefix)
        yield step('-c', 'core.disambiguate=treeish', 'rev-parse', '--verify', prefix)
    else:
        seed(r)
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()[:12]
    yield step('rev-parse', '--verify', '-q', tree + '^{tag}')
    yield step('rev-parse', '--verify', 'HEAD^{blob}^0')


def abbreviation_widths(r):
    seed(r)
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    r.setup('config', 'core.abbrev', '12')
    for width in ('+9tail', '-1', '4294967310', 'no'):
        yield step('rev-parse', '--short=' + width, 'HEAD')
        yield step('log', '--oneline', '--abbrev=' + width)
        yield step('rev-list', '--oneline', '--abbrev=' + width, 'HEAD')
    yield step('log', '--oneline', '--raw', '--no-abbrev', '--abbrev')
    yield step('log', '--raw', '--abbrev=5', '--no-abbrev-commit')
    yield step('log', '--format=%h %p', '--abbrev=6', '--abbrev')
    yield step('show', '--raw', '--abbrev=9', '--abbrev-commit', 'HEAD')


def object_refname(r):
    seed(r)
    name = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'other')
    r.setup('update-ref', 'refs/heads/' + name, 'HEAD')
    yield step('rev-parse', '--verify', name)
    yield step('rev-parse', '--verify', '-q', name)
    yield step('rev-parse', '--symbolic-full-name', name)
    yield step('-c', 'advice.objectNameWarning=false', 'rev-parse', '--abbrev-ref', name)
    yield step('-c', 'core.warnAmbiguousRefs=false', 'rev-parse', '--symbolic-full-name', name)
    r.env['GIT_ADVICE'] = '0'
    yield step('rev-parse', '--verify', name)
    r.setup('update-ref', 'refs/tags/' + name, 'HEAD')
    yield step('rev-parse', '--symbolic-full-name', name)


def verify_ambiguous(r):
    seed(r)
    r.setup('tag', 'shared')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'shared')
    yield step('rev-parse', 'shared', 'refs/heads/shared')
    yield step('rev-parse', '--verify', 'shared', '--symbolic-full-name')
    yield step('rev-parse', '--verify', '-q', 'shared')
    yield step('rev-parse', '--verify', '-q', 'shared^{commit}~0')
    yield step('rev-parse', '--verify', '--abbrev-ref', '^shared')
    yield step('rev-parse', '--verify', 'refs/tags/shared', '--abbrev-ref=loose')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'rev-parse', '--verify', 'shared', '--abbrev-ref')


def verify_options(r):
    seed(r)
    r.setup('update-ref', 'refs/heads/-tricky', 'HEAD')
    yield step('rev-parse', '--verify', '--end-of-options', '-tricky')
    yield step('rev-parse', '--quiet', '--verify', 'HEAD', 'main')
    yield step('rev-parse', '--verify', '--default', 'main')
    yield step('rev-parse', '--default', 'missing', '--verify', 'HEAD')
    yield step('rev-parse', '--default', 'HEAD', '--', 'a')
    yield step('rev-parse', '-q', '--verify', 'HEAD@{1.year.ago}')
    yield step('rev-parse', '--verify', 'HEAD@{-1}')
    r.env['GIT_TEST_DATE_NOW'] = '1711886400'  # March 31, 2024 at noon UTC
    yield step('rev-parse', '--since=1.month.ago', '--until=1.year.ago')


def ancestry(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.setup('replace', 'HEAD', 'HEAD^')
    yield step('rev-list', 'HEAD^')
    yield step('--no-replace-objects', 'rev-list', 'HEAD^')
    yield step('cat-file', '-p', 'HEAD^')
    yield step('rev-parse', 'HEAD^-', 'HEAD^!', 'HEAD^@')
    yield step('rev-list', 'HEAD^-1')
    yield step('rev-list', '--objects', 'HEAD^-1')


def linked_reflogs(r):
    seed(r)
    r.setup('worktree', 'add', '--detach', '-q', '../offline')
    r.setup('-C', '../offline', 'commit', '--allow-empty', '-qm', 'linked')
    args = ('reflog', 'show', '--all', '--date=raw', '--format=%gD:%H:%gn:%ge:%gs')
    yield step(*args)
    yield step('-C', '../offline', *args)
    yield step('rev-parse', 'worktrees/offline/HEAD')
    yield step('-C', '../offline', 'rev-parse', 'main-worktree/HEAD')
    yield step('rev-list', '--all')
    yield step('rev-list', '--exclude=worktrees/offline/HEAD', '--all')
    peer = r.root.parent / 'offline'
    moved = r.root.parent / 'away'
    peer.rename(moved)
    yield step(*args)
    yield step('log', '-g', '--all', '--format=%gd:%gs')
    yield step('rev-list', '--all')
    moved.rename(peer)


def metadata_names(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/main')
    r.setup('update-ref', 'refs/worktree/custom', 'HEAD^')
    yield step('rev-parse', 'link', 'HEAD', 'refs/worktree/custom')
    for name in ('config', 'description', 'index'):
        r.setup('tag', name, 'HEAD^')
        r.setup('branch', name)
        yield step('rev-parse', name)
        yield step('rev-parse', '--symbolic-full-name', name)
        yield step('rev-list', '-1', name)
        yield step('rev-parse', '--abbrev-ref', 'refs/tags/' + name)
        yield step('rev-parse', '--abbrev-ref=loose', 'refs/tags/' + name)
    yield step('rev-parse', '--abbrev-ref', '--tags')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'config')
    yield step('rev-parse', '--symbolic-full-name', '@{u}')
    yield step('rev-parse', '--verify', '@{u}')


def local_upstream(r):
    seed(r)
    r.setup('tag', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'topic')
    yield step('rev-parse', '--symbolic-full-name', '@{u}')
    yield step('rev-list', '-1', 'main@{upstream}')
    r.setup('branch', 'topic')
    yield step('rev-parse', '@{u}')
    yield step('rev-parse', '--symbolic-full-name', '@{u}')
    yield step('rev-parse', '--verify', 'main@{upstream}', '--abbrev-ref')
    yield step('rev-list', '-1', '@{u}')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'rev-parse', '@{u}')
    r.setup('update-ref', 'refs/tags/topic', 'HEAD', 'HEAD^')
    yield step('rev-parse', '--symbolic-full-name', '@{u}')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'rev-parse', '--symbolic-full-name', '@{u}')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    yield step('rev-parse', '--symbolic-full-name', '@{u}')
    yield step('rev-parse', '--verify', '@{u}')
    r.setup('config', 'branch.main.merge', 'absent')
    yield step('rev-parse', '@{u}')
    yield step('rev-list', '-1', '@{u}')


def selectors(r):
    seed(r)
    r.setup('checkout', '-qb', 'topic', '--track', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'topic')
    yield step('rev-parse', '@@{u}')
    yield step('log', '-1', '-g', 'topic@{u}@{now}')
    r.setup('checkout', '-q', 'main')
    yield step('rev-parse', '@{-1}@{1}', '@{-1}@{u}', '@{-1}@{u}@{0}')
    yield step('rev-list', 'HEAD^{/f.*}')
    r.setup('reflog', 'expire', '--expire=all', 'refs/heads/topic')
    yield step('rev-parse', 'topic@{0}')


def checkout_marks(r):
    seed(r)
    r.setup('checkout', '-qb', 'topic', '--track', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'topic')
    r.setup('checkout', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', '--set-upstream-to=topic', 'main')
    r.setup('config', 'push.default', 'upstream')


def walk_marks(*names):
    for name in names:
        yield step('log', '-g', '--format=%gD|%gd|%s', name)
        yield step('reflog', 'show', '--format=%gD:%gs', name)
        yield step('rev-list', '-g', '--count', name)


def push_mark_remote(r, name, source):
    r.setup('config', f'remote.{name}.fetch', f'+refs/heads/*:refs/remotes/{name}/*')
    for branch in ('main', 'topic'):
        r.setup('update-ref', f'refs/remotes/{name}/{branch}', source)


def push_mark_setup(r, fork=False):
    checkout_marks(r)
    r.setup('config', '--unset', 'push.default')
    r.setup('config', '--remove-section', 'branch.main')
    push_mark_remote(r, 'team', 'topic')
    if fork:
        push_mark_remote(r, 'fork', 'main')
        r.setup('config', 'branch.main.remote', 'team')
        r.setup('config', 'branch.main.merge', 'refs/heads/topic')


def push_queries(*settings):
    options = [arg for setting in settings for arg in ('-c', setting)]
    yield step(*options, 'rev-parse', '--verify', '@{push}')
    yield step(*options, 'rev-parse', '--symbolic-full-name', 'HEAD@{p}')
    yield step(*options, 'log', '-g', '--format=%gD:%s', 'main@{P}@{0}')
    yield step(*options, 'rev-list', '--count', '@{p}')


def push_mark_default(r):
    push_mark_setup(r)
    yield from push_queries('push.default=current')
    yield from push_queries('remote.team.mirror=true')
    yield from push_queries('push.default=matching')


def push_mark_missing(r):
    seed(r)
    for name in ('@{push}', 'missing@{P}', '@@{push}', '@{p}^', '@{p}..main', '@{p}@{1}'):
        yield step('rev-parse', '--verify', '-q', name)
        yield step('log', '-g', name)


def push_mark_policies(r):
    push_mark_setup(r, fork=True)
    for policy in ('simple', 'nothing', 'current'):
        yield from push_queries('push.default=' + policy)
        yield step('-c', 'push.default=' + policy, 'rev-parse', '--verify', '-q', '@{push}@{0}')


def push_mark_triangular(r):
    push_mark_setup(r, fork=True)
    for policy in ('upstream', 'tracking', 'simple'):
        yield from push_queries('push.default=' + policy, 'remote.pushDefault=fork')
    yield from push_queries('remote.pushDefault=team', 'branch.main.pushRemote=fork')


def push_mark_explicit(r):
    push_mark_setup(r, fork=True)
    for spec in (':', 'refs/heads/main', 'refs/heads/main:refs/heads/topic', 'refs/heads/main:refs/tags/t'):
        yield from push_queries('remote.team.push=' + spec)


def push_mark_invalid_config(r):
    push_mark_setup(r, fork=True)
    r.write('report', b'preserve\n')
    for args in (('-c', 'push.default'), ('-c', 'push.default=Current', '-c', 'push.default=current')):
        yield step(*args, 'rev-parse', '--verify', '-q', '@{p}')
        yield step(*args, 'rev-list', '--count', 'HEAD')
        yield step(*args, 'reflog', 'show', 'main')
        yield step(*args, 'log', '-g', '@{push}')
        yield step(*args, 'show', '--output=report', 'HEAD')
        yield step(*args, 'log', '--output=report', '@{push}')


def revision_branch_defaults(r):
    seed(r)
    for setting in ('branch.autoSetupMerge=bad', 'branch.autoSetupRebase=bad', 'color.pager=bad', 'pager.color=bad'):
        yield step('-c', setting, 'rev-parse', 'HEAD')
        yield step('-c', setting, 'log', '-1', '--format=%s')
        yield step('-c', setting, 'rev-list', '-g', '--count', 'main')


def push_mark_exclusions(r):
    push_mark_setup(r, fork=True)
    mapping = 'remote.team.push=refs/heads/*:refs/heads/*'
    yield from push_queries(mapping, 'remote.team.push=^refs/heads/main')
    yield from push_queries(mapping, 'remote.team.push=^refs/heads/topic')
    yield from push_queries('push.default=current', 'remote.team.fetch=^refs/heads/main')


def reflog_ancestry(r):
    checkout_marks(r)
    yield from walk_marks('main^', '@{p}~1', '@{-1}^0', '@{u}^{commit}', 'topic^{tree}', 'main~4')
    yield step('log', '-g', '--format=%gd', 'main^', 'topic')
    yield step('log', '-g', '--not', '@{p}^')


def reflog_entry_suffixes(r):
    checkout_marks(r)
    yield from walk_marks('main@{0}^', '@{u}@{0}~1', 'topic@{1}^0', 'main@{1}^', '@{p}@{1}^{commit}')
    yield step('log', '-g', '--not', '@{p}@{0}^')


def reflog_ranges(r):
    checkout_marks(r)
    yield from walk_marks('topic..main', '@{push}..main', '@{-1}...main', 'main^..topic', 'main..missing')
    for name in ('..main', 'main..', '@{u}..HEAD', 'main...topic'):
        yield step('log', '-g', '--not', name)


def reflog_parent_sets(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    yield from walk_marks('HEAD^@', 'HEAD@{0}^@', 'HEAD^!', 'HEAD^-2', 'HEAD^-3', 'HEAD^^^@')
    yield step('log', '-g', '--format=%gD', 'HEAD^^^!')


def reflog_tag_parents(r):
    checkout_marks(r)
    r.setup('update-ref', '--create-reflog', 'refs/tags/v', 'HEAD')
    r.setup('tag', '-fa', 'v', '-m', 'annotated', 'topic')
    yield from walk_marks('v', 'v^@', 'v@{0}^@', 'v^!', 'v^-')
    for name in ('v^@', 'v^!', 'v^-'):
        yield step('log', '-g', '--format=%gd|%s', '--not', name)


def revision_bad_suffix(r):
    checkout_marks(r)
    for name in ('HEAD^x', 'HEAD~x', '@{push}^0x', 'HEAD^!^!'):
        yield step('rev-parse', '--verify', '-q', name)
        yield step('rev-parse', '--verify', name)
        yield step('log', '-g', name)
    yield from walk_marks('HEAD^{tree}^@', 'HEAD^{tree}^-')


def reflog_nonref_tips(r):
    checkout_marks(r)
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    yield from walk_marks(oid, oid[:10], 'missing', 'HEAD:')
    yield step('log', '-g', '--not', oid)
    yield step('log', '-g', 'missing', '--')


def prior_entries(r):
    checkout_marks(r)
    yield from walk_marks('@{-1}@{0}', '@{-2}@{1}', '@{-1}@{now}', '@{-1}@{100000001}')
    yield step('log', '-g', '--format=%gD:%s', '@{-2}@{1}', '@{-1}', '@{-2}')


def prior_tracking(r):
    checkout_marks(r)
    yield from walk_marks('@{-1}@{u}', '@{-1}@{upstream}@{1}', '@{-2}@{U}@{now}', '@{-1}@{push}@{1}')


def push_entries(r):
    checkout_marks(r)
    yield from walk_marks('@{push}', 'topic@{P}', 'main@{push}@{1}', '@{p}@{now}')


def tracking_cutoffs(r):
    checkout_marks(r)
    for name in ('@{-1}@{4}', '@{-2}@{u}@{4}', '@{-1}@{push}@{100000001}', '@@{u}@{4}'):
        yield step('rev-parse', '--verify', name)
        yield step('log', '-1', '--format=%s', name)
        yield step('log', '-g', '--format=%gD:%s', name)
        yield step('rev-list', '--count', name)


def prior_collision(r):
    checkout_marks(r)
    r.setup('tag', '--create-reflog', 'topic', 'HEAD')
    yield from walk_marks('@{-1}', '@{-1}@{1}', '@{u}', '@{upstream}@{1}')
    yield step('rev-parse', '--verify', '@{-1}')
    yield step('rev-parse', '--verify', '@{-1}@{1}')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'log', '-g', '--format=%gD:%s', '@{-1}')


def remote_marks(r):
    checkout_marks(r)
    r.setup('config', 'remote.origin.url', '../other')
    r.setup('config', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('update-ref', '--create-reflog', 'refs/remotes/origin/main', 'HEAD^')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    yield from walk_marks('@{p}', '@{-2}@{u}@{1}')
    r.setup('branch', 'origin/main', 'HEAD^')
    yield from walk_marks('@{upstream}', '@{push}@{1}')


def prior_missing(r):
    checkout_marks(r)
    yield from walk_marks('@{-0}', '@{-3}', '@{-3}@{u}')
    r.setup('branch', '-D', 'topic')
    yield from walk_marks('@{-1}', '@{-1}@{0}', '@{u}')
    yield step('log', '-g', '@{-1}@{1}', '--')


def negative_marks(r):
    checkout_marks(r)
    for name in ('@{-1}', '@{-2}@{1}', '@{u}', '@{-1}@{push}@{1}', 'topic@{u}@{now}'):
        yield step('log', '-g', '--not', name)
        yield step('rev-list', '-g', '--count', '^' + name)


def prior_detached(r):
    checkout_marks(r)
    r.setup('checkout', '--detach', '-q', 'HEAD^')
    r.setup('checkout', '-q', 'main')
    yield from walk_marks('@{-1}', '@{-1}@{1}', '@{-1}@{u}')
    yield step('log', '-g', '--not', '@{-1}')
    yield step('rev-parse', '--verify', '@{-1}@{upstream}@{1}')
    yield step('rev-parse', '--verify', '-q', '@{-1}@{u}')


def prior_dropped(r):
    checkout_marks(r)
    r.setup('reflog', 'drop', 'HEAD')
    for name in ('@{-1}', '@{-1}@{1}', '@{-1}@{u}'):
        yield step('rev-parse', '--verify', '-q', name)
        yield step('log', '-g', name)
        yield step('rev-list', '--count', name)


def quiet_marks(r):
    checkout_marks(r)
    r.setup('branch', '--unset-upstream', 'main')
    r.setup('branch', '--unset-upstream', 'topic')
    for name in ('@{u}', 'HEAD@{u}', '@@{u}', '@{u}@{1}', '@{-1}@{u}', '@{-3}@{u}', 'missing@{u}@{1}',
                 '@{u}^', '@{u}^{}', '@{u}~0', '@{u}..main', '@{u}^!', '@{u}^@'):
        yield step('rev-parse', '--verify', '-q', name)
    yield step('rev-parse', '--verify', '@{u}..main')


def selector_reads(*names):
    for name in names:
        yield step('rev-parse', '--verify', name)
        yield step('rev-parse', '--verify', '-q', name)
        yield step('rev-parse', name)
        yield step('log', '-1', '--format=%s', name)
        yield step('show', '-s', '--format=%s', name)
        yield step('rev-list', '--count', name)


def selector_empty(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('reflog', 'expire', '--expire=all', 'HEAD')
    yield from selector_reads('HEAD@{0}', 'HEAD@{1}', 'HEAD@{2023-11-14 22:13:20 +0000}')


def selector_symbolic(r):
    seed(r)
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/main')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('reflog', 'expire', '--expire=all', 'refs/heads/alias')
    yield from selector_reads('alias@{1}')
    r.setup('reflog', 'drop', 'refs/heads/alias')
    yield from selector_reads('alias@{1}', 'alias@{3}')


def selector_dropped(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('reflog', 'drop', 'HEAD')
    yield from selector_reads('HEAD@{1}', 'HEAD@{100000001}')
    r.setup('reflog', 'expire', '--expire=all', 'refs/heads/main')
    yield from selector_reads('HEAD@{1}')


def selector_implicit(r):
    seed(r)
    yield from selector_reads('@{2}', '@{100000001}')
    r.setup('reflog', 'drop', 'refs/heads/main')
    yield from selector_reads('@{0}', '@{1}', 'main@{0}')


def selector_collision(r):
    seed(r)
    r.setup('branch', 'dual')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', 'dual')
    yield from selector_reads('dual@{0}', 'dual@{1}')
    yield step('log', '-g', '--format=%gD:%s', 'dual', 'dual@{0}')
    yield step('rev-list', '-g', '--count', 'dual@{0}')


def selector_ambiguous(r):
    seed(r)
    r.setup('branch', 'both')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', '--create-reflog', 'both')
    yield from selector_reads('both@{0}', 'both@{1}')
    yield step('reflog', 'show', '--format=%gD:%s', 'both@{0}')
    yield step('log', '-g', '--format=%gD:%s', 'both')
    r.setup('config', 'core.warnAmbiguousRefs', 'false')
    yield step('log', '-g', '--format=%gD:%s', 'both@{0}')
    yield step('rev-parse', 'both@{0}')


def selector_absent(r):
    seed(r)
    r.setup('tag', 'plain')
    yield from selector_reads('plain@{0}')
    yield step('log', '-g', 'plain@{0}')
    yield step('reflog', 'show', 'plain@{1}')
    yield step('rev-list', '-g', '--count', 'plain@{0}')
    yield step('log', 'plain@{1}', '--')


def selector_epoch(r):
    seed(r)
    r.env['GIT_COMMITTER_DATE'] = '@1700000010 +0000'
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield from selector_reads('HEAD@{@1700000005}', 'HEAD@{@1700000010}')
    for value in ('99999999', '100000000', '1700000005', '1700000010', '@1700000005'):
        name = 'HEAD@{' + value + '}'
        yield step('log', '-g', '--format=%gD:%s', name)
        yield step('rev-list', '-g', '--count', name)


def selector_old_date(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for ref in ('HEAD', 'main', ''):
        name = ref + '@{2001-02-03 04:05:06 +0000}'
        yield step('log', '-g', '--format=%gD:%s', name)
        yield step('reflog', 'show', '--format=%gd:%s', name)
        yield step('rev-list', '-g', '--count', name)


def split_failure(r):
    seed(r)
    r.setup('tag', 'parent')
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '-qm', 'second', '--allow-empty')
    objects = r.root / '.git/objects'
    parent = objects / oid[:2] / oid[2:]
    saved = parent.read_bytes()
    parent.unlink()
    yield step('commit-graph', 'write', '--reachable', '--split')
    assert list((objects / 'info/commit-graphs').iterdir()) == []
    parent.write_bytes(saved)
    parent.chmod(0o444)


def short_reverse(r):
    seed(r)
    r.setup('commit', '-qm', 'second', '--allow-empty')
    r.setup('repack', '-ad', '--no-write-bitmap-index')
    r.setup('multi-pack-index', 'write', '--bitmap')
    path = r.root / '.git/objects/pack/multi-pack-index'
    original = path.read_bytes()
    data = bytearray(original)
    table = range(12, 12 + 12 * data[6], 12)
    row = next(i for i in table if data[i:i+4] == b'RIDX')
    def offset(i):
        return int.from_bytes(data[i+4:i+12], 'big')
    start, end = offset(row), offset(row + 12)
    for i in range(row + 12, table.stop + 1, 12):
        data[i+4:i+12] = (offset(i) - (end - start) + 4).to_bytes(8, 'big')
    data[start:end] = bytes(4)
    path.chmod(0o600)
    path.write_bytes(data)
    yield step('rev-list', '--all', '--use-bitmap-index')
    path.write_bytes(original)


def approx_dates(r):
    r.env['GIT_TEST_DATE_NOW'] = '1251660000'
    seed(r)
    for date in ('noon yesterday', 'last friday', '2009-08-28 12:34:56 PST', '@1251500000 +0530'):
        yield step('rev-parse', '--since=' + date)
        yield step('commit', '--allow-empty', '-qm', 'dated', '--date=' + date)
    yield step('log', '--since=Friday', '--until=last Sunday', '--format=%at')
    yield step('commit', '--allow-empty', '-qm', 'invalid', '--date=Friday')


def graph_tracking(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'upstream')
    r.setup('checkout', '-q', 'topic')
    r.setup('branch', '--set-upstream-to=main')
    r.setup('commit', '--allow-empty', '-qm', 'local')
    r.setup('commit-graph', 'write', '--reachable', '--changed-paths')
    yield step('status', '--porcelain=v2', '--branch', '--ahead-behind')
    yield step('branch', '-vv')
    yield step('log', '--format=%m %ct', '--left-right', '--boundary', 'main...topic')
    yield step('log', '--oneline', '--left-right', '--boundary', 'main...topic')
    yield step('rev-list', '--oneline', '--graph', 'main', 'topic')
    yield step('log', '--format=%s', '--since-as-filter=2000-01-01', '--', 'a')


def display_modes(r):
    seed(r)
    r.setup('commit', '--allow-empty', '--allow-empty-message', '-qm', '', '--author=Known Author <known@example.org>')
    yield step('rev-list', '--oneline', 'HEAD')
    yield step('whatchanged', '--i-still-use-this', '-1', '--format=%s')
    yield step('whatchanged', '--i-still-use-this', '-s', '--format=%s')
    yield step('log', '-1', '--format=%GX %G %G? %Q %(unknown) %Cfoo %G')
    yield step('-c', 'log.date=short', 'log', '-1', '--format=%ad')
    yield step('-c', 'log.date=short', 'log', '-1', '-g', '--format=%gd/%ad')
    yield step('rev-list', '--date=local', '--format=%ad', 'HEAD')
    r.env['GIT_TEST_DATE_NOW'] = str(int(r.setup('log', '-1', '--format=%at')) + 3600)
    for mode in ('human', 'auto:short', 'local', 'human-local'):
        yield step('log', '--date=' + mode, '--format=%ad')
        yield step('for-each-ref', '--format=%(authordate:' + mode + ')')
    yield step('commit', '--allow-empty', '-qm', 'pattern', '--author=known author')
    yield step('log', '-1', '--format=%an <%ae>')


def counts(r):
    seed(r)
    yield step('rev-list', '--use-bitmap-index', '--count', '--objects', 'HEAD')
    yield step('rev-list', '--use-bitmap-index', '--count', '-n', '1', 'HEAD', '--', 'a')
    yield step('rev-list', '--objects', '--no-object-names', '--object-names', 'HEAD')


def bitmap(r):
    seed(r)
    r.setup('tag', '-am', 'release', 'release')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('repack', '-adb')
    yield step('rev-list', '--test-bitmap', 'HEAD')
    yield step('rev-list', '--objects', '--use-bitmap-index', 'HEAD')
    yield step('rev-list', '--objects', '--use-bitmap-index', 'HEAD', 'release')
    yield step('rev-list', '--disk-usage', '--objects', 'HEAD')
    r.write('b', b'loose\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'third')
    yield step('rev-list', '--objects', '--use-bitmap-index', 'HEAD')
    preferred = next((r.root / '.git/objects/pack').glob('pack-*.pack')).name
    r.setup('repack', '-d', '--no-write-bitmap-index')
    r.setup('multi-pack-index', 'write', '--bitmap', '--preferred-pack=' + preferred)
    yield step('rev-list', '--test-bitmap', 'HEAD')
    yield step('rev-list', '--objects', '--use-bitmap-index', 'HEAD')


def bitmap_layers(r):
    seed(r)
    for name in ('base', 'tip'):
        r.write('a', name.encode())
        r.setup('commit', '-qam', name)
        r.setup('tag', name)
        r.setup('repack', '-d', '--no-write-bitmap-index')
        r.setup('multi-pack-index', 'write', '--bitmap', '--incremental')
    for name in ('base', 'tip'):
        yield step('rev-list', '--test-bitmap', name)
        yield step('rev-list', '--use-bitmap-index', '--objects', '--count', name)
    yield step('rev-list', '--use-bitmap-index', '--objects', '--filter=blob:none', 'tip')
    yield step('rev-list', '--use-bitmap-index', '--objects', '--filter=tree:1', 'tip')


def layered_frontier(r):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory

    seed(r)
    r.setup('tag', 'base')
    r.setup('repack', '-d', '--no-write-bitmap-index')
    write = ('multi-pack-index', 'write', '--incremental', '--bitmap')
    r.setup(*write)
    args = ('rev-list', '--use-bitmap-index', '--count', '--objects')
    keys = ('bitmap/hits', 'pseudo_merges_satisfied', 'pseudo_merges_cascades')
    for layer, cache in enumerate(('false', 'true'), 1):
        r.setup('config', 'pack.writeBitmapHashCache', cache)
        r.setup('config', 'pack.writeBitmapLookupTable', cache)
        key = f'bitmapPseudoMerge.set{layer}'
        r.setup('config', key + '.pattern', 'refs/tags/')
        r.setup('config', key + '.maxMerges', '1')
        for i in range(3):
            name = f'v{layer}-{i}'
            r.write('a', name.encode())
            r.setup('commit', '-qam', name)
            r.setup('tag', name)
        r.setup('repack', '-d', '--no-write-bitmap-index')
        r.setup(*write)
        r.setup('commit', '--allow-empty', '-qm', 'loose')
        for tips, expected in [(('--all',), (0, layer, 1)), (('HEAD',), (1, 0, 0)),
                               (('HEAD', 'base'), (2, 0, 0)), (('base', name), (1, 0, 0))]:
            with TemporaryDirectory() as directory:
                trace = Path(directory) / 'events'
                r.env['GIT_TRACE2_EVENT'] = str(trace)
                yield step(*args, *tips)
                del r.env['GIT_TRACE2_EVENT']
                counters = {e['key']: int(e['value']) for e in map(json.loads, trace.read_bytes().splitlines())
                            if e.get('category') == 'bitmap' and e.get('key') in keys}
                assert tuple(counters[k] for k in keys) == expected, (layer, tips, counters)


def kept(r):
    seed(r)
    r.setup('repack', '-ad')
    pack = next((r.root / '.git/objects/pack').glob('pack-*.pack'))
    pack.with_suffix('.keep').touch()
    r.setup('commit', '--allow-empty', '-qm', 'outside')
    yield step('rev-list', '--objects', '--no-kept-objects', 'HEAD')


def empty_head_log(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('reflog', 'expire', '--expire=all', 'HEAD')
    for target in ('HEAD', '--all', 'HEAD@{0}', 'HEAD@{1}'):
        yield step('reflog', 'show', '--format=%gD:%gs', target)
    yield step('rev-list', '-g', '--count', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    yield step('log', '-g', '--format=%gD:%gs', 'HEAD')


def empty_head_selectors(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('reflog', 'expire', '--expire=all', 'HEAD')
    for cmd in (('log', '-g', '--format=%gD:%gs'), ('rev-list', '-g', '--count')):
        for target in ('HEAD', 'HEAD@{0}', 'HEAD@{1}', 'HEAD@{2023-11-14 22:13:21 +0000}'):
            yield step(*cmd, target)
    r.setup('reflog', 'drop', 'HEAD')
    yield step('reflog', 'show', '--format=%gD:%gs', 'HEAD@{1}')


def reflog_limits(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('commit', '-qm', 'second', '--allow-empty')
    r.setup('switch', '-q', 'topic')
    r.setup('commit', '-qm', 'third', '--allow-empty')
    r.setup('merge', '-q', '--no-edit', 'main')
    for n, ref in enumerate(('HEAD^', 'HEAD', 'HEAD^2', 'HEAD~2')):
        r.env['GIT_COMMITTER_DATE'] = f'@{1800000000 + n} +0000'
        r.setup('update-ref', '-m', str(n), 'refs/heads/events', ref)
    yield step('log', '-g', '--since=1800000001', '--until=1800000002', '--format=%gs', 'events')
    yield step('log', '-g', '--no-merges', '--format=%gd %P', 'events')
    yield step('log', '-g', '--parents', '--oneline', '-1')
    yield step('rev-list', '-g', '--parents', '--min-parents=2', 'events')
    yield step('rev-list', '--walk-reflogs', '--count', '--max-parents=1', 'events')
    yield step('rev-list', '-g')


def bisect_gitlink(r):
    seed(r)
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/file', b'retained\n')
    r.setup('-C', 'sub', 'add', 'file')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'link')
    r.setup('rm', '--cached', 'sub')
    r.setup('commit', '-qm', 'unlink')
    r.setup('commit', '--allow-empty', '-qm', 'bad')
    r.setup('switch', '-q', '--detach', 'HEAD^^')
    r.write('sub/file', b'local edit\n')
    yield step('bisect', 'start', 'main', 'HEAD')
    assert (r.root / 'sub/file').read_bytes() == b'local edit\n'
    yield step('bisect', 'reset')


def refresh_rename(r, path):
    import os
    # Git can miss a ctime-only change within one second. Force a content check.
    os.utime(r.root / path, (1550000000, 1550000000))
    r.setup('update-index', '--refresh')


def everyday(r):
    seed(r)
    r.setup('mv', 'a', 'new.txt')
    r.setup('commit', '-qm', 'café')
    refresh_rename(r, 'new.txt')
    yield step('log', '--follow', '--format=%s', '--', '*.txt')
    yield step('log', '--encoding=ISO-8859-1', '--format=%s', '--grep=.*é')
    yield step('blame', '--date=short', 'new.txt')
    yield step('blame', '--date=iso-strict', 'new.txt')
    yield step('-c', 'blame.date=unix', 'blame', 'new.txt')


def release_history(r):
    seed(r)
    r.setup('tag', '-a', 'release', '-m', 'release')
    r.setup('switch', '-qc', 'topic')
    r.write('feature', b'new feature\n')
    r.setup('add', 'feature')
    r.setup('commit', '-qm', 'feature')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-ff', '-qm', 'integrate', 'topic')
    r.setup('mv', 'feature', 'renamed')
    r.setup('commit', '-qm', 'rename')
    refresh_rename(r, 'renamed')
    yield step('log', '--first-parent', '-Sfeature', '--format=%s', '--', 'feature')
    yield step('log', '--reverse', '-Gfeature', '--format=%s', '--', 'feature')
    yield step('log', '--follow', '--diff-filter=R', '--oneline', '--', 'renamed')
    yield step('-c', 'log.date=rfc', 'log', '--pretty=reference')
    yield step('-c', 'log.date=rfc', 'log', '--date=iso', '--pretty=reference')
    yield step('show', '-s', '--format=%h:%s', 'release')
    yield step('show', '-s', '--pretty=format:%s', 'release')
    yield step('show', '-s', '--pretty=fuller', 'release')


def historical_lines(r):
    seed(r)
    r.write('old/code.c', b'int value(void) {\n    return 1;\n}\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'function')
    r.setup('branch', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'other')
    r.setup('switch', '-q', 'topic')
    r.write('old/code.c', b'int value(void) {\n    int n = 2;\n    return n;\n}\n')
    r.setup('commit', '-qam', 'fix')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '-qm', 'merge', 'topic')
    r.setup('mv', 'old', 'new')
    r.setup('commit', '-qm', 'move')
    refresh_rename(r, 'new/code.c')
    yield step('log', '--summary', '-1', 'topic')
    yield step('log', '-L1,1:old/code.c', '-L3,3:old/code.c', '--format=%h', 'topic')
    yield step('log', '-L:value:old/code.c', '--oneline', 'HEAD^')
    yield step('log', '-L2,2:old/code.c', '--first-parent', 'HEAD^')
    yield step('log', '--follow', '-Sreturn', '--format=%s', '--', 'new/code.c')
    r.write('.git/shallow', r.setup('rev-parse', 'HEAD^'))
    yield step('log', '-L2,2:new/code.c', '--format=%p:%s')
    yield step('log', '--graph', '--decorate', '--oneline', '-p')


def mixed_show(r):
    seed(r)
    for tag, target in [('release', 'HEAD'), ('nested', 'release'), ('snapshot', 'HEAD^{tree}'), ('file', 'HEAD:a')]:
        r.setup('tag', '-am', tag, tag, target)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield step('show', '--color=always', '--oneline', 'nested', 'HEAD')
    yield step('show', '--format=email', 'release', 'release^{tree}', 'HEAD:a')
    yield step('show', '--pretty=format:%s', 'snapshot', 'HEAD', 'file')
    yield step('show', '-s', 'HEAD', 'HEAD:a')


def history_selection(r):
    seed(r)
    r.write('test.t', b'first\n')
    r.write('dir/file', b'new\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'test first')
    r.setup('notes', 'add', '-m', 'reviewed')
    for title in ('test second', 'unrelated', 'test third'):
        r.setup('commit', '-q', '--allow-empty', '-m', title)
    yield step('log', '--format=%s', 'HEAD@{now [or thereabouts]}')
    yield step('-C', 'dir', 'log', '--format=%s', ':/*.t')
    yield step('log', '--reverse', '--grep=test', '--skip=1', '--pretty=format:%s')
    yield step('log', '--reverse', '--grep=test', '-2')
    yield step('log', '--reverse', '-Sfirst', '-1', '--format=%s')
    yield step('rev-list', '--reverse', '--grep=test', '--skip=1', '-2', 'HEAD')
    yield step('log', '--notes', '--grep=reviewed', '--oneline')
    yield step('rev-list', '--timestamp', '--parents', 'HEAD')
    yield step('name-rev', '--stdin', data=r.setup('rev-parse', 'HEAD'))
    yield step('name-rev', '--no-undefined', '--refs=refs/heads/absent', 'HEAD')
    yield step('describe', '--contains', '--match=absent*', 'HEAD')
    r.setup('commit-graph', 'write', '--reachable')
    graph = r.root / '.git/objects/info/commit-graph'
    data = graph.read_bytes()
    graph.unlink()
    graph.write_bytes(b'BAD!' + data[4:])
    yield step('log', '--oneline')
    yield step('show', '-s', 'HEAD')
    yield step('diff', 'HEAD~4', 'HEAD')
    yield step('diff', 'HEAD^!')
    yield step('diff', '--cached', '--name-only')
    yield step('diff', '--', 'a')
    yield step('ls-tree', 'HEAD')
    yield step('notes', 'show', 'HEAD~3')
    yield step('rev-parse', 'HEAD^0', 'HEAD~2')
    yield step('range-diff', 'HEAD~4..HEAD~3', 'HEAD~4..HEAD')
    yield step('rev-parse', 'HEAD', 'HEAD:a')
    yield step('-c', 'core.commitGraph=false', 'ls-tree', 'HEAD')


def history_output(r):
    seed(r)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'second')
    yield step('log', '--output=history', '-L1,1:a', '--stdin', data=b'HEAD\n')
    yield step('log', '--stdin', '-L1,1:a', '--output=history', data=b'HEAD^\n')
    yield step('shortlog', '--output=summary', data=b'Author: Test <a@example.org>\n\n    body\n\n')
    yield step('shortlog', '-ns', '--output=summary', 'HEAD')
    yield step('log', '--format=%s', '--not', 'HEAD^', '--stdin', '--not', 'HEAD', data=b'HEAD\n')
    yield step('log', '--format=%s', '--stdin', '--', 'a', data=b'HEAD\n--\na\n')
    yield step('log', '--stdin', '--', '--output=history', data=b'HEAD\n')


def quiet_output(r):
    seed(r)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'second')
    for cmd in ('log', 'show'):
        for flags in (('-q',), ('--quiet', '-p'), ('-p', '-q'), ('-q', '--no-quiet'),
                      ('--stat', '-q'), ('-s', '-p'), ('-p', '-s'), ('-q', '--name-only')):
            yield step(cmd, '--format=%h', '-1', *flags, 'HEAD')


def explicit_child(r):
    seed(r)
    path = 'lib/other'
    r.setup('init', '-q', '-b', 'main', '--object-format=' + r.algo, path)
    for title in ('initial', 'update'):
        r.setup('-C', path, 'commit', '--allow-empty', '-qm', title)
    oid = r.setup('-C', path, 'rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000,' + oid + ',' + path)
    yield step('--git-dir=' + path + '/.git', 'show', '--pretty=format:%h', '-q', 'HEAD~1')
    r.cwd = r.root / path
    r.env.update(GIT_DIR=str(r.cwd / '.git'), GIT_WORK_TREE=str(r.cwd), GIT_INDEX_FILE=str(r.cwd / '.git/index'))
    yield step('rev-parse', '--show-superproject-working-tree')
    yield step('rev-parse', '--path-format=relative', '--show-superproject-working-tree')
    for key in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE'):
        del r.env[key]
    r.cwd = r.root


def graph_tips(r):
    seed(r)
    r.setup('switch', '-qc', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'topic')
    r.setup('switch', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'other')
    r.setup('merge', '--no-ff', '-qm', 'merge', 'topic')
    r.setup('commit-graph', 'write', '--reachable')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    yield step('log', '--graph', '--first-parent', '--oneline', 'main', 'topic')
    yield step('-c', 'core.commitGraph=false', 'log', '--graph', '--first-parent', '--oneline', 'main', 'topic')


def graph_absent_tip(r):
    seed(r)
    orphan = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'unavailable').strip().decode()
    r.setup('branch', 'bad', orphan)
    with missing_loose(r, orphan):
        for threshold in (100, 1):
            args = ('-c', f'maintenance.commit-graph.auto={threshold}', 'maintenance')
            yield step(*args, 'is-needed', '--auto', '--task=commit-graph')
            yield step(*args, 'run', '--no-detach', '--auto', '--task=commit-graph')
        yield step('maintenance', 'is-needed', '--auto', '--task=commit-graph')
    yield step('commit-graph', 'verify')
    yield step('rev-list', '--count', '--all')


def graph_layer_spelling(r):
    seed(r)
    r.setup('commit-graph', 'write', '--split=replace', '--reachable')
    directory = r.root / '.git/objects/info/commit-graphs'
    chain = directory / 'commit-graph-chain'
    original = chain.read_text().strip()
    upper = original.upper()
    assert upper != original
    chain.unlink()
    chain.write_text(upper + '\n')
    yield step('commit-graph', 'verify')
    lower_path = directory / ('graph-' + original + '.graph')
    upper_path = directory / ('graph-' + upper + '.graph')
    if not upper_path.exists():
        lower_path.rename(upper_path)
    yield step('commit-graph', 'verify', '--shallow')
    yield step('rev-list', '--parents', 'HEAD')


def filter_backups(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    r.setup('config', 'core.logAllRefUpdates', 'always')
    empty = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip().decode()
    r.setup('branch', 'topic', empty)
    yield step('filter-branch', '--prune-empty', '--', 'topic')
    yield step('rev-parse', 'topic', 'refs/original/refs/heads/topic')
    yield step('reflog', 'show', '--all', '--format=%gD:%H:%gs')
    # A normal retry must not take ownership of an existing backup.
    yield step('filter-branch', '--prune-empty', '--', 'topic')


def filter_backup_prefixes(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    empty = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'empty').strip().decode()
    for name in ('area/tip', 'area-two'):
        r.setup('branch', name, empty)
    # The old backup occupies a parent of the new name, but -f deletes it first.
    r.setup('update-ref', 'refs/original/refs/heads/area', 'HEAD')
    yield step('filter-branch', '-f', '--prune-empty', '--', 'area/tip', 'area-two')
    yield step('for-each-ref', '--format=%(refname) %(objectname)', 'refs/heads', 'refs/original')
    r.setup('update-ref', 'refs/heads/area-two', empty)
    r.setup('update-ref', '-d', 'refs/original/refs/heads/area-two')
    r.setup('update-ref', 'refs/original/refs/heads/area-two/old', 'HEAD')
    yield step('filter-branch', '-f', '--prune-empty', '--', 'area-two')
    yield step('rev-parse', 'area-two', 'refs/original/refs/heads/area-two')


filter_backup_prefixes.observe = elapsed_time


def filter_delete(r):
    seed(r)
    r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    r.setup('config', 'core.logAllRefUpdates', 'false')
    tree = r.setup('mktree', data=b'').strip().decode()
    empty = r.setup('commit-tree', tree, '-m', 'empty root').strip().decode()
    r.setup('branch', 'topic', empty)
    yield step('filter-branch', '--prune-empty', '--', 'topic')
    yield step('for-each-ref', '--format=%(refname) %(objectname)')
    yield step('reflog', 'list')


filter_backups.observe = filter_delete.observe = elapsed_time


def bisect_stale(r):
    seed(r)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'second')
    for name, rev in (('bad-1', 'HEAD'), ('go', 'HEAD^'), ('skip-old', 'HEAD^')):
        r.setup('update-ref', 'refs/bisect/' + name, rev)
    yield step('bisect', 'start', '--term-old=known', '--term-new=curious')
    yield step('bisect', 'terms')
    yield step('bisect', 'log')
    yield step('for-each-ref', 'refs/bisect/')
    r.setup('update-ref', 'refs/bisect/curious-1', 'HEAD')
    r.setup('update-ref', 'refs/bisect/known-1', 'HEAD^')
    yield step('rev-parse', '--symbolic', '--bisect')


def bisect_stale_paths(r):
    seed(r)
    r.setup('update-ref', 'refs/bisect/bad', 'HEAD')
    r.setup('update-ref', 'refs/bisect/good-old', 'HEAD')
    yield step('bisect', 'start', '--first-parent', '--reset-when-found=original', '--', 'a', 'two words')
    yield step('bisect', 'log')
    yield step('bisect', 'bad', 'HEAD')
    yield step('bisect', 'reset')


def bisect_paths(r):
    for n in range(9):
        r.write('dir/a' if n % 2 else 'b', f'{n}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', f'change {n}')
    for path in ('dir', 'b', 'missing', 'dir/*', ':(exclude)b'):
        for mode in ('--bisect', '--bisect-vars', '--bisect-all'):
            yield step('rev-list', mode, 'HEAD', '^HEAD~7', '--', path)
    yield step('rev-list', '--bisect-all', '--bisect-vars', 'HEAD', '--', 'missing')
    yield step('rev-list', '--bisect-vars', 'HEAD..HEAD', '--', 'dir')
    r.setup('switch', '-qc', 'side', 'HEAD~3')
    r.write('dir/side', b'side\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '-qm', 'merge', 'side')
    for flags in ((), ('--first-parent',)):
        yield step('rev-list', '--bisect-vars', *flags, 'HEAD', '^HEAD~8', '--', 'dir')
        yield step('rev-list', '--bisect-vars', '--bisect-all', *flags, 'HEAD', '^HEAD~8', '--', 'dir')


def current_graph(r):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory

    seed(r)
    r.setup('commit-graph', 'write', '--reachable', '--split=replace')
    objects = r.root / '.git/objects'
    directory = objects / 'info/commit-graphs'
    before = {p.name: p.read_bytes() for p in directory.iterdir()}
    lock = objects / 'maintenance.lock'
    for options, busy, expected in [((), False, 1), (('--auto',), False, 0),
                                    ((), True, 0), (('--task=pack-refs',), False, 1)]:
        if busy:
            lock.write_bytes(b'busy')
        with TemporaryDirectory() as base:
            trace = Path(base) / 'events'
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            yield step('maintenance', 'run', '--no-detach', '--quiet', '--task=commit-graph', *options)
            del r.env['GIT_TRACE2_EVENT']
            events = [e['event'] for e in map(json.loads, trace.read_bytes().splitlines())
                      if e.get('category') == 'maintenance' and e.get('label') == 'commit-graph']
            assert events == ['region_enter', 'region_leave'] * expected, (options, busy, events)
        if busy:
            assert lock.read_bytes() == b'busy'
            lock.unlink()
        assert not lock.exists()
        assert {p.name: p.read_bytes() for p in directory.iterdir()} == before
    yield step('commit-graph', 'verify')


def shared_graph(r):
    seed(r)
    for shared, mode in [('0600', 0o400), ('0666', 0o444)]:
        r.setup('commit', '--allow-empty', '-qm', shared)
        yield step('-c', 'core.sharedRepository=' + shared, 'commit-graph', 'write', '--split=replace', '--reachable')
        directory = r.root / '.git/objects/info/commit-graphs'
        chain = directory / 'commit-graph-chain'
        layer = directory / ('graph-' + chain.read_text().strip() + '.graph')
        assert chain.stat().st_mode & 0o777 == layer.stat().st_mode & 0o777 == mode


def gitlink_heading(r):
    seed(r)
    for title in ('pin child', 'update child'):
        oid = r.setup('rev-parse', 'HEAD').strip().decode()
        r.setup('update-index', '--add', '--cacheinfo', '160000,' + oid + ',child')
        r.setup('commit', '-qm', title)
    yield step('log', '--color=always', '--submodule=log', '-p', '--', 'child')


def pending_history(r):
    seed(r)
    r.setup('branch', 'topic')
    for branch in ('main', 'topic'):
        r.setup('switch', '-q', branch)
        r.write('a', b'shared change\n')
        r.setup('commit', '-qam', 'shared on ' + branch)
        r.write('a', branch.encode() + b'\n')
        r.setup('commit', '-qam', branch)
    yield step('log', '--cherry-pick', '--right-only', '--oneline', 'main...topic')
    yield step('log', '--left-only', '--cherry-pick', '--format=%H', 'main...topic')
    yield step('log', '--right-only', '--skip=1', '--format=%s', 'main...topic')
    yield step('log', '--cherry-mark', '--left-right', '--oneline', 'main...topic')
    yield step('log', '--cherry', '--format=%m:%s', 'main...topic')
    yield step('log', '--cherry-pick', '--format=%s', 'main...topic')


def grep_standalone_attributes(r):
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.resolve())
    r.env['GIT_ATTR_NOSYSTEM'] = '1'
    r.write('../outside/a', b'needle\n').chmod(0o755)
    r.write('../outside/b', b'needle\n').chmod(0o644)
    r.write('../outside/dir/a', b'needle\n')
    r.write('../outside/.gitattributes', b'a local\ndir other\n')
    r.write('../outside/dir/.gitattributes', b'a local\n')
    r.write('../outside/global', b'a pick\nb -pick\n')
    (r.base / 'outside/alias').symlink_to('dir')
    for pattern in (':(attr:local)a', ':(attr:!local)a', ':(attr:!local,glob)**/a',
                    ':(attr:builtin_objectmode=100755)', ':(exclude,attr:!local)b',
                    ':(glob)../a', ':/a', ':(top)alias/a'):
        yield step('-C', '../outside', 'grep', '--no-index', '-l', 'needle', '--', pattern)
    for pattern in (':(attr:pick)', ':(attr:-pick)', ':(attr:pick !local)a'):
        yield step('-C', '../outside', '-c', 'core.attributesFile=global', '-c', 'grep.fallbackToNoIndex=true',
                   'grep', '-l', 'needle', '--', pattern)


def grep_directory_attributes(r):
    seed(r)
    r.write('dir/a', b'first\n')
    r.write('dir/b', b'first\n')
    r.write('other/a', b'first\n')
    r.write('.gitattributes', b'a pick\ndir pick\n')
    r.write('dir/.gitattributes', b'a pick\nb -pick\n')
    r.write('other/.gitattributes', b'a pick\n')
    r.write('.gitignore', b'dir/b\n')
    for pattern in (':(attr:pick)', ':(attr:pick)other/a', ':(attr:!pick)', ':(exclude,attr:pick)a'):
        yield step('grep', '--no-index', '-l', 'first', '--', pattern)
    r.write('.git/info/attributes', b'a -pick\n')
    yield step('grep', '--no-index', '-l', 'first', '--', ':(attr:pick)')
    for args in (('../a',), (':/a',), (':(top,attr:-pick)a',), ('../other', 'a')):
        yield step('-C', 'dir', 'grep', '--no-index', '-l', 'first', '--', *args)
    yield step('-C', 'dir', 'grep', '--no-index', '--exclude-standard', '--max-depth=0', '-l', 'first')


def grep_depth(r):
    seed(r)
    for path in ('dir/a', 'dir/b', 'dir/sub/a', 'dir/sub/deep/b', 'other/a'):
        r.write(path, b'first\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested')
    for mode, tree in (((), ()), (('--cached',), ()), (('--no-index',), ()), ((), ('HEAD',))):
        for patterns in ((':(icase)DIR',), ('dir', '*/a'), ('dir/sub/..',),
                         ('dir/', ':(exclude)dir/b'), (':(glob)**/a',), (':(exclude)dir',)):
            yield step('grep', *mode, '--max-depth=0', '-l', 'first', *tree, '--', *patterns)
    yield step('-C', 'dir', 'grep', '-l', '--max-depth=0', 'first', '--', '../other', 'sub')
    yield step('grep', '--max-depth=0', '-l', 'first', 'HEAD', '--', '*/a', 'dir')
    yield step('grep', '--max-depth=0', '-l', 'first', 'HEAD', '--', 'dir', 'dir/*')


def grep_object_modes(r):
    seed(r)
    r.write('bin', b'first\n').chmod(0o755)
    r.write('.gitattributes', b'bin pick\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'executable')
    for mode, tree in (((), ()), (('--cached',), ()), (('--no-index',), ()), ((), ('HEAD',))):
        yield step('grep', *mode, '-l', 'first', *tree, '--', ':(attr:builtin_objectmode=100755)')
    (r.root / 'bin').chmod(0o644)
    yield step('grep', '--cached', '-l', 'first', '--', ':(attr:builtin_objectmode=100644)bin')
    (r.root / '.gitattributes').unlink()
    yield step('grep', '--cached', '-l', 'first', '--', ':(attr:pick)bin')
    yield step('grep', '--no-index', '-l', 'first', '--', ':(attr:pick)bin')
    yield step('grep', '-l', 'first', 'HEAD', '--', ':(attr:pick)bin')
    yield step('grep', '-l', 'first', '--', ':(attr:builtin_objectmode=100644)bin')
    yield step('grep', '-l', 'first', 'HEAD', '--', ':(attr:builtin_objectmode=100644)bin')


def tree_attributes(r):
    seed(r)
    r.write('sub/b', b'first\n')
    r.write('.gitattributes', b'a label\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attributes')
    r.write('.gitattributes', b'a -label\nsub/* label=here\n')
    yield step('grep', '-l', 'first', 'HEAD', '--', ':(attr:-label)')
    yield step('grep', '-l', 'first', 'HEAD', ':(attr:label=here)sub/')
    yield step('grep', '-l', 'first', 'HEAD', '--', ':(attr:label)')


def search_origins(r):
    seed(r)
    for field in ('author', 'committer', 'grep'):
        for cmd in ('log', 'rev-list'):
            yield step(cmd, '--' + field + '=[', 'HEAD')
    yield step('log', '--grep=m[', '--committer=c[', '--author=a[')
    yield step('log', '--grep=first\nx[')
    yield step('log', '-g', '--grep-reflog=[')
    yield step('format-patch', '--stdout', '--root', '--grep=[')


def search_reflog(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('log', '-g', '--author=a[', '--grep-reflog=r[')
    yield step('log', '-g', '--grep-reflog=r[', '--committer=c[')
    yield step('log', '-g', '--grep=m[', '--grep-reflog=r[')
    yield step('log', '-g', '--format=%gs', '--grep-reflog=first', '--grep=first')
    yield step('log', '-g', '--format=%gs', '--grep-reflog=first', '--grep=second', '--invert-grep')
    yield step('log', '-g', '--format=%gs', '--grep-reflog=first', '--grep-reflog=second', '--all-match')


def grep_origins(r):
    seed(r)
    r.write('patterns', b'first\n\nx[\n')
    yield step('grep', '[')
    yield step('grep', '-e', 'first', '-e', 'x[')
    yield step('grep', '-f', 'patterns')
    yield step('grep', '-f', '-', data=b'first\n\nx[\n')
    yield step('grep', '-f', '-', data=b'first\r\n')
    yield step('grep', '-F', '-e', '[', '-e', 'first')


def search_errors(r):
    seed(r)
    for expr in ('[a', '[^', '[]', '[[:bogus:]]', '[z-a]', 'x\\', r'\('):
        yield step('log', '--author=' + expr)
        yield step('grep', '-e', expr)
    yield step('rev-list', '-E', '--grep=(', 'HEAD')
    yield step('log', '-E', '--grep=(first|other')
    yield step('grep', '-E', '*a')
    yield step('log', '-F', '--grep=[')


def search_brackets(r):
    seed(r)
    r.write('a', b'[first]\nstar*\nplain\n&|~\n')
    r.setup('commit', '-qam', '[second]')
    for expr in ('[[]', '[]]', '[^]]', '[]a]', '[a[b]', '[&|~]', '[[]second[]]'):
        yield step('grep', '-n', expr, '--', 'a')
        yield step('log', '--format=%s', '--grep=' + expr)
    for expr in ('[]-z]', '[a-z-]', '[[:alpha:]-]', '[a--b]', '[a-z-A]', '[a&&b]'):
        yield step('grep', '-E', expr, '--', 'a')
    yield step('grep', '-G', '*')
    yield step('grep', '-E', 'a)')


def regex_history(r):
    seed(r)
    r.write('a', b'a\nb\naa\naaa\na$b\na^b\n^a\na$\n*\n+\n?\n(\n\\\n\\]\n]\n|\na{\na{}\n')
    r.setup('commit', '-qam', 'a^b')
    r.setup('commit', '--allow-empty', '-qm', 'a$b')


def search_anchors(r):
    regex_history(r)
    for expr in ('a^b', 'a$b', '^^a', 'a$$', '^a$|^b$', '(^a|b$)', 'a$|b'):
        for mode in ('-G', '-E'):
            yield step('grep', mode, '-n', '-e', expr, '--', 'a')
    for expr in (r'\(^a$\)', r'\(a$\)', r'a\|^b', r'a$\|b'):
        yield step('grep', '-G', '-n', '-e', expr, '--', 'a')


def search_anchor_messages(r):
    regex_history(r)
    for expr in ('a^b', 'a$b', '^first$|^a', '(^first$)', '^^a', 'b$$'):
        yield step('log', '--format=%s', '--grep=' + expr)
        yield step('rev-list', '--count', '-E', '--grep=' + expr, 'HEAD')
    yield step('log', '-E', '--format=%s', '--author=^Nobody$|^.*<')


def search_repetition(r):
    regex_history(r)
    for expr in ('^*', '^+', '^?', '$*', '(^*)', '(+)', 'a|*', 'a|?', 'a|+', '^{2}'):
        yield step('grep', '-E', '-e', expr, '--', 'a')
    yield step('log', '-E', '--author=^*')
    yield step('rev-list', '-E', '--grep=$+', 'HEAD')
    yield step('grep', '-E', '-f', '-', data=b'first\n^?\n')


def search_basic_operators(r):
    regex_history(r)
    for expr in (r'\(^*\)', r'\(*\)', r'\+', r'\?', r'^\+', r'^\?', 'a+', 'a?', 'a{2}'):
        yield step('grep', '-G', '-n', '-e', expr, '--', 'a')
    for expr in (r'\(*', r'\(+', r'\(?'):
        yield step('grep', '-E', '-n', '-e', expr, '--', 'a')


def search_backslash_sets(r):
    regex_history(r)
    for expr in (r'[a\]', r'[\]]', r'[\-]', r'[A-\]', r'[\-z]', r'[\[]', r'[^\]', r'[\|]', r'[\$]'):
        for mode in ('-G', '-E'):
            yield step('grep', mode, '-n', '-e', expr, '--', 'a')
    yield step('log', '--format=%s', '--grep=' + r'[\$]')
    yield step('rev-list', '--count', '--grep=' + r'[\^]', 'HEAD')


def search_intervals(r):
    regex_history(r)
    for expr in ('a{1', 'a{3,2}', 'a{1,x}', 'a{256}', 'a{,3}', 'a{1,}', 'a{02}', 'a{0}', 'a{}'):
        yield step('grep', '-E', '-n', '-e', expr, '--', 'a')
    for expr in (r'a\{1', r'a\{3,1\}', r'a\{256\}', r'a\{,2\}', r'a\{1,2\}', r'a\{x\}'):
        yield step('grep', '-G', '-n', '-e', expr, '--', 'a')
    yield step('log', '-E', '--grep=a{2,1}')
    yield step('rev-list', '--grep=' + r'a\{1', 'HEAD')


def search_empty_branches(r):
    regex_history(r)
    for expr in ('a||b', '|b', 'a|', '()', 'a|()', '()|b'):
        yield step('grep', '-E', '-n', '-e', expr, '--', 'a')
        yield step('log', '-E', '--format=%s', '--grep=' + expr)


def grep_sources(r):
    seed(r)
    r.write('b', b'second\n')
    r.write('.gitattributes', b'a mark\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'attributes')
    r.setup('clone', '-q', '--bare', '.', '../bare')
    r.setup('-C', '../bare', 'config', '--unset', 'remote.origin.url')
    r.setup('init', '-q', '--object-format=' + r.algo, 'child')
    r.write('child/a', b'first\n')
    r.write('child/.gitattributes', b'a mark\n')
    r.setup('-C', 'child', 'add', '.')
    r.setup('-C', 'child', 'commit', '-qm', 'child')
    r.setup('submodule', 'add', './child', 'child')
    r.setup('commit', '-qm', 'child')
    r.setup('config', 'diff.upper.textconv', 'tr a-z A-Z <')
    r.write('.gitattributes', b'b mark diff=upper\nchild mark\n')
    yield step('grep', '--cached', '-l', 'second', '--', ':(attr:mark)')
    yield step('grep', '--recurse-submodules', '-l', 'first', '--', ':(attr:mark)')
    yield step('grep', '--recurse-submodules', '-l', 'first', 'HEAD', '--', ':(attr:mark)')
    yield step('grep', '--textconv', 'SECOND', '--', ':(attr:mark)')
    yield step('grep', '--textconv', 'SECOND', 'HEAD', '--', ':(attr:mark)')
    yield step('-C', '../bare', 'grep', '-l', 'first', 'HEAD', '--', ':(attr:!mark)')


def perl_search(r):
    seed(r)
    r.write('a', b'value (a+b) 1|\nCALL(arg)\n')
    r.setup('commit', '-qam', 'Second 1|')
    yield step('log', '-P', '-i', '--grep=s[e]c', '--format=%s')
    yield step('log', '-P', r'--grep=[\d]\|', '--format=%s')
    yield step('grep', '-P', '-o', r'\p{Ps}.*?\p{Pe}', 'HEAD')
    yield step('grep', '-P', '-i', r'call\([^\d]+\)')
    yield step('grep', '-P', '-o', r'a\x{2b}b|a')
    yield step('grep', '-P', '-o', 'a|arg')
    yield step('grep', '-P', '-o', r'(.)\1')
    yield step('grep', '-P', '-o', r'(?P<letter>.)(?P=letter)')


def tag_log(r):
    seed(r)
    r.setup('tag', '--create-reflog', '-m', 'body', 'demo')
    r.setup('symbolic-ref', 'refs/tags/alias', 'refs/tags/demo')


def reflog_tag_tip(r):
    tag_log(r)
    for name in ('demo', 'refs/tags/demo', 'alias', 'refs/tags/alias', '--all'):
        yield step('reflog', 'show', '--format=%H %gs', name)
        yield step('log', '-g', '--format=%gD:%gd:%s', name)
    r.setup('tag', '-f', 'demo', 'HEAD')
    r.setup('tag', '-f', '-m', 'again', 'demo', 'HEAD')
    for name in ('demo', 'alias', 'demo@{0}', 'refs/tags/demo', '--all'):
        yield step('reflog', 'show', '--format=%H %gs', name)


def reflog_tag_entries(r):
    tag_log(r)
    r.setup('tag', '-f', 'demo', 'HEAD')
    yield step('reflog', 'show', '--format=%H %gs', 'refs/tags/demo')
    for name in ('demo', 'alias', 'refs/tags/demo', 'refs/tags/alias', '--all'):
        yield step('reflog', 'show', '--format=%gD:%gd:%gs', name)
        yield step('log', '-g', '--skip=1', '--format=%H', name)
    yield step('rev-list', '--walk-reflogs', 'refs/tags/demo')


def reflog_tag_selectors(r):
    tag_log(r)
    r.setup('tag', '-f', 'demo', 'HEAD')
    r.setup('tag', '-f', '-m', 'again', 'demo', 'HEAD')
    for name in ('demo', 'alias', 'refs/tags/demo', 'refs/tags/alias'):
        yield step('log', '-g', '--format=%gD:%gd:%s', name + '@{1}')
        yield step('reflog', 'show', '--format=%H %gs', name + '@{2}')


def reflog_tag_missing(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'middle')
    r.setup('tag', '-a', 'point', '-m', 'middle')
    r.setup('commit', '--allow-empty', '-qm', 'latest')
    with missing_loose(r, 'HEAD^'):
        for name in ('HEAD', 'HEAD@{1}', 'point', '--branches', '--all'):
            yield step('reflog', 'show', '--format=%gD:%s', name)
    with missing_loose(r, 'HEAD'):
        for name in ('HEAD', 'HEAD@{1}', 'main', '--branches', '--all'):
            yield step('log', '-g', '--format=%gD:%s', name)


def excluded_tags(r, deep=False):
    checkout_marks(r)
    if deep:
        for i in range(10):
            r.setup('commit', '--allow-empty', '-qm', f'row-{i}')
        r.setup('tag', '-a', 'middle', '-m', 'middle', 'main~4')
    r.setup('tag', '-a', 'tip', '-m', 'tip', 'main')
    r.setup('tag', '-a', 'side', '-m', 'side', 'topic')


def tagged_walks(*queries):
    for args in queries:
        yield step('log', '-g', '--format=%gD|%s', *args)
        yield step('reflog', 'show', '--format=%gd|%s', *args)
        yield step('rev-list', '-g', '--count', *args)


def reflog_tag_ranges(r):
    excluded_tags(r)
    yield from tagged_walks(('tip..HEAD',), ('--not', 'HEAD..tip'), ('side..main',),
                            ('tip..topic',), ('tip..HEAD@{1}',), ('tip..tip',))


def reflog_tag_exclusions(r):
    excluded_tags(r)
    r.setup('tag', '-a', 'outer', '-m', 'nested', 'tip')
    r.setup('tag', '-a', 'tree', '-m', 'tree', 'main^{tree}')
    yield from tagged_walks(('HEAD', '^tip'), ('^side', 'HEAD'), ('HEAD', '^outer'),
                            ('HEAD', '^tree'), ('--not', 'tip', '--not', 'HEAD'))


def reflog_tag_groups(r):
    excluded_tags(r)
    yield from tagged_walks(('HEAD', '--not', '--tags'), ('--branches', '^side'),
                            ('--all', '^tip'), ('HEAD', '--not', '--exclude=side', '--tags'))


def reflog_tag_frontier(r):
    excluded_tags(r, deep=True)
    # Only the pending tags participate in limit_list; the log is not a walk tip.
    yield from tagged_walks(('tip..HEAD',), ('middle..HEAD',), ('HEAD', '^tip', '--skip=2'),
                            ('HEAD', '^tip', 'side'), ('HEAD', '^middle', '^tip'))


def reflog_tag_preparsed(r):
    excluded_tags(r, deep=True)
    for name in ('HEAD~9', 'HEAD^^^^^^', 'HEAD@{6}', 'HEAD~7^{tree}'):
        yield step('log', '-g', '--format=%gd:%s', '^tip', name, 'HEAD')
        yield step('rev-list', '-g', '--count', 'HEAD', name, '^tip')


def reflog_tag_no_walk(r):
    excluded_tags(r, deep=True)
    yield from tagged_walks(('--no-walk', 'tip..HEAD'), ('tip..HEAD', '--no-walk'),
                            ('HEAD', '^tip', '--no-walk=unsorted'), ('HEAD', '^tip', '--no-walk', '--do-walk'),
                            ('HEAD', '^tip', '--no-walk=bad'))


def reflog_tag_limit_order(r):
    excluded_tags(r, deep=True)
    for args in (('-2',), ('-n', '2'), ('-n2',), ('--max-count=2',), ('--skip=2',)):
        yield step('log', '-g', '--format=%gd:%s', 'HEAD', '^tip', '--no-walk', *args)
        yield step('reflog', 'show', '--format=%gd:%s', 'HEAD', '^tip', *args, '--no-walk')


def reflog_tag_merge(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    for ref in ('HEAD^^', 'HEAD^', 'HEAD^2', 'HEAD'):
        r.setup('update-ref', 'refs/heads/rows', ref)
    r.setup('tag', '-a', 'merge', '-m', 'merge', 'HEAD')
    yield from tagged_walks(('rows', '^merge'), ('rows', '^merge', '--first-parent'),
                            ('merge..rows', '--exclude-first-parent-only'), ('rows', '^merge', '--no-walk'))


def reflog_tag_gaps(r):
    excluded_tags(r, deep=True)
    with missing_loose(r, 'main~4'):
        yield from tagged_walks(('HEAD', '^middle'), ('middle..HEAD',), ('--not', 'HEAD..middle'),
                                ('HEAD', '^tip'), ('HEAD', 'middle'))
    with missing_loose(r, 'middle'):
        yield from tagged_walks(('middle..HEAD',), ('HEAD', '^middle'))


def reflog_tag_clock(r):
    excluded_tags(r)
    for stamp, branch, ref in ((50, 'a', 'topic'), (10, 'a', 'main'), (30, 'b', 'topic')):
        r.env['GIT_COMMITTER_DATE'] = f'@17000000{stamp} +0000'
        r.setup('update-ref', f'refs/heads/{branch}', ref)
    # A hidden commit consumes its heap turn before the older physical record.
    yield from tagged_walks(('a', 'b', '^tip'), ('a', 'b', '^tip', '-1'), ('a', 'b', '^tip', '--skip=1'))
    # The seed file named a requires an explicit end of revisions.
    yield from tagged_walks(('a', 'b', '^tip', '--'), ('-1', 'a', 'b', '^tip', '--'),
                            ('--skip=1', 'a', 'b', '^tip', '--'))


def reflog_tag_filenames(r):
    excluded_tags(r)
    r.write('tip', b'file\n')
    r.write('topic@{0}', b'file\n')
    yield from tagged_walks(('HEAD', '^tip'), ('tip..HEAD',), ('topic@{0}',), ('topic@{0}', '--'))


def boundary_walks(*queries):
    for args in queries:
        yield step('log', '-g', '--boundary', '--format=%m%gd:%s|%p|%gs', *args)
        yield step('reflog', 'show', '--boundary', '--oneline', '--parents', *args)
        yield step('rev-list', '-g', '--boundary', '--count', *args)


def reflog_boundary_limits(r):
    checkout_marks(r)
    yield from boundary_walks(('-1', 'HEAD'), ('-2', 'HEAD'), ('-3', 'HEAD'), ('HEAD',),
                              ('--skip=1', '-1', 'HEAD'), ('-1', 'HEAD@{2}'), ('--max-count=0', 'HEAD'))


def reflog_boundary_filters(r):
    checkout_marks(r)
    # The boundary uses the last scanned record, not the last matching one.
    yield from boundary_walks(('--grep=next', 'HEAD'), ('--grep=next', '-1', 'HEAD'),
                              ('--grep=topic', '--grep=next', 'HEAD'), ('--grep-reflog=checkout', 'HEAD'))


def reflog_boundary_tags(r):
    excluded_tags(r, deep=True)
    yield from boundary_walks(('middle..HEAD',), ('HEAD', '^middle', '-2'), ('HEAD', '^tip'),
                              ('--skip=1', 'HEAD', 'main', '^middle', '-3'))


def reflog_boundary_merge(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    for ref in ('HEAD^^', 'HEAD^', 'HEAD^2', 'HEAD'):
        r.setup('update-ref', 'refs/heads/rows', ref)
    yield from boundary_walks(('-1', 'rows'), ('-2', 'rows'), ('-3', 'rows'),
                              ('--first-parent', '-1', 'rows'), ('-1', 'rows', '--', 'a'))
    yield step('log', '-g', '--boundary', '--stat', '-1', 'rows')


def reflog_boundary_paths(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    # Both parents change a; z is unchanged back to the common root, and g is new.
    for path in ('a', 'z', 'g'):
        for flags in ((), ('--first-parent',)):
            args = ('--boundary', '--parents', '-1', *flags, 'HEAD', '--', path)
            yield step('log', '-g', '--format=%m%h:%p', *args)
            yield step('rev-list', '-g', '--timestamp', *args)
            yield step('rev-list', '-g', '--count', *args)


def reflog_boundary_repeated(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    for ref in ('HEAD^2', 'HEAD', 'HEAD^', 'HEAD'):
        r.setup('update-ref', 'refs/heads/rows', ref)
    for flags in (('-3',), ('--merges',), ('--no-merges',)):
        yield step('log', '-g', '--boundary', '--format=%m%gd:%h:%p', *flags, 'rows')
        yield step('rev-list', '-g', '--boundary', '--format=%m%h:%p', *flags, 'rows')
        yield step('rev-list', '-g', '--boundary', '--parents', *flags, 'rows')
        yield step('rev-list', '-g', '--boundary', '--count', *flags, 'rows')


def reflog_boundary_prefix(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    # Only a parent already parsed at prefix time contributes its date and parents.
    for extra in ((), ('HEAD^',), ('HEAD^2',)):
        yield step('rev-list', '-g', '--boundary', '--timestamp', '--parents', '--format=%m%h:%p', '-1', 'HEAD', *extra)
        yield step('log', '-g', '--boundary', '--parents', '-1', 'HEAD', *extra)
        yield step('rev-list', '-g', '--boundary', '-z', '--parents', '--abbrev-commit', '-1', 'HEAD', *extra)


def reflog_boundary_formats(r):
    checkout_marks(r)
    for fmt in ('oneline', 'short', 'fuller', 'raw', 'reference', 'format:%m%h|%gd|%gs'):
        yield step('log', '-g', '--boundary', '--pretty=' + fmt, '-1', 'HEAD')
        yield step('rev-list', '-g', '--boundary', '--pretty=' + fmt, '-1', 'HEAD')
    yield step('reflog', 'show', '--boundary', '--color=always', '-1', 'HEAD')
    yield step('log', '-g', '--boundary', '-p', '-1', 'HEAD')


def reflog_boundary_sides(r):
    from scenarios.patches import resolve_merge
    checkout_marks(r)
    resolve_merge(r)
    # The two tips have no common base; only the named left commit gets '<'.
    for args in (('main...topic',), ('topic...main',), ('HEAD',), ('-1', 'main...topic')):
        yield step('log', '-g', '--boundary', '--format=%m%gd:%h', *args)
        yield step('reflog', 'show', '--left-right', '--boundary', *args)
        yield step('rev-list', '-g', '--left-right', '--boundary', '--count', *args)
        yield step('rev-list', '-g', '--left-right', '--boundary', '--abbrev-commit', *args)
        yield step('rev-list', '-g', '--timestamp', '--parents', '--boundary', '--format=%m%h:%p', *args)


def reflog_rev_headers(r):
    checkout_marks(r)
    for args in (('--oneline', '--parents'), ('--pretty=reference',), ('--pretty',),
                 ('--format=%m%h', '--parents', '--no-commit-header'), ('--pretty=raw', '--timestamp'),
                 ('--no-commit-header',), ('--left-right', '--count', '--quiet')):
        yield step('rev-list', '-g', *args, 'HEAD')


def reflog_rev_nul(r):
    checkout_marks(r)
    for args in ((), ('--parents',), ('--abbrev-commit',), ('--count',), ('--quiet',),
                 ('--timestamp',), ('--left-right',), ('--pretty',), ('--format=%m%h',)):
        yield step('rev-list', '-g', '-z', '--boundary', '-1', *args, 'HEAD')


def reflog_shallow(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    r.write('.git/shallow', r.setup('rev-parse', 'HEAD'))
    yield from boundary_walks(('-1', 'HEAD'), ('-1', 'HEAD', '--', 'a'))
    yield step('log', '-g', '--stat', '--oneline', '-1', 'HEAD')
    yield step('rev-list', '-g', '--max-parents=0', '--parents', '-1', 'HEAD')


def reflog_graft(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    r.write('.git/info/grafts', r.setup('rev-parse', 'HEAD').strip() + b' ' + r.setup('rev-parse', 'HEAD^^'))
    yield from boundary_walks(('-1', 'HEAD'), ('-1', 'HEAD', '--', 'a'))
    yield step('log', '-g', '--raw', '--no-merges', '-1', 'HEAD')
    yield step('reflog', 'show', '--pretty=short', '--parents', '-1', 'HEAD')


def comparison_merge(r):
    from scenarios.patches import resolve_merge
    checkout_marks(r)
    resolve_merge(r)


def comparison_formats():
    for command in (('log',), ('show',), ('log', '-g'), ('reflog', 'show')):
        for option in (('--cc',), ('-c',), ('--cc', '--stat'), ('--first-parent', '--raw')):
            yield step(*command, '-1', *option, 'HEAD')


def comparison_graft(r):
    comparison_merge(r)
    r.setup('config', 'advice.graftFileDeprecated', 'false')
    ids = r.setup('rev-parse', 'HEAD', 'HEAD^', 'HEAD^^').splitlines()
    r.write('.git/info/grafts', b' '.join(ids) + b'\n')
    yield from comparison_formats()
    yield step('log', '-g', '-1', '--format=%H:%P', 'HEAD')


def comparison_shallow(r):
    comparison_merge(r)
    # An initially combined comparison becomes a root diff at the shallow edge.
    r.write('.git/shallow', r.setup('rev-parse', 'HEAD'))
    yield from comparison_formats()
    yield step('log', '-g', '--parents', '--boundary', '--format=%m%h:%p', '-1', 'HEAD')


def comparison_parent(r):
    comparison_merge(r)
    r.setup('replace', 'HEAD^', 'topic')
    yield from comparison_formats()
    # The heading names the original parent, the comparison uses its replacement tree.
    yield step('show', '-m', '--oneline', 'HEAD')
    yield step('log', '-1', '-m', '-p', 'HEAD')
    yield step('log', '-1', '--first-parent', '-p', '--format=%h:%p', 'HEAD', '--', 'a')
    yield step('log', '-g', '-1', '--boundary', '--format=%m%h:%s', 'HEAD')
    yield step('log', '-1', '--boundary', '--pretty=raw', 'HEAD')


def comparison_chain(r):
    comparison_merge(r)
    r.setup('replace', 'HEAD', 'HEAD^')
    r.setup('replace', 'HEAD^', 'topic')
    for command in (('log', '-g'), ('reflog', 'show'), ('rev-list', '-g')):
        for flags in ((), ('--no-replace-objects',), ('-c', 'core.useReplaceRefs=false')):
            yield step(*flags, *command, '--format=%H|%T|%P|%s|%gd', 'HEAD')
        yield step(*command, '--no-merges', '--grep=topic', '--format=%h:%p:%s', 'HEAD')
        yield step(*command, '--parents', '--format=%h:%p', 'HEAD', '--', 'a')
    yield step('log', '-g', '-1', '--pretty=raw', 'HEAD')
    yield step('rev-list', '-g', '--timestamp', '--parents', 'HEAD')


def comparison_replace_graft(r):
    comparison_merge(r)
    r.setup('replace', '--graft', 'HEAD', 'HEAD^', 'HEAD^^')
    yield from comparison_formats()
    yield step('log', '-L1,1:a', '--parents', 'HEAD')
    yield step('rev-list', '-g', '--format=%H:%P', 'HEAD')


def comparison_replace_root(r):
    comparison_merge(r)
    r.setup('replace', '--graft', 'HEAD')
    yield step('log', '-g', '-1', '--format=%H:%P', '--stat', 'HEAD')
    yield step('reflog', 'show', '--no-merges', '--parents', 'HEAD')
    yield step('rev-list', '-g', '--max-parents=0', '--parents', 'HEAD')
    yield step('log', '-L1,1:a', '--parents', 'HEAD')
    yield step('--no-replace-objects', 'log', '-g', '-1', '--format=%H:%P', 'HEAD')


def blame_images(r):
    seed(r)
    for body, subject in ((b'first\nsecond\nthird\n', 'original'), (b'first\nchanged\nthird\n', 'middle'),
                          (b'first\nchanged\nlast\n', 'final')):
        r.write('dir/code', body)
        r.setup('add', 'dir/code')
        r.setup('commit', '-qm', subject)


def blame_history(path='dir/code'):
    for mode in ((), ('--porcelain',), ('--line-porcelain',), ('--incremental',), ('-M', '-C'), ('-L1,2',)):
        yield step('blame', *mode, 'HEAD', '--', path)
    yield step('blame', '--porcelain', 'HEAD^^..HEAD', '--', path)
    yield step('blame', '-s', '--', path)
    yield step('--no-replace-objects', 'blame', '--porcelain', 'HEAD', '--', path)
    yield step('-c', 'core.useReplaceRefs=false', 'blame', 'HEAD', '--', path)
    yield step('log', '-L1,3:' + path)
    yield step('log', '--parents', '--format=%h:%p:%s', '-L2,2:' + path)
    yield step('log', '--no-patch', '--format=%s', '-L3,3:' + path)


def blame_commit(r):
    blame_images(r)
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    r.env['GIT_AUTHOR_NAME'] = 'Revised'
    new = r.setup('commit-tree', tree, '-p', 'HEAD^', '-m', 'corrected').strip().decode()
    r.setup('replace', 'HEAD', new)
    yield from blame_history()
    yield step('annotate', 'HEAD', '--', 'dir/code')
    r.setup('replace', 'HEAD^', 'HEAD^^')
    yield step('blame', '--line-porcelain', 'HEAD', '--', 'dir/code')
    yield step('blame', '--reverse', 'HEAD^..HEAD', '--', 'dir/code')


def replace_code(r):
    new = r.setup('hash-object', '-w', '--stdin', data=b'first\nsecond\nreplaced\nextra\n').strip().decode()
    r.setup('replace', 'HEAD:dir/code', new)
    return new


def grep_named_blobs(r):
    blame_images(r)
    oid = r.setup('rev-parse', 'HEAD:dir/code').strip().decode()
    r.setup('tag', '-am', 'file', 'file', oid)
    for name in ('HEAD:dir/code', ':dir/code', 'file', oid):
        yield step('grep', '-n', 'changed', name)
    yield step('grep', '-lz', 'first', 'HEAD^:dir/code', 'HEAD:dir/code')
    yield step('grep', '-c', '.', 'HEAD:dir/code', 'HEAD', '--', 'a')
    yield step('grep', 'absent', 'HEAD:dir/code')
    yield step('-C', 'dir', 'grep', '-n', 'first', 'HEAD:./code')
    r.write('.gitattributes', b'dir/code -diff\n')
    for name in ('HEAD:dir/code', ':0:dir/code', oid):
        yield step('grep', 'changed', name)


def grep_operands(r):
    blame_images(r)
    r.setup('branch', 'a')
    for flags in ((), ('--cached',)):
        yield step('grep', *flags, 'first', 'a')
        yield step('grep', *flags, 'first', '--', 'a')
        yield step('grep', *flags, 'first', 'HEAD')
    yield step('grep', 'first', 'a', '--')
    yield step('grep', 'first', 'dir/code', 'missing')
    yield step('grep', 'first', 'HEAD:dir/code', 'missing')
    yield step('grep', 'first', ':dir/code', ':a')
    yield step('grep', 'first', ':dir/code', ':missing')
    yield step('grep', 'first', 'HEAD:dir/code', '--', 'missing')
    yield step('grep', 'first', 'HEAD:dir/code', 'dir/*')
    yield step('grep', 'first', 'HEAD:missing', '--')
    r.setup('replace', 'HEAD', 'HEAD^^')
    yield step('grep', 'first', 'HEAD:dir/code', 'HEAD^:dir/code')


def grep_effective(r, source, target):
    blame_images(r)
    r.setup('tag', '-am', 'tip', 'v', 'HEAD')
    r.setup('tag', '-am', 'old', 'u', 'HEAD^^')
    r.setup('replace', source, target)
    for name in ('HEAD', 'v', 'HEAD:dir', 'HEAD^{tree}'):
        yield step('grep', '-n', '.', name)
        yield step('ls-tree', '-rlt', name)
    yield step('grep', '--textconv', '.', 'HEAD', '--', 'dir/code')
    yield step('grep', '-n', 'changed', 'v', 'HEAD^')
    yield step('--no-replace-objects', 'grep', '-n', 'changed', 'v')
    yield step('-c', 'core.useReplaceRefs=false', 'ls-tree', '-rl', 'v')


def grep_child_image(r):
    seed(r)
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.write('sub/leaf', b'first\n')
    r.setup('-C', 'sub', 'add', 'leaf')
    r.setup('-C', 'sub', 'commit', '-qm', 'child')
    r.write('.gitmodules', b'[submodule "child"]\n path = sub\n')
    r.setup('config', 'submodule.child.active', 'true')
    r.setup('add', '.gitmodules', 'sub')
    r.setup('commit', '-qm', 'parent')
    new = r.setup('-C', 'sub', 'hash-object', '-w', '--stdin', data=b'child image\n').strip().decode()
    r.setup('-C', 'sub', 'replace', 'HEAD:leaf', new)
    for flags, names in (((), ('HEAD',)), (('--cached',), ()), ((), ())):
        yield step('grep', '--recurse-submodules', *flags, '-n', '-e', 'image', '-e', 'first', *names)
    yield step('-C', 'sub', 'fsck', '--full', '--strict')


def grep_converted_images(r):
    blame_images(r)
    replace_code(r)
    r.setup('config', 'diff.upper.textconv', 'tr a-z A-Z <')
    r.write('.gitattributes', b'dir/code diff=upper\n')
    for dirty in (False, True):
        if dirty:
            r.write('dir/code', b'local\n')
        yield step('grep', '--textconv', '--cached', '.', '--', 'dir/code')
        yield step('grep', '--textconv', '.', ':dir/code')
        yield step('grep', '--textconv', '.', 'HEAD:dir/code')
        yield step('grep', '--textconv', '.', 'HEAD', '--', 'dir/code')
        yield step('grep', '--cached', 'replaced')


def grep_index_images(r):
    blame_images(r)
    new = replace_code(r)
    for flags in ((), ('--cached',), ('--cached', '--recurse-submodules')):
        yield step('grep', *flags, 'replaced')
    yield step('grep', '--cached', '-n', '.', '--', 'dir')
    yield step('grep', '--textconv', 'replaced', 'HEAD:dir/code')
    yield step('grep', '--textconv', '--cached', 'replaced')
    yield step('grep', '-n', 'replaced', 'HEAD', 'HEAD:dir/code', ':dir/code')
    yield step('ls-tree', '-rl', 'HEAD')
    yield step('ls-tree', '-r', '--format=%(objectsize):%(objectname):%(path)', 'HEAD')
    yield step('--no-replace-objects', 'grep', '--cached', '-n', '.')
    r.setup('update-index', '--assume-unchanged', 'dir/code')
    yield step('grep', '-n', 'replaced')
    r.setup('replace', new, 'HEAD^^:dir/code')
    yield step('grep', '-n', 'third', 'HEAD')
    yield step('grep', '--cached', '-n', 'third')


def blame_blob(r):
    blame_images(r)
    new = replace_code(r)
    yield from blame_history()
    yield step('log', '-L4,4:dir/code')
    # A clean worktree matches the logical ID before a content comparison.
    yield step('blame', '--porcelain', '--', 'dir/code')
    yield step('blame', '--contents', '-', 'HEAD', '--', 'dir/code', data=b'first\nchanged\nlast\n')
    r.setup('replace', new, 'HEAD^^:dir/code')
    yield from blame_history()


def blame_parent_blob(r):
    blame_images(r)
    r.setup('replace', 'HEAD^:dir/code', 'HEAD:dir/code')
    yield from blame_history()
    yield step('blame', '--reverse', 'HEAD^^..HEAD', '--', 'dir/code')


def blame_tree(r):
    blame_images(r)
    r.setup('replace', 'HEAD^{tree}', 'HEAD^^^{tree}')
    yield from blame_history()


def blame_subtree(r):
    blame_images(r)
    r.setup('replace', 'HEAD:dir', 'HEAD^^:dir')
    yield from blame_history()
    r.setup('replace', '-d', 'HEAD:dir')
    r.setup('replace', 'HEAD^:dir', 'HEAD:dir')
    yield from blame_history()


def blame_sources(r):
    blame_images(r)
    replace_code(r)
    r.setup('mv', 'dir/code', 'renamed')
    yield step('blame', '-sf', '--', 'renamed')
    r.setup('commit', '-qm', 'move')
    yield from blame_history('renamed')
    r.write('copy', b'second\nreplaced\nextra\n')
    r.setup('add', 'copy')
    yield step('blame', '-sf', '-C', '-C1', '--', 'copy')
    r.setup('commit', '-qm', 'copy')
    yield step('blame', '-sf', '-C', '-C1', 'HEAD', '--', 'copy')


def blame_similarity(r):
    blame_images(r)
    replace_code(r)
    # Only the replacement is similar enough to identify this rename.
    image = b'first\nsecond\nreplaced\nextra\nmore\n'
    r.setup('mv', 'dir/code', 'renamed')
    r.write('renamed', image)
    r.setup('add', 'renamed')
    yield step('blame', '-sf', '--', 'renamed')
    yield step('blame', '-s', '--contents', '-', 'HEAD', '--', 'renamed', data=image)
    r.setup('commit', '-qm', 'move and edit')
    yield step('blame', '--line-porcelain', 'HEAD', '--', 'renamed')
    yield step('blame', '-sf', '-C1', 'HEAD', '--', 'renamed')
    yield step('log', '-L2,3:renamed')


def blame_bare_ignore(r):
    blame_images(r)
    name = '.git-blame-ignore-revs'
    r.write(name, b'# none\n')
    r.setup('add', name)
    r.setup('commit', '-qm', 'ignore list')
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    r.setup('clone', '-q', '--bare', '--ref-format=' + refs, '.', '../bare')
    r.setup('-C', '../bare', 'remote', 'set-url', 'origin', '../repo')
    r.cwd = r.base / 'bare'
    ignored = r.setup('rev-parse', 'HEAD^')
    new = r.setup('hash-object', '-w', '--stdin', data=ignored).strip().decode()
    r.setup('replace', 'HEAD:' + name, new)
    yield step('blame', '--porcelain', 'HEAD', '--', 'dir/code')
    yield step('--no-replace-objects', 'blame', '--porcelain', 'HEAD', '--', 'dir/code')
    for flags in ((), ('--no-replace-objects',)):
        yield step(*flags, '-c', 'blame.markUnblamableLines=true', 'blame', '--line-porcelain', 'HEAD', '--', 'dir/code')
    r.cwd = r.root


def blame_contents(r):
    blame_images(r)
    image = b'first\nsecond\nthird\n'
    r.write('input', image)
    for rev in ('HEAD', 'HEAD^', 'HEAD^^', 'HEAD~3', 'HEAD^..HEAD'):
        yield step('blame', '-s', '--contents', '-', rev, '--', 'dir/code', data=image)
        yield step('blame', '-s', '--contents=input', rev, '--', 'dir/code')
    yield step('blame', '--porcelain', '--contents', 'input', 'HEAD^^', '--', 'dir/code')
    yield step('blame', '-s', '--contents', '-', '--reverse', 'HEAD', '--', 'dir/code', data=image)
    yield step('blame', '-s', '--contents', '-', 'HEAD', '--', 'missing', data=image)
    yield step('blame', '--contents', 'absent', 'HEAD', '--', 'dir/code')
    yield step('blame', '--contents', '.', 'HEAD', '--', 'dir/code')


def blame_contents_conversion(r):
    blame_images(r)
    image = b'first\r\nsecond\r\nthird\r\n'
    r.write('.gitattributes', b'dir/code text\ninput -text\n')
    r.write('input', image)
    for args in ((), ('HEAD^',), ('HEAD^^',)):
        yield step('blame', '-s', '--contents', '-', *args, '--', 'dir/code', data=image)
        yield step('blame', '-s', '--contents', 'input', *args, '--', 'dir/code')
    yield step('blame', '-s', '-L2,2', '--contents', '-', 'HEAD^^', '--', 'dir/code', data=image)
    r.write('.gitattributes', b'dir/code text filter=unconfigured\n')
    yield step('blame', '-s', '--contents', '-', 'HEAD^^', '--', 'dir/code', data=image)


def comparison_lines(r):
    comparison_merge(r)
    r.setup('replace', 'HEAD^^', 'topic')
    for args in ((), ('--parents',), ('--first-parent',)):
        yield step('log', '-L1,1:a', *args, 'HEAD')
    yield step('log', '--first-parent', '-p', 'HEAD', '--', 'a')


def comparison_paths(r):
    comparison_merge(r)
    for path in ('a', 'g', 'z', 'absent'):
        yield step('show', '--parents', '--format=%h:%p', 'HEAD', '--', path)
        yield step('show', '-s', '--parents', '--format=%h:%p', 'HEAD', '--', path)
        yield step('show', '--format=%h:%p', 'HEAD', '--', path)
        yield step('show', '-1', '--parents', '--oneline', 'HEAD', '--', path)
        yield step('log', '-1', '--parents', '--format=%h:%p', '--cc', 'HEAD', '--', path)
        yield step('log', '-g', '-1', '--parents', '--format=%h:%p', '--cc', 'HEAD', '--', path)
        yield step('log', '-1', '--parents', '--full-diff', '--cc', 'HEAD', '--', path)


def comparison_side_paths(r):
    from scenarios.patches import detection_commit
    seed(r)
    base = detection_commit(r, dict(a=b'one\n', b=b'one\n'))
    left = detection_commit(r, dict(a=b'one\n', b=b'left\n'), base)
    right = detection_commit(r, dict(a=b'right\n', b=b'one\n'), base)
    tip = detection_commit(r, dict(a=b'right\n', b=b'left\n'), left, right)
    r.setup('reset', '--hard', tip)
    # The merge matches a different parent for each path.
    for path in ('a', 'b', 'absent'):
        for args in ((), ('-m',), ('-m', '--parents'), ('--diff-merges=first-parent',),
                     ('--full-history', '--parents'), ('--first-parent',), ('-s',)):
            yield step('show', *args, 'HEAD', '--', path)
    yield step('show', '-m', '--parents', '--oneline', 'HEAD', '--', 'a')


def comparison_first_edges(r):
    comparison_merge(r)
    for path in ('a', 'g', 'z'):
        for cmd in ('log', 'show', 'rev-list'):
            yield step(cmd, '-1', '--first-parent', '--parents', '--format=%h:%p', 'HEAD', '--', path)
    yield step('log', '-1', '--parents', '-m', '-p', '--format=%h:%p', 'HEAD', '--', 'absent')
    yield step('log', '-1', '--parents', '--diff-merges=separate', '--format=%h:%p', 'HEAD', '--', 'absent')


def comparison_follow(r):
    comparison_merge(r)
    for args in ((), ('--first-parent',), ('--first-parent', '--stat'), ('--first-parent', '-p'),
                 ('--first-parent', '--no-diff-merges'), ('--diff-merges=first-parent',)):
        yield step('log', '--follow', '--format=%h', *args, 'HEAD', '--', 'a')
    yield step('log', '--follow=merges', '--first-parent', '--format=%h', 'HEAD', '--', 'a')


def comparison_follow_each(r):
    comparison_merge(r)
    r.setup('replace', 'HEAD^', 'topic')
    for args in (('-m', '--oneline'), ('-m', '-p'), ('--diff-merges=separate',),
                 ('-m', '--no-patch', '--oneline'), ('--follow=merges', '-m', '--format=%h')):
        yield step('log', '--follow', '-1', *args, 'HEAD', '--', 'a')


def comparison_follow_skip(r):
    checkout_marks(r)
    # The first skipped commit changes nothing; the earlier addition is still visible.
    for flag in ('--follow', '--follow=merges'):
        yield step('log', flag, '--skip=1', '-1', '--format=%h:%s', 'HEAD', '--', 'a')
    from scenarios.patches import detection_commit
    text = b'one\ntwo\nthree\n'
    base = detection_commit(r, dict(old=text))
    left = detection_commit(r, dict(old=text, other=b'left\n'), base)
    right = detection_commit(r, dict(new=text), base)
    merge = detection_commit(r, dict(new=text, other=b'left\n'), left, right)
    r.setup('reset', '--hard', merge)
    for args in (('--first-parent',), ('--first-parent', '--skip=1'), ('-m', '--skip=1'),
                 ('--follow=merges', '--first-parent', '--skip=1')):
        yield step('log', '--follow', '-p', '--format=%h', *args, 'HEAD', '--', 'new')


def reflog_tag_order(r):
    seed(r)
    # A hidden tag between commits must not delay its older, later-dated neighbor.
    for stamp, args in ((40, ('--create-reflog',)), (10, ('-f', '-m', 'middle')), (50, ('-f',))):
        r.env['GIT_COMMITTER_DATE'] = f'@17000000{stamp} +0000'
        r.setup('tag', *args, 'demo', 'HEAD')
    r.env['GIT_COMMITTER_DATE'] = '@1700000020 +0000'
    r.setup('tag', '--create-reflog', 'other', 'HEAD')
    for flags in ((), ('-2',), ('--skip=1',)):
        yield step('reflog', 'show', '--format=%gD:%gd:%s', *flags, 'demo', 'other')
        yield step('log', '-g', '--format=%gD:%s', *flags, '--all')


def signed_fixture(r, armor=b'PGP SIGNATURE'):
    seed(r)
    return sign_tip(r, armor)


def sign_tip(r, armor):
    raw = r.setup('cat-file', 'commit', 'HEAD')
    key = b'gpgsig-sha256' if r.algo == 'sha256' else b'gpgsig'
    header = b'\n' + key + b' -----BEGIN ' + armor + b'-----\n fixture\n -----END ' + armor + b'-----\n\n'
    data = raw.replace(b'\n\n', header, 1)
    signed = r.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=data).strip().decode()
    r.write('verify', b'''#!/bin/sh
cat >/dev/null
echo check >>calls
echo '[GNUPG:] NEWSIG'
echo '[GNUPG:] GOODSIG ABC Signer'
echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 DEF'
echo '[GNUPG:] TRUST_FULLY'
echo diagnostic >&2
''').chmod(0o755)
    r.setup('config', 'gpg.program' if armor == b'PGP SIGNATURE' else 'gpg.x509.program', './verify')
    return signed


def signature_capture(r, armor):
    signed = signed_fixture(r, armor)
    fmt = '--format=%G? %GT %GK %GS %GF %GP%n%GG%GG'
    for cmd in (('log', '-1'), ('show', '-s')):
        yield step(*cmd, fmt, signed)
        yield step('hash-object', 'calls')
        yield step(*cmd, '--format=%G? %GK', signed)
        yield step('hash-object', 'calls')
    yield step('log', '-1', fmt, 'HEAD')
    yield step('hash-object', 'calls')


def signature_pgp_capture(r):
    yield from signature_capture(r, b'PGP SIGNATURE')


def signature_x509_capture(r):
    yield from signature_capture(r, b'SIGNED MESSAGE')


def signature_escape(r):
    signed = signed_fixture(r)
    r.write('calls', b'')
    for fmt in ('%%G?', '%%GG %%GS', '%x25G?', '%%%G?', '%%%%GK', '%G?%%GG'):
        yield step('log', '-1', '--format=' + fmt, signed)
        yield step('hash-object', 'calls')
    yield step('show', '-s', '--format=%%GG', signed)
    yield step('hash-object', 'calls')


def signature_modifiers(r):
    signed = signed_fixture(r)
    for fmt in ('%+G?', '% GG', '%-GT', '%+GS % GF % GK % GP', '%<(12)%+GS'):
        yield step('show', '-s', '--format=' + fmt, signed)
        yield step('hash-object', 'calls')


def signature_revisions(r):
    signed = signed_fixture(r)
    r.write('calls', b'')
    for flags in (('--show-signature',), ('--show-signature', '--format=%s'), ('--format=%GG%GG',),
                  ('--format=%G? %GT %GK %GS %GF %GP',), ('--no-show-signature', '--format=%+G?'),
                  ('--no-commit-header', '--format=%GG'), ('--format=%G?', '--grep=absent')):
        yield step('rev-list', '-1', *flags, signed)
        yield step('hash-object', 'calls')


def signature_reflogs(r):
    signed = signed_fixture(r)
    r.setup('update-ref', '-m', 'signed', 'refs/heads/main', signed)
    r.write('calls', b'')
    for cmd in (('log', '-g'), ('reflog', 'show'), ('rev-list', '--walk-reflogs')):
        for fmt in ('%%G?%gd%%GG', '%G?%gD%GG%GS', '%+G?%gD%-GT % GG %GK', '%GG%gs%GG'):
            yield step(*cmd, '-1', '--format=' + fmt, 'HEAD')
            yield step('hash-object', 'calls')


def signature_quiet(r):
    signed = signed_fixture(r)
    r.setup('update-ref', '-m', 'signed', 'refs/heads/main', signed)
    r.write('calls', b'')
    for cmd in (('rev-list', '--walk-reflogs'), ('log', '-g'), ('reflog', 'show')):
        for flags in (('--quiet',), ('--quiet', '--no-quiet')):
            yield step(*cmd, '-1', *flags, '--format=%G?', 'HEAD')
            yield step('hash-object', 'calls')
    yield step('rev-list', '--walk-reflogs', '--quiet', '--count', 'HEAD')
    yield step('log', '-g', '-1', '-q', '--format=%GG', 'HEAD')


def signature_reports(r):
    signed = signed_fixture(r)
    r.setup('update-ref', '-m', 'signed', 'refs/heads/main', signed)
    r.write('calls', b'')
    for cmd in (('log', '-g'), ('reflog', 'show'), ('rev-list', '--walk-reflogs')):
        for fmt in ('--oneline', '--pretty=short', '--format=%s'):
            yield step(*cmd, '-1', '--show-signature', fmt, 'HEAD')
            yield step('hash-object', 'calls')
    yield step('-c', 'log.showSignature=true', 'log', '-g', '-1', '--format=%s', 'HEAD')
    yield step('-c', 'log.showSignature=true', 'log', '-g', '-1', '--no-show-signature', '--format=%s', 'HEAD')
    yield step('hash-object', 'calls')


def count_verifications(r):
    r.write('calls', b'')
    r.write('verify', b'''#!/bin/sh
cat >/dev/null
echo check >>calls
wc -l <calls >&2
''').chmod(0o755)


def signature_report_order(r):
    signed = signed_fixture(r)
    r.setup('update-ref', '-m', 'signed', 'refs/heads/main', signed)
    count_verifications(r)
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '-1', '--show-signature', '--format=%GG:%GG', 'HEAD')
        yield step('hash-object', 'calls')


def signature_unavailable(r):
    signed = signed_fixture(r)
    for program in ('false', 'true', 'absent-verifier', './missing'):
        yield step('-c', 'gpg.program=' + program, 'log', '-1', '--show-signature', '--format=%s', signed)
        yield step('-c', 'gpg.program=' + program, 'show', '-s', '--format=%G? %GT %GG', signed)


def signature_grades(r):
    signed = signed_fixture(r)
    r.setup('update-ref', '-m', 'signed', 'refs/heads/main', signed)
    for trust in ('', 'NEVER', 'UNDEFINED', 'MARGINAL', 'FULLY', 'ULTIMATE', 'UNKNOWN'):
        script = b'''#!/bin/sh
cat >/dev/null
echo '[GNUPG:] GOODSIG ABC Signer'
echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 DEF'
echo diagnostic >&2
'''
        if trust:
            script += f"echo '[GNUPG:] TRUST_{trust} 0 pgp'\n".encode()
        r.write('verify', script).chmod(0o755)
        yield step('log', '-1', '--format=%G? %GT %GS %GK %GF %GP %GG')
        yield step('refs', 'list', '--format=%(signature:grade) %(signature:trustlevel) %(signature:signer)',
                   'refs/heads/main')


def signature_listing(r):
    signed = signed_fixture(r)
    r.setup('update-ref', 'refs/heads/main', signed)
    r.write('calls', b'')
    r.write('silent', b'''#!/bin/sh
cat >/dev/null
echo check >>calls
echo diagnostic >&2
exit 1
''').chmod(0o755)
    for program in ('./silent', 'absent-verifier', './missing'):
        for fmt in ('%(signature:grade)|%(signature:trustlevel)', '%(signature:grade)|%(signature)|%(signature:key)'):
            yield step('-c', 'gpg.program=' + program, 'refs', 'list', '--format=' + fmt, 'refs/heads/main')
            yield step('hash-object', 'calls')


def signature_ssh_config(r):
    signed = signed_fixture(r, b'SSH SIGNATURE')
    r.setup('config', 'gpg.ssh.program', './verify')
    r.write('calls', b'')
    yield step('log', '-1', '--show-signature', '--format=%s', signed)
    yield step('show', '-s', '--format=%G? %GT %GG', signed)
    r.setup('update-ref', 'refs/heads/main', signed)
    yield step('refs', 'list', '--format=%(signature:grade)|%(signature)', 'refs/heads/main')
    yield step('hash-object', 'calls')


def signature_invalid(r, armor):
    signed = signed_fixture(r)
    raw = r.setup('cat-file', 'commit', signed)
    identity = next(line for line in raw.splitlines() if line.startswith(b'committer '))
    r.write('calls', b'')
    if armor:
        variants = (raw.replace(b'PGP SIGNATURE', b'UNKNOWN'),
                    raw.replace(b'-----BEGIN PGP SIGNATURE-----', b'bad\n -----BEGIN PGP SIGNATURE-----'))
    else:
        variants = (raw.replace(identity, b'committer invalid'), raw.replace(identity + b'\n', b''),
                    raw.replace(identity, b'committer Test <test@example.org>'))
    for data in variants:
        oid = r.setup('hash-object', '--literally', '-w', '-t', 'commit', '--stdin', data=data).strip().decode()
        try:
            yield step('log', '-1', '--format=%G? %GT %GG', oid)
            yield step('show', '-s', '--show-signature', '--format=%s', oid)
            yield step('rev-list', '-1', '--format=%G?', oid)
            yield step('hash-object', 'calls')
        finally:
            (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()


def signature_bad_armor(r):
    yield from signature_invalid(r, True)


def signature_identity(r):
    yield from signature_invalid(r, False)


def signed_history(r):
    signed = signed_fixture(r)
    r.setup('update-ref', '-m', 'signed', 'refs/heads/main', signed)
    r.setup('commit', '--allow-empty', '-qm', 'after')
    r.write('calls', b'')


def signature_lazy(r):
    signed_history(r)
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        for limit in ('-0', '-1'):
            yield step('-c', 'gpg.minTrustLevel=invalid', *cmd, limit, '--show-signature', '--format=%G? %s', 'HEAD')
    yield step('hash-object', 'calls')


def signature_filtered(r):
    signed_history(r)
    config = ('-c', 'log.showSignature=true', '-c', 'gpg.minTrustLevel=invalid')
    yield step(*config, 'log', '--grep=after', '--format=%G? %s', 'HEAD')
    yield step(*config, 'log', '-g', '--grep-reflog=after', '--format=%G? %gD', 'HEAD')
    yield step(*config, 'reflog', 'show', '--oneline', 'HEAD')
    yield step(*config, 'log', '--no-show-signature', '--format=%%G?', 'HEAD')
    yield step('hash-object', 'calls')


def signature_prefix(r):
    signed_history(r)
    for fmt in ('medium', 'oneline', 'reference', 'format:%s', 'email'):
        yield step('-c', 'gpg.minTrustLevel=invalid', 'log', '-2', '--show-signature', '--format=' + fmt)
    yield step('hash-object', 'calls')


def signature_reflog_prefix(r):
    signed_history(r)
    for fmt in ('short', 'fuller', 'raw', 'format:%gD', 'email'):
        yield step('-c', 'gpg.minTrustLevel=invalid', 'log', '-g', '-2', '--show-signature', '--format=' + fmt)
    yield step('hash-object', 'calls')


def signature_separator(r):
    signed_history(r)
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        yield step('-c', 'gpg.minTrustLevel=invalid', *cmd, '-2', '--pretty=format:%s:%G?', 'HEAD')
    yield step('hash-object', 'calls')


def signature_reflog_headers(r):
    signed_history(r)
    for fmt in ('full', 'fuller', 'raw'):
        yield step('log', '-g', '--show-signature', '--format=' + fmt, 'HEAD')
        yield step('reflog', 'show', '--show-signature', '--format=' + fmt, 'HEAD')
    yield step('reflog', 'show', '--format=raw', '--abbrev-commit', 'HEAD')
    yield step('hash-object', 'calls')


def signature_reflog_mail(r):
    signed_history(r)
    for fmt in ('email', 'mboxrd'):
        yield step('log', '-g', '--show-signature', '--format=' + fmt, 'HEAD')
        yield step('reflog', 'show', '--show-signature', '--format=' + fmt, '-p', '--stat', 'HEAD')
    yield step('hash-object', 'calls')


def grouped_logs(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('branch', 'd/topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for name in ('tags/lite', 'tags/d/mark', 'remotes/origin/main', 'remotes/up/test', 'custom/one'):
        r.setup('update-ref', '--create-reflog', '-m', 'start', 'refs/' + name, 'HEAD^')
        r.setup('update-ref', '-m', 'change', 'refs/' + name, 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    r.setup('tag', '--create-reflog', '-m', 'body', 'annotated')
    r.setup('tag', 'empty')


def walk_groups(*groups):
    for args in groups:
        yield step('log', '-g', '--format=%gD|%gd|%gs|%s', *args)
        yield step('reflog', 'show', '--format=%gD:%H', *args)
        yield step('rev-list', '-g', '--count', *args)


def reflog_namespaces(r):
    grouped_logs(r)
    yield from walk_groups(('--tags',), ('--tags=d',), ('--remotes',), ('--remotes=origin',),
                           ('--glob=custom',), ('--glob=refs/tags/*',))


def reflog_mixed_tips(r):
    grouped_logs(r)
    yield from walk_groups(('HEAD', '--branches'), ('--branches', 'HEAD'), ('main@{1}', '--all'),
                           ('--tags', 'main', '--remotes'), ('--branches=d', 'HEAD@{1}', '--branches'))


def reflog_repeated_groups(r):
    grouped_logs(r)
    yield from walk_groups(('--branches', '--branches'), ('--tags', '--glob=tags', '--skip=1', '-4'),
                           ('--glob=heads', '--branches'), ('--branches', '--all'))


def reflog_exclusions(r):
    grouped_logs(r)
    yield from walk_groups(('--exclude=main', '--branches', '--branches'), ('--exclude=origin/HEAD', '--remotes'),
                           ('--exclude=d/*', '--tags'), ('--exclude=refs/tags/*', '--all'), ('--exclude=HEAD', '--all'))


def reflog_hidden(r):
    grouped_logs(r)
    r.setup('config', 'uploadpack.hideRefs', 'refs/tags')
    r.setup('config', '--add', 'uploadpack.hideRefs', '!refs/tags/d')
    yield from walk_groups(('--exclude-hidden=uploadpack', '--glob=tags'), ('--exclude-hidden=uploadpack', '--all'),
                           ('--exclude-hidden=fetch', '--branches'), ('--exclude-hidden=receive', '--tags=d'))


def reflog_single_worktree(r):
    seed(r)
    r.setup('worktree', 'add', '--detach', '-q', '../linked')
    r.setup('-C', '../linked', 'commit', '--allow-empty', '-qm', 'other')
    yield from walk_groups(('--single-worktree', '--all'), ('--all', '--single-worktree', '--all'),
                           ('--exclude=worktrees/linked/HEAD', '--all'))
    yield step('-C', '../linked', 'log', '-g', '--single-worktree', '--all', '--format=%gD:%s')


def reflog_group_aliases(r):
    grouped_logs(r)
    r.setup('branch', 'lite', 'HEAD^')
    r.setup('branch', 'origin/main', 'HEAD^')
    yield from walk_groups(('--tags', '--branches'), ('--remotes', '--tags'), ('--glob=tags', '--tags'))


def reflog_empty_groups(r):
    grouped_logs(r)
    yield from walk_groups(('--tags=absent',), ('--tags=empty*',), ('--tags=annotated*',),
                           ('--glob=none',), ('--exclude=*', '--all'))


def reflog_negative(r):
    grouped_logs(r)
    yield from walk_groups(('--not', 'HEAD'), ('^main',), ('--not', '^main'), ('--not', '--tags'),
                           ('--not', '--tags=annotated*'), ('--not', '--not', '--remotes'))


def reflog_glob_operand(r):
    grouped_logs(r)
    yield from walk_groups(('--glob', 'tags'), ('--glob', '--graph'), ('--glob', '--all'), ('--glob',))
    yield step('log', '-g', '--graph', '--no-graph', '--format=%gd', 'HEAD')
    yield step('log', '-g', '--graph', 'HEAD')
    yield step('rev-list', '-g', '--graph', 'HEAD')
    yield step('reflog', 'show', '--graph', '--no-graph', 'HEAD')


def reflog_alias_selectors(r):
    grouped_logs(r)
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/main')
    r.setup('reflog', 'expire', '--expire=all', 'refs/heads/alias')
    for ref in ('alias', 'alias@{0}', 'alias@{1}', 'main@{10}', '@{10}', 'origin@{10}'):
        yield step('log', '-g', '--format=%gd|%gD|%s', ref)


def reflog_short_names(r):
    seed(r)
    r.setup('update-ref', '--create-reflog', 'refs/tags/main', 'HEAD')
    r.setup('update-ref', '--create-reflog', 'refs/other/topic', 'HEAD')
    for name in ('refs/heads/main', 'heads/main', 'refs/tags/main', 'tags/main', 'refs/other/topic', '--all', '--branches'):
        yield step('log', '-g', '--format=%gD|%gd|%gd', name)


def reflog_remote_names(r):
    seed(r)
    r.setup('update-ref', '-m', 'entry', 'refs/remotes/origin/main', 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    for name in ('origin', 'origin@{0}', 'origin/HEAD', 'origin/main', 'remotes/origin/main', 'refs/remotes/origin/HEAD'):
        yield step('reflog', 'show', '--format=%gD|%gd:%gs', name)
    r.setup('branch', 'origin/main')
    yield step('log', '-g', '--format=%gD|%gd', 'refs/remotes/origin/main')


def formatted_log(r):
    signed = signed_fixture(r)
    r.write('.mailmap', b'Writer <writer@example.org> <test@example.org>\n')
    r.write('calls', b'')
    r.setup('update-ref', '-m', 'literal %G? %gD %n', 'refs/heads/main', signed)


def reflog_mapped(r):
    formatted_log(r)
    fmt = '--format=%gn|%gN|%ge|%gE|%aN|%cE|%aL|%cL'
    for cmd in (('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, fmt, 'HEAD')
        yield step(*cmd, '--no-use-mailmap', fmt, 'HEAD')
        yield step(*cmd, '--no-mailmap', '--format=medium', 'HEAD')
        yield step(*cmd, '--use-mailmap', '--format=fuller', 'HEAD')


def reflog_modifiers(r):
    formatted_log(r)
    for fmt in ('%+gs% gn% gE%n%-gN', '%gD%+gE%+cE%+aL', '%%gN|%%%ge|%gX|%gL', '%gd%n%-b% gs'):
        yield step('log', '-g', '--format=' + fmt, 'HEAD')
    yield step('hash-object', 'calls')


def reflog_layout(r):
    formatted_log(r)
    for fmt in ('%<(9,trunc)%gs|%>(13)%gd|%s', '%w(20,2,3)%gs %s %gn %ge %gD',
                '%h %<|(22)%gd %gN', '%gD%w(14,4,4)%gs %aN %s %gE %h'):
        yield step('reflog', 'show', '--format=' + fmt, 'HEAD')
    yield step('hash-object', 'calls')


def reflog_values(r):
    formatted_log(r)
    for fmt in ('%gs %gD %%GG %s', '%gd|%gN|%gs|%+GG|%gD|%GG', '%gD|%gE|%gs|%G?%x00%GG'):
        yield step('log', '-g', '--format=' + fmt, 'HEAD')
        yield step('hash-object', 'calls')


def reflog_reference(r):
    seed(r)
    for cmd in (('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '--format=reference', '--date=iso', 'HEAD')
        yield step(*cmd, '--format=reference', '--color=always', 'HEAD')
        yield step(*cmd, '--oneline', '--color=always', 'HEAD')


def decorated_log(r):
    seed(r)
    r.setup('tag', 'v1')
    r.setup('update-ref', 'refs/custom/test', 'HEAD')


def reflog_labels(r):
    decorated_log(r)
    for cmd in (('log', '-g'), ('reflog', 'show'), ('rev-list', '-g')):
        yield step(*cmd, '--format=%gD|%gd|%D|%d|%m|%S', 'HEAD')
        yield step(*cmd, '--format=%gd %(decorate:prefix=[,suffix=])', 'HEAD')


def pretty_label_colours(r):
    decorated_log(r)
    for cmd in (('log',), ('log', '-g'), ('rev-list', '-g')):
        for fmt in ('%D|%gd %C(auto)%h%d', '%C(auto)%d%Creset%d', '%C(red)%gd%Creset %C(auto)%h%D'):
            yield step(*cmd, '--color=always', '--format=' + fmt, 'HEAD')


def pretty_notes_fields(r):
    seed(r)
    r.setup('notes', 'add', '-m', 'annotation')
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '--format=%+N|%-N|% N', 'HEAD')
        yield step(*cmd, '--format=%gd:%N|%%N|%s', 'HEAD')
        yield step(*cmd, '--no-notes', '--format=%gD|%N|%+N', 'HEAD')


def note_fanout(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip()
    data = b'commit refs/notes/commits\ncommitter A <a@example.org> 1234 +0000\ndata 1\nx\n'
    for path, text in ((oid, b'last'), (oid[:2] + b'/' + oid[2:], b'first')):
        data += b'M 100644 inline ' + path + b'\ndata <<END\n' + text + b'\nEND\n'
    r.setup('fast-import', '--quiet', data=data + b'\n')


def reflog_notes_fanout(r):
    note_fanout(r)
    for fmt in ('%%N', '%+N'):
        yield step('log', '-g', '--format=%gD|' + fmt, 'HEAD')
        yield step('cat-file', '--batch-all-objects', '--batch-check=%(objectname)')


def notes_repeated(r):
    note_fanout(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    for cmd in (('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '--grep=^last$', '--format=%gd|%N', 'HEAD')
        yield step('cat-file', '--batch-all-objects', '--batch-check=%(objectname)')


def display_notes(r):
    seed(r)
    for ref, text in [('commits', 'primary'), ('extra', 'second'), ('more/detail', 'third')]:
        r.setup('notes', '--ref=' + ref, 'add', '-m', text)
    r.setup('config', 'notes.displayRef', 'refs/notes/more/*')


def notes_reset(r):
    display_notes(r)
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        for flag in ('--show-notes=extra', '--notes=extra'):
            yield step(*cmd, '--format=%N', '--notes=more/detail', '--no-notes', flag, 'HEAD')


def notes_standard(r):
    display_notes(r)
    for flags in [('--no-standard-notes',), ('--standard-notes',), ('--notes', '--no-standard-notes'),
                  ('--no-standard-notes', '--show-notes-by-default'), ('--no-notes', '--show-notes-by-default')]:
        yield step('log', '--format=%N|%+N', *flags, 'HEAD')
        yield step('log', '-g', '--format=%N|%+N', *flags, 'HEAD')


def notes_patterns(r):
    display_notes(r)
    for cmd in (('log', '-g'), ('reflog', 'show')):
        for flags in [('--notes=more/*',), ('--notes=*', '--notes', '--notes=extra'),
                      ('--no-standard-notes', '--show-notes=extra'), ('--notes=notes/extra', '--notes=refs/notes/extra')]:
            yield step(*cmd, '--format=medium', *flags, 'HEAD')


def notes_config(r):
    display_notes(r)
    r.setup('config', '--unset-all', 'notes.displayRef')
    for ref in ('notes/extra', 'notes/*', 'notes/commits', 'refs/notes/extra^0', 'missing', ''):
        yield step('-c', 'notes.displayRef=' + ref, 'log', '-g', '--notes', 'HEAD')
    yield step('-c', 'notes.displayRef', 'log', '-0', '--notes')
    yield step('-c', 'notes.displayRef', 'log', '--notes=extra', '--format=%N', 'HEAD')


def notes_unknown(r):
    seed(r)
    for cmd in (('log',), ('reflog', 'show')):
        for name in ('absent', '', 'absent*'):
            yield step(*cmd, '--format=%s|%N', '--notes=' + name, 'HEAD')


def notes_implicit(r):
    display_notes(r)
    for cmd in (('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, 'HEAD')
        for flags in [(), ('--pretty=medium',), ('--no-notes',), ('--notes=extra',)]:
            yield step(*cmd, '--grep=third', *flags, 'HEAD')


def notes_search(r):
    display_notes(r)
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        for pattern in ('^primary$', '^    primary', 'Notes:', '^third$'):
            yield step(*cmd, '--format=%s', '--notes', '--grep=' + pattern, 'HEAD')
        yield step(*cmd, '--format=%s', '--notes=extra', '--grep=first', '--grep=second', '--all-match', 'HEAD')


def notes_bytes(r):
    seed(r)
    for data in [b'one   \n \ntwo\t\n\n', b'\n', b'a\0b\nc\n', b'no newline']:
        blob = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
        r.setup('notes', 'add', '-f', '-C', blob)
        yield step('log', '--format=medium', '--notes', 'HEAD')
        yield step('log', '-g', '--format=%N', 'HEAD')
        yield step('reflog', 'show', '--format=email', '--notes', 'HEAD')


def notes_encoding(r):
    seed(r)
    r.setup('notes', 'add', '-m', 'caf\u00e9')
    for cmd in (('log',), ('show', '-s'), ('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '--encoding=ISO-8859-1', '--format=%N', 'HEAD')
        yield step(*cmd, '--encoding', 'ascii', '--format=medium', '--notes', 'HEAD')
        yield step('-c', 'i18n.logOutputEncoding=ISO-8859-1', *cmd, '--notes', '--format=raw', 'HEAD')


def pretty_notes_mail(r):
    seed(r)
    r.setup('notes', 'add', '-m', 'annotation')
    for cmd in (('log',), ('log', '-g'), ('reflog', 'show')):
        for fmt in ('email', 'mboxrd'):
            yield step(*cmd, '--notes', '--format=' + fmt, '--stat', '-p', 'HEAD')
    yield step('reflog', 'show', '--notes', '--format=raw', 'HEAD')


def pretty_unknown_fields(r):
    formatted_log(r)
    for cmd in (('log',), ('reflog', 'show'), ('rev-list', '-g')):
        yield step(*cmd, '--format=%+q|%+gL|%+GZ|%+S|%+', 'HEAD')
        yield step('hash-object', 'calls')


def revision_pretty_fields(r):
    formatted_log(r)
    r.setup('tag', 'v1')
    r.setup('update-ref', 'refs/custom/test', 'HEAD')
    for fmt in ('%cN|%aE|%aL|%cL', '%D|%d|%gd|%S|%N', '%+N|%-N|% N', '%C(auto)%h%d %gN'):
        yield step('rev-list', '--color=always', '--format=' + fmt, 'HEAD')
        yield step('rev-list', '--walk-reflogs', '--format=' + fmt, 'HEAD')


def reflog_formats(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('rev-list', '-g', '--format=%h %gd:%gs %s', '--parents', 'HEAD')
    yield step('rev-list', '-g', '--pretty=format:%H%x00%an', '--no-commit-header', 'HEAD')
    yield step('rev-list', '--walk-reflogs', '--oneline', 'HEAD')
    yield step('rev-list', '-g', '--format=%C(red)%h%Creset %s', '--color=always', 'HEAD')


def history_options(r):
    r.env['GIT_TEST_DATE_NOW'] = '1700049600'
    seed(r)
    r.setup('tag', '-a', 'version', '-m', 'version')
    r.write('a', b'first\nsecond\n')
    r.setup('commit', '-qam', 'café')
    yield step('grep', '-c', 'first', 'version', 'HEAD')
    yield step('last-modified', '--foo')
    yield step('log', '--cc', '--stat', '-1')
    yield step('log', '--cc', '--stat', '-p', '-1')
    yield step('rev-parse', '--since=last.friday')
    yield step('log', '-P', '--encoding=ISO-8859-1', '--format=%s', '--grep=.*caf()')


def bisect_mailmap(r):
    r.env.update(GIT_AUTHOR_NAME='Alias', GIT_AUTHOR_EMAIL='old@example.org')
    r.write('.mailmap', b'Mapped <new@example.org> Alias <old@example.org>\n')
    r.setup('add', '.mailmap')
    seed(r)
    r.write('marker', b'changed\n')
    r.setup('add', 'marker')
    r.setup('commit', '-qm', 'change')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    r.setup('bisect', 'start', 'main', 'main~2')
    yield step('bisect', 'run', 'sh', '-c', 'test ! -f marker')


def object_history(r):
    seed(r)
    r.write('dir/file', b'earlier\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'directory')
    r.write('a', b'later\n')
    r.setup('commit', '-qam', 'replacement')


def object_union(r):
    object_history(r)
    a, b = '--find-object=HEAD:a', '--find-object=HEAD:dir/file'
    for args in [(a, b), (b, a, b), (a, b, '--reverse'), (a, b, '--skip=1', '-1'), (a, b, '--', 'a')]:
        yield step('log', '--format=%s', '--name-status', *args)
    yield step('log', '-p', b, a)


def object_heading(r):
    object_history(r)
    for args in [('--summary',), ('--dirstat',), ('--no-patch',), ()]:
        yield step('log', '-1', '--format=%s', '--find-object=HEAD:a', *args)
    yield step('show', '--format=%s', '--summary', '-Slater')
    yield step('log', '--format=%s', '--summary', '--line-prefix=X', '-Slater')


def object_operands(r):
    object_history(r)
    yield step('log', '--format=%s', '--find-object', 'HEAD:a', '--find-object', 'HEAD:dir/file')
    yield step('log', '--name-only', '-t', '--find-object', 'HEAD:dir', '--find-object=HEAD:a')
    yield step('log', '--format=%s', '-S', '-g')
    yield step('log', '--format=%s', '-G', '--walk-reflogs')
    yield step('log', '--format=%s', '--', '--find-object=missing')


def object_errors(r):
    seed(r)
    for args in [('--find-object=missing', '--find-object=HEAD:a'), ('--find-object', 'missing'),
                 ('--find-object',), ('--find-object=',), ('--find-object', '-g'),
                 ('--pickaxe-all', '--find-object=HEAD:a'), ('--find-object=HEAD:a', '-Gfirst'),
                 ('-Sfirst', '--find-object', 'HEAD:a')]:
        yield step('log', *args)


def object_show(r):
    object_history(r)
    for args in [('--find-object=HEAD:dir/file',), ('--find-object', 'HEAD:a'), ('-Slater',), ('-Gabsent',),
                 ('--name-only', '-G', 'later'), ('-s', '-Sabsent'), ('--diff-filter=A',)]:
        yield step('show', '--format=%s', *args)


def prefix_history(r):
    seed(r)
    r.setup('branch', 'side')
    r.write('left', b'left\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'left')
    r.setup('switch', '-q', 'side')
    r.write('right', b'right\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'right')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '--no-commit', 'side')
    r.write('both', b'both\n')
    r.write('line\nbreak', b'newline\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'merge')


def object_merges(r):
    prefix_history(r)
    for flags in [('--cc',), ('--first-parent',), ('-m',), ('-m', '-s')]:
        yield step('show', *flags, '--find-object=HEAD:left', '--find-object', 'HEAD:right')
    yield step('show', '--cc', '--find-object=HEAD:both')
    yield step('log', '-m', '--format=%s', '--find-object=HEAD:both', '-1')
    yield step('log', '-m', '--name-only', '--format=%s', '-Sboth')


def signature_merge_parents(r):
    prefix_history(r)
    signed = sign_tip(r, b'PGP SIGNATURE')
    count_verifications(r)
    for status in ('M', 'A'):
        for cmd in ('log', 'show'):
            yield step(cmd, '-1', '-m', '--diff-filter=' + status, '--name-status', '--show-signature',
                       '--format=%s:%GG%GG', signed)
            yield step('hash-object', 'calls')


def merge_formats(r, *options):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    for command in ('log', 'show'):
        for args in options:
            yield step(command, '-1', '--format=%s', *args, 'HEAD')


def remerge_formats(r):
    yield from merge_formats(r, ('--remerge-diff', '--stat'), ('--remerge-diff', '--raw'),
                             ('--stat', '--remerge-diff'), ('--remerge-diff', '--numstat'),
                             ('--remerge-diff', '--raw', '-p'), ('--stat', '-p', '--remerge-diff'))


def first_parent_formats(r):
    yield from merge_formats(r, ('--dd', '--stat'), ('--raw', '--dd'), ('--dd', '--shortstat'),
                             ('--dd', '--summary'), ('--dd', '--stat', '-p'), ('--dd',))


def merge_mode_order(r):
    yield from merge_formats(r, ('--dd', '--diff-merges=r'), ('--remerge-diff', '-m'),
                             ('-m', '--diff-merges=r'), ('--cc', '--remerge-diff', '--stat'))
    for args in (('--dd', '--diff-merges=r'), ('-c', '--diff-merges=off'), ('--cc', '--diff-merges=m'),
                 ('--remerge-diff', '--no-diff-merges'), ('--remerge-diff', '-m', '-p')):
        yield step('log', '-1', '--format=%s', *args, 'HEAD^')


def merge_mode_values(r):
    yield from merge_formats(r, ('--diff-merges', 'remerge', '--stat'), ('--diff-merges', 'first-parent', '--raw'),
                             ('--diff-merges', 'cc'), ('--diff-merges', 'off'))
    for args in (('--diff-merges',), ('--diff-merges', '--'), ('--diff-merges', '-g'), ('--diff-merges=bad',)):
        yield step('log', '-1', *args)
    yield step('-c', 'log.diffMerges=first-parent', 'show', '--diff-merges=m', '--stat', 'HEAD')


def merge_status_combined(r):
    prefix_history(r)
    for cmd in ('show', 'log'):
        for flags in (('--name-status',), ('--raw',), ('--stat', '-p'), ('-p',)):
            yield step(cmd, '-1', '--format=%s', '--cc', '--diff-filter=A', *flags, 'HEAD')
        yield step(cmd, '-1', '--format=%s', '-c', '--diff-filter=D', '--name-only', 'HEAD')


def merge_status_parents(r):
    prefix_history(r)
    for mode in ('--first-parent', '--diff-merges=first-parent', '--diff-merges=separate'):
        yield step('log', '-1', '--format=%s', mode, '--diff-filter=A', '--name-status', 'HEAD')
        yield step('show', '--format=%s', mode, '--diff-filter=D', '-R', '-p', 'HEAD')
        yield step('log', '--format=%s', mode, '--diff-filter=M', '--raw', 'HEAD')


def merge_status_implicit(r):
    prefix_history(r)
    for mode in ('first-parent', 'separate', 'combined'):
        yield step('log', '--format=%s', '--diff-merges=' + mode, '--diff-filter=A', 'HEAD')
        yield step('log', '--format=%s', '--diff-merges=' + mode, '-Gboth', 'HEAD')
        yield step('log', '--format=%s', '--diff-merges=' + mode, '--diff-filter=A', '-s', 'HEAD')


def prefix_combined(r):
    prefix_history(r)
    for flags in [(), ('--stat',), ('--name-only',), ('--name-status', '-z'), ('--numstat', '-z')]:
        yield step('show', '--format=', '--cc', '--line-prefix=X', *flags)
    yield step('log', '-1', '--cc', '--format=%s', '--line-prefix=X', '--numstat', '-z')


def prefix_records(r):
    prefix_history(r)
    for flag in ['--numstat', '--raw', '--name-only', '--name-status']:
        yield step('show', '--first-parent', '--line-prefix', 'row: ', '--format=', flag, '-z')
        yield step('log', '--first-parent', '--line-prefix=X', '--format=%s', '-2', flag, '-z')
    yield step('log', '-2', '--first-parent', '--line-prefix=X', '--numstat', '-z')
    yield step('log', '-1', '--format=%s', '--line-prefix', '-g')
    yield step('show', '--line-prefix')
    yield step('show', '-s', '--format=', '--line-prefix=X')
    yield step('show', '--line-prefix=X', '--format=', 'HEAD^')


def decoration_history(r):
    seed(r)
    for i in range(3):
        r.write('a', f'step {i}\n'.encode())
        r.setup('commit', '-qam', f'step {i}')
    r.setup('branch', 'topic', 'HEAD^')
    r.setup('tag', '-am', 'release', 'release')
    r.setup('tag', 'light', 'HEAD^')
    r.setup('update-ref', 'refs/extra/other', 'HEAD')
    r.setup('update-ref', 'refs/extra/previous', 'HEAD^')
    r.setup('update-ref', 'refs/extra/outside', 'HEAD~2')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')


def decoration_covers(r):
    decoration_history(r)
    for fmt in ('%D %s', 'log:%d', '%(decorate:prefix=[,suffix=],separator=|,pointer=->,tag=T:)'):
        yield step('format-patch', '--stdout', '--commit-list-format=' + fmt, '-2')
    yield step('-c', 'log.excludeDecoration=refs/extra/*', '-c', 'log.decorate=full',
               'format-patch', '--stdout', '--commit-list-format=%D', '-2')
    yield step('format-patch', '--stdout', '--commit-list-format=%D', '--skip=1', '-1')
    yield step('log', '-3', '--format=%D')


def decoration_tags(r, packed):
    decoration_history(r)
    r.setup('tag', '-am', 'previous', 'previous', 'HEAD^')
    r.setup('update-ref', 'refs/extra/alias', 'previous')
    r.setup('update-ref', 'refs/remotes/upstream/latest', 'release')
    r.setup('symbolic-ref', 'refs/extra/symbolic', 'refs/tags/release')
    if packed:
        r.setup('pack-refs', '--all')
    yield step('log', '-3', '--format=%D')
    yield step('show', '-s', '--decorate=full', '--format=%d')
    yield step('log', '-3', '--clear-decorations', '--format=%D')
    yield step('log', '-3', '--decorate-refs=extra', '--format=%(decorate:tag=T:,separator=|)')
    yield step('log', '-3', '--decorate-refs-exclude=HEAD', '--format=%D')
    yield step('format-patch', '--stdout', '--commit-list-format=%D', '-2')
    yield step('switch', '--detach', '-q')
    yield step('log', '-2', '--format=%D')
    yield step('format-patch', '--stdout', '--commit-list-format=%d', '-2')


def decoration_nested(r):
    decoration_history(r)
    r.setup('-c', 'advice.nestedTag=false', 'tag', '-am', 'nested', 'nested', 'release')
    r.setup('update-ref', 'refs/extra/deep', 'nested')
    r.setup('update-ref', 'refs/remotes/team/deep', 'nested')
    r.setup('update-ref', 'refs/extra/blob', 'HEAD:a')
    r.setup('update-ref', 'refs/extra/tree', 'HEAD^{tree}')
    for flags in (('--decorate-refs=extra',), ('--decorate-refs-exclude=tags',), ('--simplify-by-decoration',)):
        yield step('log', '-3', '--format=%D %s', *flags)
    yield step('format-patch', '--stdout', '--commit-list-format=%D', '-1')
    yield step('format-patch', '--stdout', '--commit-list-format=%D', '-2', '--reverse')


def decoration_colours(r):
    decoration_history(r)
    for pattern in ('extra', 'extra/*', 'remotes/*', 'heads/*'):
        yield step('log', '-3', '--color=always', '--format=%C(auto)%D', '--decorate-refs=' + pattern)
    yield step('-c', 'color.decorate.branch=blue', 'log', '--color=always', '--clear-decorations',
               '--format=%C(auto)%D', '-3')
    yield step('-c', 'log.initialDecorationSet=all', 'log', '--color=always', '--format=%C(auto)%d', '-3')


def decoration_aliases(r):
    decoration_history(r)
    for i in range(12):
        r.setup('update-ref', f'refs/extra/é-{i:02}', 'HEAD')
        r.setup('branch', f'topic-{i:02}', 'HEAD')
    yield step('format-patch', '--stdout', '--commit-list-format=%D', '-1')
    yield step('log', '-1', '--format=%D', '--clear-decorations')
    yield step('log', '-1', '--format=%D', '--decorate-refs-exclude=heads/main')
    yield step('log', '-1', '--format=%(decorate:pointer=+,separator=|,tag=*)', '--clear-decorations')


def reflog_patches(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    for ref in ('HEAD', 'HEAD^', 'HEAD', 'HEAD^'):
        r.setup('update-ref', 'refs/heads/repeated', ref)
    yield step('log', '-g', '-p', 'repeated')
    yield step('log', '-g', '-p', 'main', 'repeated')
    yield step('log', '-g', '--abbrev=12', '--format=%gD %h', 'repeated@{1}', 'main')
    yield step('reset', 'HEAD^{tree}', '--', 'a')


def renamed_history(r):
    seed(r)
    for n, count in enumerate((3, 3, 2)):
        for i in range(count):
            if n:
                r.setup('rm', '-q', f'd{n - 1}/{i}')
            r.write(f'd{n}/{i}', f'line {i}\ncommon\nshared\nchange {n}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', f'step{n}')
    r.setup('commit', '--allow-empty', '-qm', 'last')


def rename_limits(r):
    renamed_history(r)
    for args in (('-l1',), ('-l', '1'), ('-l0',), ('-l-1',), ('-l1k',),
                 ('-l1', '-l0'), ('-l0', '-l1'), ('-l1', '--no-renames')):
        yield step('log', '-1', '-p', 'HEAD^', *args)
    yield step('show', '--name-status', '-l', '1', 'HEAD^')
    yield step('-c', 'diff.renameLimit=1', 'log', '-p', '-l', '-1', 'HEAD^')
    yield step('log', '--format=%s', '-l', '1', 'HEAD')
    yield step('log', '--format=%s', 'HEAD', '--', '-l1')


def rename_advice(r):
    renamed_history(r)
    for mode in ('--stat', '--name-status', '--raw', '-p'):
        yield step('log', mode, '-l1', 'HEAD')
    yield step('-c', 'diff.renameLimit=1', 'log', '--name-status', 'HEAD')
    yield step('log', '-p', '-l1', '--find-copies-harder', 'HEAD')
    yield step('log', '-p', '-l1', '-C', '-C', 'HEAD')
    yield step('log', '-p', '-l1', '--find-renames=100%', 'HEAD')
    yield step('log', '-1', '-p', '-l1', 'HEAD')
    yield step('log', '-s', '-l1', 'HEAD')
    yield step('diff', '--name-status', '-l1', 'HEAD~2', 'HEAD^')
    yield step('format-patch', '--stdout', '-l1', '-2', 'HEAD^')


def rename_scores(r):
    renamed_history(r)
    for opt in ('--find-renames=90%', '--find-renames=.3', '--find-copies=30%',
                '--break-rewrites=20/60', '-B20/60', '-C.3', '-M90%'):
        yield step('log', '--name-status', opt, 'HEAD')
        yield step('show', opt, 'HEAD^')
    yield step('log', '-p', '-D', '--no-renames', 'HEAD^')
    yield step('log', '-p', '--irreversible-delete', '--no-renames', 'HEAD^')
    yield step('log', '--name-status', '--find-renames=90%', '--find-copies=.3', 'HEAD')


def rename_follow(r):
    renamed_history(r)
    for args in (('--find-renames=90%',), ('-M90%',), ('-l1',), ('-l', '1', '--find-renames=.3')):
        yield step('log', '--follow', *args, '--', 'd2/0')
        yield step('log', '--follow', '-p', *args, '--', 'd2/0')


def rename_empty(r):
    seed(r)
    r.write('old', b'')
    r.setup('add', 'old')
    r.setup('commit', '-qm', 'old')
    r.setup('rm', '-q', 'old')
    r.write('new', b'')
    r.setup('add', 'new')
    r.setup('commit', '-qm', 'new')
    for flags in (('--no-rename-empty',), ('--rename-empty',), ('--no-rename-empty', '--rename-empty')):
        yield step('log', '-1', '--name-status', '-M', *flags)
        yield step('show', '--raw', '-M', *flags)


def rename_reflog(r):
    renamed_history(r)
    for cmd in (('log', '-g'), ('reflog', 'show')):
        yield step(*cmd, '--name-status', 'HEAD', '-l1')
        yield step(*cmd, '-p', '-l', '2', 'HEAD')
        yield step(*cmd, '--stat', '--find-renames=90%', 'HEAD')
        yield step(*cmd, '--format=%gs', '-l1', 'HEAD')
        yield step(*cmd, '-s', '-l1', 'HEAD')


def rename_validation(r):
    seed(r)
    for cmd in (('log',), ('show',), ('rev-list', '--count'), ('log', '-g')):
        for args in (('-l',), ('-l', ''), ('-lbogus',), ('-l2147483648',), ('-Mbad',),
                     ('--find-copies=bad',), ('-Bbad',)):
            yield step(*cmd, 'HEAD', *args)
    yield step('log', 'HEAD', '-l', '-g')
    yield step('log', 'HEAD', '-l', '--quiet')
    yield step('log', '-p', 'HEAD', '-l', '-q', '1')
    yield step('rev-list', '--count', '-l', '1', '--find-renames=.5', 'HEAD')
    yield step('rev-list', '--grep', '-l1', '--count', 'HEAD')
    yield step('rev-list', '--count', 'HEAD', '--', '-lbad')


def mail_titles(r):
    seed(r)
    for width in (61, 62, 78, 100):
        r.write('a', f'{width}\n'.encode())
        r.setup('commit', '-qam', 'x' * width)
    yield step('log', '-4', '--pretty=email')
    yield step('show', '-s', '--format=mboxrd', 'HEAD^')
    yield step('format-patch', '--stdout', '-4')
    yield step('format-patch', '--stdout', '-1', '-k')
    yield step('format-patch', '--stdout', '--subject-prefix=Series [one] extra', '-2')


def mail_cover_title(r):
    seed(r)
    r.write('a', b'change\n')
    r.setup('commit', '-qam', 'x' * 78)
    r.setup('config', 'branch.main.description', 'z' * 100 + '\n\nDetails')
    yield step('format-patch', '--stdout', '--cover-letter', '-1')
    yield step('format-patch', '--stdout', '--cover-letter', '--cover-from-description=subject', '-1')
    yield step('format-patch', '--stdout', '--cover-letter', '--subject-prefix=Patch series', '-v2', '-1')


def mail_spacing(r):
    seed(r)
    for i, title in enumerate(('a' * 55 + '\tend', 'b' * 58 + '  more  words',
                               'c' * 62 + ' ' + 'd' * 80, 'first  line\nsecond  line')):
        r.write('a', f'{i}\n'.encode())
        r.setup('commit', '-qam', title)
    yield step('log', '-4', '--format=mboxrd')
    yield step('format-patch', '--stdout', '-4')
    yield step('format-patch', '--stdout', '--no-numbered', '-4')


def mail_address(r):
    seed(r)
    for i, name in enumerate(('Last, First', 'Dr. A', 'a' * 72, 'b' * 73, 'one ' * 22 + 'two')):
        r.write('a', f'{i}\n'.encode())
        r.setup('commit', '-qam', 'plain', f'--author={name} <a@example.org>')
    yield step('log', '-5', '--pretty=email')
    yield step('show', '--format=mboxrd', 'HEAD~4')
    yield step('format-patch', '--stdout', '-5')
    yield step('format-patch', '--stdout', '--from=' + 'r' * 80 + ' <new@example.org>', '-1')


def mail_encoded(r):
    seed(r)
    for i, (name, title) in enumerate((('René', 'ASCII'), ('Name', '=?literal'),
                                       ('界' * 30, 'a界' * 24), ('é' * 38, 'résumé\n\nFrom here\n>From there'))):
        r.write('a', f'{i}\n'.encode())
        r.setup('commit', '-qam', title, f'--author={name} <a@example.org>')
    yield step('log', '-4', '--pretty=email')
    yield step('log', '-4', '--pretty=mboxrd', '--no-encode-email-headers')
    yield step('-c', 'format.encodeEmailHeaders=false', 'show', '-s', '--format=email', 'HEAD^')
    yield step('-c', 'format.encodeEmailHeaders=false', 'log', '--encode-email-headers', '--pretty=email', '-4')
    yield step('format-patch', '--stdout', '-4')
    yield step('format-patch', '--stdout', '--no-encode-email-headers', '-4')


def mail_charset(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'café', '-m', 'entrée', '--author=René <a@example.org>')
    for charset in ('ISO-8859-1', 'UTF8', 'none', 'us-ascii'):
        yield step('log', '-1', '--pretty=email', '--encoding=' + charset)
        yield step('show', '-s', '--pretty=mboxrd', '--encoding=' + charset, '--no-encode-email-headers')
    yield step('-c', 'i18n.logOutputEncoding=ISO-8859-1', 'log', '-1', '--pretty=email')
    yield step('log', '-1', '--pretty=email', '--encoding', 'ISO-8859-1')
    yield step('show', '-s', '--pretty=mboxrd', '--encoding', 'UTF8')
    yield step('log', '-1', '--pretty=email', '--encoding')
    yield step('show', '--encoding', '--')
    yield step('log', '-1', '--pretty=medium', '--no-encode-email-headers')


def pretty_wrap_spacing(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'edit  9')
    yield step('log', '-1', '--format=%w(72)%s')
    for fmt in ('%w(6)%s', '%w(5,1,2)  a   b  ', '%w(8)a%x09b c',
                '%w(7,2,1)ab%x09cd ef', '%w(4)longword  x', '%w(72)a%x0db c', '%w(1)a%x0cb'):
        yield step('show', '-s', '--format=' + fmt, 'HEAD')
    yield step('shortlog', '-w6,1,2', 'HEAD')


def pretty_wrap_series(r):
    seed(r)
    for i, title in enumerate(('edit  9', 'second   change', 'third  ' + 'wide  word ' * 7)):
        r.write('a', f'{i}\n'.encode())
        r.setup('commit', '-qam', title)
    for fmt in ('modern', 'log:%w(72)%s', 'log:%w(10,1,2)%s'):
        yield step('format-patch', '--stdout', '--cover-letter', '--commit-list-format=' + fmt, '-3')


def pretty_wrap_lines(r):
    seed(r)
    body = 'body  text\ncontinues\n- bullet\n  indented\n\nend'
    r.setup('commit', '--allow-empty', '-qm', 'subject', '-m', body)
    for fmt in ('%w(72)%B', '%w(8,1,2)%b', '%w(0,1,2)%B', '%w(5)one%ntwo%nthree',
                '%w(20)abc%n-x%n  xyz', '%w(10)a%n%nb%n%n%nc', '%w(4)%nabc%n'):
        yield step('log', '-1', '--format=' + fmt)


def pretty_wrap_switch(r):
    seed(r)
    for fmt in ('%w(5)one %w(5)two three', '%w(5)one two three%', '%w(5)a%x00b c',
                '%w(4,1,2)abc def%w(0)  end', 'x%w(4,1,2,3)%s', '%w(4,1,1)one %w(4,1,1)two'):
        yield step('log', '-1', '--format=' + fmt)


def pretty_cells(r):
    seed(r)
    for title in ('wide \u754c ab', 'x\u754c\u754cyz', 'ab\u0301cdef'):
        r.setup('commit', '--allow-empty', '-qm', title)
    for fmt in ('%w(7)%s', '%<(9)%s|', '%>(9)%s|', '%><(9)%s|',
                '%<(5,trunc)%s', '%>(5,ltrunc)%s', '%><(4,mtrunc)%s',
                '%s%>|(12)%x21', 'X  %<|(4,mtrunc)%s', '%C(always,red)%w(8)%s%C(always,reset)'):
        yield step('log', '--format=' + fmt)
    yield step('shortlog', '-w8,0,2', 'HEAD')


def pretty_record_boundaries(r):
    seed(r)
    for title in ('edit  9', 'third title', 'last change'):
        r.setup('commit', '--allow-empty', '-qm', title)
    for fmt in ('%-b%s', '%n%-b%s', '   %>>(2)%s|', '%>|(9)%s', 'X %C(always,blue)  %>>(3,trunc)%s'):
        yield step('log', '--format=' + fmt)
        yield step('log', '-z', '--format=' + fmt)


def pretty_colour_padding(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'long subject')
    for fmt in ('%<(8)%C(always,red)%s%C(always,reset)|', '%>(8)%C(blue)%s%Creset|',
                '%><(8)%C(always,green)%s%C(always,reset)|', '%<(6,trunc)%C(always,red)%s%Creset',
                '%C(always,blue)x%C(always,reset)%>|(9)%s', '%w(7)%C(always,blue)%s%C(always,reset)',
                'X   %C(always,blue)%>>(4)%s%C(always,reset)|'):
        yield step('log', '--format=' + fmt)


def pretty_rows(r):
    seed(r)
    r.setup('switch', '-qc', 'side')
    r.setup('commit', '--allow-empty', '--allow-empty-message', '-qm', '')
    r.setup('switch', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'title\n\nbody\ttext')
    r.setup('merge', '-qm', 'merge', 'side')
    for style in ('short', 'raw', 'medium', 'full', 'fuller', 'oneline', 'reference'):
        yield step('rev-list', '--pretty=' + style, '--parents', '--abbrev-commit', 'HEAD')
    yield step('rev-list', '--pretty', '--timestamp', 'HEAD')
    yield step('rev-list', '--pretty=fuller', '--date=iso-strict', '--header', 'HEAD')
    yield step('rev-list', '--format=%s', '--timestamp', '--no-commit-header', 'HEAD')
    yield step('rev-list', '--format=%-b', 'HEAD')
    yield step('rev-list', '--format=%s', '--parents', '--no-commit-header', 'HEAD')
    yield step('log', '--pretty=raw', 'side')
    yield step('show', '-s', 'side')


def object_rows(r):
    seed(r)
    for n in range(1, 6):
        r.write('a' if n % 2 else 'b', f'{n}\n'.encode())
        r.setup('add', '.')
        r.setup('commit', '-qm', f'change {n}')
    yield step('rev-list', '--objects', '--parents', '--timestamp', '--header', 'HEAD')
    yield step('rev-list', '--objects', '--parents', '--format=%h:%P', 'HEAD', '--', 'a')
    yield step('rev-list', '--objects', '--filter=blob:none', '--oneline', '--parents', 'HEAD')
    yield step('rev-list', '--objects', '--filter=object:type=blob', '--format=%H:%s', 'HEAD', 'HEAD~3')
    yield step('rev-list', '--objects', '--in-commit-order', '--no-object-names', '--pretty=short', 'HEAD')
    for extra in ((), ('--in-commit-order',)):
        yield step('rev-list', '--objects', *extra, '--grep=change', '--skip=1', '-2', '--reverse', '--format=%s', 'HEAD')
    yield step('rev-list', '--objects', '--count', '--grep=first', 'HEAD')
    yield step('rev-list', '--objects', '--timestamp', '-z', 'HEAD')
    yield step('rev-list', '--objects', '--format=%s', '-z', 'HEAD')
    yield step('rev-list', '--objects', '--parents', '-z', 'HEAD')
    yield step('rev-list', '--objects', '--timestamp', '--use-bitmap-index', 'HEAD')
    r.setup('repack', '-adb')
    yield step('rev-list', '--objects', '--timestamp', '--use-bitmap-index', 'HEAD')
    yield step('rev-list', '--objects', '--pretty=short', '--use-bitmap-index', 'HEAD')


def pretty_tab_cells(r):
    seed(r)
    message = '\u754c\twide\te\u0301\tnarrow\n\n\u0301\tzero\n\u754c\u754c\tstop\n'.encode()
    r.setup('commit', '--allow-empty', '-qF', '-', data=message)
    for command in [('log', '-1'), ('show', '-s')]:
        for option in ('--expand-tabs=4', '--expand-tabs', '--no-expand-tabs'):
            yield step(*command, '--pretty=medium', option, 'HEAD')


def pretty_tab_controls(r):
    seed(r)
    message = b'head\tpart\x01\tkeep\ttabs\n\nnext\tline\n\x1b[31mred\tx\nend\ttext\n'
    r.setup('commit', '--allow-empty', '-qF', '-', data=message)
    for style in ('medium', 'full', 'fuller'):
        yield step('log', '-1', '--pretty=' + style, '--expand-tabs=4')
        yield step('show', '-s', '--pretty=' + style)


def pretty_tab_encoding(r):
    seed(r)
    r.setup('config', 'i18n.commitEncoding', 'ISO-8859-1')
    r.setup('commit', '--allow-empty', '-qF', '-', data=b'caf\xe9\tline\tagain\n\nbody\ttext\n')
    for charset in ('none', 'ISO-8859-1', 'UTF-8'):
        yield step('log', '-1', '--pretty=medium', '--encoding=' + charset)
        yield step('show', '-s', '--pretty=medium', '--encoding=' + charset)


def pretty_headers(r):
    seed(r)
    r.setup('config', 'i18n.commitEncoding', 'ISO-8859-1')
    r.setup('commit', '--allow-empty', '-qF', '-', data=b'caf\xe9\n')
    yield step('log', '-1', '--format=%e:%B', '--encoding=none')
    yield step('log', '-1', '--format=%s', '--encoding=US-ASCII')
    r.setup('config', '--unset', 'i18n.commitEncoding')
    yield step('rev-list', '--format=%e %S %s', 'HEAD')
    yield step('rev-list', '--pretty=format:%b', 'HEAD')
    yield step('rev-list', '--no-commit-header', '--abbrev=4', '--format=%h %s', 'HEAD')
    yield step('rev-list', '--pretty=short', '--no-commit-header', 'HEAD')
    yield step('rev-list', '--color', '--format=%C(auto,green)%s%C(reset)', 'HEAD')


def separate_common(r):
    # No index: an external admin directory is compared byte-for-byte, including stat timestamps.
    r.setup('init', '-q', '--separate-git-dir=../admin')
    yield step('rev-parse', '--git-common-dir')
    yield step('rev-parse', '--path-format=relative', '--git-common-dir')
    yield step('rev-parse', '--git-path', 'index', '--git-path', 'objects/pack')


def git_path_formats(r):
    r.write('sub/file', b'work\n')
    (r.root / 'link').symlink_to('sub')
    (r.root / 'dangling').symlink_to('missing/dir')
    yield step('rev-parse', '--git-path', '/index', '--git-path', 'objects//pack/')
    yield step('--git-dir=' + str(r.root / '.git'), 'rev-parse', '--git-path', 'HEAD')
    for mode in ('absolute', 'relative'):
        fmt = '--path-format=' + mode
        yield step('-C', 'sub', 'rev-parse', fmt, '--git-path', 'objects/missing/../pack//', '--git-path', './config')
        for hooks in ('link', 'dangling'):
            yield step('-c', 'core.hooksPath=' + hooks, 'rev-parse', fmt, '--git-path', 'hooks/pre-commit')
    r.env['GIT_INDEX_FILE'] = str(r.root / 'custom-index')
    r.env['GIT_OBJECT_DIRECTORY'] = str(r.root / '.git/objects')
    yield step('rev-parse', '--git-path', 'index', '--git-path', 'objects/info')
    del r.env['GIT_INDEX_FILE'], r.env['GIT_OBJECT_DIRECTORY']
    yield step('rev-parse', '--git-path', 'index', '--path-format=unknown')
    yield step('rev-parse', '--git-path', 'index', '--git-path')
    (r.root / 'sub/.git').symlink_to('../.git')
    yield step('-C', 'sub', 'rev-parse', '--git-common-dir', '--git-path', 'index')


def pseudo_count(r):
    seed(r)
    for i in range(4):
        r.write('a', str(i).encode())
        r.setup('commit', '-qam', str(i))
        r.setup('tag', 'v' + str(i))
    for group in ('all', 'tags'):
        key = 'bitmapPseudoMerge.' + group
        r.setup('config', key + '.pattern', 'refs/tags/')
        r.setup('config', key + '.maxMerges', '1')
        r.setup('config', key + '.stableThreshold', 'never')
    r.setup('repack', '-adb')
    r.setup('commit', '-qm', 'outside', '--allow-empty')
    yield step('rev-list', '--count', '--objects', '--use-bitmap-index', 'HEAD')
    yield step('rev-list', '--count', '--objects', '--use-bitmap-index', 'HEAD', '^HEAD~2')


def bitmap_damage(r):
    seed(r)
    r.setup('repack', '-adb')
    yield step('rev-list', '--objects', '--use-bitmap-index', '--count', 'HEAD', 'HEAD')
    bitmap = next((r.root / '.git/objects/pack').glob('pack-*.bitmap'))
    bitmap.chmod(0o600)
    bitmap.write_bytes(bitmap.read_bytes()[:24])
    yield step('rev-list', '--use-bitmap-index', '--count', '--all')
    yield step('rev-list', '--objects', '--use-bitmap-index', '--no-object-names', 'HEAD')


def reachable_counts(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'main')
    r.setup('switch', '-qc', 'side', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    r.setup('merge', '-q', '-s', 'ours', '--no-edit', 'side')
    for args in [('HEAD',), ('--all',), ('--first-parent', 'HEAD'), ('HEAD^...side',),
                 ('--exclude-first-parent-only', 'side', '^HEAD'), ('--reverse', 'base..HEAD'),
                 ('HEAD', 'side', 'HEAD', '^base'), ('base', '^HEAD'), ('--skip=1', '-1', 'HEAD')]:
        yield step('rev-list', '--count', *args)
    r.setup('commit-graph', 'write', '--reachable', '--split')
    r.setup('commit', '--allow-empty', '-qm', 'above graph')
    yield step('rev-list', '--count', 'HEAD', '^base')
    yield step('rev-list', '--count', 'HEAD~2..HEAD')
    r.setup('replace', '--graft', 'HEAD^', 'base')
    yield step('rev-list', '--count', 'HEAD')
    yield step('rev-list', '--count', '--first-parent', 'HEAD')
    r.setup('replace', '-d', 'HEAD^')
    (r.root / '.git/shallow').write_bytes(r.setup('rev-parse', 'HEAD^'))
    yield step('rev-list', '--count', 'HEAD')
    yield step('rev-list', '--count', 'HEAD', 'side')


def object_edges(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('switch', '-qc', 'side')
    r.write('b', b'shared\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'shared on side')
    r.write('c', b'side\n')
    r.setup('add', 'c')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    r.write('b', b'shared\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'shared on main')
    # The excluded side contains the same tree, but not at the crossing edge.
    yield step('rev-list', '--objects', 'side..main')
    yield step('rev-list', '--objects', '--count', 'side..main')
    yield step('rev-list', '--objects-edge', 'side..main')
    yield step('rev-list', '--objects-edge-aggressive', 'side..main')
    yield step('rev-list', '--objects-edge-aggressive', 'base', '^side')
    yield step('rev-list', '--objects-edge-aggressive', '^side', 'base')
    r.setup('merge', '-q', '--no-edit', 'side')
    yield step('rev-list', '--objects-edge', '--count', 'side..main')
    yield step('rev-list', '--objects-edge', '--first-parent', 'side..main')
    yield step('rev-list', '--objects-edge', '--filter=blob:none', '--reverse', 'side..main')
    yield step('rev-list', '--objects-edge', '-1', 'side..main')
    yield step('rev-list', '--objects-edge', '--quiet', 'side..main')
    yield step('rev-list', '--objects-edge', 'side..main', '--', 'b')
    yield step('rev-list', '--objects-edge', '-z', 'side..main')


def child_rows(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'gap')
    r.setup('switch', '-qc', 'side')
    r.write('b', b'side\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'side')
    r.setup('switch', '-q', 'main')
    r.write('a', b'main\n')
    r.setup('commit', '-qam', 'main')
    r.setup('merge', '-qm', 'merge', 'side')
    r.write('a', b'tip\n')
    r.setup('commit', '-qam', 'tip')
    # The row names direct children, including hidden ones. %P names simplified parents.
    yield step('rev-list', '--children', '--format=%h:%P:%s', 'HEAD', '--', 'a')
    yield step('rev-list', '--children', '--first-parent', 'HEAD', 'side')
    yield step('rev-list', '--children', '--no-walk=unsorted', 'HEAD^', 'HEAD')
    yield step('rev-list', '--children', '--no-walk', '--format=%P', 'HEAD', '--', 'b')
    yield step('rev-list', '--children', '--no-walk', '--objects', 'HEAD', '--', 'missing')
    yield step('rev-list', '--children', '--timestamp', '--header', 'HEAD')
    yield step('rev-list', '--children', '--grep=main', '--oneline', 'HEAD')
    yield step('rev-list', '--children', '--left-right', 'HEAD^1^1...side')
    yield step('rev-list', '--children', '--reverse', '--skip=1', '-3', '-z', 'HEAD')
    yield step('rev-list', '--children', '--objects', '--filter=blob:none', '--pretty=short', 'HEAD')
    yield step('rev-list', '--children', '--objects', '--in-commit-order', '--reverse', '--author=Test', '-3', 'HEAD')
    yield step('rev-list', '--children', '--objects', '--count', 'HEAD')
    yield step('rev-list', '--children', '--quiet', 'HEAD')
    yield step('rev-list', '--children', '--parents', 'HEAD')


def child_limits(r):
    seed(r)
    # The parent sorts ahead of its child. Even a one-row walk needs the later edge.
    r.env['GIT_COMMITTER_DATE'] = '1699999999 +0000'
    r.setup('commit', '--allow-empty', '-qm', 'earlier')
    yield step('rev-list', '--children', '-1', 'HEAD', 'HEAD^')
    yield step('rev-list', '--children', '--topo-order', '-1', 'HEAD', 'HEAD^')
    yield step('rev-list', '--children', '--boundary', '-z', 'HEAD^..HEAD')
    yield step('rev-list', '--parents', '--boundary', '-z', 'HEAD^..HEAD')


def rewritten(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'gap')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    for arg in ('--parents', '--children'):
        yield step('rev-list', arg, 'HEAD', '--', 'a')
    yield step('log', '--graph', '--full-history', '--simplify-merges', '--oneline', '--', 'a')
    yield step('rev-list', '--default', 'HEAD', '--parents', '--stdin', data=b'')
    yield step('rev-list', '--maximal-only', 'HEAD', 'HEAD^')
    yield step('rev-list', '-z', '--boundary', 'HEAD^..HEAD')
    yield step('rev-list', '--reverse', '--boundary', 'HEAD^..HEAD')
    yield step('rev-list', '--reverse', '--boundary', '--parents', '--full-history', 'HEAD~2..HEAD', '--', 'a')
    yield step('rev-list', '--graph', '--no-walk', 'HEAD')
    yield step('name-rev', '--refs=refs/heads/main', '--no-refs', '--refs=refs/tags/*', '--name-only', 'HEAD')


def lines(r):
    r.write('a', b'int f()\n{\n    return 1;\n}\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'first')
    r.setup('commit', '--allow-empty', '-qm', 'gap')
    r.write('a', b'int f()\n{\n    return 2;\n}\n')
    r.setup('commit', '-qam', 'second')
    yield step('log', '-L3,3:a')
    yield step('log', '-L3,3:a', '--parents', '--format=%h %p', '--no-patch')
    yield step('log', '-L', ':f:a', '--format=%s', '--no-patch')
    yield step('log', '-L/return/,+1:a', '--format=')


def cherry_fork(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'common\n')
    r.setup('commit', '-qam', 'side')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'common\n')
    r.setup('commit', '-qam', 'main')
    r.write('a', b'extra\n')
    r.setup('commit', '-qam', 'extra')


def cherry(r):
    cherry_fork(r)
    # Both local patches change the same path, but only one full patch matches.
    for verbose in ((), ('-v',)):
        yield step('cherry', *verbose, 'side', 'main')
    for side in ('--left-only', '--right-only'):
        yield step('rev-list', '--cherry-pick', side, 'main...side')
    for arg in ('--cherry-mark', '--cherry-pick', '--left-only', '--right-only'):
        yield step('rev-list', '--left-right', arg, 'main...side')
    yield step('rev-list', '--cherry-mark', '--left-right', '--count', 'main...side')
    for mode in ((), ('--right-only',), ('--quiet',), ('--cherry-mark',), ('--cherry-pick',), ('--skip=1', '-1')):
        yield step('rev-list', '--boundary', '--left-right', '--count', *mode, 'main...side')
    yield step('rev-list', '--children', '--cherry-mark', '--left-right', 'main...side')
    yield step('rev-list', '--children', '--reverse', '--boundary', 'main...side')
    yield step('rev-list', '--parents', '--cherry-pick', '--left-right', 'main...side')
    yield step('merge-base', '--independent', 'main^', 'side', 'main', 'side')
    yield step('log', '--format=%s', '--ancestry-path=side', 'main~2..main', 'side')
    yield step('rev-list', '--ancestry-path=main^', 'main~2..main', 'side')
    r.setup('merge', '-q', '-s', 'ours', '--no-edit', 'side')
    yield step('rev-list', '--count', '--boundary', '--left-right', '--first-parent', 'main...side')
    yield step('log', '--format=%P %s', '--parents', '--ancestry-path', 'main^..main', '--', 'a')


def marked_tips(r):
    from scenarios.patches import detection_commit
    seed(r)
    base = detection_commit(r, dict(f=b'a\n'))
    mid = detection_commit(r, dict(f=b'b\n'), base)
    up = detection_commit(r, dict(f=b'c\n'), mid)
    other = detection_commit(r, dict(f=b'c\n'), base)
    r.setup('branch', 'up', up)
    r.setup('branch', 'other', other)
    return base, mid, up, other


def marked_matches():
    # Exercise the matched side in both orientations, independently of the patch index.
    for side, span in (('--left-only', 'up...other'), ('--right-only', 'other...up')):
        for options in (('--cherry-mark', '--left-right'), ('--cherry-pick',),
                        ('--cherry-mark', '--count'), ('--cherry-mark', '--oneline', '--parents'),
                        ('--cherry-mark', '--format=%m%h:%p', '--no-commit-header')):
            yield step('rev-list', side, *options, span)


def marked_graft(r):
    base, _, up, _ = marked_tips(r)
    r.setup('config', 'advice.graftFileDeprecated', 'false')
    r.write('.git/info/grafts', f'{up} {base}\n'.encode())
    yield from marked_matches()
    yield step('rev-list', '--format=%m%h:%p', 'up...other')
    yield step('rev-list', '--boundary', '-1', 'up', '--', 'f')
    yield step('rev-list', '--boundary', '--parents', '--timestamp', 'up', '--', 'f')


def marked_replace(r):
    _, _, up, other = marked_tips(r)
    r.setup('replace', up, other)
    yield from marked_matches()
    for opts in ((), ('--no-replace-objects',), ('-c', 'core.useReplaceRefs=false')):
        yield step(*opts, 'rev-list', '--boundary', '--format=%m%H:%P', '-1', 'up', '--', 'f')
        yield step(*opts, 'rev-list', '--cherry-mark', '--left-right', '--count', 'up...other')


def marked_parent(r):
    base, mid, _, _ = marked_tips(r)
    r.setup('replace', mid, base)
    yield from marked_matches()
    yield step('--no-replace-objects', 'rev-list', '--left-only', '--cherry-mark', 'up...other')


def marked_merge(r):
    from scenarios.patches import detection_commit
    base, mid, up, _ = marked_tips(r)
    merge = detection_commit(r, dict(f=b'c\n'), mid, base)
    r.setup('config', 'advice.graftFileDeprecated', 'false')
    # Only commits with zero or one effective parent have patch IDs.
    r.setup('branch', '-f', 'up', merge)
    r.write('.git/info/grafts', f'{merge} {base}\n'.encode())
    yield from marked_matches()
    r.setup('branch', '-f', 'up', up)
    r.write('.git/info/grafts', f'{up} {base} {mid}\n'.encode())
    yield from marked_matches()


def marked_shallow(r):
    from scenarios.patches import detection_commit
    _, _, up, _ = marked_tips(r)
    root = detection_commit(r, dict(f=b'c\n'))
    r.setup('branch', '-f', 'other', root)
    r.write('.git/shallow', up.encode() + b'\n')
    yield from marked_matches()
    yield step('rev-list', '--format=%h:%p', 'up')
    for mode in ((), ('--parents',), ('--children',), ('--timestamp', '--oneline')):
        yield step('rev-list', '--boundary', *mode, 'up', '--', 'f')


def marked_sides(r):
    cherry_fork(r)
    for args in ((), ('--left-right',), ('--left-only',), ('--right-only',), ('--cherry',),
                 ('--cherry-mark',), ('--cherry-mark', '--left-right'), ('--cherry-pick', '--boundary')):
        yield step('rev-list', *args, '--format=%m%h:%p:%s', 'main...side')
        yield step('rev-list', *args, '--no-commit-header', '--format=%m%H:%P', 'main...side')


def marked_headers(r):
    cherry_fork(r)
    for mode in (('--cherry-mark', '--left-right'), ('--cherry-pick', '--boundary'), ('--right-only',)):
        for args in (('--timestamp',), ('--abbrev-commit', '--parents'), ('--oneline', '--abbrev=9'),
                     ('--header',), ('--pretty=raw',), ('--pretty=medium', '--reverse'),
                     ('--children', '--format=%m%h:%p'), ('--quiet',)):
            yield step('rev-list', *mode, *args, 'main...side')


def marked_messages(r):
    cherry_fork(r)
    # Compare patches before filtering the subject, then skip and limit matching rows.
    for args in (('--grep=main',), ('--grep=side', '--count'), ('--grep=extra', '--boundary'),
                 ('--grep=extra', '--invert-grep', '--skip=1', '-1', '--reverse', '--oneline')):
        for mode in (('--cherry-mark', '--left-right'), ('--cherry-pick',), ('--left-only',)):
            yield step('rev-list', *mode, *args, 'main...side')


def marked_first_parent(r):
    from scenarios.patches import resolve_merge
    resolve_merge(r)
    # The untouched side parent has no parsed prefix edges, but %p still reads its body.
    for paths in ((), ('--', 'a')):
        for args in (('--timestamp', '--oneline'), ('--parents', '--format=%m%h:%p'),
                     ('--children', '--format=%m%h:%p'), ('-z', '--parents'),
                     ('--parents', '--author-date-order', '--reverse')):
            yield step('rev-list', '--boundary', '--first-parent', '-1', *args, 'HEAD', *paths)


def missing_fields(r):
    seed(r)
    r.write('foo bar', b'missing\n')
    r.setup('add', 'foo bar')
    r.setup('commit', '-qm', 'second')
    oid = r.setup('rev-parse', 'HEAD:foo bar').strip().decode()
    path = r.root / '.git/objects' / oid[:2] / oid[2:]
    hidden = path.with_suffix('.hidden')
    path.rename(hidden)
    yield step('rev-list', '-z', '--objects', '--no-object-names', '--missing=print-info', 'HEAD')
    yield step('rev-list', '-z', '--objects', '--missing-only', '--missing=print', 'HEAD')
    hidden.rename(path)


def object_modes(r):
    seed(r)
    r.setup('repack', '-ad')
    r.write('b', b'other\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'new')
    for arg in ('--unpacked', '--in-commit-order', '-z', '--verify-objects'):
        yield step('rev-list', '--objects', arg, 'HEAD')
    yield step('rev-list', '--objects', 'HEAD', '--disk-usage=human')
    yield step('rev-list', '--objects', 'HEAD', '--disk-usage=typo')
    yield step('rev-list', '--objects', '--indexed-objects')
    yield step('rev-list', '--objects', 'HEAD', '--not', '--indexed-objects')


def omission_history(r):
    seed(r)
    # The first pair shares an initial oidset slot on SHA-1, the second on SHA-256.
    for name, number in zip(('aa', 'bb', 'cc', 'dd'), (61, 100, 176, 278)):
        r.write(name, f'item {number}\n'.encode())
    r.write('deep/sub/copy', b'shared\n')
    r.write('z', b'shared\n')
    r.write('dir/large', b'longer content\n')
    r.write('dir/tiny', b'x')
    r.write('pattern', b'/dir/\n/z\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested')
    r.setup('tag', '-a', 'nested', '-m', 'nested')


def combined_history(r):
    omission_history(r)
    for root in ('ab/b', 'dir', 'middle/tail', 'y'):
        r.write(root + '/large', b'longer content\n')
        r.write(root + '/tiny', b'x')
        r.write(root + '/nested/file', b'common\n')
    r.write('tiny', b'x')
    r.write('pat1', b'/ab/\n/dir/\n/aa\n')
    r.write('pat2', b'/y/\n/z\n/aa\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'copies')


def combined_slots(r):
    combined_history(r)
    for pair in [('blob:limit=8', 'blob:limit=5'), ('blob:none', 'tree:1'),
                 ('sparse:oid=HEAD:pat1', 'blob:none')]:
        yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=combine:' + '+'.join(pair), 'HEAD')
        yield step('rev-list', '--objects', '--quiet', '--filter-print-omitted',
                   '--filter=' + pair[0], '--filter=' + pair[1], 'HEAD')


def combined_depths(r):
    combined_history(r)
    for spec in ['tree:2+tree:3', 'tree:2+blob:limit=8', 'blob:limit=9+tree:2']:
        for flags in [(), ('--count',), ('--no-object-names',), ('--filter-provided-objects',)]:
            yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=combine:' + spec, *flags, 'HEAD')


def combined_sparse(r):
    combined_history(r)
    for spec in ['object:type=blob+sparse:oid=HEAD:pat2', 'sparse:oid=HEAD:pat1+tree:2',
                 'tree:2+sparse:oid=HEAD:pat1', 'blob:limit=9+sparse:oid=HEAD:pat2']:
        yield step('rev-list', '--objects', '--filter=combine:' + spec, 'HEAD')
        yield step('rev-list', '--objects', '-z', '--filter-print-omitted', '--filter=combine:' + spec, 'HEAD')


def combined_patterns(r):
    combined_history(r)
    for a, b in [('pat1', 'pat2'), ('pat2', 'pat1')]:
        flags = ['--filter=sparse:oid=HEAD:' + a, '--filter=sparse:oid=HEAD:' + b]
        yield step('rev-list', '--objects', *flags, 'HEAD')
        yield step('rev-list', '--objects', *flags, '--filter-print-omitted', 'HEAD')
        yield step('rev-list', '--objects', *flags, '--filter-print-omitted', 'HEAD', '--', 'dir')


def combined_single(r):
    combined_history(r)
    for spec in ['tree:1', 'blob:none', 'sparse:oid=HEAD:pat2']:
        for order in ['--in-commit-order', '--reverse']:
            yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=combine:' + spec, order, 'HEAD')


def provided_filter_root(r):
    combined_history(r)
    yield step('rev-list', '--objects', '--filter=sparse:oid=HEAD:pat1', '--filter-print-omitted',
               '--filter-provided-objects', 'HEAD:ab/b', 'HEAD:dir')
    for spec in ['tree:2', 'sparse:oid=HEAD:pat1', 'combine:tree:1+blob:none',
                 'combine:tree:1+object:type=commit', 'combine:tree:3+tree:1+blob:limit=8']:
        yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=' + spec, 'HEAD', 'HEAD:dir')
        yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=' + spec,
                   '--filter-provided-objects', 'HEAD', 'HEAD:dir')


def omitted_slots(r):
    omission_history(r)
    for flags in [(), ('--quiet',), ('-z',), ('--count',), ('--no-object-names',), ('--reverse',)]:
        yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=blob:none', *flags, 'HEAD')
    yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=blob:limit=8', 'HEAD', 'HEAD:aa')


def omitted_types(r):
    omission_history(r)
    for kind in ('tree', 'blob', 'commit', 'tag'):
        for flags in [(), ('--filter-provided-objects',), ('--count',)]:
            yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=object:type=' + kind,
                       *flags, 'nested')


def omitted_paths(r):
    omission_history(r)
    for spec in ('tree:0', 'tree:1', 'tree:2', 'tree:3', 'sparse:oid=HEAD:pattern'):
        yield step('rev-list', '--objects', '--quiet', '--filter-print-omitted', '--filter=' + spec, 'HEAD')
    yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=tree:1', 'HEAD', '--', 'dir')


def omitted_combined(r):
    omission_history(r)
    for spec in ('object:type=commit+tree:2', 'object:type=tree+blob:limit=8', 'object:type=tree+blob:none'):
        yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=combine:' + spec, 'HEAD')
    yield step('rev-list', '--objects', '--quiet', '--filter-print-omitted', '--filter=object:type=blob',
               '--filter=tree:2', 'HEAD')


@contextmanager
def missing_loose(r, name):
    oid = r.setup('rev-parse', name).strip().decode()
    path = r.root / '.git/objects' / oid[:2] / oid[2:]
    hidden = path.with_suffix('.hidden')
    path.rename(hidden)
    try:
        yield
    finally:
        hidden.rename(path)


def grouped_objects(r):
    omission_history(r)
    r.setup('tag', '-a', 'filetag', '-m', 'file', 'HEAD:dir/large')
    r.setup('tag', '-a', 'tree-tag', '-m', 'tree', 'HEAD:dir')
    r.setup('tag', 'plain', 'HEAD:dir/tiny')
    for key, rev in [('notes/one', 'HEAD:dir'), ('notes/two', 'HEAD:dir/tiny'),
                     ('notes/three', 'nested'), ('remotes/up/one', 'filetag'), ('custom/abc', 'HEAD:aa')]:
        r.setup('update-ref', 'refs/' + key, rev)


def group_pending(r):
    grouped_objects(r)
    for group in ['--all', '--tags=f*', '--tags=tree-*', '--tags=n*', '--remotes=up',
                  '--glob=refs/notes/*', '--glob=custom', '--glob=tags/*']:
        yield step('rev-list', '--objects', group)
        yield step('rev-list', '--objects', '--count', group)
    yield step('rev-list', '--objects', '-z', '--tags=f*', '--tags=tree-*')


def object_counts(r):
    omission_history(r)
    args = ('rev-list', '--objects', '--count', 'HEAD')
    yield step(*args)
    yield step('-c', 'core.maxTreeDepth=0', *args)
    for name in ('HEAD:dir/tiny', 'HEAD:dir'):
        with missing_loose(r, name):
            yield step(*args)


def group_exclusions(r):
    grouped_objects(r)
    for args in [('--exclude=file*', '--tags'), ('--exclude=refs/tags/*', '--all'),
                 ('--exclude=refs/notes/t*', '--glob=refs/notes/*'), ('--tags', '--not', '--tags=f*'),
                 ('HEAD', '--not', '--glob=refs/notes/one*'), ('--exclude=tree-*', '--tags', '--tags=tree-*')]:
        yield step('rev-list', '--objects', *args)
        yield step('rev-list', '--objects', '--no-object-names', *args)


def group_filters(r):
    grouped_objects(r)
    r.setup('pack-refs', '--all')
    for group in ['--tags', '--tags=tree-*', '--remotes', '--glob=custom']:
        for spec in ['tree:0', 'blob:none']:
            yield step('rev-list', '--objects', '--filter-print-omitted', '--filter=' + spec, group)
            yield step('rev-list', '--objects', '--filter-provided-objects', '--filter=' + spec, group)


def dangling_history(r):
    omission_history(r)
    orphan = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'orphan').strip().decode()
    r.setup('branch', 'bad', orphan)
    r.setup('tag', 'reg', orphan)
    r.setup('tag', '-a', 'annot', '-m', 'annot', orphan)
    return missing_loose(r, orphan)


def missing_named(r):
    with dangling_history(r):
        for args in [('bad',), ('refs/heads/bad', 'HEAD'), ('reg',), ('^bad', 'HEAD')]:
            yield step('rev-list', '--missing=print-info', *args)
            yield step('rev-list', '--objects', '--missing=allow-promisor', '--count', *args)
            yield step('rev-list', '--objects', '--missing=print', '-z', *args)


def missing_groups(r):
    with dangling_history(r):
        for group in ['--all', '--branches', '--branches=b*', '--tags', '--glob=heads/*']:
            yield step('rev-list', '--missing=print-info', '--missing-only', group)
            yield step('rev-list', '--objects', '--missing=allow-any', group)
        yield step('rev-list', '--missing=print', '--exclude=bad', '--branches')


def missing_tag_target(r):
    with dangling_history(r):
        for args in [('annot',), ('--tags=a*',), ('HEAD', '^annot')]:
            for action in ['print-info', 'allow-promisor']:
                yield step('rev-list', '--missing=' + action, *args)
                yield step('rev-list', '--objects', '--missing=' + action, *args)


def missing_range(r):
    with dangling_history(r):
        for name in ['bad..HEAD', 'HEAD..bad']:
            yield step('rev-list', '--missing=print', name)
            yield step('rev-list', '--objects', '--missing=allow-any', name)


def ordered_fork(r):
    omission_history(r)
    side = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD^', '-m', 'side').strip().decode()
    merge = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-p', side, '-m', 'merge').strip().decode()
    return side, merge


def missing_ordered_limits(r):
    omission_history(r)
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    with missing_loose(r, 'HEAD~2'):
        # The pre-sort walk finds the gap even when no commit will be printed.
        for args in (('-0',), ('-1',), ('--skip=2',), ('--min-parents=1',), ('--max-parents=0',),
                     ('--since=@1000000000',), ('--reverse', '--count'), ('--missing-only', '-1')):
            yield step('rev-list', '--topo-order', '--missing=print-info', *args, 'HEAD')
        yield step('rev-list', '--missing=print-info', '-1', 'HEAD')


def missing_ordered_fork(r):
    side, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for order in ('--date-order', '--topo-order'):
            for args in ((merge,), ('--parents', merge), ('--first-parent', merge), ('--reverse', merge),
                         ('--abbrev-commit', 'HEAD', side), ('--count', side, 'HEAD')):
                yield step('rev-list', order, '--missing=print', *args)


def missing_ordered_objects(r):
    _, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for action in ('print-info', 'allow-any'):
            for args in ((), ('--count',), ('--reverse',), ('--no-object-names',), ('--skip=3',)):
                yield step('rev-list', '--objects', '--date-order', '--missing=' + action, *args, merge)
        yield step('rev-list', '--objects', '--topo-order', '--missing=print', '--missing-only', merge)


def missing_ordered_author(r):
    side, merge = ordered_fork(r)
    yield step('rev-list', '--author-date-order', '--missing=print-info', merge)
    with missing_loose(r, 'HEAD^'):
        for args in (('HEAD',), ('-0', merge), ('--count', side, 'HEAD'), ('--objects', merge)):
            yield step('rev-list', '--author-date-order', '--missing=print', *args)
        yield step('rev-list', '--author-date-order', '--missing=allow-any', '-1', merge)


def missing_ordered_promises(r):
    _, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for args in ((), ('-1',), ('--min-parents=1',), ('--reverse',), ('--objects',), ('--count',)):
            yield step('rev-list', '--topo-order', '--missing=allow-promisor', *args, merge)
        yield step('rev-list', '--date-order', '--missing=allow-any', '--parents', merge)


def missing_ordered_timestamps(r):
    _, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for args in ((), ('--reverse',), ('--parents',), ('--objects',), ('--abbrev-commit',)):
            yield step('rev-list', '--date-order', '--timestamp', '--missing=print-info', *args, merge)
        yield step('rev-list', '--topo-order', '--timestamp', '--missing=allow-any', merge)


def missing_ordered_siblings(r):
    side, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD'), missing_loose(r, side):
        for order in ('--date-order', '--topo-order'):
            for args in ((), ('--parents',), ('--reverse',), ('--first-parent',), ('--count', '-1')):
                yield step('rev-list', order, '--missing=print-info', *args, merge)


def missing_children(r):
    for subject in ('root', 'middle', 'tip'):
        r.setup('commit', '--allow-empty', '-qm', subject)
    with missing_loose(r, 'HEAD~2'):
        for order in ('--date-order', '--topo-order'):
            for action in ('print', 'allow-any', 'allow-promisor'):
                yield step('rev-list', order, '--children', '--missing=' + action, 'HEAD')
        yield step('rev-list', '--children', '--missing=print-info', '--timestamp', 'HEAD')
        yield step('rev-list', '--children', '--missing=print', '--reverse', 'HEAD')


def missing_child_limits(r):
    _, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for args in (('-0',), ('-1',), ('--count',), ('--skip=2',), ('--min-parents=1',),
                     ('--missing-only',), ('--objects', '--count'), ('--reverse', '--first-parent')):
            yield step('rev-list', '--children', '--missing=print-info', *args, merge)
        yield step('rev-list', '--children', '--reverse', '--missing=allow-promisor', merge)
        yield step('rev-list', '--children', '--author-date-order', '--missing=print', '-0', merge)


def missing_shared_children(r):
    side, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for order in ('--topo-order', '--date-order'):
            for args in ((merge,), ('--objects', merge), ('--reverse', merge), ('HEAD', side)):
                yield step('rev-list', '--children', '--missing=print', order, *args)
            yield step('rev-list', '--children', '--missing=allow-any', order, merge)


def graph_prefix(r):
    omission_history(r)
    r.setup('commit-graph', 'write', '--reachable')
    r.setup('commit', '--allow-empty', '-qm', 'above')
    r.setup('commit', '--allow-empty', '-qm', 'tip')


def missing_graph_rows(r):
    graph_prefix(r)
    with missing_loose(r, 'HEAD~2'):
        for args in ((), ('--timestamp',), ('--parents',), ('--missing-only',), ('--objects',),
                     ('--objects', '--count'), ('--date-order', '--reverse'), ('--topo-order', '--timestamp')):
            yield step('rev-list', '--missing=print-info', *args, 'HEAD')
        yield step('rev-list', '--objects', '--missing=allow-promisor', 'HEAD')
        yield step('-c', 'core.commitGraph=false', 'rev-list', '--missing=print-info', 'HEAD')
    yield step('commit-graph', 'verify')


def missing_graph_frontier(r):
    graph_prefix(r)
    with missing_loose(r, 'HEAD^'):
        # An uncovered gap enters the report but not the generation queue.
        for order in ('--date-order', '--topo-order', '--author-date-order'):
            for args in (('-0',), ('--parents',), ('--objects', '--count')):
                yield step('rev-list', order, '--missing=print-info', *args, 'HEAD')
            yield step('rev-list', order, '--missing=allow-promisor', 'HEAD')
    yield step('commit-graph', 'verify')


def missing_graph_children(r):
    graph_prefix(r)
    for hole in ('HEAD^', 'HEAD~2'):
        with missing_loose(r, hole):
            for args in ((), ('--topo-order',), ('--date-order', '--count'), ('--author-date-order', '-0')):
                yield step('rev-list', '--children', '--missing=print', *args, 'HEAD')
            yield step('rev-list', '--children', '--missing=allow-promisor', '--reverse', 'HEAD')
    yield step('commit-graph', 'verify')


def missing_graph_author(r):
    graph_prefix(r)
    with missing_loose(r, 'HEAD~2'):
        for args in (('-0',), ('-1',), ('-2',), ('--objects',), ('--count',), ('--reverse',)):
            yield step('rev-list', '--author-date-order', '--missing=print-info', *args, 'HEAD')
    yield step('commit-graph', 'verify')


def missing_graph_names(r):
    omission_history(r)
    r.setup('branch', 'cached')
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit-graph', 'write', '--reachable', '--split=replace')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    with missing_loose(r, 'HEAD^'):
        for names in ((oid,), ('cached',), ('--branches',), ('--all',), ('nested',),
                      ('nested', 'cached'), ('cached', 'nested'), ('^cached', 'HEAD')):
            yield step('rev-list', '--missing=print-info', *names)
            yield step('rev-list', '--objects', '--date-order', '--missing=print', *names)
        yield step('rev-list', '--author-date-order', '--missing=print', '^cached', 'HEAD')
    yield step('commit-graph', 'verify')


def missing_graph_paranoia(r):
    graph_prefix(r)
    r.setup('branch', 'cached', 'HEAD~2')
    with missing_loose(r, 'HEAD~2'):
        for value in ('true', 'false'):
            r.env['GIT_COMMIT_GRAPH_PARANOIA'] = value
            for name in ('HEAD', 'cached', '--branches'):
                yield step('rev-list', '--missing=print-info', name)
                yield step('rev-list', '--objects', '--missing=print', name)
    yield step('commit-graph', 'verify')


def missing_search(r):
    omission_history(r)
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    with missing_loose(r, 'HEAD~2'):
        for args in ((), ('--reverse',), ('--topo-order',), ('--children',), ('--date-order', '--children'),
                     ('--reverse', '--topo-order', '-1'), ('--skip=1',), ('--children', '--min-parents=1')):
            yield step('rev-list', '--missing=print-info', '--grep=tip', *args, 'HEAD')
        yield step('rev-list', '--children', '--missing=allow-any', '--author=Test', 'HEAD')
        yield step('rev-list', '--date-order', '--missing=allow-promisor', '--grep=tip', 'HEAD')


def missing_search_graph(r):
    graph_prefix(r)
    with missing_loose(r, 'HEAD~2'):
        for args in ((), ('--reverse',), ('--date-order', '-1'), ('--children', '--count'),
                     ('--objects', '--in-commit-order'), ('--topo-order', '--reverse', '--skip=1')):
            yield step('rev-list', '--missing=print', '--grep=tip', *args, 'HEAD')
    yield step('commit-graph', 'verify')


def missing_filtered_order(r):
    _, merge = ordered_fork(r)
    with missing_loose(r, 'HEAD^'):
        for spec in ('blob:none', 'tree:1', 'object:type=tree', 'object:type=commit'):
            args = ('rev-list', '--objects', '--missing=print-info', '--filter=' + spec, '--filter-print-omitted')
            yield step(*args, '--topo-order', '--in-commit-order', merge)
            yield step(*args, '--date-order', '--children', '--count', merge)
            yield step(*args, '--date-order', '--filter-provided-objects', '--reverse', merge)


def missing_hidden_tree(r):
    omission_history(r)
    with missing_loose(r, 'HEAD:dir'):
        for spec in ('tree:1', 'tree:2', 'object:type=blob', 'object:type=tree'):
            args = ('rev-list', '--objects', '--missing=allow-promisor', '--filter=' + spec)
            yield step(*args, '--filter-print-omitted', 'HEAD')
            yield step(*args, '--topo-order', '--in-commit-order', 'HEAD')
            yield step(*args, '--children', '--count', 'HEAD')


def missing_tip_order(r):
    omission_history(r)
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    with missing_loose(r, 'HEAD~2'):
        for args in (('--parents',), ('--children',), ('--grep=tip',), ('--objects', '--in-commit-order')):
            yield step('rev-list', '--missing=print', '--topo-order', '--no-walk', *args, 'HEAD^', 'HEAD')
            yield step('rev-list', '--missing=print', '--author-date-order', '--no-walk=unsorted', *args, 'HEAD')


def pending_tip_order(r):
    side, merge = ordered_fork(r)
    r.env['GIT_COMMITTER_DATE'] = '@1700000100 +0000'
    r.setup('commit', '--allow-empty', '-qm', 'latest')
    for flags in (('--no-walk',), ('--no-walk=unsorted',), ('--no-walk', '--reverse'), ('--no-walk', '-1')):
        yield step('rev-list', '--topo-order', *flags, 'HEAD^', 'HEAD')
        yield step('log', '--format=%H', '--date-order', *flags, side, merge, 'HEAD')
        yield step('show', '-s', '--format=%H', '--author-date-order', *flags, 'HEAD^', 'HEAD')


def pending_show_walk(r):
    omission_history(r)
    for flags in (('--do-walk',), ('--no-walk', '--do-walk'), ('--do-walk', '--no-walk'),
                  ('--do-walk', '--reverse')):
        yield step('show', '-s', '--format=%s', *flags, 'HEAD')
        yield step('show', '--oneline', '--date-order', *flags, 'HEAD', 'HEAD^')
    yield step('show', '--topo-order', '--reverse', '-s', '--format=%H', 'HEAD:a', 'HEAD')


def pending_show_groups(r):
    grouped_objects(r)
    r.setup('branch', 'old', 'HEAD^')
    for group in ('--all', '--tags', '--tags=tree-*', '--branches', '--remotes=up', '--glob=refs/notes/*',
                  '--glob=custom', '--tags=absent'):
        yield step('show', '--date-order', '-s', '--format=%H', group)
        yield step('show', '--reverse', '--oneline', group)


def source_branches(r):
    seed(r)
    for branch in ('left', 'right'):
        r.setup('checkout', '-qb', branch, 'main')
        for i, path in enumerate(('a', 'b', 'c')):
            r.env['GIT_COMMITTER_DATE'] = f'@{1700000000 + 10 * i + (branch == "right")} +0000'
            r.write(path, (branch + path + '\n').encode())
            r.setup('add', '.')
            r.setup('commit', '-qm', branch + path)
    r.setup('tag', '-a', 'point', '-m', 'here', 'right~1')
    merge = r.setup('commit-tree', 'right^{tree}', '-p', 'left', '-p', 'right', '-m', 'join').strip().decode()
    r.setup('branch', 'join', merge)


def source_order(r):
    source_branches(r)
    for flags in (('--reverse',), ('--skip=2',), ('--reverse', '-3'), ('--topo-order', '--reverse')):
        yield step('log', '--format=%S:%s', *flags, 'left', 'right')
        yield step('log', '--oneline', '--source', *flags, 'left', 'left~1', 'right')
    yield step('show', '--do-walk', '--source', '-s', '--oneline', 'left', 'right')


def source_paths(r):
    source_branches(r)
    for names in (('left', 'right'), ('right', 'point'), ('left...right',), ('--branches',)):
        yield step('log', '--format=%S:%s', *names, '--', 'a')
        yield step('log', '--pretty=short', '--source', *names, '--', 'b')
        yield step('log', '--reverse', '--source', '--oneline', *names, '--', 'a')


def source_groups(r):
    source_branches(r)
    r.setup('checkout', '--detach', '-q', 'left^')
    for names in (('--all',), ('--glob=refs/heads/*',), ('--exclude=left', '--branches'), ('--tags',)):
        yield step('log', '--format=%S:%s', *names)
        yield step('log', '--source', '--oneline', '--reverse', *names)
    yield step('log', '--format=%S:%s', '--reflog')


def source_ranges(r):
    source_branches(r)
    for names in (('join^@',), ('join^!',), ('join^-2',), ('left...right',), ('right', '^main'),
                  ('--not', 'main', '--not', 'left', 'right')):
        yield step('log', '--boundary', '--format=%S:%s', *names)
        yield step('log', '--source', '--oneline', '--boundary', *names)


def source_formats(r):
    source_branches(r)
    for fmt in ('%+S:%s', '% S:%s', '%-S:%s'):
        yield step('log', '--format=' + fmt, 'left', 'right')
    for style in ('email', 'mboxrd', 'reference'):
        yield step('log', '--source', '--pretty=' + style, 'right')


def pending_show_sources(r):
    grouped_objects(r)
    r.setup('branch', 'old', 'HEAD^')
    for names in (('HEAD', 'old'), ('nested', 'HEAD'), ('HEAD', 'nested'), ('--branches',), ('--tags',), ('--all',)):
        yield step('show', '-s', '--format=%S:%s', *names)
        yield step('show', '--oneline', '--source', '--topo-order', *names)


def pending_show_exclusions(r):
    grouped_objects(r)
    for names in (('--exclude=tree-*', '--tags'), ('--exclude=refs/tags/*', '--all'), ('--branches', '--tags'),
                  ('--tags', 'HEAD'), ('HEAD', '--tags'), ('--exclude=main',), ('--exclude-hidden=fetch', '--tags')):
        yield step('show', '-s', '--format=%H', *names)


def missing_commit_walk(r):
    omission_history(r)
    with missing_loose(r, 'HEAD^'):
        for flags in [(), ('--parents',), ('--count',), ('--quiet',), ('-z',),
                      ('--missing-only',), ('--missing-only', '-z'), ('--reverse',)]:
            yield step('rev-list', '--missing=print-info', *flags, 'HEAD')
        yield step('rev-list', '--missing=allow-any', 'HEAD')
        yield step('rev-list', '--missing=allow-promisor', 'HEAD')


def missing_commit_limits(r):
    omission_history(r)
    with missing_loose(r, 'HEAD^'):
        for flags in [('-1',), ('-2',), ('--skip=1',), ('--skip=2',), ('--min-parents=1',),
                      ('--max-parents=0',), ('--first-parent',), ('--reverse', '-1')]:
            yield step('rev-list', '--missing=print', '--count', *flags, 'HEAD')
        yield step('rev-list', '--missing=allow-promisor', '-1', 'HEAD')
        yield step('rev-list', '--missing=allow-promisor', '--reverse', 'HEAD')
        yield step('rev-list', '--missing=print', '--grep=nested', 'HEAD')


def missing_tip_ids(r):
    omission_history(r)
    oid = 'f' * len(r.setup('rev-parse', 'HEAD').strip())
    for flags in [(), ('--objects',)]:
        yield step('rev-list', *flags, '--missing=allow-promisor', '--count', oid)
        yield step('rev-list', *flags, '--missing=allow-promisor', '--count', oid, 'HEAD')
        yield step('rev-list', *flags, '--missing=print-info', '-z', oid, oid)
        yield step('rev-list', *flags, '--missing=print', '--missing-only', '^' + oid, 'HEAD')


def missing_tip_links(r):
    omission_history(r)
    for name in ['HEAD^', 'HEAD:dir', 'HEAD:dir/large']:
        oid = r.setup('rev-parse', name).strip().decode()
        with missing_loose(r, name):
            for tip in (oid, '^' + oid):
                yield step('rev-list', '--objects', '--missing=print-info', '--missing-only', tip, 'HEAD')
                yield step('rev-list', '--objects', '--missing=allow-promisor', '--count', tip, 'HEAD')
            yield step('rev-list', '--missing=print-info', 'HEAD', oid)


def missing_promise_prefix(r):
    omission_history(r)
    for name in ['HEAD^', 'HEAD:dir', 'HEAD:dir/large']:
        with missing_loose(r, name):
            yield step('rev-list', '--objects', '--missing=allow-promisor', 'HEAD')
            yield step('rev-list', '--objects', '--missing=allow-promisor', '-z', 'HEAD')
            yield step('rev-list', '--missing=allow-promisor', '--count', 'HEAD')


def missing_promised_links(r):
    omission_history(r)
    mark_promisor(r, 'HEAD', 'HEAD^{tree}')
    r.setup('config', 'remote.offline.promisor', 'true')
    for name in ['HEAD^', 'HEAD:dir', 'HEAD:dir/large']:
        oid = r.setup('rev-parse', name).strip().decode()
        with missing_loose(r, name):
            yield step('rev-list', '--missing=allow-promisor', '--count', oid, 'HEAD')
            yield step('rev-list', '--objects', '--missing=allow-promisor', '--count', oid, 'HEAD')
            yield step('rev-list', '--objects', '--missing=print-info', '--missing-only', 'HEAD')
            yield step('rev-list', '--missing=allow-promisor', '--reverse', 'HEAD')
            yield step('rev-list', '--missing=allow-promisor', '--skip=1', 'HEAD')


def missing_parents(r):
    omission_history(r)
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    with missing_loose(r, 'HEAD^'):
        for flags in [('-1',), ('-2',), ('--skip=1',), ('--skip=2',), ('--min-parents=1',),
                      ('--max-parents=0',), ('--reverse', '-1'), ('--filter=object:type=tree',)]:
            yield step('rev-list', '--objects', '--missing=print-info', '--count', *flags, 'HEAD')
        yield step('rev-list', '--objects', '--missing=print', '-1', 'HEAD')
        yield step('rev-list', '--objects', '--missing=allow-promisor', '--count', 'HEAD')
        yield step('rev-list', '--objects', '--missing=print', '--count', '--grep=tip', '-1', 'HEAD')
        yield step('rev-list', '--objects', '--missing=print', '--count', '--grep=tip', 'HEAD')


def missing_counts(r):
    omission_history(r)
    with missing_loose(r, 'HEAD:dir/large'):
        for action in ('print', 'print-info', 'allow-any'):
            yield step('rev-list', '--objects', '--count', '--missing=' + action, 'HEAD')
        yield step('rev-list', '--objects', '--count', '--missing=print-info', '-z',
                   '--filter-print-omitted', '--filter=blob:limit=5', 'HEAD')
        yield step('rev-list', '--objects', '--missing=print', '--count', '--missing-only', 'HEAD')
        yield step('rev-list', '--objects', '--missing=print', '--disk-usage', '--missing-only', 'HEAD')
        yield step('rev-list', '--objects', '--missing=allow-promisor', '--count', 'HEAD')


def omitted_missing(r):
    omission_history(r)
    with missing_loose(r, 'HEAD:dir'):
        for spec in ('blob:none', 'tree:1', 'object:type=commit', 'object:type=blob'):
            yield step('rev-list', '--objects', '--missing=print-info', '--filter-print-omitted',
                       '--filter=' + spec, 'HEAD')
        for flags in [('-z',), ('--missing-only',), ('--in-commit-order',)]:
            yield step('rev-list', '--objects', '--missing=print', '--filter-print-omitted',
                       '--filter=blob:limit=5', *flags, 'HEAD')


def filters(r):
    seed(r)
    r.write('pattern', b'/z/\n')
    r.write('d/deep/file', b'shared\n')
    r.write('z/file', b'shared\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'paths')
    for spec in ('tree:0', 'tree:2', 'tree:3', 'blob:none', 'blob:limit=6', 'object:type=blob',
                 'sparse:oid=HEAD:pattern', 'combine:tree%3a2+blob:none'):
        yield step('rev-list', '--objects', '--filter=' + spec, 'HEAD')
    yield step('rev-list', '--objects', '--filter=tree:2', '--filter=blob:none', 'HEAD')
    yield step('rev-list', '--objects', '--filter=combine:tree:2++blob:none', 'HEAD')
    yield step('rev-list', '--objects', '--filter=combine:tree:1+combine:blob:none%2btree:0', 'HEAD')
    yield step('rev-list', '--objects', '--filter=tree:0', '--filter-provided-objects', 'HEAD:a')
    yield step('rev-list', '--objects', '--filter=blob:none', 'HEAD', 'HEAD:a')
    yield step('rev-list', '--objects', '--filter=object:type=tree', '--count', 'HEAD')
    yield step('rev-list', '--objects', '--filter=object:type=tree', '--filter-provided-objects', 'HEAD')
    yield step('rev-list', '--objects', '--filter=blob:none', '--filter-provided-objects', 'HEAD:a')
    yield step('rev-list', '--objects', '--filter=tree:0', '--stdin', data=b'HEAD\n')
    yield step('rev-list', '--objects', '--quiet', '--filter-print-omitted', '--filter=blob:none', 'HEAD^')


def message_tips(r):
    seed(r)
    # All dates tie. HEAD precedes the refs, then later names come first.
    r.setup('commit', '--allow-empty', '-qm', 'current match')
    for name in ('aa', 'zz'):
        oid = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD^', '-m', 'side match ' + name)
        r.setup('branch', name, oid.strip().decode())
    yield step('rev-parse', '--verify', ':/match')
    yield step('rev-list', '-1', ':/side', '--')
    r.setup('tag', '-a', '-m', 'annotation', 'last', 'aa')
    yield step('show', '-s', '--format=%s', ':/side', '--')
    yield step('merge-base', 'aa', ':/^side')
    yield step('rev-list', '-1', ':/!-current', '--')
    yield step('rev-parse', '--verify', 'HEAD^{/side}')
    r.setup('pack-refs', '--all')
    yield step('log', '-1', '--format=%H', ':/side', '--')
    r.setup('checkout', '-q', '--detach')
    r.setup('commit', '--allow-empty', '-qm', 'detached match')
    yield step('rev-parse', '--verify', ':/match')
    r.setup('worktree', 'add', '-q', '--detach', '../peer')
    r.setup('-C', '../peer', 'commit', '--allow-empty', '-qm', 'peer only')
    yield step('rev-parse', '--verify', '-q', ':/peer only')
    yield step('-C', '../peer', 'rev-parse', '--verify', ':/peer only')


def message_patterns(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', '!note 123: title', '-m', 'body line')
    r.setup('commit', '--allow-empty', '-qm', 'latest')
    yield step('rev-list', '-1', ':/!!note', '--')
    yield step('log', '-1', '--format=%s', ':/^!note.*body', '--')
    yield step('rev-list', '-1', ':/[[:digit:]]+', '--')
    yield step('rev-parse', '--verify', r'HEAD^{/\!note}')
    yield step('rev-parse', '--verify', r'HEAD^{/\w+}')
    yield step('rev-parse', '--verify', 'HEAD^{/(^first|[0-9])}')
    yield step('rev-parse', '--verify', 'HEAD^{/1[0-9]{2}:}')
    yield step('show', '-s', '--format=%s', 'HEAD^{/[0-9]{3}}^', '--')
    yield step('rev-list', '--count', ':/fi..t', '--')
    yield step('rev-parse', 'HEAD^{/fi..t}')
    yield step('show', '-s', '--format=%s', ':/la..st')
    yield step('show', '-s', '--format=%s', 'HEAD^{/la..st}')
    yield step('show', '-s', '--format=%s', ':/la.*t^!')
    yield step('rev-parse', ':/first..HEAD', 'HEAD~2..:/latest')
    yield step('rev-list', '--count', ':/first..HEAD')
    yield step('show', '-s', '--format=%s', ':/first..HEAD')
    yield step('rev-parse', ':/latest^!', ':/latest^@')
    yield step('show', '-s', '--format=%s', ':/latest^@')
    yield step('cat-file', '-p', 'HEAD^{/note 123:}:a')
    yield step('log', '--format=%s', 'HEAD^{/note 123:}:a')
    yield step('log', '--format=%s', 'HEAD^{/note}^{tree}')
    yield step('rev-parse', '--verify', 'HEAD^{/1[0-9]{2}:}:a')
    yield step('rev-parse', 'HEAD^{/}', 'HEAD^{/!-latest}', 'HEAD^{/!!note}:a')
    yield step('merge-base', 'HEAD', ':/^!note [0-9]+')


def message_paths(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'alpha 7')
    yield step('rev-list', '--count', ':/a')
    yield step('log', '-1', '--format=%s', ':/a')
    yield step('show', '-s', '--format=%s', ':/a')
    yield step('log', '-1', '--format=%s', ':/a', '--')
    yield step('log', '-1', '--format=%s', '--', ':/a')
    yield step('log', '-1', '--format=%s', ':/')
    yield step('rev-list', '--count', ':/[0-9]+')
    yield step('log', '-1', '--format=%s', ':/fi.*t')
    yield step('log', '-1', '--format=%s', ':/a*.txt')
    yield step('log', '-1', '--format=%s', 'HEAD^{/[abc}')


def revision_usage(r):
    seed(r)
    yield step('rev-list', '--count', ':/')
    yield step('rev-list', '--count', 'HEAD^{/[abc}')
    yield step('rev-list', '--', 'a')
    yield step('rev-list', '--ignore-missing')
    yield step('rev-list', '--3', 'HEAD')
    yield step('rev-list', '-g')
    yield step('rev-list', '--exclude-hidden=fetch', '--branches')


def message_errors(r):
    seed(r)
    yield step('rev-parse', '--verify', ':/')
    yield step('rev-parse', ':/')
    yield step('rev-parse', ':/absent')
    yield step('rev-parse', '--verify', ':/[abc')
    yield step('rev-parse', '--verify', ':/(?i)[F]irst')
    yield step('rev-parse', '--verify', '--quiet', 'HEAD^{/[abc}')
    yield step('log', ':/!invalid', '--')
    yield step('rev-list', 'HEAD^{/absent}', '--')
    yield step('show', '-s', ':/absent', '--')
    yield step('merge-base', 'HEAD', ':/absent')
    yield step('cat-file', '-t', ':/first')
    yield step('cat-file', '--filters', ':/first')
    yield step('cat-file', '-t', 'HEAD^{/first}')
    yield step('cat-file', '--batch-check', data=b':/first\n:/absent\nHEAD^{/first}\n')


def search(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'another')
    yield step('rev-list', '--author=.', '--grep', 'second', 'HEAD')
    yield step('rev-list', '--grep=SECOND', '-i', '--count', 'HEAD')
    yield step('rev-list', '--header', '--fixed-strings', '--author=', '--skip=1', '--max-count=1', 'HEAD')
    yield step('rev-list', '--pretty=%H', '--maximal-only', 'HEAD^', 'HEAD')
    yield step('log', '--sparse', '--graph', '--format=%s', '--', 'a')


def pulls(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'side\n')
    r.setup('commit', '-qam', 'side')
    r.setup('checkout', '-q', 'main')
    r.setup('merge', '-q', '--no-ff', '-m', 'pull', 'side')
    yield step('log', '--show-pulls', '--parents', '--format=%H %P', '--', 'a')
    yield step('log', '--show-pulls', '--simplify-merges', '--graph', '--format=%s', '--', 'a')


def broken_quote(r):
    r.setup('init', '-q', '--bare', '--object-format=' + r.algo, '"alt')
    oid = r.setup('-C', '"alt', 'hash-object', '-w', '--stdin', data=b'other').strip().decode()
    r.env['GIT_ALTERNATE_OBJECT_DIRECTORIES'] = '"alt/objects'
    yield step('cat-file', '-p', oid)


def alternate(r):
    seed(r)
    r.setup('clone', '-qs', '.', '../shared')
    yield step('-C', '../shared', 'rev-list', '--alternate-refs')
    yield step('-C', '../shared', 'log', '--oneline', '--source', '--alternate-refs')
    yield step('-C', '../shared', 'log', '--oneline', '--source', '--remotes=origin')
    yield step('-C', '../shared', 'rev-list', 'HEAD', '--not', '--alternate-refs')


def promised(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    r.setup('clone', '-qn', '--filter=blob:none', (r.base / 'repo').as_uri(), '../partial')
    yield step('-C', '../partial', 'rev-list', oid)
    yield step('-C', '../partial', 'cat-file', 'blob', oid)


def partial_cat(r, op, name):
    seed(r)
    r.write('data', b'next\n')
    r.setup('add', 'data')
    r.setup('commit', '-qm', 'next')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    tree = op == 'tree'
    target = r.setup('rev-parse', 'HEAD^{tree}' if tree else 'HEAD:data').strip().decode()
    unrelated = r.setup('rev-parse', 'HEAD:a').strip().decode()
    refs = r.setup('rev-parse', '--show-ref-format').strip().decode()
    dest = '../partial'
    at = ('-C', dest)
    r.setup('clone', '-qn', '--no-tags', '--ref-format=' + refs, '--filter=' + ('tree:0' if tree else 'blob:none'),
            r.root.as_uri(), dest)
    if name == 'tag':
        # Install just the tag. Updating a ref could fetch its target during setup.
        r.setup('tag', '-am', 'file', 'file', target)
        raw = r.setup('cat-file', 'tag', 'file')
        name = r.setup(*at, 'hash-object', '-t', 'tag', '-w', '--stdin', data=raw).strip().decode()
    missing = b'?' + target.encode()
    assert missing in r.setup(*at, 'rev-list', '--objects', '--missing=print', 'HEAD').splitlines()
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step(*at, 'cat-file', '-e', target)
    del r.env['GIT_NO_LAZY_FETCH']
    yield step(*at, 'cat-file', op, name or target)
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step(*at, 'cat-file', '-e', target)
    yield step(*at, 'cat-file', '-e', unrelated)
    objects = r.setup(*at, 'rev-list', '--objects', '--missing=print', 'HEAD').splitlines()
    assert missing not in objects and b'?' + unrelated.encode() in objects
    assert not (r.base / 'partial/.git/FETCH_HEAD').exists()
    r.setup(*at, 'fsck', '--full', '--strict')
    del r.env['GIT_NO_LAZY_FETCH']


def partial_readers(r):
    seed(r)
    old = r.setup('rev-parse', 'HEAD:a').strip()
    r.write('a', b'first\nsecond\n')
    r.setup('commit', '-qam', 'extend')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    for i, args in enumerate([('blame', 'a'), ('blame', '-C', 'a'), ('show', 'HEAD^:a'),
                              ('cat-file', '--batch'), ('rev-list', '--objects', 'HEAD'),
                              ('archive', '--format=tar', 'HEAD^')]):
        path = '../partial-' + str(i)
        r.setup('clone', '-q', '--filter=blob:none', r.root.as_uri(), path)
        yield step('-C', path, *args, data=old + b'\n' if args[0] == 'cat-file' else b'')
        r.env['GIT_NO_LAZY_FETCH'] = '1'
        yield step('-C', path, 'cat-file', '-e', old.decode())
        del r.env['GIT_NO_LAZY_FETCH']


def batch_filters(r):
    seed(r)
    data = b'HEAD\nHEAD:a\nmissing\n'
    yield step('cat-file', '--filter', 'blob:none', '--batch', data=data)
    yield step('cat-file', '--batch-command', '-Z', '--filter', 'object:type=blob',
               data=b'info HEAD\0contents HEAD:a\0')
    yield step('cat-file', '--filter', 'object:type=tree', '--batch-check', '--batch-all-objects')
    yield step('cat-file', '--filter=tree:1', '--no-filter', '-t', 'HEAD')
    yield step('cat-file', '--filters', '--path', '--filter', 'HEAD:a')
    for spec in ('blob:limit=0x6', 'blob:limit=010', 'blob:limit=09', 'blob:limit=18446744073709551616',
                 'combine:blob:none+object:type=blob', 'combine:blob:none++tree:1', 'combine:blob:none+bad',
                 'tree:bad', 'auto'):
        yield step('cat-file', '--batch-check', '--filter=' + spec, data=data)
    for tail in ((), ('--no-filter',), ('--no-filter', '--filter', 'blob:none')):
        yield step('cat-file', '--batch-check', '--filter', 'tree:1', '--filter=blob:none', *tail, data=data)
    yield step('cat-file', '--batch-check', '--filter=combine:tree%3a1+blob:none', '--no-filter', data=data)
    yield step('cat-file', '--batch-check', '--filter=blob:none', '--filter=bad', data=data)
    yield step('cat-file', '--batch-check', '--filter', data=data)


def batch_links(r):
    seed(r)
    r.write('sub/b', b'child\n')
    for name, target in [('link', 'a'), ('sub/up', '../link'), ('dir', 'sub'), ('missing', 'none'),
                         ('cycle', 'cycle'), ('outside', '../other')]:
        (r.root / name).symlink_to(target)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'links')
    data = b'HEAD:link\nHEAD:dir/up\nHEAD:missing\nHEAD:cycle\nHEAD:outside\nHEAD:a/b\nHEAD:none\n'
    yield step('cat-file', '--batch-check', '--follow-symlinks', data=data)
    yield step('cat-file', '--batch', '--follow-symlinks', '-Z', data=data.replace(b'\n', b'\0'))
    yield step('cat-file', '--batch-command', '--follow-symlinks', data=b'info HEAD:dir/b\ncontents HEAD:link\n')


def clone_connectivity(r):
    seed(r)
    args = ('rev-list', '--objects', '--stdin', '--not', '--all', '--alternate-refs',
            '--quiet', '--progress=Checking connectivity', '--connectivity-check=full')
    yield step(*args, data=r.setup('rev-parse', 'HEAD'))
    # During clone the ref backend exists but has not published its first ref.
    git = r.root / '.git'
    head = (git / 'HEAD').read_bytes()
    stack = git / 'reftable'
    if stack.is_dir():
        saved = {path: path.read_bytes() for path in stack.iterdir()}
        for path in saved:
            path.unlink()
    else:
        r.write('.git/HEAD', b'ref: refs/heads/.invalid\n')
    yield step(*args)
    if stack.is_dir():
        for path, data in saved.items():
            path.write_bytes(data)
    else:
        r.write('.git/HEAD', head)


def object_endpoints(r):
    seed(r)
    r.write('d/f', b'new\n')
    r.setup('add', 'd/f')
    r.setup('commit', '-qm', 'second: note')
    r.setup('commit', '--allow-empty', '-qm', 'latest')
    for name, target in (('tree', 'HEAD^{tree}'), ('blob', 'HEAD:a'), ('sub', 'HEAD:d'), ('tip', 'HEAD~1')):
        r.setup('tag', '-a', '-m', name, name, target)
        r.setup('tag', 'light-' + name, target)
    r.setup('tag', '-a', '-m', 'wrapped', 'wrapped', 'blob')
    r.setup('pack-refs', '--all')


def non_commit_tips(r):
    object_endpoints(r)
    yield step('log', '--format=%s', 'blob')
    yield step('log', '--format=%s', 'tree', 'HEAD', '^wrapped')
    yield step('rev-list', '--quiet', 'light-tree')
    yield step('rev-list', '--count', 'wrapped', '--', 'a')
    yield step('rev-list', '--count', 'HEAD', '--not', 'light-blob')
    yield step('rev-list', '--count', '--stdin', data=b'HEAD\n^blob\n')
    yield step('log', '--format=%s', 'tip', '--not', 'sub')
    yield step('show', '-s', '--format=%s', 'light-blob')
    yield step('rev-list', '--count', 'wrapped^!', '--')
    yield step('rev-list', '--count', 'tree^-', '--')
    yield step('log', '--format=%s', 'blob^@', '--')


def non_commit_ranges(r):
    object_endpoints(r)
    for spec in ('tree..HEAD', 'HEAD..wrapped', 'blob..tip', 'tree..sub', 'HEAD:a..HEAD', 'HEAD~2..HEAD:d'):
        yield step('rev-list', '--count', spec, '--')
        yield step('log', '--format=%s', spec, '--')
    yield step('rev-list', '--count', '...blob')
    yield step('log', '--format=%s', 'wrapped...tree')
    yield step('rev-list', '--objects', 'HEAD:d...tip')
    yield step('rev-list', '--count', 'tip...HEAD')


def pending_ranges(r):
    object_endpoints(r)
    for spec in ('HEAD:a..HEAD:d', 'HEAD:d..HEAD:a', 'HEAD:d..HEAD', 'HEAD..tree', 'tree..sub',
                 'blob..tip', 'tree..HEAD', 'HEAD^{tree}..', '..HEAD:a', 'HEAD~2..tip'):
        yield step('rev-list', '--objects', spec, '--')
    yield step('rev-list', '--objects', '--count', 'blob..tree')
    yield step('rev-list', '--objects', '--quiet', 'tree..HEAD')
    yield step('rev-list', '--objects', 'HEAD', '--not', 'tip..blob')
    yield step('rev-list', '--objects', '--no-object-names', 'HEAD:a..HEAD:d')


def pending_order(r):
    object_endpoints(r)
    for left, right in (('tree', 'blob'), ('blob', 'tree'), ('wrapped', 'tree'), ('HEAD:d', 'blob'),
                        ('light-blob', 'tree'), ('tree', 'tip'), ('sub', 'tree')):
        yield step('rev-list', '--objects', left, right)
    yield step('rev-list', '--objects', '--no-object-names', 'tree', 'HEAD:a', 'wrapped')
    yield step('rev-list', '--verify-objects', 'tree', 'blob', 'HEAD')
    yield step('rev-list', '--objects', '--count', 'blob', 'tree')


def pending_filters(r):
    object_endpoints(r)
    for spec in ('tree:0', 'blob:none'):
        for left, right in (('tree', 'blob'), ('blob', 'tree'), ('tree', 'HEAD:a'), ('HEAD:a', 'tree')):
            yield step('rev-list', '--objects', '--filter=' + spec, left, right)
        yield step('rev-list', '--objects', '--filter=' + spec, 'wrapped')
        yield step('rev-list', '--objects', '--filter=' + spec, '--filter-provided-objects', 'wrapped')
    yield step('rev-list', '--objects', '--filter=tree:0', 'tree', 'tip')
    yield step('rev-list', '--objects', '--filter=tree:0', 'blob..tree')


def pending_paths(r):
    object_endpoints(r)
    yield step('rev-list', '--objects', 'HEAD^{/second:}:a')
    yield step('rev-list', '--objects', ':0:a')
    yield step('rev-list', '--objects', 'HEAD:./a')
    yield step('-C', 'd', 'rev-list', '--objects', 'HEAD:./f', 'HEAD:../a')
    for path in ('a^!', 'a^@', 'a^-', 'a..b'):
        r.write(path, b'extra\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'paths')
    for spec in ('HEAD:a^!', 'HEAD:a^@', 'HEAD:a^-', 'HEAD:a..b'):
        yield step('rev-list', '--objects', spec, '--')
        yield step('log', '--format=%s', spec, '--')


def no_object_tips(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-qn', '--filter=blob:none', r.root.as_uri(), '../partial')
    for options in (('--ignore-missing',), ('--count', '--ignore-missing'), ()):
        yield step('-C', '../partial', 'rev-list', '--objects', *options, '--', oid)
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step('-C', '../partial', 'cat-file', '-e', oid)
    del r.env['GIT_NO_LAZY_FETCH']


def offline_objects(r):
    seed(r)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'next')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--filter=blob:none', r.root.as_uri(), '../partial')
    r.setup('-C', '../partial', 'remote', 'set-url', 'origin', '../missing')
    yield step('-C', '../partial', 'rev-list', '--objects', 'HEAD')
    yield step('-C', '../partial', 'rev-list', '--objects', '--missing=error', 'HEAD')


def mark_promisor(r, *names):
    ids = b''.join(r.setup('rev-parse', name) for name in names)
    pack = r.setup('pack-objects', '.git/objects/pack/pack', data=ids).strip().decode()
    r.write(f'.git/objects/pack/pack-{pack}.promisor', b'')


def promisor_boundary(r):
    seed(r)
    r.setup('branch', 'base')
    r.write('b', b'packed blob\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'middle')
    r.setup('tag', '-a', 'local-tag', '-m', 'local', 'base')
    r.write('c', b'local blob\n')
    r.setup('add', 'c')
    r.setup('commit', '-qm', 'tip')
    # The packed tree also points at a local blob independently reached from HEAD.
    mark_promisor(r, 'base', 'HEAD~1^{tree}', 'HEAD:b')
    r.setup('config', 'remote.offline.promisor', 'true')
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, 'HEAD')
    yield step(*args, '--count', 'HEAD')
    yield step(*args, '--objects', 'HEAD')
    yield step(*args, '--objects', '--count', 'HEAD')
    yield step(*args, '--objects', '--filter=blob:none', 'HEAD')
    yield step(*args, '--objects-edge', 'base..HEAD')
    yield step(*args, '--objects-edge-aggressive', 'local-tag')
    yield step(*args, '--objects', 'HEAD:b')
    yield step(*args, '--count', 'HEAD:b')
    yield step('rev-list', 'HEAD:a', 'HEAD^{tree}', 'base')
    yield step(*args, '--objects', '--missing=print', 'HEAD')
    mark_promisor(r, 'local-tag')
    yield step(*args, '--objects', 'local-tag')


def promisor_gaps(r):
    seed(r)
    r.write('dir/b', b'nested\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested')
    # The missing subtree should not leave a dangling cache-tree pointer.
    (r.root / '.git/index').unlink()
    ids = []
    for i, name in enumerate(('HEAD^', 'HEAD:dir', 'HEAD:a')):
        oid = r.setup('rev-parse', name).strip().decode()
        tag = f'promise-{i}'
        r.setup('tag', '-a', tag, '-m', tag, oid)
        mark_promisor(r, tag)
        r.setup('tag', '-d', tag)
        (r.root / '.git/objects' / oid[:2] / oid[2:]).unlink()
        ids.append(oid)
    r.setup('config', 'remote.offline.promisor', 'true')
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, 'HEAD')
    yield step(*args, '--objects', 'HEAD')
    yield step(*args, '--objects', '--count', 'HEAD')
    yield step(*args, ids[0] + '^@')
    for oid in ids:
        yield step(*args, '--objects', oid)
        yield step(*args, '--ignore-missing', '--objects-edge-aggressive', oid)
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    for oid in ids:
        yield step('cat-file', '-e', oid)
    del r.env['GIT_NO_LAZY_FETCH']


def promised_fork(r):
    seed(r)
    r.setup('branch', 'base')
    middle = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'base', '-m', 'middle').strip().decode()
    r.setup('tag', '-a', 'promise', '-m', 'promise', middle)
    mark_promisor(r, 'promise')
    r.setup('tag', '-d', 'promise')
    for branch in ('side', 'other'):
        r.write(branch, branch.encode())
        r.setup('add', branch)
        tree = r.setup('write-tree').strip().decode()
        tip = r.setup('commit-tree', tree, '-p', middle, '-m', branch).strip().decode()
        r.setup('branch', branch, tip)
    merge = r.setup('commit-tree', tree, '-p', 'other', '-p', 'side', '-m', 'merge').strip().decode()
    r.setup('update-ref', 'refs/heads/main', merge)
    mark_promisor(r, 'base', 'HEAD:side')
    r.setup('config', 'remote.offline.promisor', 'true')
    return middle


def promisor_marks(r):
    middle = promised_fork(r)
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, '--left-right', 'side...other')
    yield step(*args, '--boundary', '--left-right', '--count', 'side...other')
    yield step(*args, '--boundary', '--parents', 'HEAD', '^side')
    yield step(*args, '--boundary', '--children', '--first-parent', 'HEAD')
    yield step(*args, '--boundary', '-z', '-1', 'HEAD')
    (r.root / '.git/objects' / middle[:2] / middle[2:]).unlink()
    yield step(*args, '--boundary', '--parents', 'HEAD')
    yield step(*args, '--boundary', '--reverse', '--children', 'HEAD')
    yield step(*args, '--boundary', '--author-date-order', 'HEAD')
    yield step(*args, '--boundary', '--author-date-order', '--count', 'HEAD')
    yield step(*args, '--left-right', 'side...other')
    yield step(*args, '--objects', 'side...other', '--')
    yield step(*args, '--stdin', data=b'side...other\n')
    mark_promisor(r, 'side')
    yield step(*args, '--boundary', '--parents', '--first-parent', 'HEAD')
    yield step(*args, '--boundary', '--parents', '--first-parent', 'HEAD', '^other')
    yield step(*args, '--boundary', '--children', '--date-order', 'HEAD')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step('cat-file', '-e', middle)


def promisor_tips(r):
    middle = promised_fork(r)
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, '--no-walk', 'base', 'HEAD', '--')
    yield step(*args, '--no-walk=unsorted', 'other', 'side', '--')
    yield step(*args, '--no-walk', '--children', '--all')
    yield step(*args, '--no-walk', '--objects-edge', 'HEAD', '^side')
    mark_promisor(r, 'side')
    (r.root / '.git/objects' / middle[:2] / middle[2:]).unlink()
    yield step(*args, '--no-walk', '--objects', '--all')
    yield step(*args, '--no-walk', '--count', 'side', 'other', '--')
    yield step(*args, '--no-walk', '--parents', 'HEAD', '^side')


def boundary_order(r):
    promised_fork(r)
    for order in ('--topo-order', '--date-order', '--author-date-order'):
        yield step('rev-list', '--boundary', '--first-parent', '--parents', order, '--all')
        yield step('rev-list', '--boundary', order, '-1', 'HEAD')
    yield step('rev-list', '--boundary', '--parents', 'HEAD', '^side')
    yield step('rev-list', '--boundary', '--children', '--first-parent', 'HEAD')
    yield step('rev-list', '--boundary', '--reverse', '-1', 'HEAD')


def path_fork(r):
    middle = promised_fork(r)
    # Each parent supplies a different path to the merge.
    r.setup('update-index', '--force-remove', 'side')
    tree = r.setup('write-tree').strip().decode()
    other = r.setup('commit-tree', tree, '-p', middle, '-m', 'other').strip().decode()
    r.setup('update-ref', 'refs/heads/other', other)
    merge = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'other', '-p', 'side', '-m', 'merge').strip().decode()
    tip = r.setup('commit-tree', 'HEAD^{tree}', '-p', merge, '-m', 'tip').strip().decode()
    r.setup('update-ref', 'refs/heads/main', tip)
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    return r.root / '.git/objects' / middle[:2] / middle[2:]


def promisor_paths(r):
    hole = path_fork(r)
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--first-parent', '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--full-history', '--parents', 'HEAD', '--', 'missing')
    yield step(*args, '--children', 'HEAD', '--', 'other')
    yield step(*args, '--stdin', '--objects', data=b'HEAD\n--\nside\n')
    yield step(*args, '--objects', 'HEAD', '--', 's*')
    yield step(*args, '--parents', 'HEAD', '--', ':(glob)other')
    yield step(*args, '--no-walk', '--parents', 'side', '--', 'side')
    hole.unlink()
    yield step(*args, '--no-walk', '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--no-walk', '--children', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--boundary', '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--parents', 'other', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--parents', '--first-parent', 'HEAD', '--', 'other')
    yield step(*args, '--sparse', '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--children', 'HEAD', '--', 'side')
    assert not hole.exists()


def promisor_path_errors(r):
    hole = path_fork(r)
    hole.unlink()
    args = ('rev-list', '--exclude-promisor-objects')
    for flags in ((), ('--parents',), ('--objects',), ('--full-history',), ('--full-history', '--boundary'),
                  ('--full-history', '--reverse'), ('--full-history', '--children'), ('--first-parent',)):
        yield step(*args, *flags, 'HEAD', '--', 'side')
    yield step(*args, '--full-history', '-1', 'HEAD', '^base', '--', 'side')
    yield step(*args, '--date-order', 'other', 'side', '--', 'side')
    mark_promisor(r, 'side')
    yield step(*args, '--no-walk', 'side', '--', 'side')
    yield step(*args, '--boundary', 'HEAD', '--', 'side')
    yield step(*args, '--objects-edge', 'HEAD', '^side', '--', 'side')
    yield step(*args, '--sparse', '--parents', 'HEAD', '^side', '--', 'side')
    assert not hole.exists()


def promisor_path_graph(r):
    hole = path_fork(r)
    r.setup('commit-graph', 'write', '--reachable', '--changed-paths')
    saved = hole.read_bytes()
    hole.unlink()
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--boundary', 'HEAD', '--', 'side')
    yield step(*args, '--full-history', '--children', 'HEAD', '--', 'other')
    yield step('-c', 'core.commitGraph=false', *args, '--parents', 'HEAD', '--', 'side')
    mark_promisor(r, 'side')
    yield step(*args, '--full-history', '--parents', 'HEAD', '--', 'other')
    yield step(*args, '--sparse', '--topo-order', '--parents', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--date-order', '--boundary', 'HEAD', '--', 'side')
    yield step(*args, '--sparse', '--date-order', '--children', 'HEAD', '--', 'side')
    yield step(*args, '--full-history', '--topo-order', '--parents', 'HEAD', '--', 'other')
    assert not hole.exists()
    hole.write_bytes(saved)


def promisor_order(r):
    middle = promised_fork(r)
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, '--topo-order', '--children', 'HEAD')
    yield step(*args, '--date-order', '--objects-edge', 'HEAD')
    yield step(*args, '--author-date-order', '--objects', 'other', 'side')
    yield step(*args, '--author-date-order', '--objects', 'other', 'side', '--')
    yield step(*args, '--objects-edge', middle)
    (r.root / '.git/objects' / middle[:2] / middle[2:]).unlink()
    for order in ('--topo-order', '--date-order', '--author-date-order'):
        yield step(*args, order, '--parents', 'HEAD')
        yield step(*args, order, '--children', 'HEAD')
        yield step(*args, order, '--objects', 'HEAD')
        yield step(*args, order, '--count', 'other', 'side')
        yield step(*args, order, '--count', 'other', 'side', '--')
    yield step(*args, '--children', '--reverse', 'HEAD')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step('cat-file', '-e', middle)


def promisor_edges(r):
    middle = promised_fork(r)
    args = ('rev-list', '--exclude-promisor-objects', '--objects-edge')
    yield step(*args, '--topo-order', 'HEAD')
    yield step(*args, '--children', 'HEAD')
    yield step(*args, 'side..HEAD')
    (r.root / '.git/objects' / middle[:2] / middle[2:]).unlink()
    yield step(*args, '--topo-order', 'side..HEAD')
    yield step(*args, '--date-order', '--exclude-first-parent-only', 'HEAD', '^side')
    yield step(*args, '--date-order', '--exclude-first-parent-only', 'HEAD', '^side', '--')
    mark_promisor(r, 'side')
    yield step(*args, '--author-date-order', 'HEAD')
    yield step(*args, '--topo-order', 'other', 'side')
    yield step(*args, '--topo-order', 'other', 'side', '--')
    yield step(*args, '--topo-order', '--first-parent', 'HEAD')


def promisor_graph(r):
    middle = promised_fork(r)
    r.setup('commit-graph', 'write', '--reachable')
    args = ('rev-list', '--exclude-promisor-objects')
    yield step(*args, '--topo-order', '--objects-edge', 'HEAD')
    yield step(*args, '--date-order', '--objects-edge', 'HEAD', '^side', '--')
    path = r.root / '.git/objects' / middle[:2] / middle[2:]
    saved = path.read_bytes()
    path.unlink()
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step(*args, '--topo-order', '--parents', 'HEAD')
    yield step(*args, '--date-order', '--children', 'HEAD')
    yield step(*args, '--author-date-order', '--objects', 'HEAD')
    yield step(*args, '--topo-order', '--objects', 'HEAD')
    yield step(*args, '--topo-order', '--count', 'HEAD')
    yield step('-c', 'core.commitGraph=false', *args, '--topo-order', '--count', 'HEAD')
    yield step('cat-file', '-e', middle)
    # Restore the fixture's missing object before verifying the graph.
    assert not path.exists()
    path.write_bytes(saved)


def promisor_input(r):
    middle = promised_fork(r)
    (r.root / '.git/objects' / middle[:2] / middle[2:]).unlink()
    args = ('rev-list', '--exclude-promisor-objects', '--stdin')
    yield step(*args, data=b'HEAD\n')
    yield step(*args, '--objects', data=b'HEAD\n^base\n')
    yield step(*args, '--children', data=b'other\nside\n')
    yield step(*args, '--topo-order', '--count', data=b'HEAD\n--not\nside\n')
    yield step(*args, '--date-order', '--parents', data=b'--branches\n')
    yield step(*args, '--objects-edge', data=b'side..HEAD\n')
    yield step(*args, '--count', data=b'')
    yield step(*args, '--count', data=b'HEAD\n\nside\n')
    yield step(*args, '--count', data=middle.encode() + b'\n')
    yield step('rev-list', '--stdin', '--count', data=b'base\r\n')
    yield step(*args, data=b'--invalid\n')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step('cat-file', '-e', middle)


def promisor_connectivity(r):
    seed(r)
    parent = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'missing').strip().decode()
    r.setup('tag', '-a', 'promise', '-m', 'promise', parent)
    mark_promisor(r, 'promise')
    r.setup('tag', '-d', 'promise')
    r.write('b', b'local only\n')
    r.setup('add', 'b')
    tree = r.setup('write-tree').strip().decode()
    tip = r.setup('commit-tree', tree, '-p', parent, '-m', 'local')
    blob = r.setup('rev-parse', ':b').strip().decode()
    (r.root / '.git/objects' / parent[:2] / parent[2:]).unlink()
    r.setup('config', 'remote.offline.promisor', 'true')
    args = ('rev-list', '--objects', '--stdin', '--not', '--all', '--quiet', '--exclude-promisor-objects')
    for mode in ('full', 'auto', 'incremental'):
        yield step(*args, '--connectivity-check=' + mode, data=tip)
    # A promised parent is not a valid explicit root in either input order.
    missing = parent.encode() + b'\n'
    for roots in (missing + tip, tip + missing):
        yield step(*args, '--connectivity-check=full', data=roots)
    # A remote promise for the parent does not cover a local tree or its blob.
    for oid in (blob, tree):
        path = r.root / '.git/objects' / oid[:2] / oid[2:]
        saved = path.read_bytes()
        path.unlink()
        yield step(*args, '--connectivity-check=full', data=tip)
        yield step('rev-list', '--objects', '--exclude-promisor-objects', tip.strip().decode())
        path.write_bytes(saved)


def partial_walk(r):
    seed(r)
    r.write('dir/file', b'child\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'nested')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    r.setup('clone', '-qn', '--filter=tree:0', r.root.as_uri(), '../partial')
    for mode in ('allow-promisor', 'print', 'error', 'print'):
        yield step('-C', '../partial', 'rev-list', '--objects', '--missing=' + mode, 'HEAD')


def graft_advice(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    for data in (b'', r.setup('rev-parse', 'HEAD')):
        r.write('.git/info/grafts', data)
        yield step('rev-list', '--count', 'HEAD')
        yield step('-c', 'advice.graftFileDeprecated=false', 'log', '--format=%s')
        r.env['GIT_ADVICE'] = '0'
        yield step('rev-list', '--count', 'HEAD')
        del r.env['GIT_ADVICE']


def graft(r):
    seed(r)
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.write('.git/info/grafts', r.setup('rev-parse', 'HEAD').strip() + b' ' + base + b'\n')
    yield step('-c', 'advice.graftFileDeprecated=false', 'rev-parse', 'HEAD^')
    yield step('-c', 'advice.graftFileDeprecated=false', 'log', '--decorate', '--format=%h:%p%d')


def crlf(r):
    seed(r)
    r.setup('commit', '--allow-empty', '--cleanup=verbatim', '-qF', '-', data=b'title\r\nnext\r\n\r\nbody\r\n')
    yield step('show', '-s', '--format=%s%n%b', 'HEAD')


cases = {
    'revision.historical-lines': historical_lines,
    'revision.mixed-show': mixed_show,
    'revision.history-selection': history_selection,
    'revision.search-origins': search_origins,
    'revision.search-reflog': search_reflog,
    'revision.grep-named-blobs': grep_named_blobs,
    'revision.grep-operands': grep_operands,
    'revision.grep-effective-commit': lambda r: grep_effective(r, 'HEAD', 'HEAD^^'),
    'revision.grep-effective-tree': lambda r: grep_effective(r, 'HEAD^{tree}', 'HEAD^^^{tree}'),
    'revision.grep-effective-subtree': lambda r: grep_effective(r, 'HEAD:dir', 'HEAD^^:dir'),
    'revision.grep-effective-tag': lambda r: grep_effective(r, 'v', 'u'),
    'revision.grep-index-images': grep_index_images,
    'revision.grep-child-image': grep_child_image,
    'revision.grep-converted-images': grep_converted_images,
    'revision.grep-origins': grep_origins,
    'revision.search-errors': search_errors,
    'revision.search-brackets': search_brackets,
    'revision.search-anchors': search_anchors,
    'revision.search-anchor-messages': search_anchor_messages,
    'revision.search-repetition': search_repetition,
    'revision.search-basic-operators': search_basic_operators,
    'revision.search-backslash-sets': search_backslash_sets,
    'revision.search-intervals': search_intervals,
    'revision.search-empty-branches': search_empty_branches,
    'revision.grep-sources': grep_sources,
    'revision.grep-standalone-attributes': grep_standalone_attributes,
    'revision.grep-directory-attributes': grep_directory_attributes,
    'revision.grep-depth': grep_depth,
    'revision.grep-object-modes': grep_object_modes,
    'revision.partial-readers': partial_readers,
    'revision.partial-cat-path': lambda r: partial_cat(r, 'blob', 'HEAD:data'),
    'revision.partial-cat-id': lambda r: partial_cat(r, 'blob', None),
    'revision.partial-cat-tag': lambda r: partial_cat(r, 'blob', 'tag'),
    'revision.partial-cat-tree': lambda r: partial_cat(r, 'tree', 'HEAD'),
    'revision.partial-cat-type': lambda r: partial_cat(r, '-t', None),
    'revision.partial-cat-size': lambda r: partial_cat(r, '-s', None),
    'revision.partial-cat-pretty': lambda r: partial_cat(r, '-p', None),
    'revision.offline-objects': offline_objects,
    'revision.promisor-boundary': promisor_boundary,
    'revision.promisor-gaps': promisor_gaps,
    'revision.promisor-connectivity': promisor_connectivity,
    'revision.promisor-marks': promisor_marks,
    'revision.promisor-tips': promisor_tips,
    'revision.boundary-order': boundary_order,
    'revision.promisor-paths': promisor_paths,
    'revision.promisor-path-errors': promisor_path_errors,
    'revision.promisor-path-graph': promisor_path_graph,
    'revision.promisor-order': promisor_order,
    'revision.promisor-edges': promisor_edges,
    'revision.promisor-input': promisor_input,
    'revision.promisor-graph': promisor_graph,
    'revision.clone-connectivity': clone_connectivity,
    'revision.no-object-tips': no_object_tips,
    'revision.non-commit-tips': non_commit_tips,
    'revision.non-commit-ranges': non_commit_ranges,
    'revision.pending-ranges': pending_ranges,
    'revision.pending-paths': pending_paths,
    'revision.pending-order': pending_order,
    'revision.pending-filters': pending_filters,
    'revision.batch-links': batch_links,
    'revision.batch-filters': batch_filters,
    'revision.graph-tips': graph_tips,
    'revision.graph-absent-tip': graph_absent_tip,
    'revision.explicit-child': explicit_child,
    'revision.history-output': history_output,
    'revision.quiet-output': quiet_output,
    'revision.shared-graph': shared_graph,
    'revision.current-graph': current_graph,
    'revision.graph-layer-spelling': graph_layer_spelling,
    'revision.filter-backups': filter_backups,
    'revision.filter-delete': filter_delete,
    'revision.filter-backup-prefixes': filter_backup_prefixes,
    'revision.bisect-stale': bisect_stale,
    'revision.bisect-stale-paths': bisect_stale_paths,
    'revision.bisect-paths': bisect_paths,
    'revision.gitlink-heading': gitlink_heading,
    'rev-parse.prefix': parse_prefix,
    'rev-parse.verify-options': verify_options,
    'rev-parse.verify-late': verify_late,
    'rev-parse.verify-expansions': verify_expansions,
    'rev-parse.verify-short': verify_short,
    'rev-parse.prefix-objects': prefix_objects,
    'rev-parse.prefix-peel': prefix_peel,
    'rev-parse.object-refname': object_refname,
    'revision.abbreviation-widths': abbreviation_widths,
    'rev-parse.verify-ambiguous': verify_ambiguous,
    'rev-parse.filters': parse_filters,
    'rev-parse.quoted': parse_quoted,
    'rev-parse.selection': parse_selection,
    'rev-parse.ref-names': parse_ref_names,
    'revision.ancestry': ancestry,
    'revision.linked-reflogs': linked_reflogs,
    'revision.local-upstream': local_upstream,
    'revision.metadata-names': metadata_names,
    'revision.selectors': selectors,
    'revision.mark-prior-entries': prior_entries,
    'revision.mark-prior-tracking': prior_tracking,
    'revision.mark-push-entries': push_entries,
    'revision.mark-tracking-cutoffs': tracking_cutoffs,
    'revision.mark-prior-collision': prior_collision,
    'revision.mark-remote': remote_marks,
    'revision.mark-prior-missing': prior_missing,
    'revision.mark-negative': negative_marks,
    'revision.mark-prior-detached': prior_detached,
    'revision.mark-prior-dropped': prior_dropped,
    'revision.mark-quiet': quiet_marks,
    'revision.push-mark-default': push_mark_default,
    'revision.push-mark-missing': push_mark_missing,
    'revision.push-mark-policies': push_mark_policies,
    'revision.push-mark-triangular': push_mark_triangular,
    'revision.push-mark-explicit': push_mark_explicit,
    'revision.push-mark-exclusions': push_mark_exclusions,
    'revision.push-mark-invalid-config': push_mark_invalid_config,
    'revision.branch-defaults': revision_branch_defaults,
    'revision.reflog-ancestry': reflog_ancestry,
    'revision.reflog-entry-suffixes': reflog_entry_suffixes,
    'revision.reflog-ranges': reflog_ranges,
    'revision.reflog-parent-sets': reflog_parent_sets,
    'revision.reflog-nonref-tips': reflog_nonref_tips,
    'revision.reflog-tag-parents': reflog_tag_parents,
    'revision.bad-suffix': revision_bad_suffix,
    'revision.selector-empty': selector_empty,
    'revision.selector-symbolic': selector_symbolic,
    'revision.selector-dropped': selector_dropped,
    'revision.selector-implicit': selector_implicit,
    'revision.selector-collision': selector_collision,
    'revision.selector-ambiguous': selector_ambiguous,
    'revision.selector-absent': selector_absent,
    'revision.selector-epoch': selector_epoch,
    'revision.selector-old-date': selector_old_date,
    'revision.counts': counts,
    'revision.bitmap': bitmap,
    'revision.bitmap-layers': bitmap_layers,
    'revision.layered-frontier': layered_frontier,
    'revision.kept': kept,
    'revision.object-union': object_union,
    'revision.object-heading': object_heading,
    'revision.object-operands': object_operands,
    'revision.object-errors': object_errors,
    'revision.object-show': object_show,
    'revision.object-merges': object_merges,
    'revision.signature-merge-parents': signature_merge_parents,
    'revision.merge-remerge-formats': remerge_formats,
    'revision.merge-first-parent-formats': first_parent_formats,
    'revision.merge-mode-order': merge_mode_order,
    'revision.merge-mode-values': merge_mode_values,
    'revision.merge-status-combined': merge_status_combined,
    'revision.merge-status-parents': merge_status_parents,
    'revision.merge-status-implicit': merge_status_implicit,
    'revision.prefix-combined': prefix_combined,
    'revision.prefix-records': prefix_records,
    'revision.decoration-covers': decoration_covers,
    'revision.decoration-tags': lambda r: decoration_tags(r, False),
    'revision.decoration-packed': lambda r: decoration_tags(r, True),
    'revision.decoration-nested': decoration_nested,
    'revision.decoration-colours': decoration_colours,
    'revision.decoration-aliases': decoration_aliases,
    'revision.reflog-patches': reflog_patches,
    'revision.reflog-limits': reflog_limits,
    'revision.empty-head-log': empty_head_log,
    'revision.empty-head-selectors': empty_head_selectors,
    'revision.bisect-gitlink': bisect_gitlink,
    'revision.everyday': everyday,
    'revision.release-history': release_history,
    'revision.pending-history': pending_history,
    'revision.perl-search': perl_search,
    'revision.tree-attributes': tree_attributes,
    'revision.reflog-tag-tip': reflog_tag_tip,
    'revision.reflog-tag-entries': reflog_tag_entries,
    'revision.reflog-tag-selectors': reflog_tag_selectors,
    'revision.reflog-tag-order': reflog_tag_order,
    'revision.reflog-tag-ranges': reflog_tag_ranges,
    'revision.reflog-tag-exclusions': reflog_tag_exclusions,
    'revision.reflog-tag-groups': reflog_tag_groups,
    'revision.reflog-tag-frontier': reflog_tag_frontier,
    'revision.reflog-tag-preparsed': reflog_tag_preparsed,
    'revision.reflog-tag-no-walk': reflog_tag_no_walk,
    'revision.reflog-tag-limit-order': reflog_tag_limit_order,
    'revision.reflog-tag-merge': reflog_tag_merge,
    'revision.reflog-tag-gaps': reflog_tag_gaps,
    'revision.reflog-tag-clock': reflog_tag_clock,
    'revision.reflog-tag-filenames': reflog_tag_filenames,
    'revision.reflog-boundary-limits': reflog_boundary_limits,
    'revision.reflog-boundary-filters': reflog_boundary_filters,
    'revision.reflog-boundary-tags': reflog_boundary_tags,
    'revision.reflog-boundary-merge': reflog_boundary_merge,
    'revision.reflog-boundary-prefix': reflog_boundary_prefix,
    'revision.reflog-boundary-paths': reflog_boundary_paths,
    'revision.reflog-boundary-repeated': reflog_boundary_repeated,
    'revision.reflog-boundary-formats': reflog_boundary_formats,
    'revision.reflog-boundary-sides': reflog_boundary_sides,
    'revision.reflog-rev-headers': reflog_rev_headers,
    'revision.reflog-rev-nul': reflog_rev_nul,
    'revision.reflog-shallow': reflog_shallow,
    'revision.reflog-graft': reflog_graft,
    'revision.comparison-graft': comparison_graft,
    'revision.comparison-shallow': comparison_shallow,
    'revision.comparison-parent': comparison_parent,
    'revision.comparison-chain': comparison_chain,
    'revision.comparison-replace-graft': comparison_replace_graft,
    'revision.comparison-replace-root': comparison_replace_root,
    'revision.comparison-lines': comparison_lines,
    'revision.blame-commit': blame_commit,
    'revision.blame-blob': blame_blob,
    'revision.blame-parent-blob': blame_parent_blob,
    'revision.blame-tree': blame_tree,
    'revision.blame-subtree': blame_subtree,
    'revision.blame-sources': blame_sources,
    'revision.blame-similarity': blame_similarity,
    'revision.blame-bare-ignore': blame_bare_ignore,
    'revision.blame-contents': blame_contents,
    'revision.blame-contents-conversion': blame_contents_conversion,
    'revision.comparison-paths': comparison_paths,
    'revision.comparison-side-paths': comparison_side_paths,
    'revision.comparison-first-edges': comparison_first_edges,
    'revision.comparison-follow': comparison_follow,
    'revision.comparison-follow-each': comparison_follow_each,
    'revision.comparison-follow-skip': comparison_follow_skip,
    'revision.reflog-tag-missing': reflog_tag_missing,
    'revision.signature-pgp-capture': signature_pgp_capture,
    'revision.signature-x509-capture': signature_x509_capture,
    'revision.signature-escape': signature_escape,
    'revision.signature-modifiers': signature_modifiers,
    'revision.signature-revisions': signature_revisions,
    'revision.signature-reflogs': signature_reflogs,
    'revision.signature-reports': signature_reports,
    'revision.signature-quiet': signature_quiet,
    'revision.signature-report-order': signature_report_order,
    'revision.signature-unavailable': signature_unavailable,
    'revision.signature-ssh-config': signature_ssh_config,
    'revision.signature-grades': signature_grades,
    'revision.signature-listing': signature_listing,
    'revision.signature-bad-armor': signature_bad_armor,
    'revision.signature-identity': signature_identity,
    'revision.signature-lazy': signature_lazy,
    'revision.signature-filtered': signature_filtered,
    'revision.signature-prefix': signature_prefix,
    'revision.signature-reflog-prefix': signature_reflog_prefix,
    'revision.signature-separator': signature_separator,
    'revision.signature-reflog-headers': signature_reflog_headers,
    'revision.signature-reflog-mail': signature_reflog_mail,
    'revision.reflog-namespaces': reflog_namespaces,
    'revision.reflog-mixed-tips': reflog_mixed_tips,
    'revision.reflog-repeated-groups': reflog_repeated_groups,
    'revision.reflog-exclusions': reflog_exclusions,
    'revision.reflog-hidden': reflog_hidden,
    'revision.reflog-single-worktree': reflog_single_worktree,
    'revision.reflog-group-aliases': reflog_group_aliases,
    'revision.reflog-empty-groups': reflog_empty_groups,
    'revision.reflog-negative': reflog_negative,
    'revision.reflog-glob-operand': reflog_glob_operand,
    'revision.reflog-alias-selectors': reflog_alias_selectors,
    'revision.reflog-short-names': reflog_short_names,
    'revision.reflog-remote-names': reflog_remote_names,
    'revision.reflog-mapped': reflog_mapped,
    'revision.reflog-modifiers': reflog_modifiers,
    'revision.reflog-layout': reflog_layout,
    'revision.reflog-values': reflog_values,
    'revision.reflog-reference': reflog_reference,
    'revision.reflog-labels': reflog_labels,
    'revision.pretty-label-colours': pretty_label_colours,
    'revision.pretty-notes-fields': pretty_notes_fields,
    'revision.pretty-notes-mail': pretty_notes_mail,
    'revision.reflog-notes-fanout': reflog_notes_fanout,
    'revision.notes-repeated': notes_repeated,
    'revision.notes-reset': notes_reset,
    'revision.notes-standard': notes_standard,
    'revision.notes-patterns': notes_patterns,
    'revision.notes-unknown': notes_unknown,
    'revision.notes-config': notes_config,
    'revision.notes-implicit': notes_implicit,
    'revision.notes-search': notes_search,
    'revision.notes-bytes': notes_bytes,
    'revision.notes-encoding': notes_encoding,
    'revision.pretty-unknown-fields': pretty_unknown_fields,
    'revision.rev-list-pretty-fields': revision_pretty_fields,
    'revision.reflog-formats': reflog_formats,
    'revision.history-options': history_options,
    'revision.bisect-mailmap': bisect_mailmap,
    'revision.pretty-tab-cells': pretty_tab_cells,
    'revision.pretty-tab-controls': pretty_tab_controls,
    'revision.pretty-tab-encoding': pretty_tab_encoding,
    'revision.pretty-headers': pretty_headers,
    'revision.pretty-rows': pretty_rows,
    'revision.rename-limits': rename_limits,
    'revision.rename-advice': rename_advice,
    'revision.rename-scores': rename_scores,
    'revision.rename-empty': rename_empty,
    'revision.rename-follow': rename_follow,
    'revision.rename-reflog': rename_reflog,
    'revision.rename-validation': rename_validation,
    'revision.mail-titles': mail_titles,
    'revision.mail-cover-title': mail_cover_title,
    'revision.mail-spacing': mail_spacing,
    'revision.mail-address': mail_address,
    'revision.mail-encoded': mail_encoded,
    'revision.mail-charset': mail_charset,
    'revision.pretty-wrap-spacing': pretty_wrap_spacing,
    'revision.pretty-wrap-lines': pretty_wrap_lines,
    'revision.pretty-wrap-series': pretty_wrap_series,
    'revision.pretty-wrap-switch': pretty_wrap_switch,
    'revision.pretty-cells': pretty_cells,
    'revision.pretty-colour-padding': pretty_colour_padding,
    'revision.pretty-record-boundaries': pretty_record_boundaries,
    'revision.object-rows': object_rows,
    'revision.graph-tracking': graph_tracking,
    'revision.split-failure': split_failure,
    'revision.short-reverse': short_reverse,
    'revision.approx-dates': approx_dates,
    'revision.display-modes': display_modes,
    'revision.bitmap-damage': bitmap_damage,
    'revision.pseudo-count': pseudo_count,
    'revision.separate-common': separate_common,
    'revision.git-path-formats': git_path_formats,
    'revision.partial-walk': partial_walk,
    'revision.combined-single': combined_single,
    'revision.combined-slots': combined_slots,
    'revision.combined-depths': combined_depths,
    'revision.combined-sparse': combined_sparse,
    'revision.combined-patterns': combined_patterns,
    'revision.provided-filter-root': provided_filter_root,
    'revision.omitted-slots': omitted_slots,
    'revision.omitted-types': omitted_types,
    'revision.omitted-paths': omitted_paths,
    'revision.omitted-combined': omitted_combined,
    'revision.omitted-missing': omitted_missing,
    'revision.missing-counts': missing_counts,
    'revision.missing-parents': missing_parents,
    'revision.group-pending': group_pending,
    'revision.object-counts': object_counts,
    'revision.group-exclusions': group_exclusions,
    'revision.group-filters': group_filters,
    'revision.missing-named': missing_named,
    'revision.missing-groups': missing_groups,
    'revision.missing-tag-target': missing_tag_target,
    'revision.missing-range': missing_range,
    'revision.missing-ordered-limits': missing_ordered_limits,
    'revision.missing-ordered-fork': missing_ordered_fork,
    'revision.missing-ordered-objects': missing_ordered_objects,
    'revision.missing-ordered-author': missing_ordered_author,
    'revision.missing-ordered-promises': missing_ordered_promises,
    'revision.missing-ordered-siblings': missing_ordered_siblings,
    'revision.missing-ordered-timestamps': missing_ordered_timestamps,
    'revision.missing-children': missing_children,
    'revision.missing-child-limits': missing_child_limits,
    'revision.missing-shared-children': missing_shared_children,
    'revision.missing-graph-rows': missing_graph_rows,
    'revision.missing-graph-frontier': missing_graph_frontier,
    'revision.missing-graph-children': missing_graph_children,
    'revision.missing-graph-author': missing_graph_author,
    'revision.missing-graph-names': missing_graph_names,
    'revision.missing-graph-paranoia': missing_graph_paranoia,
    'revision.missing-search': missing_search,
    'revision.missing-search-graph': missing_search_graph,
    'revision.missing-filtered-order': missing_filtered_order,
    'revision.missing-hidden-tree': missing_hidden_tree,
    'revision.missing-tip-order': missing_tip_order,
    'revision.pending-tip-order': pending_tip_order,
    'revision.pending-show-walk': pending_show_walk,
    'revision.pending-show-groups': pending_show_groups,
    'revision.pending-show-exclusions': pending_show_exclusions,
    'revision.source-order': source_order,
    'revision.source-paths': source_paths,
    'revision.source-groups': source_groups,
    'revision.source-ranges': source_ranges,
    'revision.source-formats': source_formats,
    'revision.pending-show-sources': pending_show_sources,
    'revision.missing-commit-walk': missing_commit_walk,
    'revision.missing-commit-limits': missing_commit_limits,
    'revision.missing-tip-ids': missing_tip_ids,
    'revision.missing-tip-links': missing_tip_links,
    'revision.missing-promise-prefix': missing_promise_prefix,
    'revision.missing-promised-links': missing_promised_links,
    'revision.filters': filters,
    'revision.search': search,
    'revision.message-tips': message_tips,
    'revision.message-patterns': message_patterns,
    'revision.message-errors': message_errors,
    'revision.message-paths': message_paths,
    'revision.message-usage': revision_usage,
    'revision.pulls': pulls,
    'revision.rewritten': rewritten,
    'revision.reachable-counts': reachable_counts,
    'revision.object-edges': object_edges,
    'revision.child-rows': child_rows,
    'revision.child-limits': child_limits,
    'revision.lines': lines,
    'revision.cherry': cherry,
    'revision.marked-graft': marked_graft,
    'revision.marked-replace': marked_replace,
    'revision.marked-parent': marked_parent,
    'revision.marked-shallow': marked_shallow,
    'revision.marked-merge': marked_merge,
    'revision.marked-sides': marked_sides,
    'revision.marked-headers': marked_headers,
    'revision.marked-messages': marked_messages,
    'revision.marked-first-parent': marked_first_parent,
    'revision.object-modes': object_modes,
    'revision.missing-fields': missing_fields,
    'revision.alternate': alternate,
    'revision.broken-quote': broken_quote,
    'revision.promised': promised,
    'revision.graft': graft,
    'revision.graft-advice': graft_advice,
    'revision.crlf': crlf,
}
