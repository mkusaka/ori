#!/usr/bin/env python3
"""Differential check-ignore, status and negative attribute pattern probes."""
import argparse
import os
from pathlib import Path
import tempfile

from run import Repo, KINDS, binary, difference


def compare(repo, tool, args, data=b'', diagnostic=False):
    outputs = [repo.call(t, args, data) for t in (repo.git, tool)]
    if not diagnostic:
        outputs = [o[:2] for o in outputs]
    delta = difference(*outputs)
    if delta:
        raise AssertionError((repo.cwd.relative_to(repo.root), args, data, delta))


def ignored_cache(r, tool):
    # UNTR includes the absolute worktree name. Compare the complete image in place.
    r.write('a', b'tracked\n')
    os.utime(r.root / 'a', (1600000000, 1600000000))
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'base')
    r.write('.git/info/exclude', b'*.tmp\ncache/\n')
    r.write('cache/file', b'ignored\n')
    r.write('mixed/file.tmp', b'ignored\n')
    visible = r.write('mixed/file', b'visible\n')
    index = r.root / '.git/index'
    cold = index.read_bytes()
    r.setup('config', 'core.untrackedCache', 'true')
    r.setup('status', '-uno')
    empty = index.read_bytes()
    r.setup('status', '--porcelain')
    warm = index.read_bytes()
    assert b'UNTR' not in cold and b'UNTR' in empty and len(warm) > len(empty)
    visible.unlink()
    r.write('new', b'new\n')
    for directory in (r.root, visible.parent):
        os.utime(directory, (1600000000, 1600000000))
    for start, expected in ((cold, empty), (warm, warm)):
        for mode in ('matching', 'traditional'):
            args = ['status', '--porcelain=v2', '--ignored=' + mode]
            outputs = []
            for client in (r.git, tool):
                index.write_bytes(start)
                outputs.append(r.call(client, args))
                assert index.read_bytes() == expected, (mode, len(start), len(expected), len(index.read_bytes()))
            assert outputs[0] == outputs[1] and outputs[0][0] == 0, outputs
            assert b'? new\n' in outputs[0][1] and b'? mixed/' not in outputs[0][1]
    for client in (r.git, tool):
        index.write_bytes(warm)
        assert r.call(client, ['status', '--porcelain'])[0] == 0 and index.read_bytes() != warm
        assert r.call(client, ['-c', 'core.untrackedCache=false', 'status', '--ignored'])[0] == 0
        assert index.read_bytes() == cold
    r.setup('fsck', '--strict')


