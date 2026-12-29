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


cases = {'platform.autosquash': autosquash}
