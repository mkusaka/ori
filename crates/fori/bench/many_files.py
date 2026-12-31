"""One tree, every tracked file changed. Full fixture only on runners."""
import os
from pathlib import Path


COMMANDS = {
    'status': 'status --porcelain=v2 -z',
    'add': 'add -A',
    'commit': 'commit -qam record',
    'checkout': 'checkout -q topic',
}


def fixture(root, git, snapshot, tiny):
    if not tiny and not os.getenv('CI'):
        raise ValueError('full many-file fixture requires CI')
    repo = root / 'many'
    repo.mkdir()
    os.chdir(repo)
    git('init', '-qb', 'main')
    git('config', 'gc.auto', '0')
    git('config', 'maintenance.auto', 'false')
    n = 10 if tiny else 100
    for i in range(n):
        folder = Path(str(i))
        folder.mkdir()
        for j in range(n):
            (folder / str(j)).write_text(f'{i}:{j}\n')
    git('add', '.')
    git('commit', '-qm', 'base')
    paths = git('ls-files', '-z').split(b'\0')[:-1]
    assert len(paths) == n * n
    git('switch', '-qc', 'topic')
    for path in paths:
        Path(os.fsdecode(path)).write_bytes(b'topic ' + path)
    git('commit', '-qam', 'topic')
    git('switch', '-q', 'main')
    git('repack', '-ad')
    clean = snapshot(root, 'clean')
    for path in paths:
        Path(os.fsdecode(path)).write_bytes(b'edit ' + path)
    dirty = snapshot(root, 'dirty')

    def checkout():
        clean()
        git('checkout-index', '-afu')

    for label, words in COMMANDS.items():
        yield label, words.split(), checkout if label == 'checkout' else dirty


def check(label, git):
    if label == 'status':
        return
    if git('status', '--porcelain', '--untracked-files=no') and label != 'add':
        raise ValueError('dirty result')
    if label == 'checkout' and git('rev-parse', 'HEAD') != git('rev-parse', 'topic'):
        raise ValueError('wrong checkout')
    if label == 'add':
        git('diff', '--quiet')
    return git('write-tree'), git('rev-parse', 'HEAD')
