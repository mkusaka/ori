from . import seed, step


def verify(r):
    seed(r)
    r.write('provider', b'''#!/bin/sh
case "$1" in
--status-fd=2)
    cat >/dev/null
    echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
    echo '-----BEGIN PGP SIGNATURE-----'
    echo 'fixture'
    echo '-----END PGP SIGNATURE-----';;
--keyid-format=long)
    cat >>verified
    echo '[GNUPG:] NEWSIG'
    if test -f bad; then
        echo '[GNUPG:] BADSIG ABC Test <test@example.org>'
        exit 1
    fi
    echo '[GNUPG:] GOODSIG ABC Test <test@example.org>'
    echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC'
    if test -f trusted; then echo '[GNUPG:] TRUST_FULLY 0 pgp'; fi;;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.program', './provider')
    r.setup('config', 'user.signingKey', 'ABC')
    r.setup('checkout', '-qb', 'side')
    r.write('b', b'unsigned\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'unsigned')
    r.setup('branch', 'unsigned')
    r.write('b', b'signed\n')
    r.setup('commit', '-a', '-S', '-m', 'signed')
    r.setup('checkout', '-q', 'main')
    r.setup('config', 'merge.verifySignatures', 'true')
    yield step('merge', '--ff-only', 'unsigned')
    bad = r.write('bad', b'')
    yield step('merge', '--ff-only', 'side')
    bad.unlink()
    yield step('merge', '--ff-only', '--verify-signatures', 'side')
    yield step('-c', 'gpg.minTrustLevel=undefined', 'merge', '--ff-only', 'side')
    r.setup('reset', '--hard', 'HEAD~2')
    r.write('trusted', b'')
    yield step('merge', '--verbose', '--ff-only', 'side')
    r.setup('reset', '--hard', 'HEAD~2')
    yield step('merge', '--no-verify-signatures', 'unsigned')
    r.setup('config', 'merge.verifySignatures', 'false')
    r.setup('tag', '-s', '-m', 'tag message', 'original', 'side')
    raw = r.setup('cat-file', 'tag', 'original')
    extra = b'gpgsig -----BEGIN PGP SIGNATURE-----\n fixture\n -----END PGP SIGNATURE-----'
    raw = raw.replace(b'\n\n', b'\n' + extra + b'\n\n', 1)
    tag = r.setup('hash-object', '-t', 'tag', '-w', '--stdin', data=raw).strip().decode()
    r.setup('update-ref', 'refs/tags/renamed', tag)
    yield step('merge', '--no-edit', 'renamed')
    yield step('cat-file', 'commit', 'HEAD')


def scissors(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'side\n')
    r.setup('commit', '-qam', 'side')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'main\n')
    r.setup('commit', '-qam', 'main')
    r.setup('config', 'commit.cleanup', 'scissors')
    yield step('merge', 'side')
    yield step('merge', 'side')
    r.setup('add', 'a')
    yield step('merge', 'side')
    yield step('merge', '--abort')
    yield step('merge', '--squash', 'side')
    r.write('a', b'resolved\n')
    yield step('commit', '-a', '--no-edit')


def early(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('b', b'b\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.setup('checkout', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'divergent')
    yield step('merge', '--no-edit', 'side~1')
    yield step('-c', 'merge.ff=future', 'merge', 'side')
    r.setup('update-ref', 'refs/remotes/origin/other', 'HEAD')
    yield step('merge', 'other')
    r.setup('branch', 'origin/other')
    yield step('merge', 'other')


def far_date(r):
    seed(r)
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip()
    ident = b'Example <committer@example.com> 9223372036854775 +0000\n'
    body = b'tree ' + tree + b'\nauthor ' + ident + b'committer ' + ident + b'\nWeird commit date\n'
    oid = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=body).strip().decode()
    r.setup('update-ref', 'refs/heads/future', oid)
    yield step('log', '-1', 'future')
    yield step('for-each-ref', '--format=%(authordate) %(committerdate:short) %(authordate:iso)', 'refs/heads/future')


def cache(r):
    import os
    seed(r)
    r.setup('config', 'rerere.enabled', 'true')
    key = '0' * len(r.setup('rev-parse', 'HEAD').strip())
    for image in ('preimage', 'postimage'):
        path = r.write('.git/rr-cache/' + key + '/' + image, b'old\n')
        os.utime(path, (1, 1))
    lock = r.write('.git/MERGE_RR.lock', b'held\n')
    yield step('rerere', 'gc', '--skip-locked')
    lock.unlink()
    yield step('rerere', '--skip-locked', 'clear')
    yield step('-c', 'gc.rerereResolved=5.days.ago', '-c', 'gc.rerereUnresolved=now', 'rerere', 'gc', '--skip-locked')
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'one\n')
    r.setup('commit', '-qam', 'one')
    r.write('a', b'two\n')
    r.setup('commit', '-qam', 'two')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'three\n')
    r.setup('commit', '-qam', 'three')
    yield step('merge', 'side~')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'keep markers')
    yield step('merge', 'side')
    r.write('a', b'resolved\n')
    yield step('rerere')
    r.setup('reset', '--hard')
    yield step('merge', '--rerere-autoupdate', 'side')
    r.setup('reset', '--hard')
    yield step('-c', 'rerere.autoupdate=true', 'merge', '--no-rerere-autoupdate', 'side')


def driver(r):
    seed(r)
    r.setup('config', 'rerere.enabled', 'true')
    r.setup('config', 'rerere.autoupdate', 'true')
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'one\n')
    r.setup('commit', '-qam', 'one')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'two\n')
    r.setup('commit', '-qam', 'two')
    yield step('merge', 'side')
    r.write('a', b'resolved\n')
    r.setup('rerere')
    r.setup('reset', '--hard')
    yield step('-c', 'rerere.enabled=false', 'merge', 'side')
    r.write('.gitattributes', b'a merge=custom\n')
    r.setup('config', 'merge.custom.driver', 'rm %A')
    yield step('rerere')


def compact(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.setup('rm', 'a')
    r.write('regular', b'one\ntwo\n')
    r.write('exec', b'#! /bin/sh\n').chmod(0o755)
    (r.cwd / 'link').symlink_to('regular')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'modes')
    r.setup('checkout', '-q', 'main')
    yield step('-c', 'merge.stat=compact', 'merge', 'side')
    r.setup('reset', '--hard', 'HEAD^')
    yield step('merge', '--compact-summary', 'side')


def recursive(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.setup('mv', 'a', 'moved')
    r.setup('commit', '-qm', 'rename')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'modify')
    yield step('merge', '--no-edit', '--strategy=recursive', 'side')
    r.setup('reset', '--hard', 'HEAD^')
    r.write('a', b'staged\n')
    r.setup('add', 'a')
    yield step('merge', '-s', 'recursive', 'side')


def divergent(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('checkout', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    yield step('-c', 'color.advice=always', 'pull', '.', 'side')
    yield step('pull', '.', 'side', 'main')


def fetched_tag(r):
    seed(r)
    r.setup('clone', '-q', '.', '../up')
    r.setup('-C', '../up', 'commit', '--allow-empty', '-qm', 'second')
    r.setup('-C', '../up', 'tag', '-a', '-m', 'tag message', 'signed-off')
    yield step('pull', '--no-edit', '../up', 'signed-off')
    yield step('rev-parse', 'HEAD^2')


def unborn(r):
    seed(r)
    r.setup('checkout', '--orphan', 'empty')
    r.setup('rm', '-f', 'a')
    r.write('a', b'preserve me\n')
    yield step('merge', 'main')


def squash_conflict(r):
    seed(r)
    r.setup('branch', 'topic')
    r.write('a', b'main\n')
    r.setup('commit', '-qam', 'main')
    r.setup('switch', '-q', 'topic')
    r.write('a', b'topic\n')
    r.setup('commit', '-qam', 'topic')
    r.setup('switch', '-q', 'main')
    yield step('merge', '--squash', 'topic')


def squash_intent_to_add(r):
    yield from squash_conflict(r)
    yield step('add', '-N', '--', 'a')
    yield step('ls-files', '-s', '--debug', '--', 'a')


def squash_commit_selected_conflict(r):
    yield from squash_conflict(r)
    r.write('a', b'resolution\n')
    yield step('commit', '-qm', 'resolve', '--', 'a')
    yield step('ls-files', '-s')


def patch_revision_matching_path(r):
    seed(r)
    r.write('same', b'old\n')
    r.setup('add', 'same')
    r.setup('commit', '-qm', 'old')
    r.setup('branch', 'same')
    r.write('same', b'new\n')
    r.setup('commit', '-qam', 'new')
    yield step('checkout', '-p', 'same', data=b'y\n')
    yield step('diff', '--cached', '--name-only')


def integrated_options(r):
    seed(r)
    yield step('merge', '--no-progress', '--no-edit', '@{0}', 'HEAD')
    yield step('merge', '--ff-', '--no-message', '--message=unused', 'HEAD')
    yield step('merge', '-mattached', '--no-strategy', '--no-cleanup', 'HEAD')
    for command in ('cherry-pick', 'revert'):
        yield step(command, '--no-edit', 'HEAD', '--', '')


cases = {'names.merge-integrated-options': integrated_options,
         'names.squash-commit-selected-conflict': squash_commit_selected_conflict,
         'names.squash-intent-to-add': squash_intent_to_add,
         'names.patch-revision-matching-path': patch_revision_matching_path, 'names.far-date': far_date, 'names.merge-cache': cache, 'names.merge-driver': driver, 'names.merge-compact': compact, 'names.merge-recursive': recursive, 'names.merge-divergent': divergent,
         'names.merge-fetched-tag': fetched_tag, 'names.merge-verify': verify, 'names.merge-scissors': scissors,
         'names.merge-early': early, 'names.merge-unborn': unborn}
