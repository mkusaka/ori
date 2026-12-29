"""Large ref batches must not require one open descriptor per lock."""
import resource
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, Repo, check


def batches(base, table, count=1501):
    r = Repo(base, FORI, {}, table)
    kind = 'reftable' if table else 'files'
    names = [f'd{i}/topic' for i in range(count)]
    heads = {f'refs/heads/{name}' for name in names}
    tags = {f'refs/tags/{name}' for name in names}

    def run(command, data=b''):
        p = r.run(command, data, exe=FORI)
        check(not p.returncode and b'Too many open files' not in p.stderr, (p.returncode, p.stderr[:300]))

    def receipt(path, expected):
        rows = r.git(f'-C {path} for-each-ref --format=%(refname):%(objectname)').decode().splitlines()
        check(sorted(rows) == sorted(f'{ref}:{r.b}' for ref in expected), (path, len(rows), len(expected)))

    def batch(refs):
        return ''.join(f'create {ref} {r.b}\n' for ref in sorted(refs)).encode()

    main = {'refs/heads/main'}
    run('update-ref --stdin', batch(heads))
    receipt('.', main | heads)
    print(kind, 1, 'update-ref', count)
    r.git(f'init -q --bare --ref-format={kind} ../mirror')
    run('push -q --mirror ../mirror')
    receipt('../mirror', main | heads)
    print(kind, 2, 'push --mirror')
    r.git(f'init -q --ref-format={kind} ../client')
    run('-C ../client fetch -q ../mirror refs/heads/*:refs/remotes/test/*')
    receipt('../client', {ref.replace('heads/', 'remotes/test/') for ref in main | heads})
    print(kind, 3, 'fetch')
    run('pack-refs --all')
    receipt('.', main | heads)
    if not table:
        check(not list((r.dot / 'refs/heads').rglob('topic')), 'loose heads not packed')
    print(kind, 4, 'pack-refs')
    logs = r.git('reflog list').decode().splitlines()
    check(heads <= set(logs), 'missing seed logs')
    run('reflog expire --expire=all --all')
    check(not r.git('reflog show --all --format=%H'), 'unexpired reflogs')
    receipt('.', main | heads)
    print(kind, 5, 'reflog expire --all')
    run(['branch', '-d', *names])
    receipt('.', main)
    print(kind, 6, 'branch -d')
    r.git('update-ref --stdin', batch(tags))
    receipt('.', main | tags)
    run(['tag', '-d', *names])
    receipt('.', main)
    check(not list(base.rglob('*.lock')), 'leaked lock')
    print(kind, 7, 'tag -d')


if __name__ == '__main__':
    resource.setrlimit(resource.RLIMIT_NOFILE, (256, resource.getrlimit(resource.RLIMIT_NOFILE)[1]))
    with TemporaryDirectory() as tmp:
        for table in (False, True):
            batches(Path(tmp).resolve() / str(table), table)
