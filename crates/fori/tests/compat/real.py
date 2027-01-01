#!/usr/bin/env python3
"""Random read-only calls on a real repository, answered by two programs and compared.

Call n of seed s is the same on every run. Calls only read, but merge-tree writes
objects: give a scratch clone, dirtied beforehand so status and diff have work."""
import argparse, collections, concurrent.futures, gzip, io, json, os, random, re, subprocess, sys, tempfile, zipfile
from pathlib import Path

FORMATS = ['%H', '%h', '%T', '%t', '%P', '%p', '%an', '%aN', '%ae', '%aE', '%al', '%aL', '%ad', '%aD', '%ar', '%at',
           '%ai', '%aI', '%as', '%ah', '%cn', '%ce', '%cd', '%cr', '%ci', '%d', '%D', '%(decorate)',
           '%(decorate:prefix=<,suffix=>,separator=%x2C,tag=)', '%S', '%e', '%s', '%f', '%b', '%B', '%N', '%GG', '%G?',
           '%gd', '%gs', '%n', '%%', '%x09', '%m', '%C(red)', '%C(reset)', '%C(auto)', '%C(bold blue)', '%Cgreen',
           '%C(always,yellow)', '%<(20)', '%<(12,trunc)', '%>(15,ltrunc)', '%><(30,mtrunc)', '%<|(40)', '%>>(10)',
           '%w(40,2,4)', '%+b', '%-b', '% D', '%(trailers)', '%(trailers:key=Signed-off-by,valueonly,separator=%x3B )',
           '%(trailers:only,unfold,keyonly)', '%(describe)', '%(describe:tags,abbrev=4)']
PRETTY = ['oneline', 'short', 'medium', 'full', 'fuller', 'reference', 'email', 'raw', 'mboxrd']
DATES = ['relative', 'local', 'iso', 'iso-strict', 'rfc', 'short', 'raw', 'unix', 'human', 'default', 'iso-local',
         'relative-local', 'human-local', 'format:%Y %b %a %e %H:%M %z %Z %s %j', 'format-local:%c|%D|%R']
ALGO = ['--diff-algorithm=histogram', '--diff-algorithm=patience', '--diff-algorithm=minimal', '--diff-algorithm=myers',
        '--patience', '--histogram', '--minimal', '--indent-heuristic', '--no-indent-heuristic', '--anchored=return']
SPACE = ['-w', '-b', '--ignore-space-at-eol', '--ignore-blank-lines', '--ignore-cr-at-eol', '-I^ *#', '-I^$']
SHAPE = ['-p', '--stat', '--stat=60', '--stat=50,20', '--stat=80,30,3', '--stat-width=40', '--stat-name-width=12',
         '--stat-graph-width=8', '--stat-count=2', '--compact-summary', '--numstat', '--shortstat', '--dirstat',
         '--dirstat=lines,0', '--dirstat=files,cumulative', '--summary', '--name-only', '--name-status', '--raw',
         '--patch-with-stat', '--patch-with-raw', '--check', '-s']
DIFF = SHAPE + ALGO + SPACE + [
    '-M', '-M20%', '-C', '-C40', '--find-copies-harder', '-B', '-B30%/70%', '--no-renames', '-R', '-U0', '-U1', '-U10',
    '--inter-hunk-context=4', '-W', '--word-diff', '--word-diff=porcelain', '--word-diff=color',
    '--word-diff-regex=[a-z]+', '--color-words', '--color-words=.', '--color=always', '--color-moved',
    '--color-moved=zebra', '--color-moved=dimmed-zebra', '--color-moved=blocks', '--color-moved-ws=ignore-all-space',
    '--color-moved-ws=allow-indentation-change', '--ws-error-highlight=all', '--abbrev=5', '--abbrev=16',
    '--full-index', '--binary', '--text', '--no-prefix', '--src-prefix=x/', '--dst-prefix=y/', '--default-prefix',
    '--line-prefix=> ', '--output-indicator-new=}', '--output-indicator-old={', '--diff-filter=AM', '--diff-filter=d',
    '--diff-filter=R', '-Sreturn', '-Gstatic', '--pickaxe-regex', '--pickaxe-all', '-D', '-z', '--submodule=log',
    '--ita-invisible-in-index', '--exit-code', '--quiet']
