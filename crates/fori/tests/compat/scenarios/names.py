import os
import random

from . import seed, step


def configuration(r):
    seed(r)
    yield step('config', 'set', 'demo.Flag', 'yes')
    yield step('config', '--type=bool', '--get', 'demo.flag')
    yield step('config', 'get', '--show-origin', '--show-scope', 'demo.flag')
    yield step('config', '--add', 'demo.many', 'first')
    yield step('config', 'set', '--append', 'demo.many', 'second')
    yield step('config', 'get', '--all', '--show-names', 'demo.many')
    yield step('config', '--unset', 'demo.many', '^first$')
    yield step('config', '--replace-all', 'demo.many', ' x # trailing ')
    yield step('config', '--get-all', 'demo.many')
    yield step('config', 'rename-section', 'demo', 'demo.Sub')
    yield step('config', 'unset', '--all', 'demo.Sub.many')
    yield step('config', '--remove-section', 'demo.Sub')


def config_file(r):
    r.write('cfg', b'# retained\n[sec "Case"]\n a = left # right\n b = value\n\n[unchanged]\n k = v\n')
    yield step('config', 'set', '--file', 'cfg', 'sec.Case.a', 'one\ntwo\t"quoted"')
    yield step('config', '--file=cfg', '--type=int', 'sec.Case.size', '2k')
    yield step('config', 'list', '--file', 'cfg', '--show-origin', '--show-scope', '-z')
    yield step('config', '--file', 'cfg', '--add', 'sec.Case.a', 'another')
    yield step('config', '--file', 'cfg', '--replace-all', 'sec.Case.a', 'last')
    yield step('config', '--file', 'cfg', '--unset-all', 'sec.Case.b')
    yield step('config', 'remove-section', '--file', 'cfg', 'unchanged')


def config_edits(r):
    # A separate image for each seed. The runner compares every file after each step.
    for index in range(500 if os.environ.get('FORI_NAMES_STRESS') else 1):
        rng = random.Random(170031 + index)
        r.write('cfg', b'# retained\n[example]\n\tvalue = a\n[remote "Up"]\n url = origin\n')
        values = ['ab', '', ' a ', 'a;b', '#note', 'new\nline', 'x\ty', '"x"', 'a\\b']
        keys = ['example.value', 'remote.Up.url', 'test.X.y', 'section.another']
        multi = rng.choice(keys)
        yield step('config', '--file', 'cfg', multi, rng.choice(values))
        yield step('config', 'set', '--file', 'cfg', '--append', multi, rng.choice(values))
        for _ in range(4):
            key = rng.choice(keys)
            op = rng.choice(['--add', '--replace-all'])
            yield step('config', '--file', 'cfg', op, key, rng.choice(values))
        yield step('config', 'unset', '--file', 'cfg', '--all', multi)
        yield step('config', '--file', 'cfg', '--list', '-z')


def alternating(r):
    seed(r)
    rng = random.Random(90413)
    for index in range(3):
        branch = 's' + str(rng.randrange(1000))
        tag = 'v' + str(index)
        yield step('branch', branch, 'main')
        r.setup('tag', tag, branch)
        yield step('tag', '-f', '-m', 'iteration ' + str(index), tag, branch)
        r.setup('pack-refs', '--all')
        yield step('branch', '-d', branch)
        r.setup('tag', '-d', tag)
        yield step('show-ref', '--head')


def validation(r):
    seed(r)
    for args in [
        ('refs/heads/next',), ('refs/heads/bad.lock',), ('one',),
        ('--allow-onelevel', 'one'), ('--normalize', '///refs//tags/v1'),
        ('--refspec-pattern', 'refs/heads/*'), ('--refspec-pattern', 'refs/*/*'),
        ('--allow-onelevel', '--refspec-pattern', '*'),
        ('--branch', 'topic/sub'), ('--branch', 'HEAD'), ('--branch', '-bad'),
    ]:
        yield step('check-ref-format', *args)
    yield step('var', 'GIT_AUTHOR_IDENT')
    yield step('var', 'GIT_COMMITTER_IDENT')


def listing(r):
    seed(r)
    r.setup('tag', '-m', 'release', 'release/v1')
    r.setup('branch', 'topic/v1')
    yield step('show-ref', '--head', '-d')
    yield step('show-ref', '--heads', '--hash=8', 'v1')
    yield step('show-ref', '--verify', 'refs/heads/topic/v1')
    yield step('show-ref', '--verify', '-q', 'refs/heads/missing')
    yield step('show-ref', '--tags', 'other')
    yield step('show-ref', '--exists', 'refs/heads/topic/v1')
    yield step('show-ref', '--exists', 'refs/heads/missing')
    r.setup('pack-refs', '--all')
    yield step('show-ref', '-d', 'v1')
    yield step('refs', 'list', '--format=%(objectname) %(refname)')


