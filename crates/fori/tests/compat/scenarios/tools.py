from . import step


def browser(r):
    r.setup('config', 'browser.capture.cmd', 'printf "%s\\n" >urls')
    r.setup('config', 'web.browser', 'capture')
    yield step('web--browse', 'https://example.invalid/?a&b', 'a; b', '$(false)')
    r.setup('config', 'help.htmlpath', 'https://example.invalid/docs')
    r.setup('config', 'help.browser', 'capture')
    yield step('help', '--web', 'status')
    r.setup('config', 'browser.capture.cmd', 'exit 17; :')
    yield step('web--browse', '--browser=capture', 'url')


def substitution(r):
    fmt = '$LANG ${LANG} $_x $1 ${bad:-x} $GIT_AUTHOR_NAME'
    yield step('sh-i18n--envsubst', '--variables', fmt)
    yield step('sh-i18n--envsubst', fmt, data=b'$GIT_AUTHOR_NAME\n$PATH ${LANG} $1 ${bad:-x} $\xff')


def correction(r):
    r.setup('config', 'alias.recordexample', '!printf "%s\\n" >result')
    yield step('-c', 'help.autocorrect=never', 'recordexmaple', 'not run')
    yield step('-c', 'help.autocorrect=immediate', 'recordexmaple', 'safe; argument')


def build_details(r):
    yield step('version', '--git-completion-helper')
    yield step('version', '--build-options')
    yield step('--version', '--build-options')
    yield step('version', '--build-options', '--no-build-options')


def build_fields(r, args, data):
    if '--no-build-options' in args or '--git-completion-helper' in args:
        return data
    lines = data.splitlines()
    for key in (b'cpu', b'SHA-1', b'SHA-256', b'zlib', b'rust'):
        if not any(line.startswith(key + b': ') and line.partition(b': ')[2] for line in lines):
            raise AssertionError(f'missing build field: {key}')
    # The architecture spelling and linked libraries belong to the binary.
    return b'\n'.join(line for line in lines if line.startswith((
        b'git version ', b'sizeof-', b'shell-path:', b'default-ref-storage-format:', b'default-hash:')))


build_details.observe = build_fields


def reports(r):
    # The editor keeps the questionnaire, not host- and build-dependent diagnostics.
    r.env['GIT_EDITOR'] = 'f() { sed \'/^\\[System Info\\]/,$d\' "$1" >questions && cat questions >"$1"; }; f'
    yield step('bugreport', '-o', 'reports', '-s', 'fixture')
    yield step('bugreport', '-o', 'reports', '-s', 'fixture')
    yield step('bugreport', '--no-suffix')
    yield step('diagnose', '--mode=invalid', '-o', 'unused')
    # Verify the archive before the configured editor discards machine-specific data.
    r.env['GIT_EDITOR'] = ('f() { z=git-diagnostics-check.zip; '
                           'unzip -p "$z" .git/HEAD >"$1" && '
                           'unzip -p "$z" objects-local.txt | grep "^Total:" >>"$1" && rm "$z"; }; f')
    yield step('bugreport', '--diagnose=all', '-s', 'check')


def diagnostic_output(r, args, data):
    if '--diagnose=all' not in args:
        return data
    # Build flags and free space are host observations. Keep the version,
    # location and the presence of each required field for comparison.
    lines = data.splitlines()
    markers = (b'Collecting diagnostic info', b'git version 2.98.0', b'shell-path: /bin/sh', b'Available space')
    for marker in markers:
        if not any(line.startswith(marker) for line in lines):
            raise AssertionError(f'missing diagnostic field: {marker}')
    return next(line for line in lines if line.startswith(b'Repository root: '))


reports.observe = diagnostic_output


def directory_diff(r):
    r.write('dir/file', b'old\n')
    r.setup('add', '.')
    r.write('dir/file', b'new\n')
    r.setup('config', 'difftool.probe.cmd',
            'cat "$LOCAL/dir/file" "$REMOTE/dir/file"; echo resolved >"$REMOTE/dir/file"')
    yield step('difftool', '-d', '--no-symlinks', '-t', 'probe')
    yield step('difftool', '-d', '--symlinks', '-t', 'probe')