PICK = ['--merges', '--no-merges', '--first-parent', '--reverse', '--topo-order', '--date-order', '--author-date-order',
        '--author=a', '--committer=e', '--grep=fix', '--grep=Add', '-i', '--all-match', '--invert-grep', '-E', '-F', '-P',
        '--since=2 years ago', '--until=2020-06-01', '--skip=2', '--max-parents=1', '--min-parents=2', '--ancestry-path',
        '--simplify-merges', '--full-history', '--dense', '--sparse', '--simplify-by-decoration', '--boundary',
        '--left-right', '--cherry-pick', '--cherry-mark', '--cherry', '--left-only', '--right-only',
        '--show-pulls', '--exclude-first-parent-only', '--not --tags --not', '--all', '--branches', '--tags=v*',
        '--remotes', '--exclude=refs/heads/* --all', '--reflog', '--no-walk', '--do-walk', '--bisect']
LOG = ['--oneline', '--graph', '--decorate', '--decorate=full', '--no-decorate', '--source', '--parents', '--children',
       '--abbrev-commit', '--no-abbrev-commit', '--relative-date', '--show-signature', '--notes', '--no-notes',
       '--encoding=latin1', '--expand-tabs=4', '--no-expand-tabs', '--log-size', '--use-mailmap', '--no-mailmap',
       '--clear-decorations', '--decorate-refs=refs/tags', '--walk-reflogs', '--full-diff', '--show-linear-break']
MERGES = ['-m', '-c', '--cc', '--diff-merges=first-parent', '--remerge-diff', '--combined-all-paths', '-t', '--root']
ATOMS = ['refname', 'refname:short', 'refname:lstrip=2', 'refname:rstrip=-1', 'objectname', 'objectname:short=8',
         'objecttype', 'objectsize', 'objectsize:disk', 'tree', 'parent', 'numparent', 'author', 'authorname',
         'authoremail:trim', 'authordate:relative', 'committerdate:iso', 'creatordate', 'taggername', 'tag', 'subject',
         'subject:sanitize', 'body', 'contents', 'contents:lines=2', 'contents:signature', 'upstream', 'upstream:track',
         'upstream:short', 'push', 'HEAD', 'symref', 'worktreepath', 'describe', 'trailers', 'color:red', 'deltabase',
         'ahead-behind:HEAD', 'align:20)%(refname)%(end', 'if)%(HEAD)%(then)*%(else) %(end', 'is-base:HEAD', 'raw:size']
SORTS = ['refname', '-refname', 'authordate', '-committerdate', 'creatordate', 'objectsize', 'version:refname',
         '-version:refname', 'objecttype']


