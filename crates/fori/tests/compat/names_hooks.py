"""Compare hook-edited indexes, including veto and retry state."""
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check

CASES = (
    ('all', 'commit -qam recorded'),
    ('partial', 'commit -qm recorded -- one'),
    ('plain', 'commit -qm recorded'),
    ('merge', 'merge -q --no-ff --no-edit side'),
    ('reword', 'rebase -i HEAD~'),
)


def exercise(base, tool, name, command, veto):
    r = Repo(base, FORI, {}, False)
    hook = 'pre-commit'
    if name == 'merge':
        r.git('branch side')
        r.git('reset -q --hard HEAD~')
        hook = 'pre-merge-commit'
    elif name == 'reword':
        editor = base / 'reword'
        editor.write_text('#!/bin/sh\nsed "s/^pick /reword /" "$1" >todo && mv todo "$1"\n')
        editor.chmod(0o755)
        r.env['GIT_SEQUENCE_EDITOR'] = '../reword'
    else:
        (r.root / 'one').write_text('changed\n')
        if name == 'plain':
            r.git('add one')
    script = r.dot / 'hooks' / hook
    script.parent.mkdir(exist_ok=True)
    script.write_text('#!/bin/sh\nset -e\necho staged >extra\ngit add extra\ngit show :extra >.git/receipt\nexit '
                      + str(int(veto)) + '\n')
    script.chmod(0o755)
    before = r.oid()
    result = r.run(command, exe=tool)
    check((r.dot / 'receipt').read_bytes() == b'staged\n', result)
    check(not list(r.dot.rglob('*.lock')) and not list(r.dot.glob('next-index-*')), result)
    check(bool(result.returncode) == veto and b'warning: unable to remove' not in result.stderr, result)
    if veto:
        check(r.oid() == before, result)
    return (result.returncode, r.oid(), r.git('ls-files --stage'), r.git('status --porcelain'),
            r.git('ls-tree HEAD -- extra'), (r.dot / 'MERGE_HEAD').exists(), (r.dot / 'rebase-merge').exists())


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        for i, (name, command) in enumerate(CASES, 1):
            for veto in (True, False):
                base = Path(tmp).resolve() / name / str(veto)
                a, b = [exercise(base / str(n), tool, name, command, veto) for n, tool in enumerate((GIT, FORI))]
                check(a == b, (name, veto, a, b))
                print(i, name, 'veto' if veto else 'pass', a[0], 'equal; no leftover lock')
