"""Stop before checkout effects when a required blob batch is unavailable."""
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, Repo, check


def exercise(base, algorithm, table):
    r = Repo(base, FORI, {}, table, algorithm=algorithm)
    r.env.pop('GIT_NO_LAZY_FETCH')
    r.git('config uploadpack.allowFilter true')
    r.git('config uploadpack.allowAnySHA1InWant true')
    for branch in ('main', 'topic'):
        if branch == 'topic':
            r.git('checkout -qb topic')
        for name in ('one', 'two'):
            (r.root/name).write_text(branch + name)
        r.git('commit -qam ' + branch)
    r.git('checkout -q main')
    for name in ('one', 'two'):
        (r.root/name).write_text('saved' + name)
    (r.root/'extra').write_text('extra')
    r.git('stash push -u')
    r.git('branch saved refs/stash')
    r.git('checkout -qb outside')
    (r.root/'out').mkdir()
    for name in ('one', 'two'):
        (r.root/'out'/name).write_text('hidden' + name)
    r.git('add out')
    r.git('commit -qm outside')
    r.git('checkout -q main')
    for label, cmd, expected in [
        ('path', 'checkout HEAD^ -- one two', {'one': 'one\n', 'two': 'two\n'}),
        ('restore', 'restore --source=HEAD^ -- one two', {'one': 'one\n', 'two': 'two\n'}),
        ('merge', 'merge --ff-only origin/topic', {'one': 'topicone', 'two': 'topictwo'}),
        ('stash', 'stash apply', {'one': 'savedone', 'two': 'savedtwo', 'extra': 'extra'}),
        ('pick', 'cherry-pick origin/topic', {'one': 'topicone', 'two': 'topictwo'}),
        ('tree-prefix', 'read-tree --prefix=vendor/ -u origin/topic',
         {'one': 'mainone', 'two': 'maintwo', 'vendor/one': 'expandedone', 'vendor/two': 'expandedtwo'}),
        ('tree-path', 'checkout HEAD^ -- one two', {'one': 'one\n', 'two': 'two\n'}),
        ('tree-switch', 'switch topic', {'one': 'topicone', 'two': 'topictwo'}),
        ('tree-merge', 'merge --ff-only origin/topic', {'one': 'topicone', 'two': 'topictwo'}),
        ('expand', 'sparse-checkout add out', {'one': 'mainone', 'two': 'maintwo',
                                             'out/one': 'hiddenone', 'out/two': 'hiddentwo'}),
    ]:
        dest = base/label
        refs = 'reftable' if table else 'files'
        treeless = label.startswith('tree-')
        spec = 'tree:0' if treeless else 'blob:none'
        r.git(f'clone --no-local --filter={spec} --ref-format={refs} . ../{label}')
        if label == 'stash':
            r.git('update-ref --create-reflog refs/stash refs/remotes/origin/saved', cwd=dest)
        if label == 'expand':
            r.git('sparse-checkout set --sparse-index in', cwd=dest)
            r.git('switch -q --detach origin/outside', cwd=dest)
        receipt = dest/'.git/receipt'
        if label == 'tree-prefix':
            (dest/'.git/info/attributes').write_text('vendor/* filter=expand\n')
            r.git('config filter.expand.required true', cwd=dest)
            r.git('config filter.expand.clean cat', cwd=dest)
            r.git(['config', 'filter.expand.smudge', 'echo %f >>.git/receipt; sed "s/^topic/expanded/"'], cwd=dest)
        index = dest/'.git/index'

        def files():
            return {str(p.relative_to(dest)): p.read_text() for p in dest.rglob('*')
                    if p.relative_to(dest).parts[0] != '.git' and p.is_file()}

        r.git('remote set-url origin ../offline', cwd=dest)
        before = index.read_bytes(), files()
        p = r.run(cmd, exe=FORI, cwd=dest)
        check(p.returncode and before == (index.read_bytes(), files()), (cmd, 'offline mutation', p.stderr))
        check(not receipt.exists(), (cmd, 'filter ran when offline'))
        r.git('remote set-url origin ../repo', cwd=dest)
        trace = base/(label + '.packets')
        r.env['GIT_TRACE_PACKET'] = str(trace)
        p = r.run(cmd, exe=FORI, cwd=dest)
        del r.env['GIT_TRACE_PACKET']
        check(not p.returncode and files() == expected, (cmd, p.stderr, files()))
        packets = [line for line in trace.read_text().splitlines() if 'upload-pack<' in line]
        # A missing root takes a separate request before we can name the blobs.
        check(sum('command=fetch' in line for line in packets) == 1 + treeless, (cmd, 'unexpected batches'))
        if label == 'tree-prefix':
            check(receipt.read_text().splitlines() == ['vendor/one', 'vendor/two'], 'prefix smudge calls')
        wanted = (2 if label in ('expand', 'tree-prefix') else len(expected)) + treeless
        check(sum('want ' in line for line in packets) == wanted, (cmd, 'wrong blob set'))
        r.git('--no-lazy-fetch fsck --strict', cwd=dest)


