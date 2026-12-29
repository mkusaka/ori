"""Revision expressions and history reads compared with upstream."""
from . import seed, step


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


def selectors(r):
    seed(r)
    r.setup('checkout', '-qb', 'topic', '--track', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'topic')
    yield step('rev-parse', '@@{u}')
    r.setup('checkout', '-q', 'main')
    yield step('rev-parse', '@{-1}@{1}', '@{-1}@{u}', '@{-1}@{u}@{0}')
    yield step('rev-list', 'HEAD^{/f.*}')
    r.setup('reflog', 'expire', '--expire=all', 'refs/heads/topic')
    yield step('rev-parse', 'topic@{0}')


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


def cherry(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'common\n')
    r.setup('commit', '-qam', 'side')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'common\n')
    r.setup('commit', '-qam', 'main')
    r.write('a', b'extra\n')
    r.setup('commit', '-qam', 'extra')
    for arg in ('--cherry-mark', '--cherry-pick', '--left-only', '--right-only'):
        yield step('rev-list', '--left-right', arg, 'main...side')
    yield step('rev-list', '--cherry-mark', '--left-right', '--count', 'main...side')


def object_modes(r):
    seed(r)
    r.setup('repack', '-ad')
    r.write('b', b'other\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'new')
    for arg in ('--unpacked', '--in-commit-order', '-z', '--verify-objects'):
        yield step('rev-list', '--objects', arg, 'HEAD')
    yield step('rev-list', '--objects', '--indexed-objects')
    yield step('rev-list', '--objects', 'HEAD', '--not', '--indexed-objects')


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


def graft(r):
    seed(r)
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.write('.git/info/grafts', r.setup('rev-parse', 'HEAD').strip() + b' ' + base + b'\n')
    yield step('-c', 'advice.graftFileDeprecated=false', 'rev-parse', 'HEAD^')


def crlf(r):
    seed(r)
    r.setup('commit', '--allow-empty', '--cleanup=verbatim', '-qF', '-', data=b'title\r\nnext\r\n\r\nbody\r\n')
    yield step('show', '-s', '--format=%s%n%b', 'HEAD')


cases = {
    'revision.ancestry': ancestry,
    'revision.selectors': selectors,
    'revision.counts': counts,
    'revision.bitmap': bitmap,
    'revision.rewritten': rewritten,
    'revision.lines': lines,
    'revision.cherry': cherry,
    'revision.object-modes': object_modes,
    'revision.alternate': alternate,
    'revision.broken-quote': broken_quote,
    'revision.promised': promised,
    'revision.graft': graft,
    'revision.crlf': crlf,
}
