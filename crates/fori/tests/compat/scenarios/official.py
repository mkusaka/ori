"""Small reproductions of differences found by Git's t/ scripts."""
from . import seed, step


def object_storage(r):
    r.setup('init', '-q', '--object-format=sha1', '--ref-format=files', 'v0')
    r.setup('-C', 'v0', 'config', 'extensions.objectStorage', 'files')
    yield step('-C', 'v0', 'rev-parse')
    (r.cwd / 'v0/.git/config').unlink()


def add_untracked(r):
    r.write('top', b'a\n')
    r.setup('add', 'top')
    r.write('top', b'a\nb\n')
    r.write('baz', b'c\n')
    yield step('add', '-u', 'baz', 'top')


def add_glob(r):
    r.write('a.txt', b'')
    yield step('add', '*.txt')


def add_nested(r):
    r.setup('init', '-q', 'sub')
    yield step('add', 'sub')


def add_recursive(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'one')
    yield step('add', '.')


def add_ignored_dir(r):
    r.write('.gitignore', b'*.ig\n')
    r.write('d.ig/d.if', b'')
    r.write('d.ig/d.ig', b'')
    yield step('add', 'd.ig')


def add_ignored(r):
    r.write('.gitignore', b'b\n')
    r.write('a', b'')
    r.write('b', b'')
    yield step('add', 'a', 'b')


def add_stage2(r):
    oid = r.setup('hash-object', '-w', '--stdin', data=b'one\n').strip()
    r.setup('update-index', '--index-info', data=b'100644 %s 1\tfile\n100755 %s 2\tfile\n' % (oid, oid))
    r.setup('config', 'core.filemode', 'false')
    r.write('file', b'new\n')
    yield step('add', 'file')


def add_options(r):
    r.write('a', b'x')
    yield step('add', '--chmod=+x', 'a')
    yield step('add', '--refresh', 'a')
    yield step('add', '-f', 'a')
    yield step('add', '--verbose', '--ignore-errors', 'a')
    yield step('add', '--dry-run', '--ignore-missing', 'a')


def add_empty(r):
    yield step('add')


def signoff_only(r):
    r.write('a', b'x\n')
    r.setup('add', 'a')
    r.write('msg', b'Signed-off-by: hula\n')
    yield step('commit', '-F', 'msg')


def commit_options(r):
    r.write('a', b'x\n')
    r.setup('add', 'a')
    yield step('commit', '-m', 'one', '--dry-run')
    yield step('commit', '-s', '-m', 'one')
    yield step('commit', '--amend', '--no-edit')


def diff_commits(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'two')
    yield step('diff', '--name-only', 'HEAD^', 'HEAD')


def rev_parse_prefix(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'two')
    yield step('rev-parse', 'HEAD', '^HEAD')


def rev_list_path(r):
    r.write('subdir/file', b'x')
    r.setup('add', 'subdir')
    r.setup('commit', '-qm', 'one')
    yield step('rev-list', 'HEAD', 'subdir')


def status_tracking(r):
    seed(r)
    r.setup('branch', 'upstream')
    r.setup('branch', '--set-upstream-to=upstream')
    yield step('status', '--porcelain', '-b')


def status_bool(r):
    yield step('status', '-ufalse')
    yield step('-c', 'status.showuntrackedfiles=true', 'status')


def status_short(r):
    r.write('a', b'x')
    yield step('status', '-s')


def status_help(r):
    r.setup('config', 'status.showuntrackedfiles', 'CORRUPT')
    yield step('status', '-h')
    yield step('commit', '-h')


def reflog_date(r):
    seed(r)
    yield step('rev-parse', '--verify', 'main@{2005-05-25}')


def reflog_blob(r):
    seed(r)
    yield step('cat-file', 'blob', 'main@{2005-05-25}:a')


def bad_bare(r):
    yield step('-c', 'core.bare=foo', 'rev-parse')


def status_submodules(r):
    yield step('status', '--porcelain', '--ignore-submodules=none')


def hasconfig_url(r):
    r.write('.git/remote-include', b'[remote "bar"]\nurl = barurl\n')
    config = r.cwd / '.git/config'
    before = config.read_bytes()
    config.write_bytes(before + b'[includeIf "hasconfig:remote.*.url:foourl"]\npath = remote-include\n')
    yield step('status')
    config.write_bytes(before)


cases = {'official.object-storage': object_storage, 'official.add-untracked': add_untracked,
         'official.bad-bare': bad_bare, 'official.status-submodules': status_submodules,
         'official.hasconfig-url': hasconfig_url, 'official.reflog-date': reflog_date,
         'official.reflog-blob': reflog_blob, 'official.add-glob': add_glob,
         'official.add-nested': add_nested, 'official.add-ignored': add_ignored,
         'official.add-recursive': add_recursive, 'official.add-ignored-dir': add_ignored_dir,
         'official.add-stage2': add_stage2, 'official.add-options': add_options,
         'official.add-empty': add_empty, 'official.signoff-only': signoff_only,
         'official.commit-options': commit_options, 'official.diff-commits': diff_commits,
         'official.rev-parse-prefix': rev_parse_prefix, 'official.rev-list-path': rev_list_path,
         'official.status-tracking': status_tracking, 'official.status-bool': status_bool,
         'official.status-short': status_short, 'official.status-help': status_help}
