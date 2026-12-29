"""Generate self-contained, dated steps. Never consume random numbers during replay."""
import os
from pathlib import Path
import random
import re
import shlex

from scenarios import incoming


# One or more ordinary invocations per registered driver. '%' is a unique suffix.
COMMANDS = '''
init -q
init-db -q
version
clone -q --no-local ../origin ../copy%
check-ref-format --branch topic%
var GIT_AUTHOR_IDENT
rev-parse --verify HEAD
rev-list --all --parents
merge-base main other
merge-file -p a ../base ../theirs
merge-tree --write-tree main other
merge --no-edit other
merge-ours -- HEAD other
cherry-pick other
revert --no-edit HEAD
rebase other
rerere status
for-each-ref --format=%(refname)
gc --quiet
grep -n first
fsck --full
fsck-objects --strict
blame --porcelain a
pickaxe --porcelain a
branch topic% HEAD
branch --list
pack-refs --all
notes add -m note% HEAD
reflog show --format=%H
refs verify
show-index
show-ref --heads
stash push -u -m save%
stash pop
status --porcelain=v2 -z -b
status --porcelain -z -uall
add -A
add -u
stage -- a
apply --check -
read-tree HEAD
reset --mixed HEAD
restore --staged -- a
mv a moved%
rm -f -- a
clean -fd
switch -c side%
checkout -- a
worktree list --porcelain
write-tree
mktree
mktag
mailsplit -o../mail
mailinfo ../message ../patch
sparse-checkout list
format-patch -1 --stdout --no-signature
shortlog -sn HEAD
stripspace --strip-comments
tag tag% HEAD
update-index --refresh
update-ref refs/heads/save% HEAD
symbolic-ref HEAD
diff --cached --raw -z --no-abbrev
diff --name-status -z
describe --always --tags
name-rev HEAD
diff-tree --root -r HEAD
diff-index --cached --raw HEAD
diff-files --raw -z
commit -m record%
commit -am tracked%
commit-graph write --reachable
commit-tree HEAD^{tree} -p HEAD -m loose%
count-objects
verify-commit HEAD
verify-pack ../in.idx
verify-tag initial
config --get core.filemode
cat-file -p HEAD
check-attr -a -- a
check-ignore -v ignored.tmp
check-mailmap 'Test <test@example.org>'
cherry other HEAD
hash-object -w --stdin
interpret-trailers --parse
checkout-index -f -a
index-pack --stdin
unpack-file HEAD:a
unpack-objects
maintenance run --task=commit-graph
multi-pack-index write
pack-objects --stdout --revs
patch-id --stable
prune -n
prune-packed -n
repack -ad
ls-files --stage -z
ls-tree -rz HEAD
log -3 --format=%H
whatchanged -1 --format=%H
show -s --format=%T HEAD
fetch origin main
fetch-pack ../origin refs/heads/main
send-pack ../origin HEAD:refs/heads/send%
pull --ff-only origin main
push origin HEAD:refs/heads/push%
ls-remote origin
remote -v
'''.strip().splitlines()

