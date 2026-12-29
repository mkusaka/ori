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


cases = {'names.merge-fetched-tag': fetched_tag, 'names.merge-verify': verify, 'names.merge-scissors': scissors,
         'names.merge-early': early, 'names.merge-unborn': unborn}
