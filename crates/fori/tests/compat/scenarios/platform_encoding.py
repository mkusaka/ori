"""Commit subject conversion must happen before recording the fixup object."""

from . import step


def autosquash(r):
    r.write('a', b'base\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'café')
    r.setup('config', 'i18n.commitEncoding', 'ISO-8859-1')
    r.write('a', b'fix\n')
    yield step('commit', '-aq', '--fixup', 'HEAD')
    yield step('cat-file', 'commit', 'HEAD')
    r.setup('config', 'i18n.commitEncoding', 'UTF-8')
    r.write('a', b'squash\n')
    yield step('commit', '-aq', '--squash', 'HEAD', '-m', 'body')
    yield step('cat-file', 'commit', 'HEAD')


def wide(r):
    formats = [('UTF-16LE', 'utf-16-le'), ('UTF-16BE', 'utf-16-be'),
               ('UTF-32LE', 'utf-32-le'), ('UTF-32BE', 'utf-32-be')]
    r.write('.gitattributes', b''.join(
        f'{name} text eol=crlf working-tree-encoding={name}\n'.encode() for name, _ in formats))
    for name, codec in formats:
        r.write(name, 'à日本語\r\n'.encode(codec))
    yield step('add', '.')
    for name, _ in formats:
        yield step('cat-file', 'blob', ':' + name)
        (r.root / name).unlink()
    yield step('checkout-index', '-a')


def shortlog_wrap(r):
    messages = ['word 世界 a\u0301 a𝄞 word word'.encode(), b'a\t\t12\t34\t56',
                b'longword ABC 1234\xff \xc3\xa9 more words', b'[m abc   def ghij']
    log = b''.join(b'Author: Test <t@example.org>\n\n    ' + msg + b'\n\n' for msg in messages)
    yield step('shortlog', '-w15,2,4', data=log)
    yield step('--git-dir=missing', 'shortlog', '-w', data=log)
    yield step('--git-dir=missing', 'shortlog', '--author=other', data=log)
    yield step('--git-dir=missing', 'shortlog', 'extra')


def shortlog(r):
    r.write('a', b'a')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'café', '--author=René <r@example.org>')
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip()
    parent = r.setup('rev-parse', 'HEAD').strip()
    ident = b'Ren\xe9 <r@example.org> 1234567890 +0100\n'
    data = (b'tree ' + tree + b'\nparent ' + parent + b'\nauthor ' + ident +
            b'committer ' + ident + b'encoding ISO-8859-1\n\ncaf\xe9 deux\n')
    tip = r.setup('hash-object', '-t', 'commit', '-w', '--stdin', data=data).strip().decode()
    yield step('shortlog', tip)
    yield step('shortlog', '-se', tip)
    yield step('shortlog', '--date=short', '--abbrev=35', '--format=%ad %h %s', tip)
    yield step('-c', 'i18n.logOutputEncoding=ISO-8859-1', 'shortlog', tip)


def bad_bom(r):
    r.write('.gitattributes', b'*.wide text working-tree-encoding=utf-16\n')
    r.write('old.wide', 'missing'.encode('utf-16-be'))
    oid = r.setup('hash-object', '--no-filters', '-w', 'old.wide').strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '100644', oid, 'old.wide')
    yield step('diff')
    r.write('new.wide', 'changed'.encode('utf-16-be'))
    yield step('add', 'new.wide')


cases = {'platform.autosquash': autosquash, 'platform.wide': wide,
         'platform.shortlog': shortlog, 'platform.shortlog-wrap': shortlog_wrap,
         'platform.bad-bom': bad_bom}