def matrix(r, tool):
    r.write('.gitattributes', b'!bad test=no\n"!quoted" test=no\n\\!ok test=yes\n')
    compare(r, tool, ['check-attr', 'test', '--', '!bad', '!quoted', '!ok'], diagnostic=True)
    compare(r, tool, ['check-attr', '--stdin', 'test'], b'!bad\n!quoted\n!ok\n', diagnostic=True)
    (r.root/'.gitattributes').unlink()
    r.write('.gitignore', b'*.tmp\n!keep.tmp\nhidden/\n!kept/\nmissing/\n')
    r.write('sub/.gitignore', b'*.bin\n!keep.bin\n!deep/\n')
    r.write('sub/deep/.gitignore', b'*.local\n!shared.local\n')
    r.write('hidden/.gitignore', b'!visible\n')
    r.write('.git/info/exclude', b'private\n')
    global_file = r.write('../ignore', b'global\n!allowed\n')
    r.setup('config', 'core.excludesFile', str(global_file))
    for name in ('tracked.tmp', 'kept/a', 'hidden/visible', 'sub/item.bin', 'sub/keep.bin',
                 'sub/deep/a.local', 'sub/deep/shared.local', 'x.tmp', 'keep.tmp', 'plain'):
        r.write(name, b'data\n')
    r.setup('add', '-f', 'tracked.tmp', 'kept/a')
    (r.root/'link').symlink_to('sub')
    compare(r, tool, ['status', '--porcelain=v2', '-z', '-uall'])
    compare(r, tool, ['status', '--porcelain', '-z', '--ignored'])
    for name in ('.', './', 'sub/..', ':/', 'x.tmp', 'keep.tmp', 'sub/deep', 'sub/deep/', 'hidden/'):
        for flags in ([], ['-q'], ['-v']):
            compare(r, tool, ['check-ignore', *flags, '--', name])
    r.cwd = r.root/'.git'
    compare(r, tool, ['check-ignore', 'x.tmp'], diagnostic=True)
    r.cwd = r.root
    compare(r, tool, ['check-ignore', '-q', '--stdin'], b'keep.tmp\nx.tmp\n')
    for args in ([], ['-z'], ['-qv', 'x.tmp'], ['x.tmp', ''], ['--stdin', 'x.tmp'], ['x.tmp', 'link/a']):
        compare(r, tool, ['check-ignore', *args], diagnostic=True)
    for directory, names in [
        ('.', ['.', 'sub/..', 'sub/.', 'kept', 'kept/', 'hidden', 'hidden/', 'hidden/visible',
               'private', 'tracked.tmp', 'x.tmp', 'keep.tmp', 'sub/keep.bin', 'sub/item.bin',
               'sub/deep', 'sub/deep/', 'sub/deep/a.local', 'sub/deep/shared.local', 'missing',
               'missing/', 'missing/kid', 'plain', 'global', 'allowed', './x.tmp']),
        ('sub', ['.', '..', '../.', 'deep', 'deep/', 'deep/.', 'deep/shared.local', '../keep.tmp',
                 '../hidden/', '../x.tmp', ':/x.tmp']),
        ('hidden', ['.', './', '../.', 'visible', '../kept/']),
    ]:
        r.cwd = r.root/directory
        for flags in ([], ['-v'], ['-vn'], ['--no-index', '-vn']):
            args = ['check-ignore', *flags]
            compare(r, tool, [*args, *names])
            for sep in ('\n', '\0'):
                stdin = (sep.join(names)+sep).encode()
                compare(r, tool, [*args, '--stdin']+(['-z'] if sep == '\0' else []), stdin)
    r.cwd = r.root
    r.write('.gitignore', b'*\n!kept/\n')
    for flags in ([], ['--no-index']):
        compare(r, tool, ['check-ignore', '-vn', *flags, '.', 'kept', 'kept/', 'kept/a', 'kept/a/',
                          '*.tmp', 't*.tmp', '*', 'never*'])
    r.write('.gitignore', b'data/**\n!data/**/\n!data/**/*.txt\n')
    compare(r, tool, ['check-ignore', '-vn', 'data', 'data/', 'data/sub/', 'data/sub/a', 'data/sub/a.txt'])
    (r.root/'.gitignore').unlink()
    r.write('patterns', b'*\n')
    (r.root/'.gitignore').symlink_to('patterns')
    (r.root/'nested').mkdir()
    (r.root/'nested/.gitignore').symlink_to('patterns')
    compare(r, tool, ['check-ignore', 'nested/file'], diagnostic=True)
    (r.root/'.gitignore').unlink()
    r.write('.gitattributes', b'plain test=old\n')
    r.setup('add', '.gitattributes')
    r.setup('commit', '-qm', 'source')
    r.write('.gitattributes', b'plain test=index\n')
    r.setup('add', '.gitattributes')
    r.write('.gitattributes', b'plain test=work\n')
    for before, after in [([], []), ([], ['--source=HEAD']), ([], ['--source=HEAD', '--cached']),
                          (['-c', 'attr.tree=HEAD'], []), (['-c', 'attr.tree=missing'], []),
                          (['--attr-source=HEAD'], []), (['--attr-source=missing'], [])]:
        compare(r, tool, [*before, 'check-attr', *after, 'test', '--', 'plain'], diagnostic=True)
    r.env['GIT_ATTR_SOURCE'] = 'HEAD'
    compare(r, tool, ['check-attr', 'test', '--', 'plain'], diagnostic=True)
    r.env.pop('GIT_ATTR_SOURCE')
    r.setup('init', '-q', '--object-format='+r.algo, 'inner')
    r.setup('-C', 'inner', 'commit', '--allow-empty', '-qm', 'submodule')
    for flags in ([], ['--cached']):
        compare(r, tool, ['check-attr', *flags, 'builtin_objectmode', '--', 'inner', 'plain', 'sub', 'link'])
    r.write('.gitattributes', b'[attr]macro zeta -alpha\n* macro binary extra\nplain builtin_objectmode=123\n')
    r.write('.git/info/attributes', b'* override\n')
    r.write('sub/.gitattributes', b'* extra=local nested\n')
    compare(r, tool, ['check-attr', '--all', '--', 'plain', 'sub/item.bin'], diagnostic=True)
    compare(r, tool, ['check-attr', '-az', '--stdin'], b'plain\0sub/item.bin\0', diagnostic=True)
    compare(r, tool, ['check-attr', 'builtin_objectmode', '--', 'plain'], diagnostic=True)
    (r.root/'.gitattributes').unlink()
    (r.root/'.gitattributes').symlink_to('patterns')
    compare(r, tool, ['check-attr', 'test', '--', 'plain'], diagnostic=True)
    r.setup('fsck', '--full', '--strict')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream', required=True, type=binary)
    parser.add_argument('--fori', required=True, type=binary)
    parser.add_argument('--kind', choices=KINDS)
    opts = parser.parse_args()
    for kind in [opts.kind] if opts.kind else KINDS:
        with tempfile.TemporaryDirectory() as tmp:
            matrix(Repo(Path(tmp).resolve(), opts.upstream, kind), opts.fori)
            ignored_cache(Repo(Path(tmp).resolve() / 'ignored-cache', opts.upstream, kind), opts.fori)
        print(kind, 'ignore and attribute probes equal', flush=True)
