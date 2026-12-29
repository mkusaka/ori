from . import seed, step


def already_applied(r):
    seed(r)
    r.write('a', b'first\nsecond\n')
    r.setup('commit', '-qam', 'already here')
    r.write('b', b'third\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'still needed')
    series = r.setup('format-patch', '--stdout', '-2')
    r.setup('reset', '--hard', 'HEAD~')
    r.write('series', series)
    yield step('am', '-q', '-3', 'series')
    yield step('log', '--format=%s')


def forced_conflict(r):
    seed(r)
    for side in ('left', 'right'):
        r.write('a', side.encode() + b'\n')
        r.setup('commit', '-qam', side)
    r.setup('read-tree', '--reset', '-u', 'HEAD~1')
    r.setup('read-tree', '-m', 'HEAD~2', 'HEAD~1', 'HEAD')
    r.write('a', b'unresolved working file\n')
    yield step('ls-files', '--unmerged')
    yield step('rm', '-n', '-f', 'a')
    yield step('rm', '-f', 'a')
    yield step('ls-files', '--resolve-undo')


def highlighting(r):
    seed(r)
    r.write('a', b'first\n \tmixed  \n\n')
    yield step('diff', '--check')
    yield step('diff', '--check', '--exit-code')
    yield step('diff', '--color', '--ws-error-highlight=all')
    r.write('a', b'first\n  moved text with at least twenty letters\n')
    r.setup('commit', '-qam', 'origin')
    r.write('a', b'first\n')
    r.write('dest', b'  moved text with at least twenty letters\n')
    r.setup('add', 'a', 'dest')
    for mode in ('plain', 'blocks', 'zebra', 'dimmed-zebra'):
        yield step('diff', '--cached', '--no-renames', '--color', '--color-moved=' + mode)
    yield step('diff', '--cached', '--color', '--color-moved', '--color-moved-ws=allow-indentation-change')
    yield step('diff', '--cached', '-Imoved', '--stat')
    yield step('diff', '--cached', '--ignore-matching-lines=moved', '--name-only')
    r.write('src', b'// intro\nint one() {\n    return 1;\n}\n\nint two() {\n    return 2;\n}\n')
    r.setup('add', 'src')
    r.setup('commit', '-qm', 'functions')
    r.write('src', b'// intro\nint one() {\n    return 3;\n}\n\nint two() {\n    return 2;\n}\n')
    yield step('diff', '-W', '-U0')
    yield step('diff', '--function-context')


def mail_body(r):
    seed(r)
    long = ' '.join(['String that has a length of more than forty characters'] * 2)
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', long, '-m', 'From start\n>From middle', '--author=' + long + ' <long@example.com>')
    yield step('log', '--pretty=mboxrd', '-1')
    yield step('-c', 'format.mboxrd=true', 'format-patch', '--stdout', '-1')
    yield step('format-patch', '--numbered-files', '-o', 'patches', '-1')
    r.write('binary', b'\0')
    r.setup('add', 'binary')
    r.setup('commit', '-qm', 'binary blob')
    yield step('format-patch', '--stdout', '-m', 'HEAD^')
    yield step('format-patch', '-1')


def trailer_format(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'message', '-m',
            'Signed-off-by: First\n[ revised ]\nAcked-by: Second\n  <two@here>')
    yield step('log', '--no-walk', '--pretty=%(trailers)')
    yield step('log', '--no-walk', '--pretty=%(trailers:only,unfold,separator=%x00)')
    yield step('-c', 'pretty.demo=format:%(trailers:key=Acked-by,valueonly)', 'log', '--no-walk', '--pretty=DEMO')
    yield step('log', '--graph', '--format=%h%>|(30)%s')


def upstream_mail(r):
    seed(r)
    r.setup('branch', 'base')
    for branch in ('upstream', 'topic'):
        r.setup('checkout', '-qb', branch, 'base')
        r.write('same', b'equivalent change\n')
        r.setup('add', 'same')
        r.setup('commit', '-qm', branch + ' common')
        r.write('same', b'equivalent change\n' + branch.encode() + b'\n')
        r.setup('commit', '-qam', branch + ' different')
    r.setup('tag', '-am', 'annotated', 'prior', 'upstream')
    yield step('cherry', 'upstream', 'topic')
    yield step('format-patch', '--ignore-if-in-upstream', '--stdout', 'prior..topic')
    yield step('format-patch', '--ignore-if-in-upstream', 'upstream..topic')


def mail_headers(r):
    seed(r)
    r.write('a', b'first\nadded\n')
    r.setup('commit', '-qam', 'first step')
    r.write('other', b'second\n')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'second step')
    yield step('format-patch', '--stdout', '--no-prefix', '-2')
    yield step('format-patch', '-o', 'short-files', '--filename-max-length=15', '-2')
    yield step('-c', 'format.filenameMaxLength=19', 'format-patch', '--suffix=.txt', '-o', 'suffix', '-2')
    yield step('format-patch', '-o', 'reroll', '--reroll-count', '4---..././../--1/.2//', '-2')
    yield step('format-patch', '--stdout', '--from=New Author <from@example.com>', '--signoff', '-2')
    yield step('-c', 'format.from=true', '-c', 'format.signature=custom', 'format-patch',
               '--cover-letter', '--signoff', '-o', 'with-sender', '-2')
    yield step('-c', 'format.signoff=true', 'format-patch', '--stdout', '--no-signoff', '-1')
    yield step('-c', 'format.numbered=true', 'format-patch', '--start-number', '3', '-1')
    yield step('-c', 'format.to=One <one@here>', '-c', 'format.headers=Cc: Two <two@here>\n',
               'format-patch', '--add-header=X-Test: yes', '--to=Other <other@here>', '--cc', 'third@here', '-2')
    yield step('-c', 'format.to=name', '-c', 'format.cc=other', 'format-patch', '--stdout',
               '--no-add-header', '--to=only@here', '--cover-letter', '-2')
    r.setup('commit', '--allow-empty', '-qm', 'no changes', '-m', 'body')
    yield step('format-patch', '--always', '--stdout', '-1')
    yield step('format-patch', '--stdout', '-1')
    r.setup('commit', '--allow-empty', '--author=A. U. Thor <author@example.com>', '-qm', 'Foö\nsecond', '-m', 'bödy')
    yield step('format-patch', '-1', '--stdout')
    yield step('-c', 'format.encodeEmailHeaders=false', 'format-patch', '-1', '--stdout')
    yield step('format-patch', '-1', '-o', 'unicode')
    r.setup('commit', '--allow-empty', '--author=Ä U Thor <author@example.com>', '-qm', 'header ' + 'ñ' * 48)
    yield step('format-patch', '-1', '--stdout')