class Repo:
    def __init__(self, path, git, env):
        def lines(*a):
            out = subprocess.run([git, *a], cwd=path, env=env, capture_output=True).stdout
            return [l.decode('utf-8', 'surrogateescape') for l in out.split(b'\n') if l]
        self.path = path
        self.commits = lines('rev-list', '--all', '--max-count=3000')
        self.merges = lines('rev-list', '--all', '--merges', '--max-count=300') or self.commits
        self.tags = lines('tag')[-60:]
        self.branches = lines('for-each-ref', '--format=%(refname:short)', 'refs/heads', 'refs/remotes')[:40]
        self.files = lines('ls-files')
        self.dirs = sorted({f.rsplit('/', 1)[0] for f in self.files if '/' in f})
        self.gone = lines('log', '--diff-filter=D', '--format=', '--name-only', '-n200', 'HEAD')[:200] or self.files
        self.blobs = [l.split()[2] for l in lines('ls-tree', '-r', 'HEAD')][:2000]

    def commit(self, r):
        c = r.choice([r.choice(self.commits), r.choice(self.commits), r.choice(self.merges), 'HEAD', '@',
                      r.choice(self.tags or ['HEAD']), r.choice(self.branches or ['HEAD'])])
        if r.random() < .3:
            c += r.choice(['~', '~3', '^', '^2', '~2^2', '^{}', '^{commit}', '^0', '^@', '^!', '^-', '^{/fix}'])
        elif r.random() < .05:
            c = r.choice([c[:7], ':/Add', 'HEAD@{0}', '@{0}', '@{u}', 'HEAD@{1 day ago}'])
        return c

    def near(self, r):
        a = r.choice(self.commits[:1500])
        return a + '~' + str(r.choice([1, 1, 2, 5, 20])), a

    def range(self, r):
        a, b = self.near(r)
        return r.choice([[a + '..' + b], [a + '...' + b], ['^' + a, b], [b + '..' + a]])

    def file(self, r):
        return r.choice(self.files if r.random() < .9 else self.gone)

    def spec(self, r):
        f = self.file(r)
        d = r.choice(self.dirs or ['.'])
        ext = '*' + os.path.splitext(f)[1]
        return r.choice([f, f, d, d, ext, ':(glob)**/' + ext, ':(glob)' + d + '/*', ':(icase)' + f.upper(),
                         ':!' + d, ':(exclude)' + ext, ':/' + d, ':(literal)' + f, ':(top,glob)*/*.md', d + '/',
                         './' + f, ':(attr:diff)', f[:len(f) // 2] + '*', '.'])

    def paths(self, r, chance=.35):
        return ['--'] + [self.spec(r) for _ in range(r.choice([1, 1, 2, 3]))] if r.random() < chance else []


def some(r, pool, most=4):
    return [r.choice(pool) for _ in range(r.randint(0, most))]


def pretty(r):
    text = ' '.join(r.choice(FORMATS) for _ in range(r.randint(1, 5)))
    out = []
    if r.random() < .45:
        out.append(r.choice(['--format=' + text, '--pretty=format:' + text, '--pretty=' + r.choice(PRETTY)]))
    if r.random() < .3:
        out.append('--date=' + r.choice(DATES))
    return out


def command(name, r, repo):
    """Returns (fixed arguments, droppable options, operands, input)."""
    n = '-n%d' % r.choice([1, 2, 5, 12, 40])
    rev, paths, opts, stdin = repo.commit(r), repo.paths(r), [], b''
    if name == 'log':
        opts = some(r, DIFF, 3) + some(r, PICK, 2) + some(r, LOG, 2) + some(r, MERGES, 1) + pretty(r)
        if r.random() < .06:
            opts.append('--follow')
            paths = ['--', repo.file(r)]
        return [name, n], opts, (repo.range(r) if r.random() < .3 else [rev]) + paths, stdin
    if name == 'show':
        what = r.choice([[rev], [r.choice(repo.merges)], [rev + ':' + repo.file(r)], [r.choice(repo.tags or [rev])],
                         [rev + ':'], [rev + '^{tree}'], repo.near(r)[:1] + (rev,)])
        return [name], some(r, DIFF) + some(r, MERGES, 1) + some(r, LOG, 2) + pretty(r), list(what) + paths, stdin
    if name in ('diff', 'diff-tree', 'diff-index'):
        a, b = repo.near(r)
        opts = some(r, DIFF) + some(r, ['--cached', '--merge-base', '-R', '--relative'], 1 if r.random() < .3 else 0)
        if name == 'diff':
            what = r.choice([[], [a, b], [a, b], [a + '...' + b], [a], [a + ':' + repo.file(r), b + ':' + repo.file(r)],
                             [rev], [r.choice(repo.merges) + '^!']])
        elif name == 'diff-tree':
            opts += some(r, ['-r', '-t', '--root', '--no-commit-id', '-v', '--always', '-s'] + MERGES, 2)
            what = r.choice([[a, b], [b], [r.choice(repo.merges)]])
        else:
            what = [r.choice(['HEAD', a, rev])]
        return [name], opts, what + paths, stdin
    if name == 'rev-list':
        flags = ['--count', '--parents', '--children', '--objects', '--objects-edge', '--header', '--timestamp',
                 '--left-right', '--graph', '--abbrev-commit', '--quiet', '--no-object-names', '--in-commit-order',
                 '--filter=blob:none', '--filter=tree:0', '--filter=blob:limit=1k', '--use-bitmap-index',
                 '--disk-usage', '--disk-usage=human', '--oneline', '--no-commit-header', '--missing=print']
        what = repo.range(r) if r.random() < .4 or '--objects' in flags else [rev]
        return [name, n], some(r, flags, 2) + some(r, PICK) + pretty(r), what + paths, stdin
    if name == 'blame':
        flags = ['-w', '-M', '-M5', '-C', '-C -C', '-C -C -C', '--porcelain', '--line-porcelain', '--incremental', '-s',
                 '-e', '-f', '-n', '-t', '-l', '-c', '-b', '--root', '--first-parent', '--abbrev=6', '--color-lines',
                 '--color-by-age', '--show-stats', '--date=relative', '--date=short', '--date=unix', '--minimal',
                 '--diff-algorithm=histogram', '--diff-algorithm=patience', '--ignore-rev=HEAD~1',
                 '-L1,10', '-L/return/,+5', '-L:main', '-L10,-3', '--score-debug', '--since=3 years ago']
        what = r.choice([[], [rev], [rev], [repo.commit(r) + '..HEAD'], ['--reverse', repo.near(r)[0] + '..HEAD']])
        return [name], some(r, flags), what + ['--', repo.file(r)], stdin
    if name == 'shortlog':
        flags = ['-n', '-s', '-e', '-c', '-w', '-w40,2,4', '--group=committer', '--group=trailer:signed-off-by',
                 '--group=format:%ad', '--group=author', '--format=%h %s', '--date=short', '--no-merges', '--merges']
        what = repo.range(r) if r.random() < .5 else [rev]
        return [name, '-n' + str(r.choice([20, 200]))] if r.random() < .3 else [name, '--max-count=300'], \
            some(r, flags) + some(r, PICK, 1), what + paths, stdin
    if name == 'format-patch':
        flags = ['--numbered', '-N', '--cover-letter', '--thread', '--thread=deep', '--signoff', '--no-stat', '-k',
                 '--subject-prefix=X Y', '--rfc', '-v3', '--reroll-count=2', '--signature=sig', '--no-signature',
                 '--from=A <a@b.c>', '--to=t@u.v', '--cc=c@u.v', '--add-header=X-A: b', '--in-reply-to=<1@x>',
                 '--zero-commit', '--base=auto', '--start-number=7', '--attach=bnd', '--inline=bnd', '--notes',
                 '--range-diff=HEAD~2', '--interdiff=HEAD~2', '--encode-email-headers', '--no-encode-email-headers',
                 '--commit-list-format=modern', '--cover-from-description=auto', '--force-in-body-from']
        a, b = repo.near(r)
        what = r.choice([[a + '..' + b], ['-1', rev], ['-3', b]])
        return [name, '--stdout'], some(r, flags, 3) + some(r, DIFF, 2), what + paths, stdin
    if name == 'cherry':
        return [name], some(r, ['-v', '--abbrev=7'], 2), [repo.commit(r), repo.commit(r)], stdin
    if name == 'describe':
        flags = ['--all', '--tags', '--contains', '--debug', '--long', '--abbrev=0', '--abbrev=12', '--candidates=1',
                 '--candidates=0', '--exact-match', '--match=v*', '--exclude=*rc*', '--always', '--first-parent']
        what = [repo.commit(r) for _ in range(r.choice([1, 1, 2]))] if r.random() < .85 else ['--dirty']
        return [name, *(['--always'] if r.random() < .6 else [])], some(r, flags, 3), what, stdin
    if name == 'name-rev':
        flags = ['--name-only', '--tags', '--refs=refs/tags/v*', '--exclude=*rc*', '--no-undefined', '--always']
        if r.random() < .15:
            stdin = (' x '.join(r.choice(repo.commits) for _ in range(4)) + '\n').encode()
            return [name, '--annotate-stdin'], some(r, flags, 2), [], stdin
        return [name], some(r, flags, 3), [repo.commit(r) for _ in range(r.choice([1, 1, 3]))], stdin
    if name == 'merge-base':
        flags = ['--all', '--octopus', '--independent', '--is-ancestor', '--fork-point']
        return [name], some(r, flags, 2), [repo.commit(r) for _ in range(r.choice([2, 2, 3, 4]))], stdin
    if name in ('branch', 'tag', 'for-each-ref'):
        atoms = ' '.join('%(' + r.choice(ATOMS) + ')' for _ in range(r.randint(1, 4)))
        flags = ['--format=' + atoms, '--sort=' + r.choice(SORTS), '--contains=' + rev, '--no-contains=' + rev,
                 '--merged=' + rev, '--no-merged=' + rev, '--points-at=' + rev, '--color=always', '--ignore-case',
                 '--omit-empty']
        flags += {'branch': ['-v', '-vv', '-a', '-r', '--column', '--column=row,dense', '--abbrev=10', '--no-abbrev',
                             '--show-current'],
                  'tag': ['-n', '-n3', '--column', '--column=always'],
                  'for-each-ref': ['--count=5', '--shell', '--perl', '--python', '--tcl', '--exclude=refs/tags',
                                   '--include-root-refs', '--start-after=refs/heads/m']}[name]
        head = {'branch': ['branch', '--list'], 'tag': ['tag', '--list'], 'for-each-ref': ['for-each-ref']}[name]
        if name == 'for-each-ref':
            head.append('--count=80')
        pattern = [r.choice(['v2.*', '*a*', 'refs/heads', 'refs/tags/v1*', 'origin/*', 'refs/remotes/'])]
        return head, some(r, flags, 3), pattern if r.random() < .3 else [], stdin
    if name == 'ls-files':
        flags = ['-c', '-d', '-m', '-o', '-i', '-s', '-u', '-k', '-t', '-v', '-f', '-z', '--exclude-standard',
                 '--directory', '--no-empty-directory', '--eol', '--full-name', '--error-unmatch', '--stage',
                 '--abbrev=8', '--debug', '--deduplicate', '--sparse', '--exclude=*.c', '-x *.md', '--with-tree=HEAD~5',
                 '--format=%(objectmode) %(objecttype) %(objectname:short) %(objectsize) %(objectsize:padded) %(stage) '
                 '%(eolinfo:index) %(eolinfo:worktree) %(eolattr) %(path)', '--killed', '--others', '--ignored']
        return [name], some(r, flags), repo.paths(r, .5), stdin
    if name == 'ls-tree':
        flags = ['-r', '-t', '-d', '-l', '-z', '--name-only', '--name-status', '--object-only', '--full-name',
                 '--full-tree', '--abbrev=8', '--format=%(objectmode) %(objectsize:padded) %(objectname) %(path)']
        path = [repo.spec(r).removeprefix(':/')] if r.random() < .4 else []
        return [name], some(r, flags, 3), [rev] + path, stdin
    if name == 'cat-file':
        obj = r.choice([rev, rev + ':' + repo.file(r), r.choice(repo.blobs), rev + '^{tree}',
                        r.choice(repo.tags or [rev]), ':' + repo.file(r), 'nope', rev + ':no/such'])
        if r.random() < .5:
            mode = r.choice(['--batch', '--batch-check', '--batch-command', '--batch-check=%(objectname) %(objecttype) '
                             '%(objectsize) %(objectsize:disk) %(deltabase) %(rest)', '--batch=%(objecttype) %(rest)'])
            asks = [obj] + [r.choice([rev, repo.commit(r) + ':' + repo.file(r), 'HEAD:' + repo.file(r) + ' r',
                                      'missing', ':0:' + repo.file(r), 'HEAD^{/fix}', ':/Merge']) for _ in range(5)]
            if mode == '--batch-command':
                asks = [r.choice(['info ', 'contents ']) + a for a in asks] + ['flush']
            flags = ['--buffer', '--follow-symlinks', '-Z', '--filter=blob:none', '--textconv', '--use-mailmap',
                     '--unordered', '--batch-all-objects' if mode.startswith('--batch-check') and r.random() < .1
                     else '--buffer']
            opts = some(r, flags, 2)
            return [name, mode], opts, [], ('\0' if '-Z' in opts else '\n').join(asks + ['']).encode()
        kind = r.choice(['-t', '-s', '-p', '-e', 'blob', 'commit', 'tree', 'tag'])
        return [name, kind], some(r, ['--use-mailmap', '--allow-unknown-type'], 1), [obj], stdin
    if name == 'grep':
        flags = ['-n', '--column', '-i', '-w', '-v', '-c', '-l', '-L', '-o', '-h', '-H', '-I', '-a', '-E', '-F', '-P',
                 '-G', '--count', '--heading', '--break', '-A2', '-B2', '-C1', '-W', '-p', '--max-depth=1', '-m2',
                 '--all-match', '--color=always', '--full-name', '-z', '--threads=2', '--max-count=1', '-r',
                 '--no-recursive', '--cached', '--untracked', '--textconv', '--no-exclude-standard', '-q']
        pat = r.choice([['return'], ['static int'], ['-e', 'if', '-e', 'for'], ['-e', 'fn', '--and', '-e', 'pub'],
                        ['^#include'], ['[0-9]\\{3\\}'], ['TODO|FIXME'], ['(a|b)c+'], ['-e', 'x', '--or', '--not',
                                                                                    '-e', 'a'], ['\\bif\\b']])
        tree = [rev] if r.random() < .35 else []
        return [name], some(r, flags), pat + tree + ['--'] + [repo.spec(r) for _ in range(r.choice([0, 1, 2]))], stdin
    if name == 'archive':
        flags = ['--format=tar', '--format=zip', '--format=tar.gz', '--prefix=p/', '--prefix=q-', '-0', '-9',
                 '--worktree-attributes', '--mtime=2001-01-01', '--add-virtual-file=v:data']
        return [name], some(r, flags, 2), [rev, r.choice(repo.dirs or ['.'])], stdin
    if name == 'range-diff':
        a, b = repo.near(r)
        c, d = repo.near(r)
        what = r.choice([[a + '..' + b, c + '..' + d], [a + '..' + b, a + '..' + b], [a + '..' + b, a + '~2..' + b],
                         [a + '...' + b]])
        flags = ['--creation-factor=20', '--creation-factor=95', '--no-dual-color', '--color=always', '--left-only',
                 '--right-only', '--no-patch', '-s', '--stat', '--notes', '--diff-merges=1', '-w', '-U1',
                 '--max-memory=1g', '--word-diff']
        return [name], some(r, flags, 2), what, stdin
    if name == 'show-branch':
        flags = ['-a', '-r', '--current', '--topo-order', '--date-order', '--sparse', '--more=2', '--list',
                 '--merge-base', '--independent', '--no-name', '--sha1-name', '--topics', '--color=always', '--more=-1']
        return [name], some(r, flags, 3), [repo.commit(r) for _ in range(r.choice([1, 2, 3]))], stdin
    if name in ('check-attr', 'check-ignore'):
        files = [repo.file(r), r.choice([repo.spec(r), 'x.o', 'new.tmp', 'no/such/file', 'build/a'])]
        if name == 'check-attr':
            flags = ['-z', '--cached', '--source=HEAD~9']
            what = [r.choice(['-a', 'diff', 'text', 'eol', 'binary', 'whitespace', 'export-ignore'])]
            if r.random() < .3:
                sep = '\0' if r.random() < .5 else '\n'
                return [name, '--stdin', *(['-z'] if sep == '\0' else [])], some(r, flags[1:], 1), what, \
                    (sep.join(files) + sep).encode()
            return [name], some(r, flags, 2), what + ['--'] + files, stdin
        flags = ['-v', '-n', '--no-index', '-q']
        return [name], some(r, flags, 3), ['--'] + files, stdin
    if name == 'rev-parse':
        flags = ['--verify', '-q', '--short', '--short=12', '--symbolic', '--symbolic-full-name', '--abbrev-ref',
                 '--abbrev-ref=strict', '--not', '--sq', '--revs-only', '--no-revs', '--flags', '--no-flags']
        ask = ['--all', '--branches', '--tags=v*', '--remotes', '--show-toplevel', '--git-dir', '--git-common-dir',
               '--is-inside-work-tree', '--is-bare-repository', '--show-prefix', '--show-cdup', '--absolute-git-dir',
               '--show-object-format', '--since=2 weeks ago', '--until=2020-01-02 03:04', '--local-env-vars',
               '--is-shallow-repository', '--show-ref-format', '--glob=heads/*', '--disambiguate=' + rev[:5],
               '--path-format=absolute --git-dir', '--default=HEAD', '--sq-quote', '--git-path objects/x']
        what = some(r, [rev, repo.commit(r) + ':' + repo.file(r), ':' + repo.file(r), rev + '^{tree}', rev + '@{0}',
                        'main@{upstream}', 'HEAD^{/Add}', ':/fix', rev + '..' + repo.commit(r), rev + '...HEAD',
                        '@{-1}', repo.file(r)], 3) + some(r, ask, 2)
        return [name], some(r, flags, 2), what, stdin
    if name == 'status':
        flags = ['-s', '-b', '--porcelain', '--porcelain=v2', '--long', '-v', '-vv', '-z', '-uno', '-uall',
                 '--untracked-files=normal', '--ignored', '--ignored=matching', '--ignore-submodules', '--no-renames',
                 '--renames', '--find-renames=30%', '--show-stash', '--ahead-behind', '--no-ahead-behind', '--column',
                 '--no-column']
        return [name], some(r, flags), repo.paths(r, .25), stdin
    if name == 'merge-tree':
        flags = ['--messages', '--no-messages', '--name-only', '-z', '--stdin', '--allow-unrelated-histories',
                 '-X ours', '-X theirs', '-X ignore-space-change', '-X histogram', '-X find-renames=30',
                 '--merge-base=HEAD~3', '--quiet']
        opts = [o for o in some(r, flags, 3) if o != '--stdin']
        return [name, '--write-tree'], opts, [repo.commit(r), repo.commit(r)], stdin
    flags = ['-r', '-t', '--show-trees', '-z', '--max-depth=1', '--max-depth=0']
    what = repo.range(r) if r.random() < .3 else [rev]
    return ['last-modified'], some(r, flags, 3), what + repo.paths(r, .6), stdin


COMMANDS = {'log': 14, 'show': 6, 'diff': 8, 'diff-tree': 4, 'diff-index': 2, 'rev-list': 5, 'blame': 6, 'shortlog': 2,
            'format-patch': 3, 'cherry': 1, 'describe': 2, 'name-rev': 1, 'merge-base': 2, 'branch': 2, 'tag': 2,
            'for-each-ref': 3, 'ls-files': 3, 'ls-tree': 2, 'cat-file': 4, 'grep': 5, 'archive': 1, 'range-diff': 1,
            'show-branch': 1, 'check-attr': 1, 'check-ignore': 1, 'rev-parse': 4, 'status': 3, 'merge-tree': 2,
            'last-modified': 2}


def unpacked(out):
    if out.startswith(b'\x1f\x8b'):
        return gzip.decompress(out)
    if out.startswith(b'PK\x03\x04'):
        with zipfile.ZipFile(io.BytesIO(out)) as z:
            return repr([(i.filename, i.external_attr, i.date_time, z.read(i)) for i in z.infolist()]).encode()
    return re.sub(rb'(?m)^((?:literal|delta) \d+)\n(?:.+\n)+', rb'\1\n', out)


def words(option):
    """Some choices carry several arguments in one string."""
    if option.startswith(('-C -C', '-x ', '-X ', '--not ', '--exclude=refs/heads/* ', '--path-format',
                          '--git-path ')):
        return option.split(' ')
    return [option]


def main(home):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('repo')
    ap.add_argument('--upstream', required=True)
    ap.add_argument('--fori', required=True)
    ap.add_argument('--seed', type=int, default=1)
    ap.add_argument('--start', type=int, default=0)
    ap.add_argument('--calls', type=int, default=1000)
    ap.add_argument('--jobs', type=int, default=4)
    ap.add_argument('--only', help='comma-separated commands')
    ap.add_argument('--no-reduce', action='store_true', help='report original calls without rerunning differences')
    ap.add_argument('--json', type=Path, help='also save counts and seed range')
    ap.add_argument('--refusals', type=argparse.FileType('w'), help='save original refused calls as JSON lines')
    args = ap.parse_args()
    if args.calls < 1 or args.start < 0 or args.jobs < 1:
        ap.error('calls and jobs must be positive, start must be nonnegative')
    upstream, fori = (os.path.abspath(p) for p in (args.upstream, args.fori))
    env = dict(HOME=home, PATH=os.path.dirname(upstream) + ':/usr/bin:/bin', LC_ALL='C', TZ='EST5EDT',
               GIT_CONFIG_GLOBAL='/dev/null', GIT_CONFIG_NOSYSTEM='1', GIT_OPTIONAL_LOCKS='0', GIT_PAGER='cat',
               GIT_COMMITTER_NAME='T', GIT_COMMITTER_EMAIL='t@e.org',
               GIT_COMMITTER_DATE='1700000000 +0000', GIT_AUTHOR_NAME='T', GIT_AUTHOR_EMAIL='t@e.org')
    repo = Repo(args.repo, upstream, env)
    names, weights = zip(*((k, v) for k, v in COMMANDS.items() if not args.only or k in args.only.split(',')))

    def run(program, argv, stdin):
        try:
            p = subprocess.run([program, *argv], cwd=repo.path, env=env, input=stdin, capture_output=True, timeout=60)
        except subprocess.TimeoutExpired:
            return 'timeout', b'', b''
        if p.returncode < 0 and program == upstream:
            print('the reference crashed on a call', file=sys.stderr, flush=True)
            return 'crashed', b'', b''
        if p.returncode < 0:
            raise subprocess.CalledProcessError(p.returncode, p.args, stderr=p.stderr)
        return p.returncode, p.stdout, p.stderr

    def compare(argv, stdin):
        a, b = run(upstream, argv, stdin), run(fori, argv, stdin)
        if a[0] == 'crashed':
            return 'same', a, b  # There is no answer to compare with.
        if 'timeout' in (a[0], b[0]):
            print('timeout', [label for label, out in zip(('git', 'fori'), (a, b)) if out[0] == 'timeout'],
                  argv, file=sys.stderr, flush=True)
            return 'timeout', a, b
        failed = [bool(re.search(rb'^(fatal|error|usage|BUG|merge-tree):', x[2], re.M)) for x in (a, b)]
        if b'not supported by fori yet' in b[2]:
            # Negative matches and whitespace findings are valid results, not usage errors.
            check = argv[0] in ('diff', 'diff-tree', 'log', 'show') and '--check' in argv
            answered = a[0] == 0 or not failed[0] and (a[0] == 1 or check and a[0] in (2, 3))
            return ('refused' if answered else 'both-reject'), a, b
        # Compare contents, not compression or timestamps in mail headers.
        a, b = ((code, re.sub(rb'\.\d{10}\.git\.', b'.N.git.', unpacked(out)), err) for code, out, err in (a, b))
        what = [w for w, same in (('status', a[0] == b[0]), ('stdout', a[1] == b[1]),
                                  ('stderr', failed[0] == failed[1])) if not same]
        return ('+'.join(what) or 'same'), a, b

    def one(index):
        r = random.Random('%d:%d' % (args.seed, index))
        name = r.choices(names, weights)[0]
        head, opts, tail, stdin = command(name, r, repo)
        argv = lambda o, t: head + [w for x in o for w in words(x)] + t
        verdict, a, b = compare(argv(opts, tail), stdin)
        if not args.no_reduce and verdict not in ('same', 'refused', 'both-reject', 'timeout'):
            # Drop options, then trailing operands, while the two still differ.
            opts, tail = list(opts), list(tail)
            for items in (opts, tail):
                for i in range(len(items) - 1, -1, -1):
                    trial = items[:i] + items[i + 1:]
                    o, t = (trial, tail) if items is opts else (opts, trial)
                    v = compare(argv(o, t), stdin)[0]
                    if v == verdict:
                        items[:] = trial
            verdict, a, b = compare(argv(opts, tail), stdin)
        return index, name, argv(opts, tail), opts, verdict, a, b, stdin

    calls, results, gits = collections.Counter(), collections.defaultdict(collections.Counter), collections.Counter()
    found = {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for index, name, argv, opts, verdict, a, b, stdin in pool.map(one, range(args.start, args.start + args.calls)):
            calls[name] += 1
            gits[name] += a[0] not in (0, 1)
            results[verdict if verdict in ('same', 'refused', 'both-reject', 'timeout') else 'different'][name] += 1
            if args.refusals and verdict in ('refused', 'both-reject'):
                print(json.dumps(dict(index=index, argv=argv, stdin=stdin.hex(), reference=a[0],
                                      diagnostic=b[2].decode(errors='replace').strip(), verdict=verdict)),
                      file=args.refusals, flush=True)
            if verdict not in ('same', 'refused', 'both-reject', 'timeout'):
                key = name, verdict, tuple(sorted(re.sub(r'[0-9a-f]{7,}|\d+', 'N', o.split('=')[0]) for o in opts))
                found.setdefault(key, [0, index, argv, a, b, stdin])[0] += 1
    for (name, verdict, _), (count, index, argv, a, b, stdin) in found.items():
        print('\n#%d %s x%d: %r' % (index, verdict, count, argv) + (' stdin=%r' % stdin[:200] if stdin else ''))
        x, y = (out[1].split(b'\n') for out in (a, b))
        at = next((i for i, (p, q) in enumerate(zip(x, y)) if p != q), min(len(x), len(y)))
        for label, out, lines in zip(('git ', 'fori'), (a, b), (x, y)):
            print(f'  {label} {out[0]} line {at} {repr(lines[at:at + 2])[:240]!r} {out[2][:200]!r}')
    counts = ('different', 'refused', 'both-reject', 'timeout')
    print('\ncommand calls', *counts, 'git-failed')
    for name in sorted(calls):
        print(name, calls[name], *(results[k][name] for k in counts), gits[name])
    total = [sum(results[k].values()) for k in counts]
    print('total', sum(calls.values()), *total, sum(gits.values()), 'signatures', len(found))
    if args.json:
        args.json.write_text(json.dumps(dict(seed=args.seed, start=args.start, calls=sum(calls.values()),
                                             different=total[0], refused=total[1], timeout=total[3])) + '\n')
    return 1 if total[0] else 0


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as home:
        sys.exit(main(home))