def branches(r):
    seed(r)
    yield step('branch', 'side')
    yield step('branch', '--no-track', 'nested/branch', 'HEAD')
    yield step('branch', '-f', 'side', 'nested/branch')
    r.setup('pack-refs', '--all')
    yield step('branch', '-d', 'side')
    yield step('branch', '-D', 'nested/branch')


def descriptions(r):
    seed(r)
    r.setup('branch', 'topic')
    r.write('edit-message', b'#!/bin/sh\ncat "$1" >>templates\nprintf "edited text  \\n# comment\\n" >"$1"\n').chmod(0o755)
    r.env['GIT_EDITOR'] = './edit-message'
    yield step('branch', '--edit-description', 'topic')
    yield step('branch', '--edit-description', 'topic')
    yield step('config', '--get', 'branch.topic.description')
    yield step('tag', '-a', 'edited')
    yield step('tag', '-e', '-m', 'replace this', 'another')
    yield step('branch', '-d', 'topic')


def tracking(r):
    seed(r)
    r.setup('remote', 'add', 'origin', 'https://example.invalid/repo')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    yield step('branch', '--track', 'local', 'main')
    yield step('branch', 'topic', 'origin/topic')
    yield step('branch', '--no-track', 'untracked', 'origin/topic')
    yield step('branch', '--set-upstream-to=origin/topic', 'local')
    yield step('branch', '--track=inherit', 'child', 'local')
    yield step('branch', '--unset-upstream', 'local')
    yield step('branch', '-u', 'topic', 'local')
    yield step('branch', '-d', 'local', 'topic')
    yield step('branch', '-D', 'child')


def auto_tracking(r):
    seed(r)
    r.setup('config', 'branch.autoSetupMerge', 'always')
    r.setup('config', 'branch.autoSetupRebase', 'local')
    yield step('branch', 'side')
    yield step('branch', '-q', 'other', 'side')
    yield step('branch', '--no-track', 'plain', 'main')
    yield step('branch', '--unset-upstream', 'other')
    yield step('branch', '-D', 'side', 'other')


def batch_delete(r):
    seed(r)
    for name in ['x', 'y']:
        r.setup('branch', name)
        r.setup('tag', name)
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '-D', 'x', 'y')
    yield step('tag', '-d', 'x', 'y')


def veto(r):
    seed(r)
    r.setup('branch', 'x')
    r.setup('branch', 'y')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\ntest "$1" != prepared\n').chmod(0o755)
    yield step('branch', '-D', 'x', 'y')
    yield step('branch', 'rejected')
    yield step('tag', 'rejected')
    yield step('show-ref')


def packing(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '-m', 'release', 'v1')
    yield step('pack-refs', '--auto')
    yield step('pack-refs', '--no-prune')
    yield step('pack-refs', '--include=refs/heads/*', '--exclude', 'refs/heads/side')
    yield step('pack-refs')
    yield step('refs', 'optimize', '--all')
    yield step('show-ref', '-d')


def tags(r):
    seed(r)
    yield step('tag', 'light')
    yield step('tag', '-a', '-m', 'version one', '-m', 'details', 'v1')
    r.write('message', b'\nrelease  \n\n# details\n\n')
    yield step('tag', '-F', 'message', '--cleanup=whitespace', '--create-reflog', 'v2')
    yield step('tag', '--list')
    yield step('tag', '-l', 'v*', '--sort=-refname', '--format=%(refname:short) %(subject)')
    yield step('tag', '--contains', 'HEAD')
    yield step('tag', '-f', '-m', 'replacement', 'v1')
    yield step('tag', '-d', 'light')
    yield step('tag', '-d', 'v1', 'v2')


cases = {'names.descriptions': descriptions, 'names.config-edits': config_edits, 'names.alternating': alternating,
         'names.tracking': tracking, 'names.auto-tracking': auto_tracking,
         'names.config': configuration, 'names.config-file': config_file, 'names.tags': tags, 'names.validation': validation, 'names.listing': listing, 'names.branches': branches,
         'names.packing': packing, 'names.batch-delete': batch_delete, 'names.veto': veto}