def diff_intent(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    r.write('intent', b'added\n')
    r.setup('add', '-N', 'intent')
    r.setup('config', 'difftool.probe.cmd', 'cat "$REMOTE/intent"')
    yield step('difftool', '--dir-diff', '-t', 'probe')
    yield step('reset', '--hard')
    yield step('status', '--porcelain')


def diff_unmerged(r):
    r.setup('commit', '--allow-empty', '-qm', 'base')
    lines = []
    for stage, text in enumerate((b'ours', b'theirs'), 2):
        oid = r.setup('hash-object', '-w', '--stdin', data=text).strip().decode()
        lines.append(f'100644 {oid} {stage}\tconflict\n')
    r.setup('update-index', '--index-info', data=''.join(lines).encode())
    yield step('difftool', '--cached', '--no-prompt')
    r.write('added', b'added\n')
    r.setup('add', 'added')
    yield step('difftool', '--cached', '--no-prompt', '--extcmd=cat')


def diff_paths(r):
    r.write('dir/with spaces.txt', b'first\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'base')
    r.write('dir/with spaces.txt', b'second\n')
    r.setup('config', 'difftool.probe.cmd',
            'printf "%s\\n" "${LOCAL##*/}" "$REMOTE" "$MERGED" "$GIT_PREFIX" "$GIT_DIFF_TOOL" '
            '"$GIT_EXTERNAL_DIFF" "$GIT_WORK_TREE" "$GIT_DIFFTOOL_NO_PROMPT" "$GIT_DIFFTOOL_TRUST_EXIT_CODE" >seen; '
            'env | grep -E "^(LOCAL|BASE|MERGED|REMOTE)=" >>seen; cat "$LOCAL" "$REMOTE" >>seen')
    yield step('difftool', '-y', '--tool=bad-tool')
    yield step('difftool', '-y', '-t', 'probe')
    r.setup('config', 'diff.tool', 'probe')
    r.setup('config', 'difftool.prompt', 'false')
    yield step('difftool--helper', 'dir/with spaces.txt', 'dir/with spaces.txt', '0', '100644',
               'dir/with spaces.txt', '0', '100644')
    r.write('a', b'new a\n')
    r.write('z', b'new z\n')
    r.setup('add', 'a', 'z', 'dir')
    yield step('difftool', '-y', '--extcmd=cat', '--cached', '--rotate-to=dir/with spaces.txt')
    yield step('difftool', '-y', '--extcmd=cat', '--cached', '--skip-to=z')
    r.write('../left', b'left\n')
    r.write('../right', b'right\n')
    outside = ('-C', '..', '-c', 'diff.tool=probe', '-c',
               'difftool.probe.cmd=echo "$LOCAL $REMOTE $BASE $MERGED" >>seen',
               'difftool', '--no-prompt', '--no-index')
    yield step(*outside, 'left', 'right')
    r.setup('config', 'difftool.probe.cmd', 'cat "$LOCAL" "$REMOTE"')
    yield step('-C', 'dir', 'difftool', '-y', '--no-index', '../a', 'with spaces.txt')
    yield step(*outside, 'left', 'left')


def path_endings(r):
    r.write('.gitattributes', b'*.txt text=auto eol=crlf\nraw -text\n')
    r.write('Sub/File.txt', b'one\ntwo\n')
    r.write('raw', b'\0data\n')
    r.write('missing', b'no newline')
    r.setup('add', '.')
    r.write('Sub/File.txt', b'one\r\ntwo\n')
    r.write('new', b'untracked\r\n')
    yield step('ls-files', '--eol', '-co', '-z')
    yield step('--glob-pathspecs', '--icase-pathspecs', 'ls-files', '--eol', '-sz', '--', 'sub/**/*.TXT')
    yield step('--glob-pathspecs', 'ls-files', '--', '*.txt')
    yield step('--noglob-pathspecs', 'ls-files', '--', ':(glob)**/*.txt')
    yield step('--literal-pathspecs', 'ls-files', '--', ':(glob)**/*.txt')


def hunk_functions(r):
    r.setup('config', 'diff.section.funcname', '!^static\n^Section .*')
    r.setup('config', 'diff.symbol.funcname', '^obsolete')
    r.setup('config', 'diff.symbol.xfuncname', '^[ ]*((static|public) .*)$')
    r.write('.gitattributes', b'*.cfg diff=section\n*.src diff=symbol\n')
    for name in ['a.cfg', 'b.src']:
        r.write(name, b'Section outer\n  public inner\nstatic ignored\n  context\n  before\n')
    r.setup('add', '.')
    for name in ['a.cfg', 'b.src']:
        r.write(name, b'Section outer\n  public inner\nstatic ignored\n  context\n  after\n')
    yield step('diff', '-U1')
    yield step('diff', '-W', '--', 'a.cfg')


def merge_policy(r):
    lines = []
    for i, text in enumerate((b'base\n\na\n', b'local\n\nb\n', b'base\n\nc\n'), 1):
        oid = r.setup('hash-object', '-w', '--stdin', data=text).strip().decode()
        for name in ('a', 'b', 'resolved'):
            lines.append(f'100644 {oid} {i}\t{name}\n')
            r.write(name, b'unresolved\n')
    r.setup('update-index', '--index-info', data=''.join(lines).encode())
    r.setup('config', 'rerere.enabled', 'true')
    r.write('.git/MERGE_RR', b''.join(oid.encode() + b'\t' + name + b'\0' for name in (b'a', b'b')))
    r.write('order', b'b\na\n')
    r.setup('config', 'merge.tool', 'choose')
    r.setup('config', 'mergetool.choose.trustExitCode', 'true')
    r.setup('config', 'mergetool.choose.cmd',
            'test "${LOCAL#/}" != "$LOCAL" && echo "$MERGED" >>seen && cat "$REMOTE" >"$MERGED"')
    r.setup('config', 'mergetool.hideResolved', 'true')
    r.setup('config', 'mergetool.writeToTemp', 'true')
    yield step('mergetool', '-Oorder', '--no-prompt')
    yield step('ls-files', '--stage')
    yield step('mergetool', '--tool=absent', 'resolved')


def merge_choices(r):
    lines = []
    for i, text in enumerate((b'base', b'ours', b'theirs'), 1):
        oid = r.setup('hash-object', '-w', '--stdin', data=text).strip().decode()
        lines.append(f'120000 {oid} {i}\tlink\n')
        if i != 3:
            lines.append(f'100644 {oid} {i}\tnested/delete\n')
            lines.append(f'100644 {oid} {i}\tnested/keep\n')
    r.setup('update-index', '--index-info', data=''.join(lines).encode())
    (r.cwd / 'link').symlink_to('ours')
    r.write('nested/delete', b'ours')
    r.write('nested/keep', b'edited')
    r.setup('config', 'merge.tool', 'choose')
    r.setup('config', 'mergetool.choose.trustExitCode', 'true')
    r.setup('config', 'mergetool.choose.cmd', 'false')
    yield step('mergetool', '--no-prompt', 'link', 'nested/delete', 'nested/keep', data=b'r\nd\nm\n')
    yield step('ls-files', '--stage')


def merge_command(r):
    name = 'both sides.txt'
    lines = []
    for i, text in enumerate((b'base\n', b'ours\n', b'theirs\n'), 1):
        oid = r.setup('hash-object', '-w', '--stdin', data=text).strip().decode()
        lines.append(f'100644 {oid} {i}\t{name}\n')
    r.setup('update-index', '--index-info', data=''.join(lines).encode())
    r.write(name, b'unresolved\n')
    r.setup('config', 'mergetool.guiDefault', 'auto')
    r.setup('config', 'merge.tool', 'choose')
    r.setup('config', 'mergetool.choose.trustExitCode', 'true')
    r.setup('config', 'mergetool.choose.cmd', 'echo discarded >"$MERGED"; cat "$BACKUP" >recovery; false')
    yield step('mergetool', '--no-prompt', '--', name)
    yield step('--icase-pathspecs', 'mergetool', '--no-prompt', '--', name.upper())
    r.setup('config', 'mergetool.choose.cmd',
            'cat "$BASE" "$LOCAL" "$REMOTE" >"$MERGED"; printf "%s\\n" "$1" "$GIT_PREFIX" >seen')
    yield step('mergetool', '--no-prompt', '--', name)
    yield step('ls-files', '--stage')
    other = 'discard.txt'
    r.setup('update-index', '--index-info', data=''.join(lines).replace(name, other).encode())
    r.write(other, b'unsaved resolution\n')
    r.setup('config', 'mergetool.keepBackup', 'false')
    r.setup('config', 'mergetool.choose.cmd', 'cat "$REMOTE" >"$MERGED"; cat "$BACKUP" >discarded')
    yield step('mergetool', '--no-prompt', '--', other)
    yield step('ls-files', '--stage')


def clone_options(r):
    r.write('source', b'payload\n')
    r.setup('add', 'source')
    r.setup('commit', '-qm', 'source')
    yield step('clone', '--template=', '.', '-n', '../client')
    yield step('-C', '../client', 'rev-parse', 'HEAD')


def object_filters(r):
    r.write('file', b'blob\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'first')
    r.setup('tag', '-am', 'annotated tag', 'tip')
    for spec in ('blob:none', 'blob:limit=5', 'blob:limit=1k', 'object:type=tree',
                 'object:type=commit', 'object:type=tag', 'object:type=blob'):
        yield step('rev-list', '--objects', '--no-object-names', '--all', '--filter=' + spec,
                   '--filter-provided-objects')
        yield step('cat-file', '--batch-check', '--filter=' + spec, data=b'HEAD\nHEAD:file\nmissing\n')
        yield step('cat-file', '--batch-all-objects', '--batch-check', '--filter=' + spec)
    yield step('cat-file', '--batch-command', '--filter=blob:none', '-Z', data=b'contents HEAD:file\0info HEAD\0')
    yield step('cat-file', '--batch', '--filter=blob:none', '--no-filter', data=b'HEAD:file\n')


def remote_metadata(r):
    r.setup('init', '-q', '--object-format=' + r.algo, 'server repo')
    r.setup('-C', 'server repo', 'config', 'transfer.advertiseObjectInfo', 'true')
    oid = r.setup('-C', 'server repo', 'hash-object', '-w', '--stdin', data=b'only on server').strip()
    query = b'remote-object-info "server repo" ' + oid + b' ' + b'0' * len(oid)
    yield step('cat-file', '--batch-command', data=query + b'\ninfo ' + oid + b'\n')
    yield step('cat-file', '--batch-command=%(objectname) %(objectsize)', '--buffer', '-Z',
               data=query + b'\0flush\0')
    yield step('cat-file', '-e', oid.decode())


def request(r):
    r.write('file', b'base\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'first')
    r.write('file', b'base\nmore\n')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', '-a', 'release', '-m', 'release notes')
    yield step('request-pull', 'HEAD^', '.', 'tags/release')
    yield step('request-pull', 'HEAD^', '.', 'main:missing')


cases = {'tools.browser': browser, 'tools.substitution': substitution, 'tools.correction': correction,
         'tools.reports': reports, 'tools.diff-paths': diff_paths, 'tools.merge-command': merge_command,
         'tools.build-details': build_details,
         'tools.directory-diff': directory_diff,
         'tools.diff-unmerged': diff_unmerged,
         'tools.diff-intent': diff_intent,
         'tools.merge-choices': merge_choices,
         'tools.merge-policy': merge_policy,
         'tools.request': request, 'tools.remote-metadata': remote_metadata,
         'tools.path-endings': path_endings, 'tools.hunk-functions': hunk_functions,
         'tools.clone-options': clone_options, 'tools.object-filters': object_filters}