def multipart(r):
    seed(r)
    r.write('a', b'first\nadded\n')
    r.setup('commit', '-qam', 'first step', '-m', 'diff --git this is body text')
    r.write('new', b'new file\n')
    r.setup('add', 'new')
    r.setup('commit', '-qm', 'second step')
    yield step('format-patch', '--stdout', '--attach', '--suffix=.diff', '-2')
    yield step('format-patch', '--stdout', '--inline=example', '--numbered-files', '-2')
    yield step('-c', 'format.subjectPrefix=TEST', 'format-patch', '--stdout', '--inline', '-1')


def copies(r):
    seed(r)
    r.write('dir/original', b'first\nsecond\nthird\nfourth\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'source')
    r.write('target/copy', b'first\nsecond\nthird\nfourth\n')
    r.write('target/edited', b'first\nsecond\nthird\nchanged\n')
    r.setup('add', 'target')
    yield step('diff', '--cached', '-C', '-C', '--numstat')
    r.setup('commit', '-qm', 'copies')
    yield step('diff', '--stat', '-C', '-C', 'HEAD^..HEAD')
    yield step('diff', '--dirstat=0', '-C', '-C', 'HEAD^..HEAD')
    yield step('diff', '--find-copies-harder', '--name-status', 'HEAD^', 'HEAD')
    yield step('log', '-p', '-C', '-C', '-1')
    yield step('log', '--follow', '--name-status', '--pretty=format:%s', 'target/copy')
    yield step('show', '--format=<%s>', '--name-only', 'HEAD^', 'HEAD', '--', 'dir')
    yield step('log', '--source', '--oneline', 'HEAD', 'HEAD^')
    yield step('log', '--format=%s', '--all-match', '--grep=co', '--grep=ies')
    yield step('log', '--format=%s', '--author=.', '--grep=source', '--invert-grep')
    yield step('log', '-p', '-Gchanged', '--pickaxe-all', '-1')
    yield step('log', '-C', '-C', '--diff-filter', 'C', '--format=%s', '--name-status')
    yield step('log', '--diff-filter=d', '--diff-filter=A', '--format=%s', '-1')
    yield step('log', '--diff-filter=A*', '--format=%s', '--name-status')
    yield step('diff', '-Gmissing', '--pickaxe-all', '--name-only', 'HEAD^', 'HEAD')
    yield step('rev-list', '--children', 'HEAD')
    yield step('rev-list', '--parents', 'HEAD')
    r.write('target/edited', b'pending change\n')
    r.setup('add', 'target/edited')
    (r.cwd / 'target/edited').unlink()
    (r.cwd / 'target/copy').unlink()
    yield step('diff-index', '-m', 'HEAD')
    yield step('diff-index', '-m', '-p', 'HEAD')


def searches(r):
    seed(r)
    r.write('a', b'first\nsecond\n')
    r.write('b', b'Second\n')
    r.setup('add', 'a', 'b')
    r.setup('commit', '-qm', 'new files')
    yield step('log', '--format=%H', '-i', '-Ssecond')
    yield step('log', '--format=%H', '--grep=first', '-1')
    yield step('log', '-g', '--pretty=reference')
    yield step('log', '--pretty=format:%s', '--walk-reflogs', '--', 'a')
    yield step('log', '--pretty=format:%s', '--walk-reflogs', '--', 'b')
    yield step('log', '-g', '--graph', '--no-graph')
    yield step('reflog', '--grep=^new')
    yield step('-c', 'grep.patternType=fixed', 'reflog', '--grep=...')
    yield step('format-patch', '--stdout', '--grep=^new', 'HEAD~..')
    yield step('-c', 'grep.patternType=fixed', 'format-patch', '--grep=...', 'HEAD~..')
    yield step('format-patch', '--grep=^new', 'HEAD~..')
    r.setup('tag', '-a', 'v1', '-m', 'base', 'HEAD~')
    yield step('log', '--format=%(describe:match=v*,abbrev=9)')
    yield step('log', '--format=%H', '--grep=first', '--grep=new')
    yield step('log', '--format=%H', '--invert-grep', '--grep=new')
    yield step('log', '--color=always', '--grep=^new')
    yield step('log', '--format=%H', ':!b')
    r.write('.gitattributes', b'a custom\nb -custom\n')
    yield step('log', '--format=%s', '--', ':(attr:custom)a')
    yield step('log', '--format=%s', '--', ':(attr:custom)b')
    yield step('log', '--format=%H', '-G^second', '--', 'a')
    yield step('diff', '--name-only', '-Ssecond', 'HEAD^', 'HEAD')
    yield step('diff-tree', '-r', '--pretty=oneline', '-GSecond', 'HEAD')
    r.write('a', b'first\nend\n')
    yield step('diff', '-G^end', '--name-only')
    yield step('diff', '-Ssecond', '--stat')
    yield step('-c', 'diff.srcPrefix=x/', 'diff', '--dst-prefix=y/')
    yield step('-c', 'diff.dstPrefix=y/', 'diff', '--default-prefix')
    yield step('-c', 'log.showRoot=false', 'log', '-p', '--format=%s')
    yield step('-c', 'log.showRoot=false', 'log', '-p', '--root', '--format=%s')


def external(r):
    seed(r)
    r.write('a', b'changed\n')
    r.write('.gitattributes', b'a diff=color\n')
    r.setup('config', 'diff.color.command', 'echo "$GIT_DIFF_PATH_COUNTER/$GIT_DIFF_PATH_TOTAL $1 $4 $7"; cat "$2" "$5"; :')
    yield step('diff')
    yield step('diff', '--no-ext-diff')
    yield step('diff', '--output=driver-out')
    r.setup('config', 'diff.color.trustExitCode', 'true')
    r.setup('config', 'diff.color.command', 'echo same; exit 0;')
    yield step('diff', '--quiet')
    yield step('diff', '--exit-code')
    r.setup('config', 'diff.color.command', 'echo distinct; exit 1;')
    yield step('diff', '--quiet')
    yield step('diff', '--exit-code')


def binary(r):
    seed(r)
    r.write('a', b'=\n' + b'\x00\n' * 450)
    r.setup('commit', '-qam', 'binary')
    yield step('format-patch', '--no-binary', '--stdout', '-1')
    r.write('a', b'=\n' + b'\x01\n' * 450)
    yield step('diff', '-B')
    yield step('diff', '-B', '--stat', '--summary')
    yield step('diff', '-B', '--binary')
    r.write('.gitattributes', b'a diff=convert\n')
    r.setup('config', 'diff.convert.textconv', 'od -An -tx1')
    yield step('diff', '-B')


def conversion(r):
    seed(r)
    r.write('a', b'first\x00\n')
    r.setup('commit', '-qam', 'binary')
    r.write('.gitattributes', b'a diff=test\n')
    r.setup('config', 'diff.test.textconv', 'tr a-z A-Z <')
    r.setup('config', 'diff.test.cachetextconv', 'true')
    yield step('diff', 'HEAD^', 'HEAD')
    yield step('diff', 'HEAD^', 'HEAD')
    yield step('show', '--textconv', 'HEAD:a')
    yield step('log', '-p', '-GSECOND')
    r.setup('config', 'diff.test.textconv', 'wc -c <')
    yield step('diff', 'HEAD^', 'HEAD')
    yield step('show', '-s', '--format=%T %s', 'refs/notes/textconv/test')


def distribution(r):
    seed(r)
    r.write('one/a', b'first\n')
    r.write('one/two/b', b'a\nb\n')
    r.write('two/c', b'\x00binary')
    r.setup('add', 'one', 'two')
    for mode in ('files', 'lines', 'changes'):
        yield step('diff', '--cached', '--dirstat=' + mode + ',0,cumulative')
    yield step('diff', '--cached', '--stat-width=60', '--summary')


def no_index(r):
    seed(r)
    r.write('one/a', b'first\n')
    r.write('one/b', b'same\n')
    r.write('two/a', b'next\n')
    r.write('two/b', b'same\n')
    r.write('two/c/d', b'new\n')
    yield step('diff', '--no-index', 'one/a', 'two/a')
    yield step('diff', '--no-index', '--numstat', 'one/a', 'two/a')
    yield step('diff', '--no-index', '--raw', '-p', 'one/a', 'two/a')
    yield step('diff', '--no-index', '--name-status', 'one', 'two', ':!a')
    yield step('diff', '--no-index', '-R', 'one/a', 'two')
    yield step('diff', '--no-index', 'one/b', 'two/b')
    yield step('diff', '--no-index', '/dev/null', 'one/a')
    yield step('diff', '--no-index', '--summary', 'one', 'two')
    yield step('diff', '--no-index', '--stat', '--shortstat', '--numstat', 'one', 'two')
    yield step('diff', '--no-index', '--word-diff=porcelain', 'one/a', 'two/a')
    yield step('diff', '--no-index', '-I', 'first|next', 'one/a', 'two/a')
    r.write('two/a', b'first\nnext\n')
    indicators = ['--output-indicator-new=>', '--output-indicator-old=<', '--output-indicator-context=|']
    yield step('diff', '--no-index', '--color', *indicators, 'one/a', 'two/a')
    yield step('diff', '--no-index', *indicators, 'two/a', 'one/a')
    yield step('log', '-p', *indicators, '-1')


def words(r):
    seed(r)
    r.write('a', b'one two\nsame\n')
    r.write('b', b'one more two\nsame\nlast\n')
    for mode in ('plain', 'color', 'porcelain'):
        yield step('diff', '--no-index', '--word-diff=' + mode, 'a', 'b')
    r.write('before', b'print(n + 1)\n')
    r.write('after', b'print(n + 2)\n')
    r.write('.gitattributes', b'* diff=python\n')
    yield step('diff', '--no-index', '--color-words', 'before', 'after')
    yield step('diff', '--no-index', '--word-diff-regex=[0-9]+', 'before', 'after')


def local_description(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('other', b'side\n')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'side')
    r.setup('checkout', '-q', '-')
    r.write('ours', b'main\n')
    r.setup('add', 'ours')
    r.setup('commit', '-qm', 'ours')
    yield step('pull', '-q', '-s', 'ours', '--no-edit', '--no-rebase', '.', 'side')
    yield step('show', '-s', '--format=%s')
    yield step('show', '--first-parent', '--format=%s')
    yield step('log', '--diff-merges=first-parent', '-p', '--format=%s')
    yield step('diff', 'HEAD', 'HEAD^', 'side')
    r.write('series', b'resolution\n')
    r.setup('add', 'series')
    r.setup('commit', '-qm', 'resolution')
    yield step('diff', 'HEAD', 'HEAD^^', 'side')
    yield step('whatchanged', '--i-still-use-this', '--patch-with-stat', '-1')
    yield step('-c', 'log.showRoot=false', 'whatchanged', '--i-still-use-this', '--patch-with-stat')


def combined(r):
    seed(r)
    r.setup('branch', 'base')
    for side in ('left', 'right', 'result'):
        r.setup('checkout', '-qb', side, 'base')
        r.write('a', b'first\n' + side.encode() + b'\n')
        r.setup('commit', '-qam', side)
    merge = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'left', '-p', 'right', '-m', 'both').strip().decode()
    for args in [('-m',), ('-p', '-m'), ('-c',), ('-c', '--abbrev'), ('--cc',),
                 ('--cc', '--stat'), ('--cc', '--patch-with-stat'), ('-c', '--name-status')]:
        yield step('diff-tree', *args, merge)
    yield step('diff', '--stat', 'result', 'left', 'right')
    yield step('diff', '--patch-with-stat', 'result', 'left', 'right')