# New drivers land during testing. Keep the optional invocations separate so
# registration does not reshuffle the base schedule for existing seeds.
TABLE = Path(__file__).resolve().parents[2]/'commands/src/lib.rs'
DRIVERS = set(re.findall(r'^\s*\(b"([\w-]+)",', TABLE.read_text(), re.M))
EXTRA = [s for s in '''
help -a
am --show-current-patch
annotate a
archive --format=tar HEAD
bisect log
bundle create ../bundle% --all
column --mode=plain
diff-pairs --raw
fast-export --all
fast-import --quiet
fmt-merge-msg
for-each-repo --config=missing.repos status
format-rev HEAD
get-tar-commit-id
hook run --ignore-missing pre-commit
last-modified a
merge-index -o git-merge-one-file -a
merge-one-file '' @ours '' a '' 100644 ''
pack-redundant --i-still-use-this --all
range-diff initial..main initial..other
replace -l
repo info
show-branch main other
submodule status
submodule--helper status
update-server-info
credential capability
credential-cache capability
credential-cache--daemon
credential-store --file=../empty-store get
url-parse --component=path https://example.invalid/project
backfill --all
difftool --no-prompt --extcmd=true initial main -- a
difftool--helper
merge-recursive initial -- HEAD other
merge-recursive-ours --ours initial -- HEAD other
merge-recursive-theirs --theirs initial -- HEAD other
merge-subtree initial -- HEAD initial
remote-ext origin true
sh-i18n--envsubst --variables 'Hello $USER ${name}'
web--browse
bugreport --no-diagnose -o ../base -s test
diagnose --mode=stats -o ../base -s test
request-pull initial ../origin main
replay --onto initial initial..main
mergetool --tool=mixed --no-prompt -- a
history fixup --dry-run HEAD
merge-resolve initial -- HEAD initial
merge-octopus initial -- HEAD other
filter-branch --prune-empty -- other
quiltimport --dry-run --patches=../quilt
remote-http http://example.invalid/fixture
remote-https @resource
http-fetch @pack
'''.strip().splitlines() if s.split()[0] in DRIVERS]

PATCH = 'diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-first\n+patched\n'
MAIL = ('From: Test <test@example.org>\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n'
        'Subject: [PATCH] test\n\nbody\n---\n'+PATCH)
# End the HTTP helper session before any transfer; the client advertises
# only a subset of upstream capabilities.
INPUT = {'remote-ext': 'capabilities\n', 'remote-http': '\n',
         'credential-store': 'protocol=https\nhost=example.invalid\n\n',
         'mailinfo': MAIL, 'mailsplit': 'From test Tue Nov 14 22:13:20 2023\n'+MAIL,
         'apply': PATCH, 'patch-id': PATCH, 'pack-objects': 'HEAD\n', 'hash-object': 'payload\0',
         'stripspace': '  text  \n# ignored\n', 'interpret-trailers': 'body\n\nTest: ok\n'}


def date_edit(path, step):
    # An edit and its add can straddle a clock tick on only one side. Give
    # explicit edits the same timestamp before either index records them.
    os.utime(path, (1700000000+step,)*2, follow_symlinks=False)


def fixture(r, kind):
    date_edit(r.write('a', b'first\n'), 0)
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'first')
    (r.base/'mail').mkdir()
    r.setup('tag', 'initial')
    r.setup('branch', 'other')
    r.setup('worktree', 'add', '-q', '../linked', 'other')
    date_edit(r.write('../linked/a', b'theirs\n'), 0)
    r.setup('-C', '../linked', 'commit', '-qam', 'theirs')
    date_edit(r.write('a', b'ours\n'), 0)
    r.setup('commit', '-qam', 'ours')
    r.setup('worktree', 'add', '-q', '-b', 'resolve', '../resolve', 'HEAD')
    r.setup('clone', '-q', '--no-local', '--ref-format='+kind.split('-')[1], '.', '../origin')
    r.setup('-C', '../origin', 'config', 'maintenance.auto', 'false')
    r.setup('-C', '../origin', 'config', 'gc.auto', '0')
    r.setup('remote', 'add', 'origin', '../origin')
    if 'mergetool' in DRIVERS:
        # Never start a desktop tool or wait for confirmation during a replay.
        r.setup('config', 'mergetool.mixed.cmd', 'cp "$REMOTE" "$MERGED"')
        r.setup('config', 'mergetool.mixed.trustExitCode', 'true')
    if 'filter-branch' in DRIVERS:
        r.env['FILTER_BRANCH_SQUELCH_WARNING'] = '1'
    if 'quiltimport' in DRIVERS:
        r.write('../quilt/series', b'a.patch\n')
        r.write('../quilt/a.patch', MAIL.encode())
    r.write('../base', b'first\n')
    r.write('../theirs', b'theirs\n')
    pack, _ = incoming(r)
    r.setup('index-pack', '../in.pack')
    tag = (b'object '+r.setup('rev-parse', 'HEAD')+b'type commit\ntag test\n'
           b'tagger Test <test@example.org> 1700000000 +0000\n\nmessage\n')
    return {'ours': r.setup('rev-parse', 'main:a').strip().decode(),
            'show-index': (r.base/'in.idx').read_bytes(), 'index-pack': pack,
            'unpack-objects': pack, 'mktag': tag}


