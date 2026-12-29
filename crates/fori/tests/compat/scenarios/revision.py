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


def broken_quote(r):
    r.setup('init', '-q', '--bare', '--object-format=' + r.algo, '"alt')
    oid = r.setup('-C', '"alt', 'hash-object', '-w', '--stdin', data=b'other').strip().decode()
    r.env['GIT_ALTERNATE_OBJECT_DIRECTORIES'] = '"alt/objects'
    yield step('cat-file', '-p', oid)


def alternate(r):
    seed(r)
    r.setup('clone', '-qs', '.', '../shared')
    yield step('-C', '../shared', 'rev-list', '--alternate-refs')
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
    'revision.alternate': alternate,
    'revision.broken-quote': broken_quote,
    'revision.promised': promised,
    'revision.graft': graft,
    'revision.crlf': crlf,
}