def nested_restore(base):
    r = Repo(base, FORI, {}, False)
    r.env.pop('GIT_NO_LAZY_FETCH')
    r.env.update(GIT_CONFIG_COUNT='3', GIT_CONFIG_KEY_2='protocol.file.allow', GIT_CONFIG_VALUE_2='always')
    src = base/'child'
    r.git('init -q ../child')
    for root in (src, r.root):
        r.git('config uploadpack.allowFilter true', cwd=root)
        r.git('config uploadpack.allowAnySHA1InWant true', cwd=root)
    for version in ('old', 'new'):
        (src/'file').write_text(version)
        r.git('add file', cwd=src)
        r.git('commit -qm ' + version, cwd=src)
    names = ('a-sub', 'b-sub')
    for name in names:
        r.git(['submodule', 'add', src.as_uri(), name])
        r.git('checkout -q HEAD^', cwd=r.root/name)
    r.git('commit -qam old')
    for name in names:
        r.git('checkout -q -', cwd=r.root/name)
    (r.root/'one').write_text('parent')
    r.git('commit -qam new')
    r.git(['clone', '--filter=blob:none', '--also-filter-submodules', '--recurse-submodules', r.root.as_uri(), '../copy'])
    copy = base/'copy'
    cmd = 'restore --recurse-submodules --source=HEAD^ :/'
    old = r.git('rev-parse HEAD^', cwd=src)
    blob = r.git('rev-parse HEAD^:file', cwd=src).decode()
    for name in names:
        check(r.run('--no-lazy-fetch cat-file -e ' + blob, cwd=copy/name).returncode, 'old blob already present')

    def state():
        return [(r.git('rev-parse HEAD', cwd=root), index.read_bytes(), path.read_bytes()) for root, index, path in
                [(copy, copy/'.git/index', copy/'one'),
                 *((copy/name, copy/'.git/modules'/name/'index', copy/name/'file') for name in names)]]

    before = state()
    r.git('remote set-url origin ../offline', cwd=copy/names[-1])
    p = r.run(cmd, exe=FORI, cwd=copy)
    check(p.returncode and state() == before, ('offline child changed an earlier checkout', p.stderr))
    r.git(['remote', 'set-url', 'origin', src.as_uri()], cwd=copy/names[-1])
    trace = base/'packets'
    r.env['GIT_TRACE_PACKET'] = str(trace)
    p = r.run(cmd, exe=FORI, cwd=copy)
    del r.env['GIT_TRACE_PACKET']
    check(not p.returncode, p.stderr)
    parent, *children = state()
    check(parent[:2] == before[0][:2] and parent[2] == b'one\n', 'wrong parent restore')
    check(all(head == old and data == b'old' for head, _, data in children), 'wrong child restore')
    wants = [line for line in trace.read_text().splitlines() if 'upload-pack< want ' + blob in line]
    check(len(wants) == 1, ('expected only the second child to fetch', wants))
    for root in (copy, *(copy/name for name in names)):
        r.git('--no-lazy-fetch fsck --strict', cwd=root)


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        nested_restore(Path(tmp)/'nested')
        print('recursive restore checked both partial children before updating either')
        for algo in ('sha1', 'sha256'):
            for backend in (False, True):
                exercise(Path(tmp)/f'{algo}-{backend}', algo, backend)
                print(algo, 'reftable' if backend else 'files', 'offline unchanged; one blob batch plus missing root if treeless')