def visual_roots(r):
    seed(r)
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    tips = [r.setup('commit-tree', tree, '-m', name).strip().decode() for name in ('alpha', 'beta', 'gamma')]
    for flags in ([], ['--no-graph-indent'], ['--max-count=2']):
        yield step('log', '--graph', '--format=%s%nbody', *flags, *tips)
    yield step('log', '--graph', '--left-right', '--oneline', tips[0] + '...' + tips[1])
    r.write('a', b'first\nsecond\n')
    r.setup('commit', '-qam', 'second')
    yield step('log', '--graph', '--stat=40,16', '-1')
    yield step('format-patch', '--graph', '--stdout', '-1')


def graph(r):
    seed(r)
    r.setup('branch', 'base')
    for side in ('left', 'right', 'third'):
        r.setup('checkout', '-qb', side, 'base')
        r.write(side, b'branch\n')
        r.setup('add', side)
        r.setup('commit', '-qm', side)
    r.setup('merge', '-q', '-m', 'octopus', 'left', 'right')
    for args in [('--oneline',), ('--format=%s', '--date-order', '--color=always'),
                 ('--pretty=short', '--stat', '-p'), ('--line-prefix=>>> ', '--name-status'),
                 ('--boundary', '--oneline', 'base..HEAD'), ('--graph-lane-limit=2', '--format=%s'),
                 ('--oneline', '--first-parent'), ('--no-graph', '--show-linear-break=***', '--oneline'),
                 ('--oneline', '-m', '--raw'), ('--format=%s', '-m', '--raw'), ('--pretty=short', '-m', '-p')]:
        yield step('log', '--graph', *args)