def request(r, args, inputs, stack):
    # Keep ports and temporary paths out of saved recipes and their replays.
    if args not in (['http-fetch', '@pack'], ['remote-https', '@resource']):
        return args, inputs.get(args[0], INPUT.get(args[0], '').encode())
    from writers import http_request
    if args[0] == 'http-fetch':
        r.bundle = inputs['index-pack']
        r.pack_id = r.bundle[-(len(inputs['ours']) // 2):].hex()
    return stack.enter_context(http_request(r, args[0]))


def coverage():
    import writers
    writers.coverage(DRIVERS)
    missing = DRIVERS - {s.split()[0] for s in COMMANDS+EXTRA}
    if missing:
        raise ValueError(('missing command recipes', sorted(missing)))
    scheduled = {True: set(), False: set()}
    for seed in range(170):
        for step in series(seed, 100):
            scheduled[step['fori']].add(step['args'][0])
    for client, commands in scheduled.items():
        if DRIVERS - commands:
            raise ValueError(('unscheduled commands', 'fori' if client else 'git', sorted(DRIVERS - commands)))
    print(len(DRIVERS), 'registered commands covered by both clients')


def invocation(command, n):
    return shlex.split(re.sub(r'%(?![A-Za-z(])', str(n), command))


def series(seed_number, count):
    rng = random.Random(seed_number)
    result = []

    def emit(command, tree='repo', edit=None, client=None):
        n = len(result)+1
        args = invocation(command, n)
        result.append(dict(n=n, tree=tree, edit=edit, args=args,
                           fori=rng.choice([True, False]) if client is None else client))

    paths = ['a', '日本語', 'tab\tline\n', '-dash', 'space here', 'dir/sub', 'ignored.tmp']
    recipes = COMMANDS.copy()
    rng.shuffle(recipes)
    extra_rng = random.Random(seed_number)
    for extra in EXTRA:
        recipes.insert(extra_rng.randrange(len(recipes)+1), extra)
    conflict = rng.randrange(max(1, count//2))
    while len(result) < count:
        if len(result) >= conflict:
            op = rng.choice(['merge', 'rebase', 'cherry-pick'])
            first = rng.choice([True, False])
            emit(op+' other', 'resolve', client=first)
            emit('add -- a', 'resolve', ['write', 'a'], not first)
            emit(op+' --continue', 'resolve', client=not first)
            conflict = count+1
            continue
        if rng.random() < .52:
            tree = rng.choice(['repo', 'linked'])
            path = rng.choice(paths)
            edit = rng.choice([['write', path], ['binary', path], ['link', 'sym'], ['mode', path],
                               ['delete', path], ['directory', 'shape'], ['write', 'shape'],
                               ['ignore', '.gitignore'], ['attr', '.gitattributes'], ['rename', path]])
            emit(rng.choice(['add -A', 'add -u', 'status --porcelain=v2 -z', 'commit -am edit%',
                             'stash push -u -m change%', 'diff --name-only -z']), tree, edit)
        else:
            command = recipes.pop() if recipes else rng.choice(COMMANDS)
            # The general worktree may be mid-rebase. The shell merge helper
            # embeds random temporary filenames in unresolved conflict labels.
            # Use the dedicated handoff tree after its resolution instead.
            emit(command, 'resolve' if command.startswith('merge-index ') else 'repo')
    return result[:count]