def commentary(r):
    seed(r)
    r.setup('branch', 'base')
    r.write('a', b'first\nnext\n')
    r.setup('commit', '-qam', 'next')
    yield step('format-patch', '--range-diff=base', 'base')
    r.write('a', b'first\nnext\nlast\n')
    r.setup('commit', '-qam', 'last')
    yield step('format-patch', '--range-diff=base', '-v2', 'base')
    yield step('format-patch', '--stdout', '--cover-letter', '--range-diff=base..HEAD^', 'base')
    r.setup('notes', '--ref=extra', 'add', '-m', 'note')
    yield step('format-patch', '--stdout', '--notes=extra', '--no-range-diff-notes', '--range-diff=base..HEAD^', '-1')


def ranges(r):
    seed(r)
    r.setup('branch', 'base')
    for side in ('first', 'second'):
        r.setup('checkout', '-qb', side, 'base')
        r.write('series', b'content\n')
        r.setup('add', 'series')
        r.setup('commit', '-qm', 'change ' + side)
        r.setup('notes', 'add', '-m', side)
        r.setup('notes', '--ref=extra', 'add', '-m', 'extra ' + side)
    yield step('range-diff', '--no-color', 'first^!', 'second^-1')
    yield step('range-diff', '--stat', 'first...second')
    yield step('range-diff', '--color', '--dual-color', 'first...second')
    yield step('range-diff', '--color', '--no-dual-color', 'first...second')
    yield step('range-diff', 'first...second', '--', 'series')
    yield step('range-diff', '--no-notes', 'first^!', 'second^-')
    yield step('range-diff', '--notes=extra', 'base..first', 'base..second')
    yield step('-c', 'diff.noprefix=true', 'range-diff', '--notes', '--notes=extra', 'first...second')


cases = {'notes-output.already-applied': already_applied, 'notes-output.forced-conflict': forced_conflict, 'notes-output.mail-body': mail_body, 'notes-output.trailer-format': trailer_format,
         'notes-output.upstream-mail': upstream_mail, 'notes-output.mail-headers': mail_headers, 'notes-output.multipart': multipart, 'notes-output.binary': binary, 'notes-output.visual-roots': visual_roots, 'notes-output.copies': copies, 'notes-output.combined': combined, 'notes-output.commentary': commentary, 'notes-output.highlighting': highlighting, 'notes-output.external': external, 'notes-output.conversion': conversion,
         'notes-output.graph': graph, 'notes-output.local-description': local_description, 'notes-output.ranges': ranges, 'notes-output.words': words, 'notes-output.searches': searches, 'notes-output.distribution': distribution,
         'notes-output.no-index': no_index}
