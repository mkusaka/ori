import os
import random

from . import seed, step


def refs_changes(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    name, dest = 'refs/heads/change', 'refs/heads/moved'
    yield step('refs', 'exists', name)
    yield step('refs', 'create', '--message=first', name, 'HEAD~')
    yield step('refs', 'exists', name)
    yield step('refs', 'create', name, 'HEAD')
    yield step('refs', 'update', name, 'HEAD', 'HEAD')
    yield step('refs', 'update', '--message', 'next', name, 'HEAD', 'HEAD~')
    yield step('refs', 'rename', '--message=moved', name, dest)
    yield step('refs', 'delete', dest, 'HEAD~')
    yield step('refs', 'delete', dest, 'HEAD')
    yield step('refs', 'exists', dest)


def startup_queries(r):
    seed(r)
    r.setup('tag', 'marker')
    r.setup('pack-refs', '--all')
    r.write('.git/query-extra', b'[query]\nanswer = included\n')
    with (r.cwd / '.git/config').open('ab') as config:
        config.write(b'[unused]\n' + b'field = ignored\n' * 300)
        config.write(b'[includeIf "onbranch:main"]\npath = query-extra\n')
    yield step('rev-parse', 'HEAD')
    yield step('symbolic-ref', 'HEAD')
    yield step('branch')
    yield step('for-each-ref')
    yield step('show-ref')
    yield step('tag')
    yield step('config', '--get', 'query.answer')
    yield step('config', '--get', 'unused.field')
    r.setup('checkout', '--detach', '-q')
    yield step('config', '--get', 'query.answer')
    yield step('rev-parse', 'HEAD')
    yield step('symbolic-ref', '-q', 'HEAD')


def configuration(r):
    seed(r)
    yield step('config', 'set', 'demo.Flag', 'yes')
    yield step('config', '--type=bool', '--get', 'demo.flag')
    yield step('config', 'get', '--show-origin', '--show-scope', 'demo.flag')
    yield step('config', '--add', '--fixed-value', '--no-fixed-value', 'demo.negated', 'value')
    yield step('config', '--add', 'demo.many', 'first')
    yield step('config', 'set', '--append', 'demo.many', 'second')
    yield step('config', 'get', '--all', '--show-names', 'demo.many')
    yield step('config', '--unset', 'demo.many', '^first$')
    yield step('config', '--replace-all', 'demo.many', ' x # trailing ')
    yield step('config', '--get-all', 'demo.many')
    yield step('config', 'rename-section', 'demo', 'demo.Sub')
    yield step('config', 'unset', '--all', 'demo.Sub.many')
    yield step('config', '--remove-section', 'demo.Sub')


def config_failures(r):
    yield step('config', 'set', 'a.b=x')
    yield step('config', 'set', 'a.b=x y')
    yield step('config', 'set', 'a.b')
    yield step('config', '--unset', 'example.absent')
    yield step('config', '--add', 'example.choice', 'one')
    yield step('config', '--add', 'example.choice', 'two')
    yield step('config', 'set', 'example.choice', 'three')
    yield step('config', 'get', '--regexp', r'^example\.')
    yield step('config', '--get-regexp', r'^EXAMPLE\.', 'o|t')
    yield step('config', '--get', 'example.choice', '[')
    yield step('config', 'unset', '--all', '--value=^t.*', 'example.choice')
    r.write('.git/config.lock', b'held')
    yield step('config', 'example.choice', 'blocked')
    yield step('config', 'get', 'example.choice')


def config_file(r):
    r.write('cfg', b'# retained\n[sec "Case"]\n a = left # right\n b = value\n\n[unchanged]\n k = v\n')
    yield step('config', 'set', '--file', 'cfg', 'sec.Case.a', 'one\ntwo\t"quoted"')
    yield step('config', '--file=cfg', '--type=int', 'sec.Case.size', '2k')
    yield step('config', 'list', '--file', 'cfg', '--show-origin', '--show-scope', '-z')
    yield step('config', '--file', 'cfg', '--add', 'sec.Case.a', 'another')
    yield step('config', '--file', 'cfg', '--replace-all', 'sec.Case.a', 'last')
    yield step('config', '--file', 'cfg', '--unset-all', 'sec.Case.b')
    yield step('config', 'remove-section', '--file', 'cfg', 'unchanged')


def config_inputs(r):
    data = b'\xef\xbb\xbf# caf\xff\n[demo]\nflag = 1\nflag = false\r'
    r.write('cfg', data)
    r.setup('add', 'cfg')
    r.setup('commit', '-qm', 'config input')
    for source, payload in (('--file=-', data), ('--blob=HEAD:cfg', b'')):
        yield step('config', 'list', source, '--show-scope', '--show-origin', '-z', data=payload)
        yield step('config', source, '--bool', '--get-all', 'demo.flag', data=payload)
        yield step('config', source, '--unset', 'demo.flag')
        yield step('config', 'edit', source)
    yield step('config', '--file=-', '--list', data=b'[broken\n')
    yield step('config', '--blob=missing', '--default=fallback', 'demo.flag')
    yield step('config', '--blob=missing', '--list')
    r.write('nested/settings', b'[include]\npath=other\n')
    r.write('nested/other', b'[demo]\nflag=nested\n')
    yield step('-C', 'nested', 'config', '--includes', '-f', 'settings', '--show-origin', 'demo.flag')
    include = b'[include]\npath=~/repo/nested/other\n'
    yield step('config', '--file=-', '--includes', 'demo.flag', data=include)


def config_origins(r):
    r.write('system', b'[demo]\nkey=system\n')
    r.env.pop('GIT_CONFIG_NOSYSTEM', None)
    r.env['GIT_CONFIG_SYSTEM'] = 'missing/../system'
    yield step('var', 'GIT_CONFIG_SYSTEM')
    yield step('config', 'get', '--system', '--show-origin', 'demo.key')
    yield step('-c', 'demo.key=command', 'config', 'get', '--all', '--show-origin', '--show-scope', 'demo.key')
    r.write('bad', b'[demo]\nkey=valid\n[broken "sub"\n')
    yield step('config', 'list', '--file', 'bad')
    yield step('config', 'get', '--file', 'bad', 'demo.key')


def config_selection(r):
    r.write('cfg', b'[http]\nsslVerify=true\n[http "https://*.example.com/"]\nsslVerify=false\n'
            b'[http "https://user@example.com/"]\nproxy=user\n[http "https://example.com/path"]\nproxy=path\n')
    for target in ('user@example.com/path/repo', 'user@example.com/pathology', 'sub.example.com',
                   'two.sub.example.com', 'EXAMPLE.COM:443/path'):
        url = 'https://' + target
        yield step('config', 'get', '-f', 'cfg', '--show-scope', '--url=' + url, 'HTTP')
        yield step('config', '--file=cfg', '--bool', '--get-urlmatch', 'http.sslVerify', url)
    for comment in ('plain', '#hash', '\t# indented', 'bad\nline'):
        yield step('config', 'set', '-f', 'cfg', '--comment=' + comment, 'test.message', 'abc # quoted')
    for value in ('never', 'now', 'Fri Jun 4 15:46:55 2010 UTC', '2017/11/11 11:11:11PM'):
        yield step('config', '--file=cfg', '--expiry-date', 'test.date', value)
        yield step('config', '--file=cfg', '--expiry-date', 'test.date')


def config_types(r):
    r.write('cfg', b'[sec]\nflag\nx=2\nsize=1M\ncolour=red\npath=:(optional)cfg\npath=:(optional)missing\n')
    for kind in ('int', 'bool', 'bool-or-int', 'bool-or-str', 'path', 'color'):
        yield step('config', 'list', '-f', 'cfg', '--type=' + kind, '--show-origin', '-z')
    yield step('config', 'get', '-f', 'cfg', '--path', '--show-scope', 'sec.path')
    yield step('config', '-f', 'cfg', '--int', 'sec.colour')
    yield step('config', '-f', 'cfg', '--path', 'sec.flag')
    for value in ('~root/.config', '~root//nested', '~fori-no-such-user/test'):
        yield step('-c', 'demo.path=' + value, 'config', '--path', 'demo.path')
        yield step('-c', 'core.hooksPath=' + value, 'rev-parse', '--git-path', 'hooks')
    yield step('config', '-f', 'cfg', '--bool', '--type=int', 'sec.x')
    yield step('config', 'get', '--type=color', '--default=red', '')
    yield step('config', '--default=x', '--unset', 'sec.x')
    yield step('config', 'a.b=false')
    yield step('config')


def config_inline(r):
    for path in ('hooks', 'hooks/abc', 'hooks-extra/abc'):
        yield step('-c', 'core.hooksPath=.git/custom-hooks', 'rev-parse', '--git-path', path)
    r.write('cfg', b'bare = keep\n[sec] key = old\n\tother = x\n[next]   value = line\n')
    yield step('config', '--file', 'cfg', 'sec.key', 'new')
    yield step('config', '--file', 'cfg', '--rename-section', 'next', 'renamed')
    yield step('config', '--file', 'cfg', '--list', '-z')
    r.write('cfg', b'[sec "a]b"] value = X\n  other = y\n')
    yield step('config', '--file', 'cfg', '--unset', 'sec.a]b.value')


def config_bytes(r):
    r.write('included', b'[a]\n key = included\n')
    r.write('cfg', b'\xef\xbb\xbf[a]\r\n key = old\\\r\n more\r\n[include]\r\n path = included\r\n'
                   b'[a] # keep\r\n key = last # comment\\\r\n other = stay\r\n')
    yield step('config', 'get', '--file', 'cfg', '--includes', '--all', 'a.key')
    yield step('config', 'set', '--file', 'cfg', '--all', 'a.key', 'new')
    yield step('config', 'unset', '--file', 'cfg', 'a.key')
    yield step('config', 'unset', '--file', 'cfg', 'a.other')
    yield step('config', 'rename-section', '--file', 'cfg', 'include', 'saved')
    yield step('config', 'remove-section', '--file', 'cfg', 'saved')
    r.env['GIT_EDITOR'] = 'printf "# edited\\n" >>'
    yield step('config', 'edit', '--file', 'cfg')


def config_edits(r):
    # A separate image for each seed. The runner compares every file after each step.
    for index in range(500 if os.environ.get('FORI_NAMES_STRESS') == '1' else 1):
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
        r.setup('branch', branch)
        moved = 'moved-' + str(rng.randrange(10000))
        yield step('branch', rng.choice(['-c', '-m']), branch, moved)
        r.setup('commit', '-qm', moved, '--allow-empty')
        yield step('branch', '-f', moved, rng.choice(['HEAD', 'HEAD~']))
        r.setup('config', 'branch.' + moved + '.description', 'random')
        yield step('config', 'get', 'branch.' + moved + '.description')
        r.setup('pack-refs', '--all')
        yield step('branch', '-D', moved)
        r.setup('tag', 'checkpoint-' + str(index), 'HEAD')


def pack_auto_tips(r):
    seed(r)
    if (r.cwd / '.git/reftable').is_dir():
        r.setup('branch', 'topic')
        r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/topic')
        yield step('pack-refs', '--auto', '--all')
        yield step('refs', 'optimize', '--auto', '--exclude=refs/heads/topic')
        yield step('symbolic-ref', '--no-recurse', 'refs/heads/alias')
        yield step('show-ref', '--head')
        return
    oid = r.setup('rev-parse', 'HEAD')
    missing = b'1' * len(oid.strip()) + b'\n'
    packed = r.cwd / '.git/packed-refs'
    before = packed.read_bytes() if packed.exists() else None
    # Fourteen more direct tips plus main are one short of the auto threshold.
    tips = [r.write(f'.git/refs/heads/case-{i}', oid) for i in range(14)]
    alias = r.write('.git/refs/heads/alias', b'ref: refs/heads/main\n')
    private = r.write('.git/refs/worktree/private', oid)
    bad = [r.write('.git/refs/heads/' + name, missing) for name in ('bad', 'zbad')]
    for args in [('--all',), ('--include=refs/heads/*',), ('--exclude=refs/heads/bad', '--all'), ()]:
        yield step('pack-refs', '--auto', *args)
        assert (packed.read_bytes() if packed.exists() else None) == before
        assert all(path.read_bytes() == oid for path in tips)
    # Only the first missing tip precedes the sixteenth valid tip. The locked
    # pass must check both, including the one explicitly excluded by name.
    tips.append(r.write('.git/refs/heads/more', oid))
    yield step('refs', 'optimize', '--auto', '--all', '--no-prune', '--exclude=refs/heads/zbad')
    assert all(path.read_bytes() == oid for path in tips)
    image = packed.read_bytes()
    assert b' refs/heads/more\n' in image and b'bad\n' not in image
    yield step('pack-refs', '--auto', '--all')
    assert not any(path.exists() for path in tips)
    assert alias.read_bytes() == b'ref: refs/heads/main\n' and private.read_bytes() == oid
    for path in bad:
        assert path.read_bytes() == missing
        path.unlink()
    yield step('show-ref', '--head')


def pack_option_errors(r):
    seed(r)
    r.setup('tag', 'keep')
    loose = r.cwd / '.git/refs/tags/keep'
    for command in [('pack-refs',), ('refs', 'optimize')]:
        for args in [('--a',), ('--no-a',), ('--no',), ('--no-',), ('--invalid',),
                     ('-x',), ('-al',), ('-all',), ('-no-prune',), ('-inc',),
                     ('--pr=x',), ('--no-au=x',), ('--al=',), ('--no-inc=x',),
                     ('--no-exclude=',), ('--inc',), ('--exclude',), ('--all', 'extra'),
                     ('--', '--all'), ('--end-of-options', '--prune'), ('extra', '--unknown'),
                     ('--all', '-h'), ('--prune', '--help-all')]:
            yield step(*command, *args)
            if not (r.cwd / '.git/reftable').is_dir():
                assert loose.is_file()
    yield step('refs', 'optimize', '-h')
    yield step('refs', 'optimize', '--help-all')


def pack_selection(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('branch', 'other')
    r.setup('tag', 'release')
    files = not (r.cwd / '.git/reftable').is_dir()
    topic = r.cwd / '.git/refs/heads/topic'
    other = r.cwd / '.git/refs/heads/other'
    tag = r.cwd / '.git/refs/tags/release'
    yield step('pack-refs', '--au', '--no-au', '--al', '--no-al', '--i', '--all', '--')
    yield step('refs', 'optimize', '--i=', '--end-of-options')
    if files:
        assert all(path.is_file() for path in (topic, other, tag))
    yield step('pack-refs', '--inc=refs/heads/*', '--ex', 'refs/heads/other', '--no-pr')
    if files:
        image = (r.cwd / '.git/packed-refs').read_bytes()
        assert b' refs/heads/topic\n' in image and b' refs/heads/other\n' not in image
        assert topic.is_file()
    yield step('refs', 'optimize', '--i=refs/heads/*', '--e=refs/heads/other', '--no-p', '--p')
    if files:
        assert not topic.exists() and other.is_file() and tag.is_file()
    yield step('pack-refs', '--i=*', '--no-i', '--e=*', '--no-e', '--')
    if files:
        assert other.is_file() and not tag.exists()
    yield step('refs', 'optimize', '--al', '--end-of-options')
    if files:
        assert not other.exists()
    yield step('show-ref', '--head')


def pack_missing_tip(r):
    seed(r)
    if (r.cwd / '.git/reftable').is_dir():
        return
    r.setup('branch', 'valid')
    missing = b'1' * len(r.setup('rev-parse', 'HEAD').strip()) + b'\n'
    tip = r.write('.git/refs/heads/missing', missing)
    yield step('pack-refs', '--all', '--prune')
    packed = (r.cwd / '.git/packed-refs').read_bytes()
    assert tip.read_bytes() == missing and b' refs/heads/missing\n' not in packed
    assert b' refs/heads/valid\n' in packed


def delete_lock(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('config', 'branch.old.description', 'retain')
    r.setup('tag', 'stale')
    r.setup('pack-refs', '--all')
    r.setup('config', 'core.packedRefsTimeout', '0')
    r.setup('config', 'reftable.lockTimeout', '0')
    path = 'reftable/tables.list.lock' if (r.cwd / '.git/reftable').is_dir() else 'packed-refs.lock'
    lock = r.write('.git/' + path, b'held')
    identity = lock.stat()
    for cmd in [('branch', '-D', 'old'), ('tag', '-d', 'stale')]:
        yield step(*cmd)
        assert lock.read_bytes() == b'held' and os.path.samestat(identity, lock.stat())
    lock.unlink()
    yield step('branch', '-D', 'old')
    yield step('tag', '-d', 'stale')


def expire_lock(r):
    seed(r)
    r.setup('branch', 'topic')
    ref = 'refs/heads/topic'
    locks = ['reftable/tables.list'] if (r.cwd / '.git/reftable').is_dir() else [ref, 'logs/' + ref]
    for path in locks:
        lock = r.write('.git/' + path + '.lock', b'held')
        yield step('reflog', 'expire', '--expire=all', ref)
        assert lock.read_bytes() == b'held'
        lock.unlink()
    yield step('reflog', 'expire', '--expire=all', ref)


def maintenance_lock(r):
    seed(r)
    lock = r.write('.git/objects/maintenance.lock', b'held')
    yield step('maintenance', 'run', '--task=pack-refs')
    assert lock.read_bytes() == b'held'
    lock.unlink()
    yield step('maintenance', 'run', '--task=pack-refs')
    yield step('show-ref')


def worktree_config_lock(r):
    seed(r)
    r.setup('config', 'extensions.worktreeConfig', 'true')
    lock = r.write('.git/config.worktree.lock', b'held')
    yield step('config', 'set', '--worktree', 'demo.key', 'saved')
    assert lock.read_bytes() == b'held'
    lock.unlink()
    yield step('config', 'set', '--worktree', 'demo.key', 'saved')
    yield step('config', 'get', '--worktree', 'demo.key')


def held_locks(r):
    seed(r)
    r.setup('config', 'core.filesRefLockTimeout', '0')
    r.setup('config', 'reftable.lockTimeout', '0')
    table = (r.cwd / '.git/reftable').is_dir()
    lock = r.write('.git/reftable/tables.list.lock' if table else '.git/refs/heads/topic.lock', b'held')
    yield step('update-ref', 'refs/heads/topic', 'HEAD')
    yield step('branch', 'topic')
    lock.unlink()
    yield step('branch', 'topic')
    lock = r.write('.git/reftable/tables.list.lock' if table else '.git/refs/tags/v.lock', b'held')
    yield step('tag', 'v')
    lock.unlink()
    yield step('tag', 'v')
    yield step('show-ref')


def check_branch_marks(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('checkout', '-qb', 'child', '--track', 'topic')
    r.setup('checkout', '-q', 'main')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    for name in ('@{u}', 'HEAD@{UPSTREAM}', 'child@{U}-new', '@{-+1}', '@{- 1}-extra',
                 '@{-01}@{u}', '@{-1}@{upstream}-copy', '@{-2}@{u}', '@{-99}@{u}',
                 '@{-1}x@{u}', '@{-0}@{u}', '@{-1 }', '@@{u}', 'missing@{upstream}',
                 'topic@{u}', '@{u}..', '@{u}@{p}', ':child@{u}', '@', 'HEAD'):
        yield step('check-ref-format', '--branch', name)
    yield step('tag', 'topic')
    yield step('check-ref-format', '--branch', '@{u}')
    yield step('check-ref-format', '--branch', '@{-1}@{u}-copy')
    yield step('checkout', '-q', '--detach', 'main')
    yield step('check-ref-format', '--branch', '@{u}')
    yield step('check-ref-format', '--branch', 'main@{u}')
    yield step('checkout', '-q', 'main')
    yield step('check-ref-format', '--branch', '@{-1}')


def check_branch_push(r):
    seed(r)
    r.setup('branch', 'local')
    r.setup('config', 'branch.main.remote', 'team')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'remote.team.fetch', 'refs/heads/main:refs/heads/local')
    r.setup('config', 'push.default', 'nothing')
    for policy in ('nothing', 'upstream', 'tracking', 'current', 'matching', 'simple', 'bad'):
        yield step('-c', 'push.default=' + policy, 'check-ref-format', '--branch', 'HEAD@{push}')
    for spec in ('@{P}-new', 'main@{PUSH}', 'local@{p}', 'missing@{p}'):
        yield step('check-ref-format', '--branch', spec)
    yield step('config', 'branch.main.merge', 'refs/heads/other')
    yield step('check-ref-format', '--branch', '@{p}')
    yield step('config', '--add', 'remote.team.fetch', 'refs/heads/other:refs/heads/second')
    yield step('check-ref-format', '--branch', '@{p}')
    yield step('-c', 'remote.team.mirror=true', 'check-ref-format', '--branch', '@{p}')
    yield step('config', 'remote.team.push', 'refs/heads/main:refs/heads/other')
    yield step('check-ref-format', '--branch', '@{push}-suffix')
    yield step('check-ref-format', '--branch', 'local@{push}')
    yield step('show-ref')


def check_branch_config(r):
    seed(r)
    r.setup('branch', '--track', 'child', 'main')
    for cfg in ('remote.bad.push=bad..name', 'branch.other.remote', 'remote.bad.tagOpt',
                'branch.autoSetupMerge=bogus'):
        for name in ('ordinary', '@{-99}@{u}', 'bad@{x}', 'child@{u}', 'child@{push}'):
            yield step('-c', cfg, 'check-ref-format', '--branch', name)
    yield step('check-ref-format', '--branch', os.fsdecode(b'raw-\xff'))
    yield step('check-ref-format', '--branch', os.fsdecode(b'bad-\xff..'))


def mark_namespace(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', '--create-reflog', 'protected')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/tags/protected')
    r.setup('config', 'branch.alias.description', 'keep')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/alias')
    r.setup('config', 'push.default', 'upstream')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    for name in ('@{u}', 'HEAD@{upstream}', 'main@{push}'):
        yield step('branch', '-f', name, 'HEAD~')
        yield step('branch', '-D', name)
        yield step('branch', name + '-copy')
    yield step('check-ref-format', '--branch', '@{u}')
    yield step('show-ref', '--verify', 'refs/tags/protected')
    yield step('symbolic-ref', '--no-recurse', 'refs/heads/alias')
    yield step('config', 'branch.alias.description')
    yield step('reflog', 'show', 'refs/tags/protected')


def mark_aliases(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('pack-refs', '--all')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/mid')
    r.setup('symbolic-ref', 'refs/heads/mid', 'refs/heads/topic')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/alias')
    r.setup('config', 'branch.topic.description', 'terminal')
    r.setup('config', 'branch.alias.description', 'keep')
    yield step('check-ref-format', '--branch', '@{u}')
    yield step('branch', '@{u}')
    yield step('branch', '-f', 'HEAD@{U}', 'HEAD')
    yield step('branch', '--set-upstream-to=main', '@{u}')
    yield step('config', 'branch.topic.merge')
    yield step('branch', '--unset-upstream', '@{u}')
    yield step('branch', '--track', '@{upstream}-copy', 'main')
    yield step('config', '--get-regexp', '^branch[.]topic-copy[.]')
    yield step('branch', '-D', 'main@{u}', 'topic')
    yield step('branch', '-D', '@{u}')
    yield step('symbolic-ref', '--no-recurse', 'refs/heads/alias')
    yield step('config', 'branch.topic.description')
    yield step('config', 'branch.alias.description')
    r.setup('update-ref', 'refs/heads/topic', 'HEAD')
    yield step('-c', 'remote...fetch=refs/heads/alias:refs/heads/mid', 'check-ref-format', '--branch', '@{u}')
    yield step('show-ref', '--heads')


def mark_dangling(r):
    seed(r)
    r.setup('config', 'branch.main.remote', '.')
    r.setup('symbolic-ref', 'refs/heads/gone', 'refs/heads/missing')
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/loop')
    for merge in ('gone', 'loop', 'refs/heads/gone', 'refs/heads/loop'):
        yield step('-c', 'branch.main.merge=' + merge, 'check-ref-format', '--branch', '@{u}')
        yield step('-c', 'branch.main.merge=' + merge, 'branch', '@{u}-new')
    yield step('-c', 'branch.main.merge=gone', 'branch', '-D', '@{u}')
    yield step('-c', 'branch.main.merge=loop', 'branch', '-D', '@{u}')
    r.setup('config', 'branch.unrelated.remote', '.')
    r.setup('config', 'branch.unrelated.merge', 'loop')
    yield step('branch', '-d', 'unrelated@{u}')
    yield step('branch', '-d', 'loop-new')
    yield step('branch', '-D', 'gone-new')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/gone')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/loop')
    yield step('show-ref', '--heads')


def relocate_previous(r):
    seed(r)
    r.setup('checkout', '-qb', 'old')
    r.setup('checkout', '-q', 'main')
    r.setup('branch', 'old-tail')
    r.setup('config', 'branch.old.remote', '.')
    r.setup('config', 'branch.old.merge', 'refs/heads/main')
    r.setup('config', 'branch.old-tail.description', 'previous suffix')
    yield step('branch', '-c', '@{-1}', 'copied')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('branch', '-m', 'old', '@{-1}')
    yield step('branch', '-M', 'main', 'old@{u}')
    yield step('branch', '-C', 'main', 'old@{u}')
    yield step('branch', '-m', '@{-01}-tail', 'renamed')
    yield step('branch', '-c', 'renamed', '@{-+1}-new')
    yield step('branch', '-m', '@{-1}', 'moved')
    yield step('branch', '-c', 'copied', '@{-1}')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('show-ref', '--heads')
    yield step('reflog', 'show', '--format=%gs', 'moved')


def relocate_marks(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    r.setup('config', 'push.default', 'upstream')
    r.setup('config', 'branch.topic.description', 'keep this')
    yield step('branch', '-c', '@{u}', 'topic')
    yield step('branch', '-c', 'main', 'HEAD@{p}')
    yield step('branch', '-c', 'main@{P}', '@{upstream}-copy')
    yield step('branch', '-m', '@{u}-copy', 'main@{push}-moved')
    yield step('branch', '-c', '@{u}', '@{u}')
    yield step('branch', '-C', 'topic', 'topic')
    yield step('config', '--get-all', 'branch.topic.description')
    yield step('branch', '-m', '@{u}', 'renamed')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('show-ref', '--heads')
    yield step('reflog', 'show', '--format=%gs', 'topic-moved')


def relocate_errors(r):
    seed(r)
    r.setup('symbolic-ref', 'refs/heads/dangling', 'refs/heads/absent')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/main')
    for source in ('absent', 'HEAD', 'bad..name', '@{-99}', 'dangling', 'link'):
        yield step('branch', '-m', source, 'bad..dest')
    yield step('branch', '-c', 'link', 'main')
    yield step('branch', '-m', 'link', 'link')
    yield step('branch', '-c', 'link', 'link')
    yield step('branch', '-c', '--', '-invalid', 'other')
    yield step('-c', 'advice.refSyntax=false', 'branch', '-c', 'bad..name', 'other')
    yield step('branch', '-m', 'missing@{u}', 'other')
    r.setup('update-ref', 'refs/heads/-repair', 'HEAD')
    yield step('branch', '-c', '--', '-repair', 'other')
    yield step('branch', '-m', '--', '-repair', 'repaired')
    yield step('show-ref', '--heads')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/dangling')


def create_marks(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('checkout', '-qb', 'source', '--track', 'topic')
    r.setup('checkout', '-q', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    r.setup('config', 'push.default', 'upstream')
    yield step('branch', '-f', '@{p}', 'HEAD')
    yield step('branch', '--track', '@{push}-copy', 'main')
    yield step('config', '--get-regexp', '^branch[.]topic-copy[.]')
    for name in ('@{-+1}', '@{-1}-new', '@{-01}@{u}-other', '@{-1}@{P}-previous',
                 'HEAD@{UPSTREAM}x', 'source@{Push}', '@{u}@{u}', '@{push}..bad',
                 '@{-99}@{p}', 'unknown@{u}-copy', 'main@{p}:bad'):
        yield step('branch', name, 'HEAD~')
    yield step('-c', 'push.default=nothing', 'branch', '-f', '@{push}', 'HEAD~')
    yield step('-c', 'advice.refSyntax=false', 'branch', '@{u}..bad')
    yield step('show-ref', '--heads')


def create_push_mapping(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('config', 'remote.team.fetch', 'refs/heads/main:refs/heads/topic')
    r.setup('config', 'push.default', 'current')
    yield step('branch', '@{push}', 'HEAD~')
    yield step('branch', '-f', 'main@{p}', 'HEAD')
    yield step('branch', 'HEAD@{P}-extra')
    yield step('-c', 'remote.team.tagOpt', 'branch', '-f', '@{push}', 'HEAD~')
    yield step('-c', 'remote.other.url=../other', 'branch', '-f', '@{push}', 'HEAD')
    yield step('-c', 'branch.main.pushRemote=other', 'branch', '-f', '@{p}', 'HEAD')
    yield step('-c', 'remote.team.push=bad..name', 'branch', '-f', '@{p}', 'HEAD')
    yield step('show-ref', '--heads')
    yield step('reflog', 'show', '--format=%H:%gs', 'topic')


def check_branch_scope(r):
    seed(r)
    r.setup('branch', '--track', 'child.with.dots', 'main')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.child.merge', 'unrelated')
    r.setup('symbolic-ref', 'refs/heads/unrelated', 'refs/heads/unrelated')
    yield step('check-ref-format', '--branch', 'child.with.dots@{u}')
    yield step('check-ref-format', '--branch', 'child.with.dots@{p}')
    yield step('check-ref-format', '--branch', '@{u}')
    yield step('check-ref-format', '--branch', 'missing@{u}')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/unrelated')
    yield step('show-ref')


def check_ref_usage(r):
    seed(r)
    for args in ((), ('--branch',), ('--branch', 'a', 'b'), ('-x',), ('--print',), ('--', 'refs/a'),
                 ('--normalize', '--branch', 'a'), ('--allow-onelevel', '-a'), ('--no-normalize', 'refs/a'),
                 ('--normalize', 'refs/a', 'refs/b'), ('--refspec-pattern', '--', 'refs/*'),
                 ('--branch', '-h'), ('--branch', '--help-all'), ('--print', '///refs///heads/main'),
                 ('--allow-onelevel', '--no-allow-onelevel', 'single'), ('--normalize', '///'),
                 ('--normalize', '--refspec-pattern', '///refs//heads/*'), ('--branch', 'refs/heads/main')):
        yield step('check-ref-format', *args)


def rejected_branch_marks(r):
    seed(r)
    r.setup('remote', 'add', 'team', '../team')
    r.setup('update-ref', 'refs/remotes/team/main', 'HEAD')
    r.setup('config', 'branch.main.remote', 'team')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('branch', '--track', 'local', 'main')
    r.setup('branch', 'keep')
    r.setup('config', 'branch.keep.description', 'keep')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    for name in ('@{u}@{u}', '@{p}@{u}', 'main@{u}@{push}', '@{push}-x@{upstream}'):
        yield step('check-ref-format', '--branch', name)
        yield step('branch', '-D', 'keep', name)
    yield step('branch', '-rd', 'team/main', 'local@{u}@{u}')
    yield step('show-ref', '--verify', 'refs/heads/keep', 'refs/remotes/team/main')
    yield step('config', '--get', 'branch.keep.description')
    yield step('reflog', 'show', 'keep')
    yield step('check-ref-format', '--branch', '@{u}')
    yield step('check-ref-format', '--branch', '@{push}')
    yield step('branch', '-D', 'keep', 'local@{u}@{u}')


def validation(r):
    seed(r)
    yield step('branch', '--man', '--help')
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


def list_prefixes(r):
    seed(r)
    r.setup('tag', 'release')
    fmt = '--for=%(refname)'
    for cmd in [('for-each-ref',), ('refs', 'list')]:
        yield step(*cmd, fmt, '--cou=1', '--sor=-refname', '--incl')
        yield step(*cmd, fmt, '--exc', 'refs/tags', '--no-exc', '--om', '--no-om')
        yield step(*cmd, fmt, '--ign', 'REFS/HEADS', '--she', '--no-she', '--py')
        yield step(*cmd, fmt, '--poi=HEAD', '--mer=HEAD', '--no-con=HEAD')
        yield step(*cmd, fmt, '--end-of-options', '--count=1', 'refs/tags')
        for arg in ('--co=1', '--p', '--s', '--no-co', '--no-st', '--no-p', '--bogus=1',
                    '--cou', '--no-cou=2', '--incl=1', '-sort=refname', '-s=1', '-shx', '-x'):
            yield step(*cmd, arg)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield step('for-each-ref', '--cou=1')
    yield step('for-each-ref', '--no-contains=HEAD')


def list_targets(r):
    seed(r)
    r.setup('tag', '-m', 'release', 'release')
    r.setup('branch', 'other')
    fmt = '--format=%(refname)'
    for cmd in [('for-each-ref',), ('refs', 'list'), ('branch', '--list'), ('tag', '--list')]:
        for opt in ('--contains', '--no-merged'):
            yield step(*cmd, fmt, opt)
            yield step(*cmd, fmt, opt, 'release')
            yield step(*cmd, opt, fmt)
            yield step(*cmd, opt, '--')
            yield step(*cmd, opt + '=')
            yield step(*cmd, opt + '=HEAD^{tree}')
        yield step(*cmd, '--no-contains', '-')
        yield step(*cmd, '--merged', '', fmt)
        yield step(*cmd, '--points-at', '--count=1')
        yield step(*cmd, '--points-at=missing', '--format=%(unknown)')
    yield step('branch', '--list', '--ignore-case', '--contains')
    yield step('branch', '--list', '--points-at')
    yield step('tag', '--with', '--format=%(refname)')
    for opt in ('--contains', '--merged', '--points-at'):
        yield step('for-each-ref', opt, 'missing', '--bad')
        yield step('for-each-ref', opt, 'missing', '--format=%(unknown)')
        yield step('for-each-ref', opt, '0' * (40 if r.algo == 'sha1' else 64))


def ref_fields(r):
    seed(r)
    r.setup('tag', 'light')
    r.setup('tag', '-am', 'message', 'annotated')
    fmt = ('--format=%(signature)|%(signature:grade)|%(signature:key)|%(signature:signer)|'
           '%(signature:fingerprint)|%(signature:primarykeyfingerprint)|%(signature:trustlevel)|%(*signature:grade)')
    for cmd in [('for-each-ref',), ('refs', 'list'), ('branch', '--list'), ('tag', '--list')]:
        yield step(*cmd, '--sort=bogus', '--no-sort', fmt)
        yield step(*cmd, '--format=%(*unknown:arg)')
        yield step(*cmd, '--format=%(authordate:invalid)')
    yield step('for-each-ref', '--format=%(taggerdate:invalid)', 'refs/heads')
    yield step('for-each-ref', '--format=%(authordate:invalid)', 'refs/heads/missing')
    yield step('for-each-ref', '--format=%(authordate:)')
    yield step('for-each-ref', '--format=%(authordate:format-local)')
    yield step('for-each-ref', '--format=%(authordate:unix-local)')
    yield step('for-each-ref', '--format=%(signature:invalid)')
    yield step('for-each-ref', '--format', '-h')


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


def show_links(r):
    seed(r)
    r.setup('branch', 'z-last')
    r.setup('pack-refs', '--all')
    for name, target in (('a-dangling', 'missing'), ('b-loop', 'b-loop'), ('c-alias', 'b-loop'),
                         ('d-first', 'e-second'), ('e-second', 'd-first'), ('f-valid', 'main')):
        r.setup('symbolic-ref', 'refs/heads/' + name, 'refs/heads/' + target)
    r.setup('symbolic-ref', 'refs/tags/loop', 'refs/tags/loop')
    for args in [(), ('--branches',), ('--tags',), ('--head', 'missing'), ('--quiet', 'b-loop'),
                 ('--exists', 'refs/heads/b-loop'), ('--verify', 'refs/heads/b-loop'),
                 ('--verify', '-q', 'refs/heads/c-alias'), ('--verify', 'refs/heads/main', 'refs/heads/d-first'),
                 ('--verify', 'refs/heads/a-dangling'), ('--verify', 'refs/heads/f-valid', 'refs/heads/f-valid')]:
        yield step('show-ref', *args)
    yield step('show-ref', '--exclude-existing', data=b'refs/heads/b-loop\nrefs/heads/f-valid\nrefs/tags/loop\n')
    yield step('symbolic-ref', '--short', 'HEAD')
    yield step('symbolic-ref', '--short', 'refs/heads/f-valid')
    yield step('symbolic-ref', '--short', 'refs/heads/a-dangling')
    yield step('symbolic-ref', '--no-recurse', 'refs/heads/c-alias')
    yield step('symbolic-ref', 'refs/heads/b-loop')
    yield step('symbolic-ref', '-q', 'refs/heads/d-first')
    r.setup('symbolic-ref', 'HEAD', 'refs/heads/b-loop')
    yield step('show-ref', '--head')
    yield step('show-ref', '--head', 'missing')
    yield step('show-ref', '--verify', '-q', 'HEAD')
    yield step('symbolic-ref', 'HEAD')
    yield step('symbolic-ref', '--no-recurse', '--short', 'HEAD')
    r.setup('symbolic-ref', 'HEAD', 'refs/heads/main')
    for name in ('a-dangling', 'c-alias', 'b-loop', 'd-first', 'e-second'):
        r.setup('symbolic-ref', '-d', 'refs/heads/' + name)
    r.setup('symbolic-ref', '-d', 'refs/tags/loop')
    yield step('show-ref', '--head')


def show_roots(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip()
    fetch = r.write('.git/FETCH_HEAD', oid + b'\t\ttopic\n')
    merge = r.write('.git/MERGE_HEAD', oid + b'\n')
    for args in [('FETCH_HEAD',), ('-q', 'MERGE_HEAD'), ('HEAD', 'MERGE_HEAD', 'FETCH_HEAD', 'HEAD'),
                 ('FETCH_HEAD', 'missing'), ('-q', 'FETCH_HEAD', 'refs/heads/missing')]:
        yield step('show-ref', '--verify', *args)
    fetch.unlink()
    merge.unlink()
    yield step('show-ref', '--verify', 'MERGE_HEAD')
    for name in ('bad..name', 'refs/heads/bad..name', 'refs/heads/.hidden'):
        yield step('symbolic-ref', '-q', name)
        yield step('symbolic-ref', '--no-recurse', name)
        yield step('symbolic-ref', '-d', name)
    if not (r.cwd / '.git/reftable').is_dir():
        for name in ('UPPER_NAME', 'ROOT2_HEAD', 'lower'):
            root = r.write('.git/' + name, oid + b'\n')
            yield step('show-ref', '--verify', name)
            root.unlink()
        shadow = r.write('.git/refs/tags/main', b'broken\n')
        yield step('symbolic-ref', '--short', 'HEAD')
        shadow.unlink()
        loop = 'refs/heads/a-loop'
        r.setup('symbolic-ref', loop, loop)
        for data in (b'broken\n', b'ref: refs/heads/a..b\n'):
            broken = r.write('.git/refs/heads/z-broken', data)
            yield step('show-ref', '--verify', 'refs/heads/z-broken')
            yield step('show-ref', '-q', '--verify', 'refs/heads/z-broken')
            yield step('symbolic-ref', 'refs/heads/z-broken')
            yield step('show-ref', 'main')
            if data == b'broken\n':
                yield step('show-ref')
            broken.unlink()
        r.setup('symbolic-ref', '-d', loop)
    yield step('show-ref', '--verify', 'HEAD')


def exists_options(r):
    seed(r)
    name = 'refs/heads/main'
    for args in [('-h',), ('--help',), ('--help-all',), ('-hmore',), (name, '-h'),
                 ('--bad',), ('-x1',), ('-no-option',), ('-é',), (name, '--bad=value'),
                 ('-',), ('--', '-h'), ('--end-of-options', '--help'), ('--end-of-options', name),
                 (name, '--'), (name, '--end-of-options'), ('--',), (), (name, name)]:
        yield step('refs', 'exists', *args)
    for args in [(), (name, name), ('--verify', name), ('--exclude-existing', name),
                 ('--quiet', name), ('--end-of-options', name), ('--', '-h')]:
        yield step('show-ref', '--exists', *args)


def exists_paths(r):
    seed(r)
    r.setup('branch', 'packed')
    r.setup('pack-refs', '--all')
    r.setup('branch', 'topic')
    r.setup('branch', 'folder/leaf')
    r.setup('symbolic-ref', 'refs/heads/dangling', 'refs/heads/gone')
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/loop')
    for name in ('refs/heads/topic/child', 'refs/heads/folder/leaf/x', 'refs/heads/packed/child',
                 'refs/heads/folder', 'refs/', 'refs/heads/', 'refs/heads/topic/', 'refs/heads/packed/',
                 'refs//heads/topic', 'refs/heads///folder/leaf', 'refs//heads/packed', 'refs/heads/packed',
                 'refs/heads/topic', 'refs/heads/dangling', 'refs/heads/loop', 'HEAD'):
        yield step('show-ref', '--exists', name)
        yield step('refs', 'exists', name)
    r.setup('symbolic-ref', '-d', 'refs/heads/loop')
    r.setup('symbolic-ref', '-d', 'refs/heads/dangling')
    if not (r.cwd / '.git/reftable').is_dir():
        link = r.cwd / '.git/refs/heads/probe'
        for target in ('refs/heads/gone', 'gone', '.', 'topic'):
            link.symlink_to(target)
            yield step('show-ref', '--exists', 'refs/heads/probe')
            yield step('refs', 'exists', 'refs/heads/probe')
            link.unlink()


def exists_records(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip()
    names = ['FETCH_HEAD', 'MERGE_HEAD']
    if not (r.cwd / '.git/reftable').is_dir():
        names.append('refs/heads/probe')
    for name in names:
        for data in (b'invalid\n', b'', oid + b'X\n', oid + b'\t\ttopic\n', b'0' * len(oid),
                     b'ref: \n', b'ref: refs/heads/missing\n'):
            path = r.write('.git/' + name, data)
            yield step('show-ref', '--exists', name)
            yield step('refs', 'exists', name)
            path.unlink()
        yield step('refs', 'exists', name)


def show_packed_points(r):
    seed(r)
    r.setup('branch', 'team/one')
    r.setup('tag', '-m', 'release', 'release')
    r.setup('tag', 'light')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'team/one-more')
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/team/one')
    r.setup('symbolic-ref', 'refs/tags/link', 'refs/tags/release')
    keys = ('refs/heads/team/one-more', 'refs/tags/release', 'refs/heads/team/one', 'refs/tags/link',
            'refs/heads/link', 'refs/tags/light', 'HEAD', 'refs/heads/main')
    for opts in ((), ('--quiet',), ('-d',), ('--hash=9', '-d'), ('--abbrev=8',)):
        yield step('show-ref', '--verify', *opts, *keys, *reversed(keys))
    for missing in ('refs/heads/team/on', 'refs/heads/team/one-z', 'refs/tags/zz'):
        yield step('show-ref', '--verify', *keys, missing, *keys)
        yield step('show-ref', '--verify', '--quiet', *keys, missing)
    yield step('update-ref', 'refs/heads/team/one', 'HEAD')
    yield step('show-ref', '--verify', '-d', *keys)
    yield step('for-each-ref', '--format=%(refname:short) %(symref:short) %(objectname)')


def show_suffixes(r):
    seed(r)
    for name in ('x', 'ax', 'team/x', 'team/ax', 'deep/team/x', 'deep/team/y', 'topic/next'):
        r.setup('branch', name)
    r.setup('tag', '-m', 'release', 'team/x')
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/heads/team/link', 'refs/heads/main')
    r.setup('symbolic-ref', 'refs/heads/team/loop', 'refs/heads/team/loop')
    padding = [f'absent/{i}' for i in range(9)]
    for args in [('x', 'team/x', 'x'), ('team/x', 'heads/deep/team/x'), ('ax', 'y', 'link'),
                 ('refs/heads/x', 'refs/tags/team/x'), ('eam/x', '/x', 'oop'), ('', 'loop', 'next'),
                 ('--head', 'x'), ('--quiet', 'loop'), ('--tags', '-d', 'team/x')]:
        yield step('show-ref', *args, *padding)
    r.setup('symbolic-ref', '-d', 'refs/heads/team/loop')


def show_widths(r):
    seed(r)
    r.setup('tag', '-m', 'release', 'release')
    for args in [('--hash=0',), ('--abbrev=0',), ('--hash=+6',), ('--hash=010',), ('--abbrev=-1',),
                 ('--hash=5', '--no-abbrev'), ('--no-hash',), ('--hash=7', '--no-hash'),
                 ('--abbrev=6', '--hash'), ('--hash=8', '--abbrev=4'), ('-ds6',), ('-s0',),
                 ('--hash=4294967296',), ('--abbrev=9999999999999999999999',)]:
        yield step('show-ref', *args, '--verify', 'refs/tags/release')
    yield step('-c', 'core.abbrev=11', 'show-ref', '--abbrev', '--tags')
    yield step('-c', 'core.abbrev=11', 'show-ref', '--abbrev', '--abbrev=0', '--tags')
    yield step('show-ref', '-s', 'release')
    r.setup('pack-refs', '--all')
    yield step('show-ref', '-hds6', '--tags')
    yield step('show-ref', '--dereference', '--hash=0', 'release')
    for arg in ('-sd', '-s=6', '--hash=', '--abbrev=3k', '--hash=0x6', '--hash=4=5'):
        yield step('show-ref', arg)


def show_options(r):
    seed(r)
    r.setup('tag', '-m', 'release', 'release')
    r.setup('update-ref', 'refs/other/extra', 'HEAD')
    for args in [('--tags', '--no-tags'), ('--heads', '--no-branches', '--tags'),
                 ('--branches', '--no-heads'), ('--head', '--no-head', 'absent'),
                 ('-h', 'absent'), ('-hdq', '--no-quiet', 'release'), ('-d', '--no-dereference'),
                 ('--verify', '--no-verify', 'main'), ('--exists', '--no-exists', 'main'),
                 ('--ver', '-q', 'refs/heads/main'), ('--br', '--ha=6'), ('--no-ex', '--tag'),
                 ('--he',), ('--ex',), ('--no-exclude-existing',), ('--quiet=x',), ('--no-abbrev=1',),
                 ('--exists',), ('--exclude-existing', '--verify', '--exists'), ('-x',), ('-',),
                 ('--end-of-options', '--head'), ('--', '-q'), ('--tags', '--help-all')]:
        yield step('show-ref', *args)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield step('show-ref', '--bran')
    yield step('show-ref', '--head', '--heads')


def show_exclude(r):
    seed(r)
    r.setup('tag', 'release')
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/main')
    data = (b'refs/heads/main\nold refs/tags/release^{}\nrefs/heads/alias\nnew\trefs/tags/next^{}\n'
            b'other/name\nnew refs/tags/next\ninvalid\nrefs/heads/topic')
    yield step('show-ref', '--exclude-existing', data=data)
    yield step('show-ref', '--excl=refs/tags/', data=data)
    yield step('show-ref', '--exclude-existing=refs/heads/', data=data)
    yield step('show-ref', '--exclude-existing', data=b'x refs/tags/next\0tail\nx\x0crefs/tags/new\n')
    # The second record starts at the input buffer boundary, not at a newline.
    yield step('show-ref', '--exclude-existing=refs/', data=b'x' * 1023 + b' refs/tags/new^{}\n')


def display_flags(r):
    seed(r)
    r.setup('tag', '-m', 'release', 'release')
    r.setup('branch', 'topic')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/topic')
    r.setup('symbolic-ref', 'refs/tags/link', 'refs/heads/alias')
    fmt = '--format=%(refname)|%(flag)|%(*flag)|%(symref)|%(objectname)'
    yield step('for-each-ref', '--include-root-refs', fmt)
    r.setup('pack-refs', '--all')
    r.setup('tag', 'loose')
    yield step('refs', 'list', '--sort=flag', '--include-root-refs', fmt)
    yield step('branch', '--list', '--sort=-flag', fmt)
    yield step('tag', '-l', '--sort=*flag', fmt)
    yield step('for-each-ref', '--shell', '--omit-empty', '--format=%(flag)')
    # A loose update shadows the packed value for both the branch and its aliases.
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('update-ref', 'refs/heads/topic', 'HEAD')
    yield step('for-each-ref', '--include-root-refs', fmt)
    yield step('for-each-ref', '--sort=flag', '--format=%(if)%(flag)%(then)%(refname)%(end)', '--omit-empty')
    r.setup('pack-refs', '--all', '--no-prune')
    yield step('refs', 'list', fmt)
    r.setup('pack-refs', '--all')
    yield step('for-each-ref', '--format=%(flag:short):%(refname)', 'refs/tags/link')


def list_format_errors(r):
    seed(r)
    r.setup('tag', 'one')
    for cmd in (('for-each-ref',), ('refs', 'list'), ('branch', '--list'), ('tag', '--list')):
        yield step(*cmd, '--format=prefix%(refname)tail%(missing', 'absent')
        yield step(*cmd, '--format=%%(literal')
        yield step(*cmd, '--format=%%%(missing')
        yield step(*cmd, '--format=%(unknown)%(unfinished')
        yield step(*cmd, '--sort=bad', '--format=%(unfinished')
    yield step('for-each-ref', '--format=%(unfinished', '--no-format')
    yield step('refs', 'list', '--format=%(unfinished', '--format=%(refname)')
    yield step('refs', 'list', '--start-after=a', '--sort=bad', '--format=%(unfinished')
    yield step('for-each-ref', '--shell', '--format=%(*raw)%(unfinished')
    yield step('for-each-ref', '--python', '--sort=bad', '--format=%(raw)')
    yield step('for-each-ref', '--shell', '--perl', '--format=%(unknown)')


def list_counts(r):
    seed(r)
    for tag in ('one', 'two', 'three'):
        r.setup('tag', tag)
    fmt = '--format=%(refname)'
    for value in ('+2', '0x2', ' 03', '08', '1k', '0M', '2g', '2147483648', '-2147483649', '-1', '-2G', '', 'x'):
        yield step('for-each-ref', fmt, '--count=' + value)
    yield step('refs', 'list', fmt, '--count', '-1', '--no-count')
    yield step('refs', 'list', fmt, '--count=-1', '--count=1')
    yield step('for-each-ref', fmt, '--count=bad', '--count=1')
    yield step('for-each-ref', fmt, '--count=-1', '--format=%(unknown)')
    yield step('for-each-ref', fmt, '--count=1', '--no-count', '--sort=-refname')
    yield step('refs', 'list', '--count')
    yield step('refs', 'list', '-h')
    yield step('for-each-ref', '--count=-1', '-h')
    yield step('for-each-ref', '--sort=bad', '--help-all')


def list_scan_order(r):
    seed(r)
    r.setup('branch', 'Zed')
    r.setup('branch', 'apple')
    r.setup('tag', 'banana')
    r.setup('tag', 'Zed')
    fmt = '--format=%(refname)'
    for cmd in (('for-each-ref',), ('refs', 'list')):
        for options in (('--ignore-case',), ('--no-sort', '--ignore-case'),
                        ('--no-sort', '--ignore-case', '--count=1'),
                        ('--no-sort', '--ignore-case', '--sort=refname'),
                        ('--no-sort', '--sort=refname:short', '--count=2'),
                        ('--no-sort', '--sort=refname:lstrip=2'),
                        ('--sort=refname:lstrip=2',), ('--no-sort', '--sort=-refname'),
                        ('--no-sort', '--sort=refname:lstrip=2', '--merged=HEAD'),
                        ('--no-sort', '--sort=refname:lstrip=2', '--contains=HEAD')):
            yield step(*cmd, fmt, *options)
        yield step(*cmd, '--no-sort', '--sort=refname:short', '--format=%(refname) %(ahead-behind:HEAD)')
        yield step(*cmd, '--ignore-case', '--no-sort', fmt, 'REFS/HEADS/*')


def list_scan_patterns(r):
    seed(r)
    r.setup('branch', 'team/work')
    r.setup('branch', 'team/workshop')
    r.setup('branch', 'team/other')
    r.setup('tag', 'team/work')
    r.setup('config', 'branch.team/work.remote', '.')
    r.setup('config', 'branch.team/work.merge', 'refs/heads/main')
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/heads/team/link', 'refs/heads/main')
    fmt = '--format=%(refname) %(refname:short) %(symref:short) %(upstream:short) %(HEAD)'
    for patterns in [('refs/heads/team/work',), ('refs/heads/team',), ('refs/heads/team/',),
                     ('refs/heads/team/w*', 'refs/heads/team/l?nk'), ('refs/heads/team/[lo]*',),
                     (r'refs/heads/team/\work',), ('refs/heads/team/work*', 'refs/heads/team/work'),
                     ('refs/tags/team', 'refs/heads/team/link'), ('refs/heads/ma', 'refs/heads/main'),
                     ('refs/heads/*/work',), ('refs/heads/main',), ('refs/heads/**',)]:
        yield step('for-each-ref', fmt, *patterns)
    for data in [b'refs/heads/team/work\0ignored\n', b'refs/heads/team/link\0x\r\nrefs/heads/main',
                 b'refs/heads/team/*\r\nrefs/heads/team/other\n', b'refs/tags/*\0\n', b'\0x\n']:
        yield step('refs', 'list', fmt, '--stdin', data=data)
    yield step('for-each-ref', fmt, '--ignore-case', 'REFS/HEADS/TEAM/W*')
    yield step('for-each-ref', fmt, '--include-root-refs', 'HEAD', 'refs/heads/team/work')
    counts = '--format=%(refname) %(upstream:track) %(upstream:trackshort) %(push:track)'
    yield step('for-each-ref', counts, 'refs/heads/team/work')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    yield step('refs', 'list', counts, 'refs/heads/team/*')
    r.setup('config', 'branch.team/work.merge', 'refs/heads/team/link')
    yield step('for-each-ref', counts, 'refs/heads/team/work')
    r.setup('config', 'branch.team/work.merge', 'refs/heads/missing')
    yield step('refs', 'list', counts, 'refs/heads/team/work')


def list_scan_collisions(r):
    seed(r)
    r.setup('branch', 'Team')
    r.setup('branch', 'inner')
    r.setup('tag', 'team')
    r.setup('tag', 'INNER')
    fmt = '--format=%(refname) %(refname:short) %(symref:short)'
    # Let the host filesystem decide which loose spellings alias one another.
    # Packed names compare bytewise, including targets of loose symbolic refs.
    for state in ('loose', 'packed', 'symbolic'):
        if state == 'packed':
            r.setup('pack-refs', '--all')
        elif state == 'symbolic':
            r.setup('symbolic-ref', 'refs/tags/team', 'refs/heads/main')
        yield step('for-each-ref', fmt)
        yield step('for-each-ref', fmt, 'refs/heads/Team')
        yield step('refs', 'list', '--ignore-case', fmt, 'refs/heads/*')
        yield step('for-each-ref', '--sort=refname:short', fmt, 'refs/tags/*', 'refs/heads/*')
        yield step('-c', 'core.ignoreCase=false', 'for-each-ref', fmt)
        yield step('-c', 'core.warnAmbiguousRefs=false', 'for-each-ref', fmt)


def list_scan_warnings(r):
    seed(r)
    r.setup('branch', 'a')
    r.setup('branch', 't/x')
    r.setup('tag', 'z')
    fmt = '--format=%(refname)'
    yield step('for-each-ref', fmt, '--count=1')
    if (r.cwd / '.git/reftable').is_dir():
        return
    broken = [r.write('.git/refs/' + name, b'invalid\n') for name in ('heads/0', 'heads/b', 'heads/u', 'tags/a', 'tags/zz')]
    for options in [('--count=1',), ('--count=2', '--exclude=refs/heads/a'), ('--count=1', '--sort=refname'),
                    ('--count=1', '--no-sort', '--sort=refname'), ('--count=1', '--ignore-case'),
                    ('--count=1', '--no-sort', '--ignore-case'), ('--count=1', '--points-at=HEAD'),
                    ('--count=1', '--merged=HEAD'), ('--count=1', '--contains=HEAD'),
                    ('--count=1', '--include-root-refs'), ('--include-root-refs', 'refs/heads/a'),
                    ('--ignore-case', 'REFS/HEADS/A'), ('--start-after=refs/heads/u',),
                    ('--start-after=refs/heads/main', '--count=1'), ('refs/heads/a', 'refs/tags/z*'),
                    ('refs/heads/*x', 'refs/tags', '--count=1')]:
        yield step('for-each-ref', fmt, *options)
    yield step('refs', 'list', '--count=1', '--omit-empty', '--format=%(symref)')
    yield step('refs', 'list', '--count=1', '--format=%(ahead-behind:HEAD)')
    for path in broken:
        path.unlink()


def list_option_resets(r):
    seed(r)
    r.setup('tag', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', 'tip')
    fmt = '--format=%(refname)'
    after = '--start-after=refs/heads/main'
    for cmd in (('for-each-ref',), ('refs', 'list')):
        yield step(*cmd, fmt, after, '--no-start-after', 'refs/heads')
        yield step(*cmd, fmt, after, '--no-sort', '--sort=-refname')
        yield step(*cmd, fmt, after, '--no-sort', '--sort=refname', '--sort=flag')
        yield step(*cmd, fmt, after, '--sort=bad', '--no-sort')
        yield step(*cmd, fmt, after, '--stdin', data=b'refs/tags\n')
        yield step(*cmd, fmt, after, '--no-start-after', '--stdin', data=b'refs/tags\n')
        yield step(*cmd, fmt, '--points-at=base', '--no-points-at')
        yield step(*cmd, fmt, '--points-at=base', '--no-points-at', '--points-at=tip')
        yield step(*cmd, fmt, '--contains=tip', '--points-at=base', '--no-points-at')
        yield step(*cmd, fmt, '--points-at=absent', '--no-points-at')
        yield step(*cmd, fmt, '-ss')
        yield step(*cmd, fmt, '-sp')
        yield step(*cmd, fmt, '-sp', '--no-perl')
        yield step(*cmd, fmt, '-')
    yield step('for-each-ref', '--color=ALWAYS', '--format=%(color:red)%(refname)')
    for arg in ('--color=bad', '--format', '--sort', '--start-after', '--exclude', '--points-at',
                '--no-format=x', '--shell=x', '--no-color=x', '--no-count=1', '--no-points-at=x', '--stdin=x'):
        yield step('refs', 'list', arg)


def format_conditions(r):
    seed(r)
    r.setup('tag', 'one')
    for cmd in (('for-each-ref',), ('refs', 'list'), ('branch', '--list'), ('tag', '-l')):
        yield step(*cmd, '--format=%(if)%(then)', 'absent')
        yield step(*cmd, '--format=%(then)', 'absent')
        yield step(*cmd, '--format=%(if:invalid)', 'absent')
        yield step(*cmd, '--format=%(if)%(then)%(else)%(else)%(end)')
        yield step(*cmd, '--format=%(*if)%(HEAD)%(*then)current%(*else)other%(*end)')
    for fmt in ('%(then)', '%(else)', '%(end)', '%(if)', '%(if)%(end)', '%(if)%(else)',
                '%(if)%(then)%(then)', '%(if)%(then)%(else)%(then)', '%(then)%(unknown)',
                '%(align:3)%(then)%(end)', '%(if)%(then)%(align:3)%(else)%(end)%(end)'):
        yield step('for-each-ref', '--format=' + fmt)
    for value in ('%09%0a%0d ', '%0c', '%00', 'x'):
        yield step('for-each-ref', '--shell', '--format=%(if:)' + value + '%(then)yes%(else)no%(end)')


def format_alignment(r):
    seed(r)
    for spec in ('align', 'align:', 'align:width=', 'align:bad', 'align:position=bad', 'align:right',
                 'align:width=-1', 'align:width=4294967296'):
        yield step('for-each-ref', '--format=%(' + spec + ')x%(end)', 'absent')
    yield step('refs', 'list', '--format=%(align:4)', 'absent')
    yield step('branch', '--list', '--format=%(align:4)')
    for spec in ('align:width=+5', '*align: 5,right', 'align:0', 'align:10,position=middle,width=6'):
        yield step('for-each-ref', '--format=before%00%(' + spec + ')a%00b%(end)%00after')
    yield step('refs', 'list', '--shell', '--format=%(align:7,right)%(if)%(HEAD)%(then)x%00y%(end)%(end)')
    yield step('for-each-ref', '--color=always', '--format=%(align:10)%(color:red)xx%(color:reset)%(end)|')
    yield step('for-each-ref', '--color=always', '--format=%(*color:red)%(align:5)a%0ab%(end)|')


def display_referents(r):
    seed(r)
    r.setup('branch', 'dest')
    r.setup('tag', 'dest')
    r.setup('symbolic-ref', 'refs/heads/middle', 'refs/heads/dest')
    r.setup('symbolic-ref', 'refs/heads/chain', 'refs/heads/middle')
    r.setup('symbolic-ref', 'refs/heads/tagged', 'refs/tags/dest')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/heads/chain')
    r.setup('symbolic-ref', 'refs/tags/link', 'refs/heads/chain')
    fmt = '--format=%(refname):%(symref):%(symref:short):%(symref:lstrip=2):%(objectname)'
    yield step('for-each-ref', '--sort=symref', fmt)
    yield step('refs', 'list', '--sort=-symref', fmt, 'refs/heads/chain', 'refs/tags/link')
    yield step('branch', '--list', 'chain', 'tagged')
    yield step('branch', '--list', fmt)
    yield step('branch', '-r')
    yield step('branch', '-rv')
    yield step('branch', '-a')
    yield step('tag', '-l', fmt)
    yield step('symbolic-ref', '--no-recurse', 'refs/heads/chain')
    yield step('symbolic-ref', 'refs/heads/chain')
    r.setup('pack-refs', '--all')
    yield step('for-each-ref', fmt, 'refs/heads/chain')
    yield step('branch', '-r')
    yield step('branch', '-v', '--list', 'chain')
    # The tag wins non-strict disambiguation; its colliding branch does not.
    yield step('-c', 'core.warnAmbiguousRefs=false', 'branch', '--list', 'chain', 'tagged')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'for-each-ref', fmt)
    r.setup('symbolic-ref', 'refs/heads/middle', 'refs/heads/main')
    yield step('branch', '--list', 'chain')
    yield step('tag', '-l', fmt, 'link')
    yield step('for-each-ref', '--sort=symref:short', fmt)


def display_worktree_alias(r):
    seed(r)
    r.setup('branch', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('worktree', 'add', '-q', '../linked', 'other')
    r.setup('symbolic-ref', 'refs/worktree/private', 'refs/heads/main')
    r.setup('-C', '../linked', 'symbolic-ref', 'refs/worktree/private', 'refs/heads/other')
    r.setup('symbolic-ref', 'refs/heads/via', 'refs/worktree/private')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/via')
    fmt = '--format=%(refname):%(symref):%(objectname)'
    # Both listings visit the same shared links, but their private hop differs.
    for prefix in ((), ('-C', '../linked')):
        yield step(*prefix, 'for-each-ref', fmt, 'refs/heads/alias', 'refs/heads/via')
        yield step(*prefix, 'branch', '--list', 'alias')
        yield step(*prefix, 'symbolic-ref', '--no-recurse', 'refs/heads/alias')
        yield step(*prefix, 'symbolic-ref', 'refs/heads/alias')
    r.setup('pack-refs', '--all')
    yield step('-C', '../linked', 'for-each-ref', fmt, 'refs/heads/alias')
    yield step('for-each-ref', fmt, 'refs/heads/alias')


def dangling_fields(r):
    seed(r)
    r.setup('branch', 'child')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/missing')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.child.merge', 'refs/heads/link')
    fields = '--format=%(upstream)|%(upstream:short)|%(upstream:track)|%(upstream:remoteref)'
    yield step('branch')
    yield step('branch', '-vv')
    yield step('branch', '-vv', '--list', 'main')
    yield step('for-each-ref', fields, 'refs/heads/main')
    yield step('for-each-ref', '--sort=upstream', fields, 'refs/heads')
    yield step('for-each-ref', '--format=%(push:remotename)', 'refs/heads/child')
    yield step('refs', 'list', '--format=%(upstream:remotename)', 'refs/heads/child')
    yield step('for-each-ref', '--start-after=refs/heads/child', fields)
    yield step('-c', 'remote...fetch=refs/heads/link:refs/heads/link', 'branch', '-vv')
    r.setup('branch', 'missing')
    yield step('branch', '-vv')
    yield step('for-each-ref', fields, 'refs/heads/child')


def cyclic_fields(r):
    seed(r)
    r.setup('branch', 'child')
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/loop')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.absent.remote', '.')
    r.setup('config', 'branch.absent.merge', 'loop')
    yield step('branch')
    yield step('for-each-ref', '--format=%(refname)')
    for merge in ('loop', 'refs/heads/loop'):
        r.setup('config', 'branch.child.merge', merge)
        yield step('branch', '-vv')
        yield step('branch', '--list', '-vv', 'main')
        yield step('for-each-ref', '--format=%(upstream:track)', 'refs/heads/main')
        yield step('for-each-ref', '--format=%(upstream)|%(upstream:track)|%(upstream:trackshort)')
        yield step('branch', '--forked=main')
        yield step('branch', '--forked=main', 'main')
        yield step('branch', '--dry-run', '--delete-merged=*')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/loop')
    yield step('branch', '-vv')


def dangling_forks(r):
    seed(r)
    r.setup('branch', 'child')
    r.setup('branch', 'twin')
    r.setup('branch', '--track', 'eligible', 'main')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/missing')
    for name in ('child', 'twin', 'absent'):
        r.setup('config', f'branch.{name}.remote', '.')
        r.setup('config', f'branch.{name}.merge', 'refs/heads/link')
    yield step('branch', '-vv', '--forked=l*')
    yield step('branch', '--forked=main', 'child')
    yield step('branch', '--forked=main', 'eligible')
    yield step('branch', '--forked=main')
    yield step('branch', '--dry-run', '--delete-merged=main', 'eligible')
    yield step('branch', '--delete-merged=*')
    yield step('show-ref', '--heads')
    yield step('config', '--get-regexp', '^branch\\.')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/link')
    yield step('branch', '-vv')


def dangling_precedence(r):
    seed(r)
    r.setup('branch', 'child')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.child.merge', 'base')
    r.setup('symbolic-ref', 'refs/heads/base', 'refs/heads/missing')
    r.setup('tag', 'base')
    r.setup('pack-refs', '--all')
    for opts in ((), ('-c', 'core.warnAmbiguousRefs=false')):
        yield step(*opts, 'for-each-ref', '--format=%(upstream):%(upstream:trackshort)', 'refs/heads/child')
        yield step(*opts, 'branch', '-vv', '--list', 'child')
        yield step(*opts, 'branch', '--forked=refs/tags/*')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/base')
    yield step('branch', '-vv')


def multi_upstream(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'child')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/missing')
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/loop')
    r.setup('config', 'branch.child.remote', '.')
    for merge in ('refs/heads/base', 'refs/heads/link', 'loop', 'refs/heads/link'):
        r.setup('config', '--add', 'branch.child.merge', merge)
    r.setup('pack-refs', '--all')


def repair_upstreams(r):
    r.setup('branch', 'missing')
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/main')


def multi_fields(r):
    multi_upstream(r)
    fields = '--format=%(upstream)|%(upstream:remoteref)|%(upstream:track)|%(push:remotename)'
    yield step('branch', '-vv')
    yield step('branch', '-vv', '--list', 'main')
    yield step('for-each-ref', '--sort=upstream', fields, 'refs/heads')
    yield step('refs', 'list', '--format=%(push:remotename)', 'refs/heads/child')
    yield step('for-each-ref', '--format=%(refname)', 'refs/heads/child')
    yield step('-c', 'branch.child.merge=loop', 'branch', '-vv', '--list', 'child')
    yield step('-c', 'remote...fetch=refs/heads/link:refs/heads/main', 'branch', '-vv')
    yield step('-c', 'remote...fetch=refs/heads/base:refs/heads/main', 'branch', '-vv')
    yield step('-c', 'branch.child.remote=origin', 'branch', '-vv')
    r.setup('tag', 'loop')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'branch', '-vv')
    repair_upstreams(r)
    yield step('for-each-ref', fields, 'refs/heads/child')


def multi_forks(r):
    multi_upstream(r)
    yield step('branch', '--forked=base')
    yield step('branch', '-vv', '--forked=base')
    yield step('branch', '--forked=main', 'main')
    yield step('branch', '--forked=child@{u}', 'main')
    yield step('branch', '--forked=child@{u}', '--forked=child@{u}', '-vv', 'child')
    yield step('branch', '--dry-run', '--delete-merged=child@{u}', 'main')
    yield step('branch', '--dry-run', '--delete-merged=*')
    yield step('check-ref-format', '--branch', 'child@{u}')
    yield step('branch', 'child@{u}')
    yield step('branch', '-D', 'child@{u}', 'child@{u}')
    repair_upstreams(r)
    yield step('branch', '-vv')


def multi_delete(r):
    multi_upstream(r)
    yield step('branch', '-d', 'child')
    yield step('branch', '-d', 'child', 'child')
    yield step('branch', '-d', 'absent')
    yield step('branch', '-d', 'child@{u}', 'child')
    yield step('config', '--get-all', 'branch.child.merge')
    yield step('branch', '-d', 'child')
    yield step('config', '--get-all', 'branch.child.merge')
    repair_upstreams(r)
    yield step('branch', '-vv')


def cyclic_delete(r):
    seed(r)
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/loop')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/missing')
    for name, merge in (('short', 'loop'), ('full', 'refs/heads/loop'),
                        ('other', 'link'), ('direct', 'refs/heads/link')):
        r.setup('branch', name)
        r.setup('config', f'branch.{name}.remote', '.')
        r.setup('config', f'branch.{name}.merge', merge)
    r.setup('pack-refs', '--all')
    yield step('branch', '-d', 'short', 'full')
    yield step('branch', '-qd', 'other', 'direct')
    # The fallback still requires ancestry, even with a second usable merge.
    ahead = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'ahead').strip().decode()
    r.setup('branch', 'ahead', ahead)
    r.setup('branch', 'saved', ahead)
    r.setup('config', 'branch.ahead.remote', '.')
    r.setup('config', 'branch.ahead.merge', 'refs/heads/loop')
    r.setup('config', '--add', 'branch.ahead.merge', 'refs/heads/saved')
    yield step('branch', '-d', 'ahead')
    yield step('show-ref', '--verify', 'refs/heads/ahead')
    yield step('branch', '-D', 'ahead')
    yield step('branch', '-vv')
    yield step('config', '--get-regexp', '^branch\\.')
    repair_upstreams(r)
    yield step('branch', '-vv')


def display_alias_depth(r):
    seed(r)
    target = 'refs/heads/main'
    for i in range(1, 5):
        alias = f'refs/heads/link-{i}'
        r.setup('symbolic-ref', alias, target)
        target = alias
    fmt = '--format=%(refname):%(symref):%(symref:short)'
    yield step('for-each-ref', fmt, 'refs/heads/link-*')
    yield step('branch', '--list', 'link-*')
    yield step('symbolic-ref', '--no-recurse', target)
    yield step('symbolic-ref', target)
    yield step('for-each-ref', '--start-after=refs/heads/link-2', fmt, 'refs/heads/link-*')
    r.setup('pack-refs', '--all')
    yield step('for-each-ref', '--count=1', '--sort=-refname', fmt, 'refs/heads/link-*')
    yield step('branch', '--list', 'link-4')
    r.setup('symbolic-ref', 'HEAD', 'refs/heads/link-1')
    yield step('for-each-ref', '--include-root-refs', fmt + ':%(HEAD)')
    yield step('symbolic-ref', '--no-recurse', 'HEAD')
    yield step('branch', '--show-current')


def ref_formats(r):
    seed(r)
    r.write('.mailmap', b'Canonical <mapped@example.org> <test@example.org>\n')
    r.setup('tag', '-a', 'release', '-m', "It's ready!\nNext line\n\nBody")
    yield step('for-each-ref', '--stdin', '--format=%(refname)', data=b'refs/tags\r\nrefs/heads/main')
    yield step('refs', 'list', '--format=ignored', '--no-format', 'refs/heads')
    yield step('refs', 'list', '--shell', '--format=%(if)%(tag)%(then)%(subject)%(else)%(refname)%(end):%(body)')
    yield step('branch', '--list', '--format=%(authorname:mailmap) %(authoremail:trim,mailmap,localpart) %(authoremail)')
    yield step('tag', '-l', '--format=%(taggeremail:mailmap) %(subject:sanitize) %(contents:lines=3)')
    yield step('for-each-ref', '--format=%(committeremail:trim,)')
    yield step('refs', 'list', '--format=%(refname:track)')
    yield step('for-each-ref', '--format=%(authordate:format-local:%Y) %(committerdate:default)')
    r.setup('remote', 'add', 'publish', '.')
    r.setup('config', 'remote.publish.push', 'refs/heads/*:refs/heads/topic/*')
    r.setup('config', 'branch.main.pushRemote', 'publish')
    r.setup('update-ref', 'refs/remotes/publish/topic/main', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'ahead')
    yield step('for-each-ref', '--format=%(push:short) %(push:nobracket,track) %(push:trackshort)', 'refs/heads/main')


def ref_colours(r):
    seed(r)
    fmt = '--format=%(color:green)%(refname:short)'
    yield step('refs', 'list', '--color', fmt)
    yield step('-c', 'color.ui=always', 'for-each-ref', fmt)
    yield step('for-each-ref', '--color=always', '--shell', fmt)
    yield step('for-each-ref', '--color', '--no-color', fmt)
    yield step('branch', '--color', '--list', fmt + '%(color:reset)')
    for atom in ('color:bad', 'color:', 'HEAD:foo', 'subject:foo'):
        yield step('for-each-ref', '--no-color', '--format=%(' + atom + ')')


def base_sort(r):
    seed(r)
    r.setup('branch', 'early')
    r.setup('tag', 'root')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'twin')
    r.setup('tag', '-a', 'tip', '-m', 'tip')
    fmt = '--format=%(refname:short)'
    # The first equal tip wins before sorting, not after applying --count.
    yield step('for-each-ref', '--sort=is-base:HEAD', fmt, 'refs/heads')
    yield step('refs', 'list', '--sort=-is-base:HEAD', '--count=1', fmt, 'refs/heads')
    yield step('for-each-ref', '--sort=-refname', '--sort=is-base:HEAD~',
               fmt + '|%(is-base:HEAD~)|%(is-base:HEAD)', 'refs/heads')
    yield step('for-each-ref', '--sort=-is-base:HEAD', fmt + '|%(*is-base:HEAD)', 'refs/heads/t*')
    yield step('tag', '-l', '--sort=-is-base:HEAD', fmt + '|%(is-base:HEAD)')
    yield step('branch', '--sort=-is-base:HEAD', fmt + '|%(is-base:HEAD)')
    yield step('for-each-ref', '--sort=is-base:missing', fmt, 'refs/absent')
    yield step('for-each-ref', fmt + '%(is-base:missing)', 'refs/absent')
    yield step('tag', '-l', '--sort=is-base')
    yield step('branch', '--sort=is-base:missing')
    yield step('for-each-ref', '--sort=is-base:missing', '--no-sort', fmt)
    yield step('for-each-ref', '--sort=*ahead-behind:HEAD', fmt + '|%(*ahead-behind:HEAD)')
    yield step('tag', '-l', '--sort=-*ahead-behind:HEAD', fmt + '|%(*ahead-behind:HEAD)')
    yield step('branch', fmt + '|%(*ahead-behind:HEAD)')
    yield step('for-each-ref', '--sort=is-base:HEAD^{tree}')
    yield step('refs', 'list', '--sort=ahead-behind:HEAD^{tree}')
    r.setup('tag', '-am', 'tree', 'treetag', 'HEAD^{tree}')
    yield step('for-each-ref', '--sort=is-base:treetag')
    yield step('tag', '-d', '--sort=ahead-behind:treetag', 'root')
    yield step('show-ref', '--verify', 'refs/tags/root')


def sort_validation(r):
    seed(r)
    for cmd in [('for-each-ref',), ('refs', 'list'), ('tag', '-l'), ('branch',)]:
        yield step(*cmd, '--sort=first', '--sort=second')
        yield step(*cmd, '--sort=first', '--format=%(other)')
        yield step(*cmd, '--sort=is-base:absent', '--format=%(is-base:other)')
        yield step(*cmd, '--sort=is-base:absent', '--sort=ahead-behind:other')
        yield step(*cmd, '--sort=first', '--no-sort', '--format=%(refname)')


def version_sort(r):
    seed(r)
    for name in ('v1', 'v1-rc', 'v1-post', 'v2', 'v10'):
        r.setup('tag', name)
    modern = ('-c', 'versionsort.suffix=-post')
    legacy = ('-c', 'versionsort.prereleasesuffix=-rc')
    missing = ('-c', 'versionsort.suffix')
    order = '--sort=v:refname'
    fmt = '--format=%(refname:short)'
    yield step(*modern, *legacy, 'tag', '-l', order)
    yield step(*modern, *missing, *legacy, 'tag', '-l', order)
    yield step(*missing, *missing, 'refs', 'list', order, fmt)
    yield step(*modern, '-c', 'versionsort.prereleasesuffix', 'for-each-ref', order, fmt)
    # A singleton, an equal key and an unused tiebreaker never consult suffixes.
    yield step(*missing, 'tag', '-l', order, 'v1')
    yield step(*missing, 'tag', '-l', '--sort=version:objecttype')
    yield step(*missing, 'for-each-ref', order, '--sort=refname', fmt)
    for name, data in [('a', b'foo\0z'), ('z', b'foo\0a')]:
        oid = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
        r.setup('update-ref', 'refs/blobs/' + name, oid)
    for field in ('raw', 'v:raw', '-version:raw', 'version:raw:size'):
        yield step(*missing, 'for-each-ref', '--sort=' + field, fmt, 'refs/blobs')


def numeric_sort(r):
    seed(r)
    r.setup('tag', 'a-root')
    r.setup('tag', '-a', 'z-tag', '-m', 'annotation')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', 'middle')
    fmt = '--format=%(refname:short)|%(numparent)|%(*numparent)'
    for order in ('numparent', '-numparent', '*numparent', '-*numparent'):
        yield step('tag', '-l', '--sort=' + order, fmt)
        yield step('for-each-ref', '--sort=-refname', '--sort=' + order, fmt, 'refs/tags')
    # A version sort uses the displayed weekday, not the numeric timestamp.
    for name, stamp in [('monday', 1704067200), ('friday', 1704412800)]:
        r.env['GIT_COMMITTER_DATE'] = f'{stamp} +0000'
        r.setup('commit', '--allow-empty', '-qm', name)
        r.setup('branch', 'date-' + name)
    for order in ('committerdate', 'v:committerdate', 'committerdate:short'):
        yield step('for-each-ref', '--sort=' + order, '--format=%(refname:short)', 'refs/heads/date-*')


def ref_expansions(r):
    seed(r)
    r.setup('tag', '-a', 'v1', '-m', 'First\n\nKey:   one\n continuation\nOther: two')
    yield step('for-each-ref', '--format=%(trailers)', 'refs/tags/v1')
    r.setup('commit', '--allow-empty', '-qm', 'Next')
    r.setup('tag', 'v1-rc1')
    r.setup('tag', 'v1-post1')
    yield step('refs', 'list', '--format=%(trailers:key=Key,unfold,valueonly)%(contents:trailers:separator=%x2C,key_value_separator==)', 'refs/tags/v1')
    yield step('for-each-ref', '--format=%(trailers:key)')
    yield step('log', '-1', '--format=%(trailers:unknown)')
    yield step('for-each-ref', '--shell', '--format=%(align:14,middle)%(align:width=6,right)\u754ce\u0301%(end)%(refname:short)%(end)', 'refs/heads')
    yield step('tag', '-l', '--format=%(refname) %(ahead-behind:HEAD) %(ahead-behind:v1)')
    yield step('branch', '--format=%(describe:match=v*,abbrev=12) %(describe:tags,exclude=*-post*)')
    yield step('refs', 'list', '--format=%(objectsize:disk) %(deltabase) %(*objectsize:disk) %(*deltabase)', 'refs/tags/v1')
    yield step('for-each-ref', '--format=%(authordate:raw-local) %(authordate:rfc2822-local) %(authordate:iso-strict-local)', 'refs/heads')
    yield step('-c', 'versionsort.suffix=-rc', '-c', 'versionsort.suffix=', '-c', 'versionsort.suffix=-post', 'tag', '-l', '--sort=version:refname')
    yield step('-c', 'tag.sort=-refname', 'tag', '-l', '--no-sort')
    r.setup('remote', 'add', 'publish', '.')
    r.setup('config', 'branch.main.pushRemote', 'publish')
    r.setup('config', 'remote.publish.push', 'refs/heads/*:refs/heads/topic/*')
    yield step('for-each-ref', '--format=%(push:remotename) %(push:remoteref)', 'refs/heads')
    r.setup('branch', 'implicit')
    r.setup('config', 'remote.publish.push', 'refs/heads/implicit:short')
    yield step('refs', 'list', '--format=%(push:remotename)|%(push:remoteref)', 'refs/heads/implicit')


def ref_languages(r):
    seed(r)
    r.setup('tag', '-a', 'Zoo', '-m', "It's $[text]\\n!\n\nBody")
    r.setup('tag', 'apple')
    for language in ('--perl', '--python', '--tcl'):
        yield step('for-each-ref', language, '--format=%(contents)', 'refs/tags/Zoo')
    yield step('refs', 'list', '--perl', '--format=%(raw)', 'refs/tags/Zoo')
    yield step('refs', 'list', '--tcl', '--format=%(raw)')
    yield step('for-each-ref', '--shell', '--python')
    yield step('for-each-ref', '--ignore-case', '--format=%(refname)', 'REFS/TAGS')
    yield step('for-each-ref', '--ignore-case', '--format=%(refname)', 'REFS/TAGS/*')
    yield step('for-each-ref', '--count=1', '--omit-empty', '--sort=refname', '--format=%(tag)', 'refs/heads', 'refs/tags')
    yield step('tag', '--list', '-i', '--sort=refname', 'Z*', 'A*')
    yield step('tag', '--list', '--omit-empty', '--format=%(tag)')
    yield step('branch', '--list', '--ignore-case', '--omit-empty', '--format=%(refname)', 'MA*')


def branch_display_options(r):
    seed(r)
    r.setup('branch', '--track', 'side', 'main')
    r.setup('config', 'core.abbrev', '11')
    for n in ('+6', '-2', ' 8', '010', '0', '3', '100', '4294967296', '9999999999999999999999',
              '', '2k', '0x8', '+', '8 ', 'bad'):
        yield step('branch', '-v', '--abbrev=' + n)
    for args in [('--no-abbrev', '--abbrev'), ('--abbrev=6', '--no-abbrev'),
                 ('--abbrev=6', '--format=%(objectname:short)'), ('--no-verbose',),
                 ('--no-verbose', '--verbose'), ('--no-verbose', '--column=never'),
                 ('--format=%(unknown)', '--no-format'), ('--no-format', '--format=%(refname)'),
                 ('--format=%(refname)', '--no-format', '--no-verbose')]:
        yield step('branch', '-vv', *args)
    for value in ('ALWAYS', 'Auto', 'nEvEr', '', 'true', 'bad'):
        yield step('branch', '--color=' + value)
    yield step('branch', '--color=Always', '--no-color')
    yield step('branch', '--quiet', '--no-quiet', '--no-force', '--no-create-reflog')


def branch_detached_only(r):
    r.setup('config', 'core.ignorecase', 'false')
    seed(r)
    r.setup('switch', '--detach')
    r.setup('branch', '-D', 'main')
    (r.root / '.git/worktrees/incomplete/gitdir').mkdir(parents=True)
    yield step('branch', '--list')


def branch_filter_resets(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    r.setup('pack-refs', '--all')
    for args in [('--with=HEAD',), ('--without=HEAD',), ('--with', 'base'), ('--without', 'HEAD', 'b*'),
                 ('--with', '-D'), ('--without', '--list'), ('--with=',), ('--with',),
                 ('--no-with',), ('--no-without',), ('--no-forked',), ('--no-points-at',),
                 ('--points-at=base', '--no-points-at'), ('--points-at=base', '--no-points-at', '--points-at=HEAD'),
                 ('--contains=HEAD', '--no-list'), ('--points-at=HEAD', '--no-list', 'main'),
                 ('--no-contains=HEAD', '--no-points-at'), ('--points-at=bad', '--no-points-at')]:
        yield step('branch', *args)
    for args in [('--no-show-current',), ('--list', '--no-list'), ('--points-at=base', '--no-points-at'),
                 ('--points-at=bad', '--no-points-at'), ('--with=HEAD', '--no-list'), ('--without=bad',),
                 ('--sort=bad', '--format=%(unknown)'), ('--list', '--no-show-current', 'b*')]:
        yield step('branch', '--show-current', *args)
    yield step('show-ref', '--branches')


def branch_switch_values(r):
    seed(r)
    for option in ('verbose', 'quiet', 'list', 'show-current', 'ignore-case', 'omit-empty', 'force', 'create-reflog'):
        for prefix in ('--', '--no-'):
            yield step('branch', prefix + option + '=1')
    for option in ('all', 'remotes', 'no-abbrev', 'no-color', 'no-column', 'no-format', 'no-sort',
                   'no-points-at', 'no-track', 'no-with', 'no-without'):
        yield step('branch', '--' + option + '=x')


def branch_prefixes(r):
    seed(r)
    r.setup('branch', 'other')
    r.setup('branch', '--track', 'topic', 'main')
    r.setup('update-ref', 'refs/remotes/team/tip', 'HEAD')
    for args in [('--sho',), ('--li', '--sor=-refname', '--form=%(refname)'),
                 ('--rem', '--verb', '--abb=5'), ('--al', '--colo=always', '--colu=row'),
                 ('--cont', 'HEAD', '--ig', 'TO*'), ('--no-cont=HEAD',), ('--mer', 'HEAD'),
                 ('--no-mer=HEAD',), ('--with', 'HEAD'), ('--witho', 'HEAD'), ('--fork=main',),
                 ('--po', 'HEAD', '--no-po', '--li'), ('--form=x', '--no-form'),
                 ('--sor=bad', '--no-so'), ('--sh', '--no-sh'), ('--ve', '--no-v'),
                 ('--no-colu', '--no-colo'), ('--tra=inherit', '--no-t'), ('--no-re',),
                 ('--no-de', '--no-mov', '--no-cop', '--no-dr'), ('--no-ed', '--no-uns', '--no-set-upstream-t')]:
        yield step('branch', *args)


def branch_ambiguous(r):
    seed(r)
    r.setup('branch', 'side')
    for opt in ('del', 'd', 'de=side', 'c', 'co', 'col', 'a', 'm', 'fo', 'for', 're', 'w', 's', 'set-up',
                'no', 'no-', 'no-c', 'no-co', 'no-f', 'no-d', 'no-m', 'no-se', 'no-s', 'no-w', 'no-rem',
                'no-delete-m', 'no-fo', 'no-no-merged', 'unknown'):
        yield step('branch', '--' + opt, '-D', 'side')
    yield step('show-ref', '--verify', 'refs/heads/side')
    for opt in ('delete=x', 'mo=x', 'cop=x', 'no-li=x', 'no-tr=x', 'no-colu=x', 'no-p=x', 'v=x', 'no-u=x',
                'form', 'sor', 'fork', 'delete-m', 'set-upstream-t', 'tra=bad'):
        yield step('branch', '--' + opt)
    for opt in ('-mov', '-lis', '-delete', '-quiet', '-no-list', '-abbrev', '-Z', '-co', '-format=x'):
        yield step('branch', opt)


def branch_prefix_values(r):
    seed(r)
    r.setup('branch', 'side')
    for value in ('--mov', '--del', '--fo', '--unknown', '-D', '--', '--end-of-options'):
        yield step('branch', '--li', '--form', value)
    for marker in ('--', '--end-of-options'):
        yield step('branch', '--li', marker, '--del', '--mov', 'side')
    yield step('branch', '--tra=bad', '--fo')
    yield step('branch', '-tD', '--mov', 'side')
    yield step('branch', '--tra=direct', 'tracked', 'main')
    yield step('branch', '-quside', 'tracked')
    yield step('branch', '-qu', 'main', 'tracked')
    yield step('branch', '--set-upstream-t=side', 'tracked')
    yield step('branch', '--uns', 'tracked')
    yield step('branch', '--cre', '--no-cre', 'created')
    yield step('branch', '--cop', 'side', 'copied')
    yield step('branch', '--mov', 'copied', 'moved')
    yield step('branch', '--qui', '--no-qu', '--delete', 'moved')
    yield step('branch', '--dr', '--delete-m=main')
    yield step('branch', '--li', '--form=%(refname) %(upstream)')
    yield step('show-ref', '--verify', 'refs/heads/side')


def branch_action_resets(r):
    seed(r)
    r.setup('branch', '--track', 'side', 'main')
    for args in [('-d', '--no-delete'), ('-m', '--no-move'), ('-c', '--no-copy'),
                 ('--edit-description', '--no-edit-description'), ('--unset-upstream', '--no-unset-upstream'),
                 ('-u', 'missing', '--no-set-upstream-to'), ('--dry-run', '--no-dry-run'),
                 ('--recurse-submodules', '--no-recurse-submodules'), ('-d', '--no-del', 'side'),
                 ('--list', '--no-list', 'created'), ('--show-current', '--no-show-current', 'other'),
                 ('--delete', '--no-delete', '-m', 'other', 'moved'), ('-C', '--no-copy', 'moved', 'created'),
                 ('-M', '--no-move', 'created', 'moved'), ('-D', '--no-delete', 'moved'),
                 ('--unset-upstream', '--no-unset-upstream', '-l', 'side'), ('-d', '-l', '--no-list', 'side')]:
        yield step('branch', *args)
    yield step('branch', '--format=%(refname) %(upstream)')


def branch_display_actions(r):
    seed(r)
    for args in [('--sort=missing', 'side'), ('--format=%(unknown)', 'second'), ('--color=auto', 'third'),
                 ('--abbrev=5', '--omit-empty', 'fourth'), ('-a', 'side'), ('-r', 'side'), ('-avd', 'side'),
                 ('--points-at=HEAD', '--no-points-at', 'extra'), ('--no-points-at', '-d', 'extra'),
                 ('--points-at=HEAD', '--no-points-at', '-d', 'fourth'), ('--format', '-D', '-d', 'third'),
                 ('--sort=missing', '-d', 'second'), ('-di', 'side')]:
        yield step('branch', *args)
    yield step('show-ref', '--branches')


def branch_action_validation(r):
    seed(r)
    r.setup('branch', 'side')
    for bad in ('--points-at=missing', '--contains=missing', '--no-merged=missing', '--color=bad',
                '--abbrev=bad', '--column=row,bad', '--track=bad'):
        yield step('branch', '-D', bad, '--no-points-at', 'side')
        yield step('branch', bad, '--unknown', '-D', 'side')
    yield step('branch', '-D', '--points-at=HEAD', '--no-list', 'side')
    yield step('branch', '-d', '--no-delete', '--show-current', '--list')
    yield step('show-ref', '--verify', 'refs/heads/side')


def branch_force_resets(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'target')
    yield step('branch', '--forc', '--no-forc', 'side', 'HEAD')
    yield step('show-ref', '--verify', 'refs/heads/side')
    yield step('branch', '-f', '--no-force', '-m', 'side', 'target')
    yield step('branch', '-C', '--no-force', 'side', 'target')
    yield step('show-ref', '--verify', 'refs/heads/target')
    yield step('branch', '--no-force', '-M', 'target', 'side')
    yield step('branch', '-D', '--no-forc', 'side')
    yield step('branch', '--li')


def branch_tracking_switches(r):
    seed(r)
    r.setup('branch', '--track', 'side', 'main')
    r.setup('pack-refs', '--all')
    # Everything after -t is its mode, even if it spells a forced deletion.
    for arg in ('-tD', '-qtd', '-tM', '-tC', '-tf', '-t=direct', '-tinvalid', '--track=', '--track=bad'):
        yield step('branch', arg, 'side')
    yield step('show-ref', '--verify', 'refs/heads/side')
    yield step('config', '--get-regexp', '^branch\\.side\\.')
    yield step('branch', '-tdirect', 'direct', 'main')
    yield step('branch', '-qtinherit', 'child', 'side')
    yield step('branch', '--list', '--format=%(refname) %(upstream)')
    for arg in ('-t', '-tdirect', '-tinherit', '-f', '--force', '--create-reflog', '--set-upstream'):
        yield step('branch', arg)
    yield step('branch', '--list', '-ft', 'side')
    yield step('branch', '--list', '--force', 'side')
    yield step('branch', '--list', '--create-reflog', 'side')
    yield step('branch', '--set-upstream', 'origin/main')
    yield step('branch', '-u')
    yield step('branch', '--set-upstream-to')


def branch_action_errors(r):
    seed(r)
    r.setup('branch', '--track', 'side', 'main')
    for args in [('--list', '-d', 'side'), ('-Dl', 'side'), ('-ld', 'side'), ('--show-current', '-D', 'side'),
                 ('--show-current', '--list'), ('-l', '--show-current'), ('--show-current', '--contains=HEAD'),
                 ('--points-at=HEAD', '-m', 'side', 'new'), ('--merged=HEAD', '-c', 'side', 'new'),
                 ('--forked=main', '--delete', 'side'), ('-mc', 'side', 'new'), ('-D', '-M', 'side'),
                 ('--unset-upstream', '-d', 'side'), ('--unset-upstream', '-u', 'main', 'side'),
                 ('--edit-description', '--copy', 'side', 'new'), ('--delete-merged=*', '--dry-run', '-d', 'side'),
                 ('-m', 'one', 'two', 'three'), ('-C', 'one', 'two', 'three'), ('one', 'two', 'three'),
                 ('--edit-description', 'one', 'two'), ('--dry-run', '-m'), ('--dry-run', '-d')]:
        yield step('branch', *args)
    yield step('branch', '--show-current', 'side')
    yield step('branch', '--show-current', '--show-current')
    yield step('branch', '--list', '--list', 'side')
    yield step('branch', '--list', '--format=%(refname) %(upstream)')
    yield step('show-ref', '--verify', 'refs/heads/side')


def branch_option_boundaries(r):
    seed(r)
    r.setup('branch', 'side')
    for marker in ('--', '--end-of-options'):
        yield step('branch', '--list', marker, '-d', 'side')
        yield step('branch', '-l', marker, '--move', '--delete', 'main')
    for arg in ('-D', '-mt', '--delete', '--set-upstream-to', '--dry-run'):
        yield step('branch', '--format', arg)
    for arg in ('--contains', '--no-merged', '--points-at', '--sort'):
        yield step('branch', arg, '-D')
    yield step('branch', '--list', '-h')
    yield step('branch', '-lh')
    yield step('branch', '--list', '--no-remotes')
    yield step('branch', '--list', '--no-all')
    yield step('show-ref', '--verify', 'refs/heads/side')


def branch_options(r):
    seed(r)
    yield step('branch', '--quiet', 'side', 'HEAD')
    yield step('branch', '--track', 'tracked', 'main')
    yield step('branch', '--no-track', 'plain', 'main')
    yield step('branch', '--set-upstream', 'origin/main')
    yield step('branch', '--contains=main', 'main')
    yield step('branch', '--no-merged=main', 'main')
    yield step('branch', '--contains=main', '-m', 'new')
    yield step('branch', '--list', '-d', 'side')
    r.setup('remote', 'add', 'origin', '.')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('branch', '--set-upstream-to=origin/main', 'main')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    yield step('branch', '-r', '-d', 'origin/HEAD')
    yield step('branch', '-r', '-D', '@{upstream}')
    yield step('branch', '-d', '-r', 'origin/missing')
    yield step('branch', '-r', '-D', '@{-1}')
    yield step('tag', '-m', 'release', '--trailer', 'Key=one', '--trailer=Key=two', 'release')
    yield step('tag', '--list', '--format=%(trailers)', 'release')


def branches(r):
    seed(r)
    yield step('branch', 'side')
    yield step('branch', '--no-track', 'nested/branch', 'HEAD')
    yield step('branch', '-f', 'side', 'nested/branch')
    r.setup('pack-refs', '--all')
    yield step('branch', '-d', 'side')
    yield step('branch', '-D', 'nested/branch')


def lock_errors(r):
    seed(r)
    old = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'x/y')
    yield step('update-ref', 'refs/heads/main', 'HEAD', '0' * len(old))
    yield step('update-ref', 'refs/heads/main', 'HEAD', old)
    yield step('update-ref', 'refs/heads/absent', 'HEAD', old)
    for packed in (False, True):
        if packed:
            r.setup('pack-refs', '--all')
        yield step('update-ref', 'refs/heads/main/sub', 'HEAD')
        yield step('update-ref', 'refs/heads/x', 'HEAD')


def nested_branch(r):
    seed(r)
    yield step('branch', '-m')
    yield step('branch', '-c')
    yield step('branch', '-d')
    yield step('branch', '--create-reflog', 'm')
    yield step('branch', '-m', 'm', 'm/m')
    yield step('reflog', 'exists', 'refs/heads/m/m')
    yield step('branch', '-m', 'm/m', 'm')
    yield step('reflog', 'exists', 'refs/heads/m')
    yield step('branch', '--create-reflog', 'o/o')
    yield step('branch', 'o/p')
    yield step('branch', '-m', 'o/o', 'o')
    yield step('show-ref', '--verify', 'refs/heads/o/o', 'refs/heads/o/p')
    yield step('branch', '-d', 'o/p')
    yield step('branch', '-m', 'o/o', 'o')
    yield step('branch', '-m', 'main', 'main/child')
    yield step('show-ref', '--head')


def same_branch(r):
    seed(r)
    r.setup('symbolic-ref', 'refs/heads/topic', 'refs/heads/main')
    yield step('branch', '-m', 'topic', 'new-topic')
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '-M', 'main')
    r.setup('pack-refs', '--all')
    yield step('branch', '-M', 'main', 'main')
    yield step('branch', '-m', 'main')
    yield step('branch', '-C', 'main')
    yield step('reflog', 'show', 'HEAD')
    yield step('reflog', 'show', 'main')


def pack_configured(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('config', 'hook.observe.event', 'reference-transaction')
    r.setup('config', 'hook.observe.command', './observe')
    hook = r.write('observe', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\ntest "$1" != prepared\n')
    hook.chmod(0o755)
    yield step('refs', 'optimize', '--all')
    yield step('show-ref', '--head')


def pack_hooks(r, veto=None):
    seed(r)
    r.setup('branch', 'box/topic')
    r.setup('tag', '-m', 'annotated', 'release')
    r.setup('tag', 'light')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/main')
    script = b'''#!/bin/sh
cat >last
if test -e .git/packed-refs.lock; then kind=pack; else kind=prune; fi
{
    echo "$kind-$1"
    cat last
    for path in .git/packed-refs* .git/refs/heads/* .git/refs/heads/box/* .git/refs/tags/*
    do
        if test -f "$path"; then echo "$path"; fi
    done
} >>trace
'''
    if veto:
        script += b'test "$kind-$1" != ' + veto + b'\n'
    hook = r.write('.git/hooks/reference-transaction', script)
    hook.chmod(0o755)
    if not veto:
        yield step('pack-refs', '--auto')
        yield step('pack-refs', '--no-prune')
        yield step('pack-refs', '--include=refs/heads/*', '--exclude=refs/heads/main')
    yield step('pack-refs', '--all')
    if not veto:
        yield step('pack-refs', '--all')
    yield step('show-ref', '--head')


def relocation_veto(r, phase):
    seed(r)
    r.setup('config', 'branch.main.description', 'original')
    # Veto the HEAD transaction, not an earlier source deletion in the files backend.
    hook = r.write('.git/hooks/reference-transaction',
                   b'#!/bin/sh\necho "$1" >>trace\ncat >last\ncat last >>trace\n'
                   b'if grep -q " HEAD$" last; then test "$1" != ' + phase + b'; fi\n')
    hook.chmod(0o755)
    yield step('branch', '-m', 'main', 'moved')
    yield step('symbolic-ref', 'HEAD')
    yield step('show-ref', '--heads')
    yield step('config', '--get-regexp', '^branch[.]')


def replacement_hooks(r):
    seed(r)
    r.setup('branch', 'packed')
    r.setup('branch', 'shadow')
    r.setup('pack-refs', '--all')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', '-f', 'shadow')
    r.setup('branch', 'loose')
    r.setup('branch', 'copy')
    r.setup('symbolic-ref', 'refs/heads/dangling', 'refs/heads/unborn')
    for name in ('packed', 'shadow', 'loose', 'dangling', 'copy', 'fresh'):
        r.setup('branch', 'from-' + name)
    r.setup('config', 'hook.observe.event', 'reference-transaction')
    r.setup('config', 'hook.observe.command', './observe')
    hook = r.write('observe', b'''#!/bin/sh
while read old new ref; do
    case "$ref" in
        refs/heads/from-*) ;;
        *) echo "$1 $old $new $ref" >>trace ;;
    esac
done
''')
    hook.chmod(0o755)
    for name in ('packed', 'shadow', 'loose', 'dangling', 'copy', 'fresh'):
        yield step('branch', '-C' if name == 'copy' else '-M', 'from-' + name, name)
        yield step('reflog', 'show', '--format=%H:%gs', name)
    yield step('show-ref', '--heads')


def relocation_hooks(r):
    seed(r)
    hook = r.write('.git/hooks/reference-transaction',
                   b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\ntest "$1" != prepared\n')
    hook.chmod(0o755)
    yield step('branch', '-c', 'main', 'backup')
    hook.write_bytes(b'''#!/bin/sh
echo "$1" >>trace
cat >>trace
for f in .git/refs/heads/main .git/refs/heads/moved .git/logs/refs/heads/main .git/logs/refs/heads/moved
do
    if test -f "$f"; then echo "$f" >>trace; fi
done
''')
    yield step('branch', '-m', 'main', 'moved')


def branch_config_guards(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('config', 'branch.side.description', 'retain')
    for setting in ('branch.sort', 'branch.autoSetupMerge=ALWAYS', 'branch.autoSetupRebase=LOCAL',
                    'branch.autoSetupRebase', 'submodule.recurse=bad', 'submodule.propagateBranches=bad',
                    'color.branch=bad', 'color.ui=bad', 'color.branch.current', 'color.branch.remote=broken'):
        yield step('-c', setting, 'branch', '-d', 'side')
        yield step('-c', setting, 'branch', '--show-current')
    yield step('-c', 'branch.sort', 'branch', '--no-sort', '--list')
    yield step('-c', 'branch.sort=missing', 'branch', '--show-current')
    yield step('-c', 'branch.sort=missing', 'branch', 'created')
    yield step('-c', 'branch.sort=missing', 'branch', '-d', 'created')
    yield step('-c', 'branch.autoSetupMerge=bad', 'branch', '--no-track', 'new')
    yield step('-c', 'color.branch.local=broken', 'branch', '--no-color', '-m', 'side', 'moved')
    yield step('show-ref', '--verify', 'refs/heads/side')
    yield step('reflog', 'show', 'refs/heads/side')
    yield step('config', 'get', 'branch.side.description')


def ref_config_guards(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '--create-reflog', 'release')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/side')
    for args in [('update-ref', '-d', 'refs/tags/release'), ('symbolic-ref', '-d', 'refs/heads/alias'),
                 ('refs', 'delete', 'refs/heads/side'), ('refs', 'rename', 'refs/heads/side', 'refs/heads/moved'),
                 ('refs', 'create', 'refs/heads/new', 'HEAD'), ('refs', 'update', 'refs/heads/side', 'HEAD'),
                 ('tag', '-d', 'release'), ('pack-refs', '--all'), ('refs', 'optimize'),
                 ('show-ref',), ('for-each-ref',), ('refs', 'list'), ('refs', 'verify')]:
        yield step('-c', 'branch.autoSetupMerge=bad', *args)
        yield step('-c', 'branch.autoSetupRebase=bad', *args)
    yield step('-c', 'push.default=invalid', 'update-ref', '--stdin', data=b'delete refs/tags/release\n')
    yield step('-c', 'color.pager=bad', 'tag', '-d', 'release')
    yield step('-c', 'pager.color=bad', 'symbolic-ref', '-d', 'refs/heads/alias')
    yield step('-c', 'branch.autoSetupMerge=bad', 'refs', 'exists', 'refs/heads/side')
    yield step('-c', 'branch.autoSetupMerge=bad', 'check-ref-format', 'refs/heads/side')
    yield step('symbolic-ref', 'refs/heads/alias')
    yield step('reflog', 'show', 'refs/tags/release')
    yield step('show-ref')


def ref_config_order(r):
    seed(r)
    r.setup('tag', 'release')
    config = r.cwd / '.git/config'
    original = config.read_bytes()
    for text, command in [(b'[branch]\n sort\n sort = refname', 'branch'),
                          (b'[branch]\n autoSetupRebase = broken\n autoSetupRebase = never', 'tag'),
                          (b'[color "branch"]\n current = broken\n current = green', 'branch'),
                          (b'[submodule]\n recurse = broken', 'branch'),
                          (b'[submodule]\n propagateBranches = broken', 'branch'),
                          (b'[push]\n default = broken', 'show-ref')]:
        config.write_bytes(original + b'\n' + text + b'\n')
        # The no-argument query uses a projected config; an explicit option reads all keys.
        yield step(command)
        yield step(command, '--heads' if command == 'show-ref' else '--list')
        config.write_bytes(original)
    for command in ('branch', 'tag'):
        yield step('-c', 'branch.autoSetupMerge=bad', '-c', 'branch.autoSetupMerge=true', command, '--list')
        yield step('-c', 'branch.autoSetupRebase', '-c', 'column.ui=broken', command, '--list')
        yield step('-c', 'column.ui=broken', '-c', 'branch.autoSetupRebase', command, '--list')
        yield step('-c', 'color.ui=bad', '-c', 'color.ui=never', command, '--no-color')
    for value in ('always', 'inherit', 'simple', 'yes', 'OFF', '2', ''):
        yield step('-c', 'branch.autoSetupMerge=' + value, 'show-ref')
    yield step('-c', 'branch.autoSetupMerge', 'show-ref')
    yield step('-c', 'branch.autoSetupRebase=local', 'branch', '--track', 'topic', 'main')
    yield step('config', 'get', 'branch.topic.rebase')


def ref_config_colours(r):
    seed(r)
    r.setup('tag', 'release')
    r.setup('branch', 'side')
    fmt = '--format=%(color:red)%(refname)'
    for args in [('for-each-ref',), ('refs', 'list'), ('tag', '-l')]:
        for setting in ('color.ui=bad', 'color.ui=always', 'color.tag=bad', 'color.tag=always'):
            yield step('-c', setting, *args, fmt)
        yield step('-c', 'color.ui=never', *args, '--color', fmt)
        yield step('-c', 'color.ui=always', *args, '--no-color', fmt)
    yield step('-c', 'color.branch.reset=red', 'branch', '--color')
    yield step('-c', 'color.branch.unknown=broken', 'branch', '--color')
    yield step('-c', 'color.branch.current=blue', '-c', 'color.branch.local=bold yellow', 'branch', '--color')
    yield step('-c', 'color.branch=never', '-c', 'color.ui=always', 'branch')
    yield step('-c', 'color.ui=bad', 'tag', '-d', 'release')
    yield step('show-ref', '--verify', 'refs/tags/release')


def column_guards(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('config', 'branch.side.description', 'keep this')
    r.setup('tag', '--create-reflog', 'release')
    config = r.cwd / '.git/config'
    original = config.read_bytes()
    for command, name, ref in [('branch', 'side', 'refs/heads/side'), ('tag', 'release', 'refs/tags/release')]:
        key = 'column.' + command
        for setting in ('column.ui=bad', key, key + '=row,broken,dense'):
            yield step('-c', setting, command, '-d', name)
            yield step('-c', setting, command, '--no-column', '-l')
        yield step('-c', key + '=bad', command, '--column=always', 'new')
        yield step('-c', key + '=bad', command, '--unknown')
        config.write_bytes(original + b'\n[column]\n\tui = row,broken,dense\n\tui = never\n')
        yield step(command, '-d', name)
        config.write_bytes(original)
        yield step('show-ref', '--verify', ref)
        yield step('reflog', 'show', ref)
    yield step('config', 'get', 'branch.side.description')
    yield step('-c', 'column.tag=bad', 'branch', '--list')
    yield step('-c', 'column.branch=bad', 'tag', '--list')


def column_switches(r):
    seed(r)
    r.env['COLUMNS'] = '24'
    for command in ('branch', 'tag'):
        for name in ('a', 'bb', 'ccc', 'dd', 'ee', 'fff', 'gg', 'longest'):
            r.setup(command, name)
        for options in [('--column=row', '--column=dense'), ('--column=dense', '--column=row'),
                        ('--column=row', '--no-column', '--column'), ('--colu=row', '--column=nodense'),
                        ('--column=plain', '--column'), ('--column=never', '--column=column'),
                        ('--column=row,dense', '--column=never'), ('--column=auto', '--column=row'),
                        ('--column=row,wrong,dense',), ('--column=always,,  wrong  ', '--no-column'),
                        ('--column=row\tdense',), ('--no-column=always',)]:
            yield step(command, '--list', *options)
        conflict = '-v' if command == 'branch' else '-n0'
        yield step(command, '--list', '--column=row', '--no-column', conflict)
        yield step(command, '--list', '--no-column', '--column=plain', conflict)
        yield step('-c', 'column.ui=row', '-c', 'column.' + command + '=dense', command, '-l')
        yield step('-c', 'column.ui=always', command, '-l', conflict)
    yield step('branch', '--column=row', 'new')
    yield step('branch', '--column', '-v', '-D', 'new')
    yield step('branch', '--column=bad', '-D', 'new')
    yield step('branch', '--column', '--no-column', '-v', '-D', 'new')


def column_records(r):
    seed(r)
    r.env['COLUMNS'] = '24'
    for command in ('tag', 'branch'):
        for name in ('a', 'bb', 'ccc', 'longest'):
            r.setup(command, name)
        for suffix in ('%00hidden', '%0aX', '%0d', '%0d%0aX', '%0a', '%00X%0aY%00Z'):
            yield step(command, '-l', '--column=row', '--format=%(refname:strip=2)' + suffix)
        yield step(command, '-l', '--column=plain', '--format=%(refname:strip=2)%00hidden')
        yield step(command, '-l', '--no-column', '--format=%(refname:strip=2)%00visible')


def tag_filter_order(r):
    seed(r)
    r.setup('tag', '--create-reflog', 'keep')
    for args in [('-d', '--points-at=missing'), ('-v', '--merged=missing'),
                 ('--contains=missing', '--help-all'), ('--no-merged=missing', '--unknown'),
                 ('--without=missing', '-l', '-d'), ('--with=missing', '-f'),
                 ('-d', '--contains=HEAD^{tree}'), ('--no-merged=HEAD^{tree}', '-v'),
                 ('--points-at=missing', '--no-points-at', '-d'),
                 ('--points-at=missing', '--no-points-at', '-f'),
                 ('--points-at=HEAD', '--no-points-at', '--merged=HEAD', '-d'),
                 ('--sort=bad', '--contains=missing'), ('--contains=missing', '--color=bad'),
                 ('--color=bad', '--contains=missing'), ('--color=bad', '--help-all'),
                 ('-d', '--color=bad', '--no-color'), ('-v', '--color=bad'),
                 ('-l', '--points-at=HEAD', '--no-points-at'),
                 ('--contains=HEAD', '--points-at=HEAD', '--no-points-at')]:
        yield step('tag', *args, 'keep')
    yield step('show-ref', '--verify', 'refs/tags/keep')
    yield step('reflog', 'show', 'refs/tags/keep')


def tag_sort_actions(r):
    seed(r)
    r.setup('tag', '--create-reflog', 'keep')
    for key in ('missing', 'version:missing', 'refname:strip=x', 'refname:rstrip=2147483648',
                'symref:lstrip=', 'ahead-behind:missing', 'is-base:missing'):
        yield step('tag', '-d', '--sort=' + key, 'keep')
    for args in [('-v', 'keep'), ('new',), ('-n-2',), ('-l', '-a'), ('--column', '-n'),
                 ('--no-sort', '-l'), ('--contains=HEAD', '-d', 'keep')]:
        yield step('tag', '--sort=bad', *args)
    yield step('-c', 'tag.sort=bad', 'tag', '-d', 'keep')
    yield step('-c', 'tag.sort', 'tag', '--no-sort', '-d', 'keep')
    yield step('-c', 'tag.sort=bad', 'tag', '--no-sort', '--create-reflog', 'reset')
    yield step('tag', '--sort=bad', '--no-sort', '-d', 'reset')
    yield step('tag', '--sort=version:refname', 'v2')
    yield step('tag', '--sort=is-base:HEAD', 'v10')
    yield step('-c', 'tag.sort=-version:refname', 'tag', '-l', 'v*')
    yield step('-c', 'tag.sort=-version:refname', 'tag', '--no-sort', '-l', 'v*')
    yield step('show-ref', '--verify', 'refs/tags/keep')


def tag_sort_values(r):
    seed(r)
    r.setup('tag', '--create-reflog', 'keep')
    for key in ('objectname:short=0', 'tree:short=x', 'objectname:short=4294967296',
                'contents:lines=4294967296', 'contents:lines=-0', 'describe:abbrev=bad,tags',
                'describe:abbrev=-1', 'describe:abbrev=', 'describe:tags=bad',
                'describe:match=', 'describe:exclude='):
        yield step('tag', '--sort=' + key, '-d', 'keep')
    yield step('show-ref', '--verify', 'refs/tags/keep')
    yield step('tag', '--sort=describe:tags,match=v*,abbrev=8', 'v1')
    yield step('tag', '-l', '--format=%(objectname:short=+8) %(tree:short= 8) %(contents:lines=+1)')
    yield step('tag', '--sort=contents:lines=+2', '-d', 'v1')
    config = r.cwd / '.git/config'
    original = config.read_bytes()
    config.write_bytes(original + b'\n[tag]\n\tsort\n\tsort = refname\n')
    yield step('tag', '--no-sort', '-d', 'keep')
    config.write_bytes(original)
    yield step('reflog', 'show', 'refs/tags/keep')


def tag_display_actions(r):
    seed(r)
    yield step('tag', '--points-at=HEAD', '--no-points-at', '--create-reflog', 'reset')
    yield step('tag', '--format=%(unknown)', 'formatted')
    yield step('tag', '--omit-empty', 'empty')
    yield step('tag', '--ignore-case', 'Mixed')
    yield step('tag', '--color=always', '--no-color', 'colored')
    yield step('tag', '-l', '--format=%(refname) %(objectname)')
    yield step('tag', '-d', '--ignore-case', 'mixed')
    yield step('tag', '-d', '--no-color', '-i', 'Mixed')
    yield step('tag', '--no-points-at', '-d', 'reset')
    yield step('tag', '-d', '--format=%(unknown)', 'formatted')
    yield step('tag', '-d', '--omit-empty', '--sort=-refname', 'colored', 'empty')
    yield step('tag', '-l')


def strip_fields(r):
    seed(r)
    r.setup('branch', 'same')
    r.setup('tag', 'same')
    r.setup('tag', 'box/item')
    r.setup('symbolic-ref', 'refs/tags/alias', 'refs/heads/same')
    for cmd in [('for-each-ref',), ('tag', '-l')]:
        for arg in ('strip=+2', 'lstrip= 2', 'rstrip=-2', 'strip=-0', 'strip=bad', 'rstrip=2147483648'):
            yield step(*cmd, '--format=%(refname:' + arg + ')')
        yield step(*cmd, '--format=%(refname:strip=bad)', 'not-present')
    yield step('tag', '--points-at=HEAD', '--sort=-refname', '--format=%(refname) %(symref) %(objectname)')
    yield step('tag', '-l', '--sort=refname:short', '--format=%(refname:short) %(symref:short)')
    yield step('tag', '-l', '--color=always', '--format=%(color:red)%(refname:strip=2)%(color:reset)')
    yield step('tag', '--no-color', '-l', '--format=%(color:red)%(refname:strip=2)%(color:reset)')


def tag_modes(r):
    seed(r)
    r.setup('tag', '--create-reflog', 'keep')
    for args in [('-ld',), ('-dl',), ('-dv',), ('-vl',), ('--li', '--del'),
                 ('--verify', '-d'), ('-l', '--list', '-d'), ('--delete', '-d', '--list'),
                 ('-dn0',), ('-vd',), ('-df',), ('-ad',), ('-d', '-m', 'message'),
                 ('-d', '-Fmissing', '--no-file'), ('-d', '--column=bad'),
                 ('-d', '--contains=HEAD'), ('-d', '--without=HEAD'),
                 ('-d', '--points-at=HEAD'), ('-d', '--merged=HEAD'), ('-v', '--no-merged=HEAD'),
                 ('-d', '--merged=HEAD', '--contains=HEAD'), ('-v', '--points-at=HEAD', '-n'),
                 ('-lf',), ('-l', '--local-user=key', '--no-sign')]:
        yield step('tag', *args, 'keep')
    yield step('show-ref', '--verify', 'refs/tags/keep')
    yield step('reflog', 'show', 'refs/tags/keep')
    yield step('tag', '-ll')
    yield step('tag', '-vv')
    yield step('tag', '-dd')
    yield step('tag', '-dd', 'keep')


def tag_display_switches(r):
    seed(r)
    r.setup('tag', 'light')
    r.setup('tag', '-m', 'one\ntwo\nthree', 'Release')
    for count in ('', '0', '+2', '0x2', '02', '1k', '08', '0M', '2g', '-1', '-2',
                  '2147483648', '-2147483649', '=2', 'l', 'bad'):
        yield step('tag', '-lin' + count, 'rel*')
    for args in [('-il', 'REL*'), ('--li', '--ig', '--for=%(refname)', 'rel*'),
                 ('-l', '--format=x', '--no-form', '--sor=-refname'),
                 ('-l', '--no-so', '--colu=never', '--colo=never'),
                 ('--po=HEAD', '--no-po', '-l'), ('--witH',), ('--with=HEAD',), ('--witho=HEAD',),
                 ('-l', '--no-m=HEAD'), ('-l', '--create-reflog', '--cleanup=bad'),
                 ('-n0', '--column'), ('-n1', '--column=auto'), ('-n2', '--no-column'),
                 ('-ln-2', '--format=%(refname)'), ('-l', '--end-of-options', '-n'),
                 ('-l', '-h'), ('-l', '--help-all')]:
        yield step('tag', *args)


def tag_option_errors(r):
    seed(r)
    for option in ('--l', '--co', '--no-c', '--m', '--s', '--w', '--no-fo', '--no-list',
                   '--no-message', '--no-with', '--no-delete', '--invalid', '-x', '-list',
                   '--list=x', '--no-annotate=x', '--no-points-at=x', '--no-color=x',
                   '-m', '-F', '-u', '--mes', '--file', '--format', '--sort', '--cleanup', '--trailer'):
        yield step('tag', '-l', option)
    yield step('tag', '-m', 'one', '-F', '-', 'both', data=b'two\n')
    yield step('tag', 'new', 'HEAD', 'extra')
    yield step('tag', 'new', 'missing')
    yield step('tag', '--cleanup=bad', 'new')
    yield step('tag', '-afm=message', 'first')
    yield step('tag', '--ann', '--mes=second', '--cre', 'second')
    yield step('tag', '--file=missing', '--no-file', '--no-annotate', 'light')
    yield step('tag', '-l', '--format=%(refname) %(objecttype) %(subject)')


def tag_lines(r):
    seed(r)
    r.setup('tag', 'light')
    r.setup('tag', '-m', 'a\nb\n\nc', 'path/name')
    r.setup('tag', '-m', 'long', 'very-very-very-long')
    yield step('tag', '-n')
    yield step('tag', '-n4')
    yield step('tag', '-l', 'p*')
    yield step('tag', '-l', 'path')
    yield step('tag', '-n2', '*/*')
    yield step('tag', '-n2', '--sort=-refname', 'p*')
    yield step('tag', '-n', '--contains=HEAD', '--sort=refname')
    yield step('tag', '-l', '--format=%(refname)', 'path')
    yield step('tag', '--points-at')
    yield step('tag', '--points-at', 'HEAD')
    yield step('tag', '--contains', 'HEAD')
    yield step('tag', '--sort=-refname', '--format=%(refname:short)')


def invalid_tags(r):
    seed(r)
    yield step('tag', 'HEAD')
    yield step('tag', '-m', 'invalid', 'HEAD')
    yield step('tag', '--', '-bad')
    yield step('tag', 'invalid..tag')
    yield step('tag', '-d')
    for option in ('--contains', '--no-contains', '--merged', '--no-merged', '--points-at'):
        yield step('tag', option, 'missing')
    yield step('show-ref')


def relocate_settings(r):
    seed(r)
    r.setup('branch', 'team.topic')
    r.setup('config', 'branch.team.topic.remote', '.')
    r.setup('config', 'branch.team.topic.merge', 'refs/heads/main')
    r.setup('config', '--add', 'branch.team.topic.merge', 'refs/heads/other')
    r.setup('config', 'branch.team.topic.description', 'original')
    r.setup('config', 'branch.team.topic.extra.description', 'unrelated')
    r.setup('config', 'branch.backup.description', 'existing')
    r.setup('worktree', 'add', '-q', '../linked', 'team.topic')
    yield step('branch', '-c', 'team.topic', 'backup')
    yield step('config', '--get-all', 'branch.backup.description')
    yield step('branch', '-m', 'team.topic', 'team.next')
    yield step('-C', '../linked', 'symbolic-ref', 'HEAD')
    yield step('config', '--get-all', 'branch.team.next.merge')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('branch', '-M', 'backup', 'team.topic')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('show-ref', '--heads')


def relocate_destinations(r):
    seed(r)
    r.setup('branch', 'source')
    r.setup('config', 'branch.source.description', 'keep')
    r.setup('branch', 'same')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'different')
    r.setup('pack-refs', '--all')
    for target in ('same', 'different'):
        yield step('branch', '-C', 'source', target)
        yield step('reflog', 'show', '--format=%H:%gs', target)
    r.setup('symbolic-ref', 'refs/heads/mid', 'refs/heads/unborn')
    for mode, target in [('-c', 'copied'), ('-m', 'moved')]:
        r.setup('symbolic-ref', 'refs/heads/' + target, 'refs/heads/mid')
        yield step('branch', mode, 'source', target)
        yield step('symbolic-ref', '--no-recurse', '-q', 'refs/heads/' + target)
        yield step('symbolic-ref', '--no-recurse', 'refs/heads/mid')
        yield step('reflog', 'show', '--format=%H:%gs', target)
    r.setup('symbolic-ref', '-d', 'refs/heads/mid')
    yield step('branch', '-M', 'moved', 'same')
    yield step('show-ref', '--branches')
    yield step('config', '--get-regexp', '^branch[.]')


def relocate(r):
    seed(r)
    r.setup('config', 'branch.main.description', 'preserve me')
    r.setup('config', 'other.key', 'after')
    yield step('branch', '-c', 'copied')
    yield step('branch', '-m', 'renamed')
    yield step('rev-parse', 'renamed@{1}')
    r.setup('pack-refs', '--all')
    yield step('branch', '-m', 'copied', 'nested/name')
    yield step('branch', '-C', 'renamed', 'nested/name')
    yield step('branch', '-M', 'renamed', 'nested/name')
    yield step('reflog', 'show', 'HEAD')
    yield step('reflog', 'show', 'nested/name')


def signatures(r):
    seed(r)
    r.write('sign', b'''#!/bin/sh
case "$1" in
--status-fd=2)
    test "$2" = -bsau || exit 1
    echo "$3" >>keys
    cat >>payloads
    echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
    echo '-----BEGIN PGP SIGNATURE-----'
    echo 'fixture'
    echo '-----END PGP SIGNATURE-----';;
--keyid-format=long)
    cat >>verified
    echo '[GNUPG:] NEWSIG'
    echo '[GNUPG:] GOODSIG ABC Test <test@example.org>'
    echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC';;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.program', './sign')
    r.setup('config', 'user.signingKey', 'selected')
    yield step('tag', '-s', '-m', 'signed', 'one')
    yield step('tag', '-u', 'override', '-m', 'signed again', 'two')
    yield step('tag', '-v', 'one')
    r.setup('tag', '-m', 'unsigned', 'three')
    yield step('tag', '-v', 'three')
    yield step('-c', 'gpg.program=~/repo/sign', 'tag', '-s', '-m', 'home', 'home-signed')


def mixed_verification(r):
    yield from signatures(r)
    r.write('reject', b'#!/bin/sh\ncat >/dev/null\nexit 1\n').chmod(0o755)
    # Unsigned payloads bypass buffered output. A new verifier flushes it.
    for cmd in ('verify-tag', 'tag'):
        yield step(cmd, '-v', 'one', 'three')
        yield step(cmd, '-v', 'one', 'two', 'three')
        yield step(cmd, '-v', 'one', 'three', 'two', 'three')
        yield step(cmd, '-v', 'three', 'one', 'missing', 'three')
        yield step(cmd, '-v', '--format=%(tag)%09%(type)', 'one', 'three', 'two', 'three')
        yield step('-c', 'gpg.program=./reject', cmd, '-v', 'one', 'three')
        yield step('-c', 'gpg.program=./reject', cmd, '-v', '--format=%(tag)', 'one', 'three')
    yield step('verify-tag', '--raw', '-v', 'one', 'HEAD', 'three')
    yield step('verify-tag', '--format=', '-v', 'one', 'three')
    yield step('verify-tag', '--format=%(tag)', 'one', 'three')
    r.write('message', b'x' * 17000 + b'\n')
    yield step('tag', '-s', '-F', 'message', 'large')
    yield step('verify-tag', '-v', 'large', 'three')
    yield step('tag', '-v', 'large', 'large', 'three')


def verification_options(r):
    yield from signatures(r)
    yield step('verify-tag', '-vv', 'one', '--no-v', 'three')
    yield step('verify-tag', 'one', '--verb', '--ra', '--no-r', 'three')
    yield step('verify-tag', '--for', '%(tag)', 'one', '--no-f', '-v', 'three')
    yield step('verify-tag', '--f=%(missing)', '--format=%(tag)', 'one')
    yield step('verify-tag', '--format=%(missing)', '--no-format', 'one')
    yield step('verify-tag', '--format', '--verbose', 'one')
    yield step('verify-tag', '--format')
    yield step('verify-tag', '--no-format=x', 'one')
    yield step('verify-commit', '--format=x', 'HEAD')
    for cmd in ('verify-tag', 'verify-commit'):
        yield step(cmd)
        yield step(cmd, '--no')
        yield step(cmd, '--raw=on', 'HEAD')
        yield step(cmd, '--no-verbose=off', 'HEAD')
        yield step(cmd, '-verbose', 'HEAD')
        yield step(cmd, '-vx', 'HEAD')
        yield step(cmd, '--end-of-options', '-v')
        yield step(cmd, '--', '--raw')
        yield step(cmd, '-')
        yield step(cmd, '-vv', '--no-verb', '--r', '--no-raw', 'HEAD')


def verified_tags(r):
    yield from signatures(r)
    yield step('tag', '-s', '-m', '-----BEGIN PGP MESSAGE-----\nexample\n-----END PGP MESSAGE-----', 'embedded')
    yield step('tag', '-v', '--format=%(tag)%09%(objectname) %(type) %(object)', 'one', 'embedded')
    yield step('verify-tag', '--format=%(tag) %(objecttype)', 'two', 'embedded')
    yield step('tag', '-n9', 'one', 'embedded')
    yield step('tag', '-l', '--column=row')
    yield step('-c', 'column.ui=dense', '-c', 'column.tag=row', 'tag', '-l')
    yield step('tag', '--contains', '--no-contains')


def log_signature_fields(r):
    seed(r)
    raw = r.setup('cat-file', 'commit', 'HEAD')

    def signed(kind):
        armor = b'-----BEGIN ' + kind + b' SIGNATURE-----\n fixture\n -----END ' + kind + b' SIGNATURE-----'
        data = raw.replace(b'\n\n', b'\ngpgsig ' + armor + b'\n\n', 1)
        return r.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=data).strip().decode()

    fmt = '--format=%G?%n%GK%n%GS%n%GF%n%GP'
    r.write('verify', b'''#!/bin/sh
cat >/dev/null
echo '[GNUPG:] NEWSIG'
echo '[GNUPG:] GOODSIG ABC First'
echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC'
echo '[GNUPG:] NEWSIG'
echo '[GNUPG:] GOODSIG DEF Second'
echo '[GNUPG:] VALIDSIG DEF 2023-11-14 1700000000 0 4 0 1 10 00 DEF'
''').chmod(0o755)
    r.setup('config', 'gpg.program', './verify')
    yield step('log', '-1', fmt, signed(b'PGP'))
    r.write('allowed', b'')
    r.write('verify', b'''#!/bin/sh
case "$2" in
find-principals) echo 'principal with spaces';;
verify)
    cat >/dev/null
    test ! -f bad || { echo 'Signature verification failed' >&2; exit 1; }
    echo 'Good "git" signature for principal with spaces with ED25519 key SHA256:fixture';;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.ssh.program', './verify')
    r.setup('config', 'gpg.ssh.allowedSignersFile', 'allowed')
    ssh = signed(b'SSH')
    yield step('log', '-1', fmt, ssh)
    r.setup('tag', 'signed', ssh)
    yield step('refs', 'list', '--format=%(signature:grade) %(signature:signer) %(signature:key)', 'refs/tags/signed')
    yield step('-c', 'gpg.minTrustLevel=ultimate', 'log', '-1', '--format=%G?%n%GT%n%GS', ssh)
    r.write('bad', b'')
    yield step('log', '-1', fmt, ssh)
    yield step('verify-commit', ssh)


def ssh_signatures(r):
    seed(r)
    r.write('allowed', b'test@example.org ssh-ed25519 fixture\n')
    r.write('sign-ssh', b'''#!/bin/sh
test "$1" = -Y || exit 1
case "$2" in
sign)
    test "$3" = -n && test "$4" = git && test "$5" = -f || exit 1
    cat "$7" >>payloads
    echo '-----BEGIN SSH SIGNATURE-----' >"$7.sig"
    echo fixture >>"$7.sig"
    echo '-----END SSH SIGNATURE-----' >>"$7.sig";;
find-principals) echo test@example.org;;
verify)
    cat >>verified
    echo 'Good "git" signature for test@example.org with ED25519 key SHA256:fixture';;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.format', 'ssh')
    r.setup('config', 'gpg.ssh.program', './sign-ssh')
    r.setup('config', 'gpg.ssh.allowedSignersFile', 'allowed')
    r.setup('config', 'user.signingKey', 'key-file')
    yield step('tag', '-s', '-m', 'signed', 'ssh')
    yield step('tag', '-v', 'ssh')


def x509(r):
    seed(r)
    r.write('sm', b'''#!/bin/sh
case "$1" in
--status-fd=2)
    test "$2" = -bsau && test "$3" = selected || exit 1
    cat >>payloads
    echo '[GNUPG:] SIG_CREATED D 1 10 00 1700000000 ABC' >&2
    echo '-----BEGIN SIGNED MESSAGE-----'
    echo 'fixture'
    echo '-----END SIGNED MESSAGE-----';;
--status-fd=1)
    test "$2" = --verify || exit 1
    cat >>verified
    echo '[GNUPG:] NEWSIG'
    echo '[GNUPG:] GOODSIG ABC Test <test@example.org>'
    echo '[GNUPG:] VALIDSIG ABC 2023-11-14 1700000000 0 4 0 1 10 00 ABC';;
*) exit 1;;
esac
''').chmod(0o755)
    r.setup('config', 'gpg.format', 'x509')
    r.setup('config', 'gpg.x509.program', './sm')
    r.setup('config', 'user.signingKey', 'selected')
    yield step('tag', '-s', '-m', 'signed', 'cert')
    yield step('tag', '-v', 'cert')
    yield step('commit', '-S', '-m', 'signed commit', '--allow-empty')


def config_selectors(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('branch', 'base-extra')
    r.setup('checkout', '-qb', 'previous', '--track', 'base')
    r.setup('checkout', '-q', 'main')
    r.setup('config', 'push.default', 'upstream')
    yield step('branch', '-u', 'base', 'HEAD')
    yield step('branch', '-u', 'main', '@{p}')
    yield step('branch', '-u', 'previous', '@{-01}@{U}-extra')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('branch', '--unset-upstream', 'main@{push}-extra')
    yield step('branch', '--unset-upstream', '@{-+1}@{u}')
    yield step('branch', '--unset-upstream', 'HEAD')
    yield step('config', '--get-regexp', '^branch[.]')
    r.setup('checkout', '-q', '--detach')
    yield step('branch', '-u', 'base', 'HEAD')
    yield step('branch', '--unset-upstream', 'HEAD')
    yield step('branch', '-u', 'main', 'base')
    yield step('config', '--get-regexp', '^branch[.]base[.]')


def description_selectors(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('branch', 'base-more')
    r.setup('checkout', '-qb', 'previous', '--track', 'base')
    r.setup('checkout', '-q', 'main')
    r.setup('config', 'push.default', 'upstream')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/base')
    r.write('edit', b'#!/bin/sh\ncat "$1" >>templates\nprintf "description\\n" >"$1"\n').chmod(0o755)
    r.env['GIT_EDITOR'] = './edit'
    for name in ('HEAD', 'bad..name', '@{-9}', '@{u}-missing', '@{p}', '@{-+1}@{upstream}-more', '@{-1}'):
        yield step('branch', '--edit-description', name)
    yield step('branch', '--edit-description')
    yield step('config', '--get-regexp', '^branch[.].*[.]description$')
    r.setup('update-ref', 'refs/heads/HEAD', 'refs/heads/main')
    yield step('branch', '--edit-description', 'HEAD')
    yield step('config', '--get', 'branch.HEAD.description')


def upstream_hints(r):
    seed(r)
    r.setup('config', 'remote.team.url', '../team')
    for name in ('team/topic', 'other/topic', 'team/sub/topic'):
        r.setup('update-ref', 'refs/remotes/' + name, 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/team/dangling', 'refs/remotes/team/missing')
    for target, name in (('team', 'topic'), ('other', 'topic'), ('team/sub', 'topic'), ('team', 'dangling')):
        yield step('branch', '--set-upstream-to=' + target, name)
    for advice in ('true', 'false'):
        yield step('-c', 'advice.setUpstreamFailure=' + advice, 'branch', '-u', 'team', 'topic')
        yield step('-c', 'advice.setUpstreamFailure=' + advice, 'branch', '-u', 'missing', 'main')
        yield step('-c', 'advice.setUpstreamFailure=' + advice, 'branch', '--track', 'new', 'missing')
    r.setup('update-ref', '--no-deref', '-d', 'refs/remotes/team/dangling')


def upstream_config(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('config', 'branch.topic.merge', 'refs/heads/main')
    yield step('branch', '--unset-upstream', 'topic')
    yield step('config', '--get', 'branch.topic.merge')
    yield step('-c', 'branch.topic.merge', 'branch', '-u', 'main', 'topic')
    yield step('-c', 'branch.other.remote', 'branch', '--unset-upstream', 'topic')
    yield step('-c', 'remote.team.tagOpt', 'branch', '-u', 'main', 'topic')
    yield step('-c', 'remote.team.tagOpt', 'branch', '--unset-upstream', 'topic')
    yield step('-c', 'remote.team.tagOpt', 'branch', '-u', 'main', 'absent')
    r.setup('config', 'branch.topic.remote', '.')
    r.setup('config', 'branch.topic.merge', 'gone')
    r.setup('symbolic-ref', 'refs/heads/gone', 'refs/heads/missing')
    yield step('branch', '--unset-upstream', 'topic')
    yield step('config', '--get-regexp', '^branch[.]topic[.]')
    r.setup('update-ref', '--no-deref', '-d', 'refs/heads/gone')


def config_missing(r):
    seed(r)
    r.env['GIT_EDITOR'] = ':'
    r.setup('symbolic-ref', 'refs/heads/gone', 'refs/heads/missing')
    r.setup('symbolic-ref', 'refs/heads/loop', 'refs/heads/loop')
    r.setup('remote', 'add', 'team', '../team')
    r.setup('update-ref', 'refs/remotes/team/topic', 'HEAD')
    r.setup('branch', '-u', 'team/topic', 'main')
    for name in ('gone', 'loop', 'bad..name', '@{-9}', '@{u}'):
        yield step('branch', '-u', 'main', name)
        yield step('branch', '--unset-upstream', name)
        yield step('branch', '--edit-description', name)
    yield step('config', '--get-regexp', '^branch[.]')
    for name in ('gone', 'loop'):
        r.setup('update-ref', '--no-deref', '-d', 'refs/heads/' + name)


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
    r.setup('checkout', '-q', '-t', '-b', 'other', 'main')
    yield step('branch', '-d', '@{u}')
    yield step('show-ref', '--exists', 'refs/heads/main')


def delete_upstream(r):
    seed(r)
    r.setup('update-ref', 'refs/remotes/origin/old', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('update-ref', 'refs/remotes/origin/new', 'HEAD')
    r.setup('branch', 'topic')
    r.setup('config', 'branch.topic.remote', 'origin')
    r.setup('config', 'branch.topic.merge', 'refs/heads/topic')
    old = 'refs/heads/topic:refs/remotes/origin/old'
    new = 'refs/heads/topic:refs/remotes/origin/new'
    fetch = 'remote.origin.fetch'
    r.setup('config', fetch, old)
    r.setup('config', '--add', fetch, new)
    # The first matching destination, not the last, decides whether -d is safe.
    yield step('branch', '-d', 'topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    r.setup('config', '--replace-all', fetch, old)
    r.setup('config', '--add', fetch, 'refs/heads/second:refs/remotes/origin/new')
    r.setup('config', '--add', 'branch.topic.merge', 'refs/heads/second')
    yield step('branch', '-d', 'topic')
    yield step('config', '--get-all', 'branch.topic.merge')
    r.setup('config', '--replace-all', 'branch.topic.merge', 'refs/heads/topic')
    r.setup('config', '--replace-all', fetch, new)
    r.setup('reset', '--hard', 'HEAD~')
    r.setup('config', '--add', fetch, '^refs/heads/topic')
    yield step('branch', '-d', 'topic')
    yield step('reflog', 'show', '--format=%H:%gs', 'topic')
    r.setup('config', '--replace-all', fetch, new)
    r.setup('config', '--unset', 'branch.topic.remote')
    yield step('branch', '-d', 'topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    # Conversely a resolved upstream can authorize deletion even if HEAD cannot.
    r.setup('config', 'branch.topic.remote', 'origin')
    yield step('branch', '-d', 'topic')
    yield step('show-ref', '--exists', 'refs/heads/topic')


def local_merge_target(r):
    seed(r)
    r.setup('branch', 'older')
    r.setup('tag', 'label')
    r.setup('update-ref', 'refs/remotes/peer', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('config', 'branch.topic.remote', '.')
    listing = ('for-each-ref', '--format=%(upstream)|%(upstream:trackshort)', 'refs/heads/topic')
    for name in ('older', 'heads/older', 'label', 'peer'):
        r.setup('config', 'branch.topic.merge', name)
        yield step(*listing)
        yield step('branch', '-d', 'topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    r.setup('config', 'branch.topic.merge', 'absent')
    yield step(*listing)
    yield step('-c', 'branch.topic.remote', 'branch', '-d', 'topic')
    yield step('-c', 'branch.topic.merge', 'branch', '-d', 'topic')
    yield step('branch', '-d', 'topic')


def head_branch(r, bulk=False):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/base')
    r.setup('config', 'branch.HEAD.remote', '.')
    r.setup('config', 'branch.HEAD.merge', 'refs/heads/main')
    r.setup('update-ref', '--create-reflog', 'refs/heads/HEAD', 'refs/heads/main')
    fmt = '--format=%(refname)|%(refname:short)|%(upstream)|%(upstream:track)|%(upstream:trackshort)'
    yield step('for-each-ref', fmt, 'refs/heads/HEAD')
    yield step('branch', '--forked=base')
    yield step('branch', '--forked=main')
    if bulk:
        yield step('branch', '--delete-merged=main')
        yield step('show-ref', '--verify', 'refs/heads/HEAD')
    delete = ('branch', '--delete-merged=base') if bulk else ('branch', '-d', 'HEAD')
    yield step(*delete)
    yield step('show-ref', '--verify', 'refs/heads/HEAD')
    yield step('reflog', 'show', '--format=%H:%gs', 'refs/heads/HEAD')
    r.setup('update-ref', 'refs/heads/base', 'refs/heads/main')
    yield step(*delete)
    yield step('show-ref', '--verify', '--quiet', 'refs/heads/HEAD')
    yield step('symbolic-ref', 'HEAD')
    yield step('config', '--get-regexp', '^branch\\.')


def head_branch_owner(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/base')
    r.setup('update-ref', 'refs/heads/HEAD', 'refs/heads/base')
    fmt = '--format=%(refname):%(upstream:short):%(upstream:track):%(upstream:remotename)'
    yield step('for-each-ref', fmt, 'refs/heads/HEAD')
    r.setup('checkout', '-q', '--detach', 'refs/heads/main')
    yield step('for-each-ref', fmt, 'refs/heads/HEAD')
    yield step('branch', '-d', 'HEAD')
    yield step('rev-parse', '--verify', 'HEAD')


def tag_upstream(r):
    seed(r)
    r.setup('tag', '-am', 'older', 'old')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('tag', '-am', 'newer', 'new')
    r.setup('branch', 'victim')
    r.setup('config', 'branch.victim.remote', '.')
    for tag in ('old', 'new'):
        r.setup('config', 'branch.victim.merge', 'refs/tags/' + tag)
        yield step('for-each-ref', '--format=%(upstream:short):%(upstream:track):%(upstream:trackshort)',
                   'refs/heads/victim')
        yield step('branch', '-d', 'victim')
        yield step('show-ref', '--verify', '--quiet', 'refs/heads/victim')


def literal_collision(r, label):
    seed(r)
    r.setup('update-ref', label, 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'victim')
    for name in ('main', 'victim'):
        r.setup('config', f'branch.{name}.remote', '.')
        r.setup('config', f'branch.{name}.merge', label)
    yield step('branch', '-d', 'victim')
    r.setup('branch', label)
    for warn in ('true', 'false'):
        r.setup('config', 'core.warnAmbiguousRefs', warn)
        yield step('for-each-ref', '--format=%(refname:short)|%(upstream)|%(upstream:track)|%(upstream:trackshort)')
        yield step('status', '--porcelain=v2', '--branch')
        yield step('branch', '--forked', 'refs/heads/' + label, '--format=%(refname)')
        yield step('branch', '--delete-merged=refs/heads/' + label)
        yield step('branch', '-d', 'victim')
        yield step('show-ref', '--verify', 'refs/heads/victim')
        yield step('reflog', 'show', '--format=%H:%gs', 'refs/heads/victim')
    # Advance the literal itself: the branch is now merged into both targets.
    r.setup('update-ref', label, 'HEAD')
    yield step('branch', '-d', 'victim')


def nested_upstream(r):
    seed(r)
    r.setup('update-ref', 'area/base', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'area/base')
    r.setup('branch', 'victim')
    r.setup('config', 'branch.victim.remote', '.')
    r.setup('config', 'branch.victim.merge', 'area/base')
    for strict in ('true', 'false'):
        r.setup('config', 'core.warnAmbiguousRefs', strict)
        yield step('for-each-ref', '--format=%(refname:short)|%(upstream)|%(upstream:track)')
        yield step('branch', '-d', 'victim')
        yield step('show-ref', '--verify', 'refs/heads/victim')
        yield step('reflog', 'show', '--format=%H:%gs', 'refs/heads/victim')
    r.setup('config', 'branch.victim.merge', 'missing/branch')
    yield step('branch', '-d', 'victim')


def short_collisions(r):
    seed(r)
    for name in ('slot', 'refs/heads/slot', 'refs/tags/slot', 'refs/heads/team', 'refs/remotes/team/HEAD',
                 'refs/heads/topic', 'refs/tags/topic', 'refs/tags/heads/topic', 'refs/other', 'refs/heads/other',
                 'refs/heads/config', 'refs/heads/index', 'refs/heads/packed-refs'):
        r.setup('update-ref', name, 'HEAD')
    r.setup('branch', 'scratch')
    r.write('.git/scratch', b'not an object id\n')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/topic')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    fmt = '--format=%(refname):%(refname:short):%(symref:short):%(upstream:short)'
    for strict in ('true', 'false'):
        r.setup('config', 'core.warnAmbiguousRefs', strict)
        yield step('for-each-ref', '--sort=refname:short', fmt)
        yield step('branch', '--list', fmt)
        yield step('tag', '--list', fmt)
        yield step('symbolic-ref', '--short', 'refs/heads/link')


def literal_upstream(r):
    seed(r)
    r.setup('update-ref', 'slot', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'victim')
    for name in ('main', 'victim'):
        r.setup('config', f'branch.{name}.remote', '.')
        r.setup('config', f'branch.{name}.merge', 'slot')
    for state in ('literal', 'shadow', 'first'):
        if state == 'shadow':
            r.setup('branch', 'slot')
        if state == 'first':
            r.setup('config', 'core.warnAmbiguousRefs', 'false')
        yield step('status', '-sb')
        yield step('status', '--porcelain=v2', '--branch')
        yield step('for-each-ref', '--format=%(upstream):%(upstream:track)', 'refs/heads/main')
        if state != 'shadow':
            yield step('rev-parse', '--verify', 'slot')
        yield step('branch', '-d', 'victim')
        yield step('show-ref', '--verify', 'refs/heads/victim')
        yield step('reflog', 'show', '--format=%H:%gs', 'refs/heads/victim')


def local_tracking_status(r):
    seed(r)
    r.setup('tag', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('config', 'branch.main.remote', '.')
    for index, merge in enumerate(('topic', 'topic', 'refs/heads/topic', 'refs/tags/topic',
                                   'refs/remotes/topic', 'unknown')):
        if index == 1:
            r.setup('branch', 'topic')
        if merge == 'refs/remotes/topic':
            r.setup('update-ref', merge, 'HEAD')
        r.setup('config', 'branch.main.merge', merge)
        yield step('status', '-sb')
        yield step('status', '--porcelain=v2', '--branch')
        yield step('status')


def branch_mark(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('tag', 'topic', 'HEAD~')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'topic')
    yield step('branch', '-f', 'main@{u}', 'HEAD~')
    yield step('branch', '-D', '@{upstream}')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    yield step('branch', '-D', 'main@{u}')
    yield step('branch', '-f', 'main@{u}', 'HEAD~')
    yield step('show-ref', '--verify', 'refs/heads/heads/topic', 'refs/heads/topic')
    yield step('branch', '-D', 'HEAD@{upstream}')
    r.setup('config', 'branch.main.merge', 'heads/topic')
    r.setup('tag', '-d', 'topic')
    yield step('branch', '-f', 'main@{u}', 'HEAD~')
    yield step('branch', '-D', 'main@{u}')
    yield step('branch', '-f', 'main@{u}', 'HEAD')


def remote_mark(r):
    seed(r)
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    r.setup('config', 'remote.origin.fetch', '+refs/heads/*:refs/remotes/origin/*')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    r.setup('tag', 'origin/topic')
    yield step('branch', '-D', 'main@{u}')
    yield step('branch', '-rd', 'main@{upstream}')
    yield step('show-ref', '--verify', 'refs/remotes/origin/topic')
    r.setup('tag', '-d', 'origin/topic')
    yield step('branch', '-rd', '@{u}')


def short_metadata(r):
    seed(r)
    for label in ('config', 'index', 'packed-refs'):
        r.setup('branch', label)
        r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/' + label)
        yield step('symbolic-ref', '--short', 'refs/heads/link')
        r.setup('tag', label)
        yield step('symbolic-ref', '--short', 'refs/heads/link')


def reset_hooks(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('tag', '--create-reflog', 'label')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '-f', 'topic', 'HEAD')
    yield step('tag', '-f', 'label', 'HEAD')
    yield step('tag', '-d', 'label')
    yield step('hash-object', 'trace')
    yield step('reflog', 'show', '--format=%H:%gs', 'topic')


def reset_alias(r):
    seed(r)
    r.setup('branch', 'dest')
    r.setup('symbolic-ref', 'refs/heads/mid', 'refs/heads/dest')
    r.setup('symbolic-ref', 'refs/heads/topic', 'refs/heads/mid')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('branch', '-f', 'topic', 'HEAD')
    yield step('symbolic-ref', '--no-recurse', 'refs/heads/topic')
    yield step('show-ref', '--verify', 'refs/heads/dest')


def first_local_upstream(r):
    seed(r)
    r.setup('tag', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'topic')
    r.setup('config', 'core.warnAmbiguousRefs', 'false')
    yield step('status', '-sb')
    yield step('status', '--porcelain=v2', '--branch')
    yield step('status')
    yield step('branch', '--forked', 'topic')
    r.setup('checkout', '--detach', '-q')
    for _ in range(2):
        yield step('branch', '-d', 'main')
        yield step('show-ref', '--verify', 'refs/heads/main')
        yield step('reflog', 'show', '--format=%H:%gs', 'refs/heads/main')
    yield step('branch', '--delete-merged', 'refs/tags/*')
    yield step('show-ref', '--verify', 'refs/heads/main')


def push_fields(r):
    seed(r)
    r.setup('remote', 'add', 'publish', '../publish')
    r.setup('branch', 'topic')
    r.setup('update-ref', 'refs/remotes/publish/main', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'ahead')
    fmt = '--format=%(refname:short)|%(push)|%(push:short)|%(push:remotename)|%(push:remoteref)'
    for mode in ('current', 'matching', 'simple', 'upstream', 'nothing'):
        yield step('-c', 'push.default=' + mode, 'for-each-ref', fmt, 'refs/heads')
    yield step('-c', 'remote.publish.mirror=true', 'refs', 'list', fmt, 'refs/heads')
    yield step('-c', 'remote.publish.mirror=true', '-c', 'push.default=nothing', 'branch', fmt)
    r.setup('config', 'branch.main.remote', 'publish')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    yield step('for-each-ref', '--format=%(push:nobracket,track)', 'refs/heads/main')
    yield step('branch', '--sort=push:nobracket,track', fmt)
    yield step('-c', 'push.default=current', 'refs', 'list', '--format=%(push:track)|%(push:trackshort)', 'refs/heads')
    r.setup('remote', 'add', 'second', '../second')
    yield step('-c', 'push.default=current', 'branch', fmt)
    yield step('-c', 'remote.pushDefault=second', 'branch', fmt)
    yield step('-c', 'remote.pushDefault=second', '-c', 'branch.main.pushRemote=publish', 'branch', fmt)


def push_modifiers(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '../origin')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('branch', 'side')
    r.setup('commit', '--allow-empty', '-qm', 'ahead')
    for arg in ('nobracket', 'track,nobracket,nobracket', 'trackshort,nobracket', 'track,trackshort',
                'trackshort,track', 'remotename,track', 'remoteref,nobracket,track', 'track,remotename',
                'remoteref,remotename', 'trackshort,remoteref', 'nobracket,nobracket'):
        yield step('branch', '--format=%(refname:short)|%(push:' + arg + ')|%(upstream:' + arg + ')')
    for arg in ('short,track', 'track,', 'strip=1,nobracket', 'nobracket,short'):
        yield step('for-each-ref', '--format=%(push:' + arg + ')', 'refs/missing')
        yield step('refs', 'list', '--sort=upstream:' + arg)
    r.setup('tag', 'keep')
    yield step('tag', '-d', '--sort=push:track,unknown', 'keep')
    yield step('show-ref', '--verify', 'refs/tags/keep')
    yield step('tag', '-d', '--sort=push:trackshort,nobracket', 'keep')


def push_mappings(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('remote', 'add', 'origin', '../origin')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    fmt = '--format=%(refname:short)|%(push)|%(push:remotename)|%(push:remoteref)|%(push:track)'
    for spec in (':', 'refs/heads/main', 'refs/heads/*', 'refs/heads/main:short',
                 '+refs/heads/*:refs/heads/team/*', 'refs/heads/side:refs/heads/main', 'HEAD~:refs/heads/test'):
        yield step('-c', 'remote.origin.push=' + spec, 'for-each-ref', fmt, 'refs/heads')
    first = 'refs/heads/main:refs/heads/exact'
    pattern = 'refs/heads/*:refs/heads/team/*'
    for a, b in ((first, pattern), (pattern, first), (first, '^refs/heads/main'), (pattern, '^refs/heads/main')):
        yield step('-c', 'remote.origin.push=' + a, '-c', 'remote.origin.push=' + b, 'branch', '--sort=push', fmt)
    r.setup('tag', 'mark')
    for pattern in ('refs/missing', 'refs/tags', 'refs/heads'):
        yield step('-c', 'remote.origin.push=refs/heads/main:', 'refs', 'list', fmt, pattern)
    yield step('-c', 'remote.origin.push=refs/heads/*:bad', 'branch', fmt)
    r.setup('config', 'remote.origin.push', first)
    yield step('-c', 'push.default=nothing', 'branch', fmt)
    yield step('-c', 'remote.origin.mirror=true', 'branch', fmt)


def push_upstreams(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '../origin')
    r.setup('remote', 'add', 'publish', '../publish')
    r.setup('branch', '--track', 'local', 'main')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    fmt = '--format=%(refname:short)|%(push:short)|%(push:remotename)|%(push:trackshort)'
    for mode in ('simple', 'upstream', 'tracking', 'current', 'nothing'):
        yield step('-c', 'push.default=' + mode, 'branch', fmt)
        yield step('-c', 'push.default=' + mode, '-c', 'remote.pushDefault=publish', 'for-each-ref', fmt, 'refs/heads')
    r.setup('config', 'branch.main.pushRemote', '../publish')
    yield step('refs', 'list', fmt, 'refs/heads')
    r.setup('config', 'branch.main.pushRemote', 'origin')
    r.setup('config', '--unset-all', 'remote.origin.fetch')
    for src in ('topic', 'main'):
        r.setup('config', '--add', 'remote.origin.fetch', 'refs/heads/' + src + ':refs/remotes/origin/shared')
    yield step('branch', fmt)
    yield step('-c', 'remote.origin.fetch=^refs/heads/main', 'branch', fmt)


def fork_shorthand(r):
    seed(r)
    r.setup('branch', '@')
    r.setup('branch', '--track', 'literal', 'refs/heads/@')
    r.setup('branch', '--track', 'current', 'main')
    r.setup('checkout', '-qb', 'other')
    r.setup('branch', '--track', 'previous', 'other')
    r.setup('checkout', '-q', 'main')
    for spec in ('@', 'HEAD', 'refs/heads/@', '@{-1}', '@{-2}', 'previous@{u}', 'current@{upstream}'):
        yield step('branch', '--forked', spec)
        yield step('branch', '--dry-run', '--delete-merged', spec)
    yield step('branch', '--forked=@', '--forked=@{-1}', '--format=%(refname) %(upstream)')
    yield step('branch', '--delete-merged=@')
    yield step('show-ref', '--verify', 'refs/heads/literal')
    yield step('branch', '--delete-merged=@{-1}')
    yield step('branch', '--delete-merged=refs/heads/@')
    yield step('config', '--get-regexp', '^branch\\.')


def fork_push(r):
    seed(r)
    r.setup('remote', 'add', 'team', '../team')
    for name in ('main', 'other'):
        r.setup('update-ref', 'refs/remotes/team/' + name, 'HEAD')
        r.setup('branch', '--track', 'on-' + name, 'team/' + name)
    r.setup('config', 'push.default', 'current')
    r.setup('checkout', '-qb', 'other')
    r.setup('checkout', '-q', 'main')
    for spec in ('@{p}', 'HEAD@{push}', 'main@{PUSH}', '@@{push}', '@{-1}@{p}', 'other@{push}'):
        yield step('branch', '--forked=' + spec, '--format=%(refname) %(upstream)')
        yield step('branch', '--dry-run', '--delete-merged=' + spec)
    yield step('branch', '--forked=@{push}', '--forked=@{-1}@{p}')
    yield step('branch', '--delete-merged=@{-1}@{push}')
    yield step('show-ref', '--verify', 'refs/heads/on-main')
    yield step('branch', '--delete-merged=@{p}')
    yield step('config', '--get-regexp', '^branch\\.')


def fork_previous(r):
    seed(r)
    r.setup('branch', '--track', 'local', 'main')
    r.setup('checkout', '-qb', 'other', '--track', 'main')
    r.setup('checkout', '-q', 'main')
    r.setup('config', 'push.default', 'upstream')
    for spec in ('@{-+2}', '@{- 2}', '@{-01}@{u}', '@{-+1}@{upstream}', '@{- 1}@{push}',
                 '@{-0}@{p}', '@{-1 }@{p}', '@{-99}@{p}'):
        yield step('branch', '--forked', spec)
        yield step('branch', '--dry-run', '--delete-merged', spec)
    yield step('branch', '--delete-merged=@{-1}@{p}', 'local')
    yield step('show-ref', '--verify', 'refs/heads/other')


def fork_push_policy(r):
    seed(r)
    r.setup('remote', 'add', 'team', '../team')
    r.setup('remote', 'add', 'publish', '../publish')
    for remote in ('team', 'publish'):
        r.setup('update-ref', 'refs/remotes/' + remote + '/main', 'HEAD')
        r.setup('branch', '--track', remote + '-child', remote + '/main')
    r.setup('config', 'branch.main.remote', 'team')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    for cfg in ('remote.pushDefault=publish', 'branch.main.pushRemote=../publish', 'branch.main.pushRemote=publish',
                'push.default=matching', 'push.default=simple', 'push.default=tracking'):
        yield step('-c', cfg, 'branch', '--forked=@{push}')
    r.setup('config', 'branch.main.pushRemote', 'publish')
    yield step('-c', 'push.default=upstream', 'branch', '--forked=@{push}')
    yield step('-c', 'push.default=nothing', '-c', 'remote.publish.mirror=true', 'branch', '--forked=@{push}')
    yield step('-c', 'remote.publish.push=refs/heads/*:refs/heads/*', 'branch', '--forked=@{p}')
    yield step('-c', 'remote.publish.push=refs/heads/main:refs/heads/main', 'branch', '--delete-merged=@{push}')
    yield step('show-ref', '--verify', 'refs/heads/team-child')
    yield step('-c', 'push.default=upstream', 'branch', '--delete-merged=@{p}', 'team-child')


def fork_push_order(r):
    seed(r)
    r.setup('remote', 'add', 'team', '../team')
    r.setup('config', 'push.default', 'current')
    r.setup('update-ref', 'refs/remotes/team/main', 'HEAD')
    r.setup('update-ref', 'refs/remotes/team/other', 'HEAD')
    r.setup('branch', '--track', 'topic', 'team/main')
    r.setup('branch', '--track', 'local', 'main')
    r.setup('branch', 'other')
    r.setup('config', 'branch.other.pushRemote', '../team')
    for specs in (('local@{u}', '@{p}'), ('other@{p}', '@{push}'), ('topic@{u}', '@{p}'),
                  ('@{p}', 'local@{u}', 'HEAD@{push}')):
        yield step('branch', *('--forked=' + spec for spec in specs))
        yield step('branch', '--dry-run', *('--delete-merged=' + spec for spec in specs))
    yield step('branch', '--delete-merged=local@{u}', '--delete-merged=@{p}')
    yield step('show-ref', '--verify', 'refs/heads/topic', 'refs/heads/local')
    yield step('branch', '--delete-merged=@{p}', '--delete-merged=local@{u}', '--delete-merged=main@{push}')


def fork_push_errors(r):
    seed(r)
    r.setup('branch', '--track', 'local', 'main')
    r.setup('remote', 'add', 'team', '../team')
    r.setup('update-ref', 'refs/remotes/team/main', 'HEAD')
    r.setup('branch', '--track', 'topic', 'team/main')
    for spec in ('@{p}', 'missing@{push}', 'local@{p}', 'topic@{push}'):
        yield step('branch', '--forked=' + spec, '--bad')
        yield step('branch', '--delete-merged=' + spec)
    for cfg in ('push.default=nothing', 'remote.team.push=refs/heads/other:refs/heads/main',
                'branch.main.pushRemote=missing', 'remote.team.push=refs/heads/main:refs/heads/absent'):
        yield step('-c', cfg, 'branch', '--forked=@{push}')
        yield step('-c', cfg, 'branch', '--delete-merged=@{push}')
    for spec in ('main@{push}@{u}', 'topic@{u}@{push}', 'local@{p}extra', 'main:part@{push}'):
        yield step('branch', '--forked=' + spec)
        yield step('branch', '--delete-merged=' + spec)
    yield step('show-ref', '--verify', 'refs/heads/topic', 'refs/heads/local')
    r.setup('checkout', '-q', '--detach')
    yield step('branch', '--forked=@{push}')
    yield step('branch', '--delete-merged=HEAD@{p}')


def fork_validation(r):
    seed(r)
    r.setup('branch', '--track', 'topic', 'main')
    for args in (('--forked=missing', '--bad'), ('--forked=missing', '--points-at=no'),
                 ('--forked=missing', '--color=bad'), ('--forked=main', '--forked=bad', '-tinvalid'),
                 ('--points-at=no', '--forked=missing'), ('--delete-merged=missing', '--bad'),
                 ('--forked=missing', '-D', 'topic'), ('--forked=@{-99}', '--bad')):
        yield step('branch', *args)
    for spec in ('@{u}', 'unknown@{upstream}', 'main@{u}', '@{-99}'):
        yield step('branch', '--forked', spec)
        yield step('branch', '--delete-merged', spec)
    yield step('show-ref', '--verify', 'refs/heads/topic')
    r.setup('checkout', '-q', '--detach')
    yield step('branch', '--forked=@')
    yield step('branch', '--delete-merged=@')
    yield step('branch', '--forked=@{u}')


def start_ambiguity(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('tag', 'topic', 'HEAD~')
    r.setup('branch', '--track', 'existing', 'main')
    r.setup('pack-refs', '--all')
    for opts in ((), ('--no-track',), ('--track',), ('--track=inherit',)):
        yield step('branch', *opts, 'new', 'topic')
    yield step('branch', '-f', 'existing', 'topic')
    yield step('branch', '-u', 'topic', 'existing')
    yield step('branch', 'existing', 'topic')
    yield step('show-ref', '--heads')
    yield step('config', '--get-regexp', '^branch\\.')
    yield step('reflog', 'show', '--format=%H %gs', 'existing')
    yield step('branch', 'local', 'refs/heads/topic')
    yield step('branch', 'release', 'refs/tags/topic')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'branch', 'first', 'topic')
    yield step('show-ref', '--heads')


def start_expressions(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('tag', 'topic', 'HEAD~')
    for i, source in enumerate(('topic^0', 'topic~0', 'topic^{commit}', 'topic...main',
                                '...topic', 'main...', '...', 'topic...topic')):
        yield step('branch', f'result-{i}', source)
    yield step('branch', '--track', 'direct', 'topic^0')
    yield step('branch', '--track', 'direct', 'topic...main')
    yield step('branch', '-u', 'main...main')
    yield step('branch', '--track=inherit', 'child', 'main...topic')
    yield step('show-ref', '--heads')


def start_errors(r):
    seed(r)
    r.setup('branch', 'existing')
    r.setup('tag', '-m', 'tree', 'snapshot', 'HEAD^{tree}')
    for source in ('missing', 'HEAD~99', 'HEAD^{tree}', 'snapshot', 'HEAD^{tree}...main',
                   'missing...main', 'main...missing', 'main...main...main'):
        yield step('branch', '-f', 'existing', source)
    for source in ('missing', 'missing...main', 'main...missing', 'HEAD^{tree}', 'snapshot'):
        yield step('branch', '--track', 'child', source)
    yield step('-c', 'advice.setUpstreamFailure=false', 'branch', '--track', 'child', 'missing')
    yield step('branch', '--track=inherit', 'child', 'missing')
    yield step('branch', '-u', 'missing', 'existing')
    yield step('show-ref', '--heads')
    yield step('reflog', 'show', '--format=%H %gs', 'existing')


def start_unborn(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('checkout', '-q', '--orphan', 'topic')
    yield step('branch', 'other', 'main')
    yield step('symbolic-ref', 'HEAD')
    yield step('branch', 'topic', 'main~')
    yield step('rev-parse', 'HEAD')
    yield step('branch', '-f', 'topic', 'main')
    yield step('reflog', 'show', '--format=%H:%gs', 'topic')
    r.setup('mktree')
    r.setup('worktree', 'add', '-q', '--orphan', '-b', 'blank', '../blank')
    yield step('branch', '--track', 'blank', 'main')
    yield step('-C', '../blank', 'rev-parse', 'HEAD')
    yield step('branch', '-f', 'blank', 'main~')
    yield step('worktree', 'list', '--porcelain')
    yield step('show-ref', '--heads')


def start_implicit(r):
    seed(r)
    r.setup('branch', 'existing')
    r.setup('tag', 'main')
    yield step('branch', 'implicit')
    yield step('branch', '-f', 'existing')
    yield step('branch', '--track', 'explicit', 'HEAD')
    yield step('branch', 'qualified', 'refs/heads/main')
    r.setup('update-ref', 'refs/remotes/team/main', 'HEAD')
    r.setup('branch', 'team/main', 'HEAD')
    yield step('branch', '--track', 'remote', 'team/main')
    yield step('branch', '-u', 'team/main', 'existing')
    yield step('branch', '-f', 'existing', 'team/main')
    yield step('config', '--get-regexp', '^branch\\.')
    yield step('show-ref', '--heads')


def branch_writer_scope(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('update-ref', 'refs/remotes/side', 'HEAD')
    yield step('branch', '-r', '-c', 'side', 'copy')
    yield step('branch', '--no-track', '--create-reflog', '-m', 'copy', 'moved')
    yield step('branch', '-rf', '-u', 'main', 'side')
    yield step('branch', '-r', '--unset-upstream', 'side')
    yield step('branch', '-t', '-u', 'main', 'side')
    yield step('branch', '-r', '-m', 'side', 'topic')
    yield step('branch', '-t', '-c', 'moved', 'copy')
    yield step('branch', '-a', '--format=%(refname) %(upstream)')
    yield step('branch', '-r', '--dry-run', '--delete-merged=main')
    yield step('branch', '-ft', '--create-reflog', '--delete-merged=main')
    yield step('show-ref', '--verify', 'refs/remotes/side')
    yield step('branch', '-rd', 'side')
    yield step('config', '--get-regexp', '^branch\\.')


def fork_patterns(r):
    seed(r)
    r.setup('branch', 'dev/base')
    r.setup('branch', '--track', 'topic', 'dev/base')
    for pattern in ('*', 'dev?base', 'dev/*', '**/base', 'refs/heads/dev/base'):
        yield step('branch', '--forked', pattern, '--format=%(refname)')
        yield step('branch', '--dry-run', '--delete-merged', pattern)
    yield step('branch', '--delete-merged', '*')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('branch', '--delete-merged', 'dev/*')


def merged_local_remote(r):
    seed(r)
    r.setup('branch', '--track', 'topic', 'main')
    r.setup('config', 'remote...fetch', 'refs/heads/*:refs/heads/*')
    r.setup('config', 'remote...push', 'refs/heads/topic:refs/heads/main')
    yield step('branch', '--delete-merged=main', 'topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('config', '--get-regexp', '^branch\\.topic\\.')
    r.setup('branch', 'other')
    r.setup('config', 'remote...fetch', 'refs/heads/main:refs/heads/other')
    yield step('branch', '--format=%(refname:short)|%(upstream)|%(upstream:remoteref)')
    yield step('branch', '--forked=main')
    yield step('branch', '--forked=other')
    yield step('branch', '--delete-merged=other')
    r.setup('config', 'branch.topic.merge', 'main')
    r.setup('config', 'remote...fetch', 'main:refs/heads/other')
    yield step('for-each-ref', '--format=%(upstream:short)|%(upstream:trackshort)', 'refs/heads/topic')
    yield step('branch', '--forked=other')
    yield step('branch', '--dry-run', '--delete-merged=other')
    r.setup('config', '--unset', 'remote...fetch')
    yield step('branch', '--forked=main')
    yield step('branch', '--delete-merged=main')


def mapped_merge_guard(r):
    seed(r)
    r.setup('branch', 'older')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', '--track', 'topic', 'main')
    r.setup('config', 'remote...fetch', 'refs/heads/main:refs/heads/older')
    yield step('branch', '-d', 'topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('branch', '--delete-merged=main')
    yield step('branch', '--delete-merged=older')
    yield step('branch', '-vv', '--list', 'topic')
    yield step('for-each-ref', '--format=%(upstream) %(upstream:track)', 'refs/heads/topic')
    r.setup('config', 'remote...fetch', 'refs/heads/unrelated:refs/heads/older')
    yield step('branch', '-d', 'topic')


def merged_publication(r):
    seed(r)
    r.setup('remote', 'add', 'team', '../team')
    r.setup('update-ref', 'refs/remotes/team/main', 'HEAD')
    r.setup('branch', '--track', 'topic', 'team/main')
    r.setup('config', 'branch.topic.pushRemote', 'elsewhere')
    r.setup('config', 'push.default', 'nothing')
    exact = 'refs/heads/topic:refs/heads/main'
    pattern = 'refs/heads/*:refs/heads/*'
    command = ('branch', '--dry-run', '--delete-merged=team/main')
    for spec in (':', 'refs/heads/topic', 'refs/heads/*', 'HEAD~:refs/heads/main', exact, '+' + exact, pattern):
        yield step('-c', 'remote.team.push=' + spec, *command)
    for a, b in ((exact, pattern), (pattern, exact), (exact, '^refs/heads/topic')):
        yield step('-c', 'remote.team.push=' + a, '-c', 'remote.team.push=' + b, *command)
    r.setup('config', 'remote.team.push', exact)
    yield step('branch', '--delete-merged=team/main')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    r.setup('config', '--add', 'remote.team.push', '^refs/heads/topic')
    yield step('branch', '--delete-merged=team/main')
    yield step('config', '--get-regexp', '^branch\\.topic\\.')


def merged_exclusions(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '../origin')
    r.setup('update-ref', 'refs/remotes/origin/team/topic', 'HEAD')
    r.setup('branch', '--track', 'topic', 'origin/team/topic')
    r.setup('config', 'remote.origin.push', 'refs/heads/*:refs/heads/team/*')
    r.setup('config', '--add', 'remote.origin.push', '^refs/heads/topic')
    for spec in (':', 'refs/heads/topic', 'refs/heads/*', 'refs/heads/other'):
        cfg = ('-c', 'remote.origin.push=' + spec)
        yield step(*cfg, 'for-each-ref', '--format=%(push)|%(push:remoteref)', 'refs/heads/topic')
        yield step(*cfg, 'branch', '--dry-run', '--delete-merged=origin/team/topic')
    yield step('branch', '--delete-merged=origin/team/topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('-c', 'remote.origin.push=:', 'branch', '--delete-merged=origin/team/topic')


def merged_config_guards(r):
    seed(r)
    r.setup('branch', '--track', 'topic', 'main')
    for key in ('remote.unused.push=bad..name', 'remote...push=refs/heads/topic:',
                'remote.unused.fetch=bad..name', 'remote...mirror=bad', 'remote.unused.push'):
        yield step('-c', key, 'branch', '--delete-merged=main')
        yield step('-c', key, 'branch', '-d', 'topic')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('-c', 'remote.unused.push=bad..name', 'branch', '-d', 'absent')
    flag = 'branch.topic.deleteMerged='
    for value in ('bad', 'false', 'true'):
        yield step('-c', flag + value, 'branch', '--dry-run', '--delete-merged=main')
    yield step('-c', flag + 'bad', 'branch', '--delete-merged=main', 'unrelated')
    yield step('-c', flag + 'bad', '-c', flag + 'false', 'branch', '--delete-merged=main')
    yield step('-c', flag + 'false', 'branch', '-q', '--delete-merged=main')
    yield step('-c', 'remote.unused.push=bad..name', 'branch', '-D', 'topic')


def merged_order(r):
    seed(r)
    # Two pairs collide in the initial name table. A surviving dependent protects t8.
    for name in ('t29', 't28', 't1', 't0', 't8'):
        r.setup('branch', '--track', name, 'main')
    r.setup('branch', '--track', 'keep', 't8')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '--dry-run', '--delete-merged=main')
    yield step('branch', '--delete-merged=main')
    yield step('hash-object', 'trace')
    yield step('branch', '--format=%(refname:short) %(upstream:short)')


def stacked_alias(r):
    seed(r)
    r.setup('branch', '--track', 'base', 'main')
    r.setup('config', 'branch.base.description', 'keep')
    r.setup('branch', '--track', 'sibling', 'main')
    r.setup('branch', 'child')
    r.setup('symbolic-ref', 'refs/heads/mid', 'refs/heads/base')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/mid')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.child.merge', 'refs/heads/alias')
    r.setup('pack-refs', '--all')
    yield step('branch', '--dry-run', '--delete-merged=main')
    yield step('branch', '--delete-merged=main')
    yield step('show-ref', '--heads')
    yield step('config', '--get-regexp', '^branch\\.')
    yield step('reflog', 'show', '--format=%H %gs', 'refs/heads/base')
    yield step('branch', '--forked=base')
    yield step('branch', '--forked=alias')
    yield step('branch', '--forked=b*')
    yield step('branch', '--forked=a*')
    yield step('branch', '--delete-merged=base')
    yield step('show-ref', '--heads')


def tracking_alias(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('symbolic-ref', 'refs/heads/mid', 'refs/heads/base')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/mid')
    for name, merge in (('child', 'link'), ('second', 'link'), ('third', 'mid'), ('fourth', 'main')):
        r.setup('branch', name)
        r.setup('config', f'branch.{name}.remote', '.')
        r.setup('config', f'branch.{name}.merge', 'refs/heads/' + merge)
    fields = '--format=%(refname)|%(upstream)|%(upstream:short)|%(upstream:remoteref)|%(upstream:trackshort)'
    yield step('branch', '-vv')
    yield step('branch', '--sort=upstream', fields)
    yield step('for-each-ref', '--sort=-upstream', fields, 'refs/heads/')
    yield step('-c', 'push.default=upstream', 'for-each-ref', '--format=%(refname) %(push) %(push:trackshort)')
    yield step('branch', '--forked=child@{u}')
    yield step('branch', '--dry-run', '--delete-merged=link')
    r.setup('config', 'remote...fetch', 'refs/heads/link:refs/heads/mid')
    yield step('branch', fields)
    yield step('branch', '--forked=base')
    yield step('branch', '--forked=mid*')
    yield step('branch', '--dry-run', '--delete-merged=base')
    yield step('branch', '--delete-merged=base')
    yield step('config', '--get-regexp', '^branch\\.')


def tracking_collision(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('branch', 'child')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/base')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.child.merge', 'refs/heads/link')
    r.setup('tag', 'refs/heads/link')
    for opts in ((), ('-c', 'core.warnAmbiguousRefs=false')):
        yield step(*opts, 'branch', '--forked=base')
        yield step(*opts, 'branch', '--forked=l*')
        yield step(*opts, 'for-each-ref', '--format=%(upstream)|%(upstream:remoteref)', 'refs/heads/child')
        yield step(*opts, 'branch', '--dry-run', '--delete-merged=base')
    yield step('branch', '--delete-merged=base')
    yield step('show-ref', '--verify', 'refs/heads/child')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'branch', '--delete-merged=base')
    yield step('show-ref', '--heads')


def tracking_nested(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'child')
    r.setup('config', 'branch.child.remote', '.')
    r.setup('config', 'branch.child.merge', 'refs/heads/missing')
    r.setup('tag', 'refs/heads/missing', 'HEAD~')
    yield step('branch', '-d', 'child')
    yield step('show-ref', '--verify', 'refs/heads/child')
    yield step('branch', '-vv')
    yield step('for-each-ref', '--format=%(upstream)|%(upstream:remoteref)|%(upstream:track)', 'refs/heads/child')
    yield step('branch', '--forked=refs/tags/*')
    yield step('branch', '--dry-run', '--delete-merged=refs/tags/*')
    r.setup('tag', '-f', 'refs/heads/missing', 'HEAD')
    yield step('branch', '-d', 'child')
    yield step('config', '--get-regexp', '^branch\\.')


def merged_stack(r):
    seed(r)
    r.setup('branch', '--track', 'lower', 'main')
    r.setup('branch', '--track', 'middle', 'lower')
    r.setup('branch', '--track', 'top', 'middle')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    selection = ('--delete-merged', 'main', '--delete-merged', 'lower')
    yield step('branch', '--dry-run', *selection)
    yield step('branch', *selection)
    yield step('hash-object', 'trace')
    yield step('for-each-ref', '--format=%(refname) %(upstream)', 'refs/heads/')
    yield step('config', '--local', '--get-regexp', '^branch\\.')


def fork_literal(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('branch', '--track', 'topic', 'base')
    r.setup('tag', 'base')
    yield step('branch', '--forked', 'base')
    yield step('branch', '--delete-merged', 'base')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    r.setup('tag', '-d', 'base')
    r.setup('update-ref', 'refs/remotes/base', 'HEAD')
    yield step('branch', '--delete-merged', 'base')
    yield step('branch', '--forked', 'refs/heads/base', '--format=%(refname)')
    r.setup('config', 'branch.topic.merge', 'heads/base')
    yield step('branch', '--forked', 'heads/base', '--format=%(refname)')
    yield step('branch', '--delete-merged', 'refs/heads/base')


def tracking_status(r):
    seed(r)
    r.setup('update-ref', 'refs/remotes/origin/topic', 'HEAD')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    key = 'remote.origin.fetch'
    wildcard = '+refs/heads/*:refs/remotes/origin/*'
    negative = '^refs/heads/topic'
    r.setup('config', key, negative)
    r.setup('config', '--add', key, wildcard)
    yield step('status', '--porcelain=v2', '--branch')
    r.setup('config', 'branch.main.remote', 'origin')
    for first, second in [(negative, wildcard), (wildcard, negative)]:
        r.setup('config', '--replace-all', key, first)
        r.setup('config', '--add', key, second)
        yield step('status', '--porcelain=v2', '--branch')
        yield step('status')
    r.setup('config', '--replace-all', key, '+refs/heads/*-end:refs/remotes/origin/*')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic-end')
    yield step('status', '--porcelain=v2', '--branch')
    yield step('status')


def tracking_maps(r):
    seed(r)
    r.setup('update-ref', 'refs/remotes/team/old', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('update-ref', 'refs/remotes/team/area/main-tip', 'HEAD')
    r.setup('config', 'branch.main.merge', 'refs/heads/area/main-src')
    fmt = '--format=%(upstream)|%(upstream:remotename)|%(upstream:remoteref)|%(upstream:trackshort)'
    listing = ('for-each-ref', fmt, 'refs/heads/main')
    key = 'remote.team.fetch'
    wildcard = '+refs/heads/*-src:refs/remotes/team/*-tip'
    exact = 'refs/heads/area/main-src:refs/remotes/team/old'
    exclude = '^refs/heads/area/*'
    r.setup('config', key, wildcard)
    yield step(*listing)
    r.setup('config', 'branch.main.remote', 'team')
    yield step(*listing)
    yield step('rev-parse', '--symbolic-full-name', '@{upstream}')
    r.setup('config', '--add', key, exact)
    yield step(*listing)
    r.setup('config', '--replace-all', key, exact)
    r.setup('config', '--add', key, wildcard)
    yield step(*listing)
    r.setup('config', '--add', key, exclude)
    yield step(*listing)
    r.setup('config', '--replace-all', key, exclude)
    r.setup('config', '--add', key, wildcard)
    yield step(*listing)
    yield step('branch', '--track', 'blocked', 'team/area/main-tip')
    yield step('show-ref', '--exists', 'refs/heads/blocked')
    r.setup('config', '--replace-all', key, wildcard)
    yield step('branch', '--track', 'allowed', 'team/area/main-tip')
    yield step('config', 'branch.allowed.merge')
    r.setup('config', '--add', key, 'refs/heads/other:refs/remotes/team/area/main-tip')
    yield step('branch', '--track', 'first', 'team/area/main-tip')
    yield step('config', 'branch.first.merge')


def inherit_multiple(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'parent')
    r.setup('config', 'branch.parent.remote', '.')
    for tip in ('old', 'main'):
        r.setup('config', '--add', 'branch.parent.merge', 'refs/heads/' + tip)
    yield step('branch', '--track=inherit', 'child', 'parent')
    yield step('config', '--get-all', 'branch.child.merge')
    yield step('branch', '--format=%(refname):%(upstream):%(upstream:track)', '--list', 'child')
    # The first upstream, not the last, decides whether an ordinary delete is safe.
    yield step('branch', '-d', 'child')
    yield step('show-ref', '--verify', 'refs/heads/child')
    yield step('config', '--get-all', 'branch.child.merge')
    yield step('branch', '--unset-upstream', 'child')
    yield step('config', '--get-all', 'branch.child.merge')
    yield step('branch', '-d', 'child')


def inherit_order(r):
    seed(r)
    r.setup('branch', 'parent')
    r.setup('config', 'branch.parent.remote', 'team')
    r.setup('config', 'branch.parent.merge', 'refs/heads/one')
    r.write('.git/tracking', b'[branch "parent"]\n\tmerge = refs/heads/two\n\tmerge = refs/heads/one\n')
    r.setup('config', 'include.path', 'tracking')
    yield step('-c', 'branch.parent.merge=refs/tags/label', 'branch', '-tinherit', 'ordered', 'parent')
    yield step('config', '--get-all', 'branch.ordered.merge')
    yield step('-c', 'branch.autoSetupMerge=inherit', 'branch', '-q', 'quiet', 'parent')
    yield step('config', '--get-regexp', '^branch[.]quiet[.]')
    yield step('branch', '--track=inherit', 'grandchild', 'ordered')
    yield step('config', '--get-all', 'branch.grandchild.merge')
    yield step('branch', '--track', 'direct', 'parent')
    yield step('branch', '-ftinherit', 'direct', 'parent')
    yield step('config', '--get-regexp', '^branch[.]direct[.]')
    yield step('branch', '--unset-upstream', 'ordered')
    yield step('config', '--get-regexp', '^branch[.]ordered[.]')


def inherit_children(r):
    from .switch import registered_child

    registered_child(r)
    r.setup('config', 'submodule.propagateBranches', 'true')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/one')
    r.setup('-C', 'sub', 'config', 'branch.main.remote', 'team')
    r.setup('-C', 'sub', 'config', 'branch.main.merge', 'refs/heads/first')
    r.setup('-C', 'sub', 'config', '--add', 'branch.main.merge', 'refs/heads/second')
    args = ('branch', '--recurse-submodules', '--track=inherit')
    yield step(*args, 'child', 'main')
    assert r.setup('-C', 'sub', 'config', '--get-all', 'branch.child.merge') == b'refs/heads/first\nrefs/heads/second\n'
    r.setup('-C', 'sub', 'config', '--unset-all', 'branch.main.merge')
    lock = r.write('.git/modules/sub/config.lock', b'held')
    yield step(*args, '-q', 'quiet', 'main')
    assert lock.read_bytes() == b'held'
    lock.unlink()
    r.setup('-C', 'sub', 'config', '--unset', 'branch.main.remote')
    yield step(*args, 'missing', 'main')
    for name in ('child', 'quiet', 'missing'):
        assert r.setup('-C', 'sub', 'rev-parse', name) == r.setup('rev-parse', 'main:sub')


def inherit_rebase(r):
    seed(r)
    r.setup('branch', 'parent')
    r.setup('config', 'branch.parent.remote', '.')
    r.setup('config', 'branch.parent.merge', 'refs/heads/main')
    for policy in ('local', 'remote'):
        for track in ('inherit', 'direct'):
            child = track + '-' + policy
            yield step('-c', 'branch.autoSetupRebase=' + policy, 'branch', '--track=' + track, child, 'parent')
            yield step('config', '--get-regexp', '^branch[.]' + child + '[.]')
    yield step('-c', 'branch.parent.merge=refs/heads/second', '-c', 'branch.autoSetupRebase=local',
               'branch', '--track=inherit', 'many', 'parent')
    r.setup('config', '--add', 'branch.parent.merge', 'refs/heads/second')
    for policy in ('remote', 'always'):
        yield step('-c', 'branch.autoSetupRebase=' + policy, 'branch', '-tinherit', policy, 'parent')
        yield step('show-ref', '--verify', 'refs/heads/' + policy)
        yield step('config', '--get-regexp', '^branch[.]' + policy + '[.]')
    yield step('config', '--get-regexp', '^branch[.]many[.]')


def inherit_failures(r):
    seed(r)
    r.setup('branch', 'parent')
    r.setup('config', 'branch.parent.remote', '.')
    r.setup('config', 'branch.parent.merge', 'refs/heads/self')
    yield step('branch', '--track=inherit', 'self', 'parent')
    yield step('config', '--get-regexp', '^branch[.]self[.]')
    for key in ('merge', 'remote'):
        yield step('-c', 'branch.parent.' + key, 'branch', '--track=inherit', key, 'parent')
        yield step('show-ref', '--verify', 'refs/heads/' + key)
        yield step('config', '--get-regexp', '^branch[.]' + key + '[.]')
    lock = r.write('.git/config.lock', b'held')
    yield step('branch', '--track=inherit', 'blocked', 'parent')
    yield step('-c', 'branch.parent.merge=refs/heads/two', 'branch', '--track=inherit', 'both', 'parent')
    assert lock.read_bytes() == b'held'
    lock.unlink()
    yield step('show-ref', '--verify', 'refs/heads/blocked', 'refs/heads/both')
    yield step('config', '--get-regexp', '^branch[.](blocked|both)[.]')


def auto_tracking(r):
    seed(r)
    r.setup('config', 'branch.autoSetupMerge', 'always')
    r.setup('config', 'branch.autoSetupRebase', 'local')
    yield step('branch', 'side')
    yield step('branch', '-q', 'other', 'side')
    yield step('branch', '--no-track', 'plain', 'main')
    yield step('branch', '--unset-upstream', 'other')
    yield step('branch', '-D', 'side', 'other')


def refuse_metadata(r):
    seed(r)
    path = r.write('.git/private-file', b'precious\n')
    yield step('update-ref', '-d', 'private-file')
    assert path.read_bytes() == b'precious\n'


def broken_main_head(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked', '-b', 'busy')
    table = r.root / '.git/reftable'
    if table.is_dir():
        r.setup('pack-refs', '--all')
        member, = (table / 'tables.list').read_text().splitlines()
        path = table / member
    else:
        path = r.root / '.git/HEAD'
    original = path.read_bytes()
    # The first target in the compacted ref block is HEAD. Keep its length and framing.
    target = b'refs/heads/main'
    assert target in original
    damaged = original.replace(target, b'.broken'.ljust(len(target), b'x'), 1)
    path.write_bytes(damaged)
    r.cwd = r.base / 'linked'
    yield step('worktree', 'list', '--porcelain')
    yield step('worktree', 'list')
    assert path.read_bytes() == damaged
    path.write_bytes(original)
    yield step('worktree', 'list', '--porcelain')


def linked(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../linked', '-b', 'busy')
    yield step('branch', '-D', 'busy')
    yield step('branch', '-f', 'busy', 'HEAD')
    yield step('refs', 'verify', '--strict')
    r.cwd = r.base / 'linked'
    yield step('branch', '-D', 'main')
    yield step('branch', 'free')
    yield step('reflog', 'list')
    yield step('branch', '-D', 'free')
    # A linked reset to the current tip only needs the private HEAD log.
    if (r.root / '.git/reftable').is_dir():
        r.setup('config', 'reftable.lockTimeout', '0')
        lock = r.write('../repo/.git/reftable/tables.list.lock', b'foreign')
        tip = r.setup('rev-parse', 'HEAD').strip().decode()
        yield step('update-ref', '-m', 'same tip', 'HEAD', tip, tip)
        assert lock.read_bytes() == b'foreign'
        lock.unlink()
        yield step('reflog', 'show', '--format=%gs', '-1', 'HEAD')


def long_log(r):
    r.write('msg', b'a' * 70000 + b'\n')
    yield step('commit', '--allow-empty', '-F', 'msg')
    yield step('reflog', 'show', '--format=%gs')


def merge_start(r):
    seed(r)
    yield step('branch', 'base', 'main...')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('branch', 'fork', '...base')
    yield step('branch', 'another', 'base...main')
    yield step('show-ref', '--branches')


def operations(r):
    seed(r)
    r.setup('branch', 'busy')
    r.setup('checkout', '-q', '--detach')
    r.write('.git/rebase-merge/head-name', b'refs/heads/busy\n')
    yield step('branch', '-D', 'busy')
    (r.root / '.git/rebase-merge/head-name').unlink()
    (r.root / '.git/rebase-merge').rmdir()
    r.write('.git/BISECT_LOG', b'# bisect\n')
    r.write('.git/BISECT_START', b'busy\n')
    yield step('branch', '-D', 'busy')
    (r.root / '.git/BISECT_START').unlink()
    (r.root / '.git/BISECT_LOG').unlink()
    yield step('branch', '-D', 'busy')


def log_only(r):
    seed(r)
    first = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'second')
    second = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('branch', 'side', first)
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('reflog', 'write', 'refs/heads/side', first, second, ' log\n only ')
    yield step('reflog', 'write', 'HEAD', second, first, 'history')
    yield step('reflog', 'show', '--format=%H %gs', 'side')
    yield step('for-each-ref', '--include-root-refs', '--format=%(refname) %(objectname) %(symref)')
    yield step('reflog', 'drop', 'side', 'refs/heads/absent')
    yield step('reflog', 'exists', 'refs/heads/side')
    yield step('reflog', 'expire', '--expire=all', '--all')
    yield step('reflog', 'drop', '--all')
    yield step('reflog', 'list')
    yield step('show-ref', '--head')


def reflog_bounds(r):
    seed(r)
    r.setup('tag', 'unlogged')
    r.setup('update-ref', '--create-reflog', '-m', 'only', 'refs/test', 'HEAD')
    yield step('reflog', 'delete', '--updateref', '--rewrite', 'refs/test@{1}')
    yield step('reflog', 'show', '--format=%gs', 'refs/test')
    for selector in ('refs/test@{1}', 'HEAD@{999}', 'unlogged@{1}', 'missing@{1}'):
        yield step('rev-parse', '-q', '--verify', selector)


def reflog_patch(r):
    seed(r)
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('branch', 'flip')
    for target in ('HEAD^', 'HEAD', 'HEAD^'):
        r.setup('update-ref', '-m', 'flip', 'refs/heads/flip', target)
    yield step('log', '-g', '-p', 'flip')
    yield step('log', '-g', '-p', 'main', 'flip')
    yield step('log', '-g', '--format=%gD %gd %s', '--date=raw', 'flip@{1}', 'refs/heads/main@{now}')


def pickaxe_locale(r):
    r.write('file', 'Halló\n'.encode())
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'first')
    for locale in ('C', 'en_US.UTF-8' if os.uname().sysname == 'Darwin' else 'C.UTF-8'):
        r.env['LC_ALL'] = locale
        yield step('log', '--format=%f', '-i', '-SHALLÓ')


def reflog_display(r):
    seed(r)
    r.setup('checkout', '-qb', 'other')
    yield step('log', '-g', '--format=%gd %gD', '@{-1}')
    yield step('reflog', '--format=short', '-1')
    yield step('log', '-g', '--format=%gd', '--date=raw', 'HEAD@{0}')
    yield step('log', '-g', '--format=%gd', 'HEAD@{now}')
    yield step('log', '-g', '--oneline', 'HEAD@{now}')
    for timestamp in (1700000200, 1700000100):
        r.env['GIT_COMMITTER_DATE'] = f'{timestamp} +0000'
        r.setup('commit', '--allow-empty', '-qm', str(timestamp))
    yield step('log', '-g', '--grep-reflog=commit: 1700000200', '--grep-reflog=checkout:', '--format=%gd:%s')
    yield step('log', '-g', '--grep-reflog=commit:', '--author=absent-author', '--format=%s')
    yield step('log', '--grep-reflog=commit:')
    yield step('log', '-g', '--format=%gd:%gs', '--date=raw', 'HEAD@{99}')
    yield step('log', '-g', '--format=%gd:%gs', '--date=raw', 'HEAD@{2023-11-14 23:13:30 +0100}')


def reflogs(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', '-f', 'side', 'HEAD')
    yield step('reflog', 'exists', 'HEAD')
    yield step('reflog', 'exists', 'side')
    yield step('reflog', 'list')
    yield step('reflog', 'show', 'HEAD')
    yield step('reflog', 'show', '--format=%H %gD %gs', 'side')
    yield step('reflog', 'show', '--format=%h %gD %gd %gn <%ge> %s %an', 'refs/heads/side')
    yield step('reflog', 'show', '--date=unix', '--max-count=1', 'side')
    yield step('reflog', 'show', 'side@{1}')
    yield step('reflog', 'delete', 'side@{0}')
    yield step('reflog', 'show', 'side')
    yield step('reflog', 'expire', '--expire=all', '--all')
    yield step('reflog', 'exists', 'HEAD')
    yield step('reflog', 'list')
    yield step('reflog', 'show')


def duplicate_deletes(r):
    seed(r)
    for name in ('z', 'a', 'keep'):
        r.setup('branch', name)
        r.setup('config', f'branch.{name}.description', 'keep')
        r.setup('tag', '--create-reflog', name)
        r.setup('update-ref', 'refs/remotes/team/' + name, 'HEAD')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/keep')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    for command in (('branch', '-D'), ('branch', '-dq'), ('tag', '-d')):
        yield step(*command, 'z', 'a', 'z', 'a', 'keep')
        yield step(*command, 'z', 'missing', 'z')
    yield step('branch', '-rd', 'team/z', 'team/a', 'team/z', 'team/a')
    yield step('branch', '-D', 'keep', 'main@{u}')
    yield step('branch', '-D', 'main', 'main', 'z', 'z')
    yield step('config', '--get-regexp', '^branch[.]')
    yield step('show-ref')
    yield step('tag', '-d', 'missing', 'missing', 'z', 'a')
    yield step('branch', '-D', 'missing', 'missing', 'z', 'a')


def inherit_sources(r):
    seed(r)
    r.setup('branch', 'team/feature')
    r.setup('tag', 'release')
    r.setup('update-ref', 'refs/remotes/team/tip', 'HEAD')
    yield step('branch', '--track=inherit', 'child', 'team/feature')
    yield step('branch', '-q', '-tinherit', 'quiet', 'HEAD')
    yield step('-c', 'branch.autoSetupMerge=inherit', 'branch', 'configured')
    yield step('-c', 'branch.team/feature.remote=.', 'branch', '--track=inherit', 'partial', 'team/feature')
    yield step('-c', 'branch.team/feature.merge=refs/heads/main', 'branch', '-tinherit', 'missing', 'team/feature')
    for child, start in [('tagged', 'release'), ('exact', 'HEAD~0'), ('base', 'main...main'), ('tip', 'team/tip')]:
        yield step('branch', '--track=inherit', child, start)
    yield step('-c', 'remote.team.fetch=+refs/heads/*:refs/remotes/team/*',
               'branch', '--track=inherit', 'mapped', 'team/tip')
    yield step('branch', '--no-track', 'plain', 'team/feature')
    yield step('branch', '--format=%(refname) %(upstream)')
    yield step('config', '--get-regexp', '^branch[.]')


def tag_link_updates(r):
    seed(r)
    r.setup('tag', '--create-reflog', 'base')
    r.setup('pack-refs', '--all')
    r.setup('symbolic-ref', 'refs/tags/mid', 'refs/tags/base')
    r.setup('symbolic-ref', 'refs/tags/link', 'refs/tags/mid')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('tag', 'link')
    yield step('tag', '-f', '--create-reflog', 'link', 'HEAD')
    yield step('tag', '-f', 'link', 'HEAD')
    for tag in ('link', 'mid', 'base'):
        yield step('reflog', 'show', '--format=%H %gs', 'refs/tags/' + tag)
    yield step('tag', '-fm', 'changed', 'link', 'HEAD~')
    yield step('cat-file', '-p', 'refs/tags/base')
    yield step('show-ref', '--tags', '-d')
    for tag in ('link', 'mid', 'base'):
        yield step('symbolic-ref', '--no-recurse', 'refs/tags/' + tag)
        r.write('observed-' + tag, r.setup('reflog', 'show', '--format=%H %gs', 'refs/tags/' + tag))
    yield step('tag', '-d', 'link')
    yield step('show-ref', '--tags')


def tag_link_create(r):
    seed(r)
    r.setup('symbolic-ref', 'refs/tags/mid', 'refs/tags/new')
    r.setup('symbolic-ref', 'refs/tags/link', 'refs/tags/mid')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('tag', '--create-reflog', '-F', '-', 'link', data=b'new message\n')
    yield step('symbolic-ref', '--no-recurse', 'refs/tags/link')
    yield step('symbolic-ref', '--no-recurse', 'refs/tags/mid')
    yield step('cat-file', '-p', 'refs/tags/new')
    yield step('tag', 'mid')
    yield step('tag', '-f', 'mid', 'HEAD')
    yield step('show-ref', '--tags')
    r.write('observed-new', r.setup('reflog', 'show', '--format=%H %gs', 'refs/tags/new'))
    yield step('reflog', 'exists', 'refs/tags/new')


def tag_origins(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('branch', 'topic')
    r.setup('tag', 'topic', 'HEAD~')
    r.setup('branch', 'equal')
    r.setup('tag', 'equal')
    r.setup('tag', 'prior')
    r.setup('pack-refs', '--all')
    for i, target in enumerate(('topic', 'equal', 'topic~', 'equal^', 'equal^{commit}', 'topic^{tree}',
                                'refs/heads/topic', 'refs/tags/topic', '@', 'HEAD@{0}')):
        yield step('tag', f'point-{i}', target)
    yield step('tag', '-f', 'prior', 'topic')
    yield step('tag', '-m', 'note', 'release', 'topic')
    yield step('tag', '-f', 'release', 'equal')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'tag', 'quiet', 'topic')
    yield step('show-ref', '--tags')


def tag_creation_order(r):
    seed(r)
    r.setup('tag', 'keep')
    r.setup('symbolic-ref', 'refs/tags/link', 'refs/tags/keep')
    for tag in ('keep', 'link', 'bad..name', 'HEAD', '-bad'):
        yield step('tag', '--', tag, 'missing')
        yield step('tag', '-F', 'absent', '--', tag, 'missing')
    yield step('tag', '-F', 'absent', 'a', 'b', 'c')
    yield step('tag', '-F', 'absent', '--cleanup=unknown', 'new')
    yield step('tag', '--cleanup=unknown', 'keep')
    yield step('tag', '--cleanup=verbatim', '-m', '', '-m', '', '-m', 'body', '-m', '', '-m', 'end', 'msg')
    yield step('cat-file', '-p', 'refs/tags/msg')
    yield step('show-ref', '--tags')


def tag_links_delete(r):
    seed(r)
    r.setup('tag', '--create-reflog', 'base')
    r.setup('tag', 'direct')
    r.setup('symbolic-ref', 'refs/tags/alias', 'refs/tags/base')
    r.setup('symbolic-ref', 'refs/tags/outer', 'refs/tags/alias')
    r.setup('symbolic-ref', 'refs/tags/branch', 'refs/heads/main')
    r.setup('symbolic-ref', 'refs/tags/gone', 'refs/tags/absent')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('tag', '-d', 'outer', 'direct', 'outer')
    yield step('tag', '-d', 'gone')
    yield step('symbolic-ref', '--no-recurse', 'refs/tags/gone')
    yield step('tag', '-d', 'gone', 'outer', 'direct')
    yield step('symbolic-ref', '--no-recurse', 'refs/tags/alias')
    yield step('tag', '-d', 'branch', 'alias')
    yield step('show-ref', '--verify', 'refs/heads/main', 'refs/tags/base')
    yield step('reflog', 'show', 'refs/tags/base')
    yield step('tag', 'absent')
    yield step('tag', '-d', 'absent', 'gone')
    yield step('show-ref')


def delete_push_local(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('branch', 'topic-extra')
    r.setup('checkout', '-qb', 'source', '--track', 'topic')
    r.setup('checkout', '-q', 'main')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    r.setup('config', 'push.default', 'upstream')
    r.setup('config', 'branch.topic.description', 'preserve until deletion')
    for mark in ('@{p}', 'HEAD@{P}', 'source@{push}', '@{-+1}@{PuSh}'):
        yield step('branch', '-dr', mark)
        yield step('branch', '-D', mark, 'topic')
    yield step('branch', '-D', '@{p}', 'source@{u}')
    yield step('branch', '-D', 'topic', 'missing@{push}')
    yield step('config', '--get', 'branch.topic.description')
    yield step('branch', '-D', 'source@{p}-extra')
    yield step('branch', '-d', '@{-1}@{push}')
    yield step('config', '--get', 'branch.topic.description')
    yield step('branch', '-D', '@{push}')
    yield step('show-ref')


def delete_push_remote(r):
    seed(r)
    r.setup('remote', 'add', 'team', '../team')
    r.setup('config', 'push.default', 'current')
    for name in ('main', 'publish', 'main-extra'):
        r.setup('update-ref', 'refs/remotes/team/' + name, 'HEAD')
    r.setup('branch', 'team/main')
    r.setup('branch', 'keep')
    r.setup('config', 'branch.main.pushRemote', '../team')
    yield step('branch', '-D', '@{p}')
    yield step('branch', '-dr', '@{push}')
    yield step('show-ref', '--verify', 'refs/heads/team/main')
    yield step('branch', '-D', 'team/main')
    yield step('branch', '-dr', 'HEAD@{push}-extra')
    yield step('branch', '-dr', 'team/main', '@{p}')
    yield step('branch', '-dr', 'main@{p}')
    yield step('config', 'branch.main.pushRemote', 'team')
    yield step('config', 'remote.team.push', 'refs/heads/main:refs/heads/publish')
    yield step('branch', '-rd', 'keep@{p}')
    yield step('branch', '-rd', '@{p}', 'team/publish')
    yield step('branch', '-rdq', '@{push}')
    yield step('show-ref')


def delete_push_order(r):
    seed(r)
    r.setup('branch', 'victim')
    r.setup('branch', '--track', 'local', 'main')
    r.setup('config', 'push.default', 'current')
    r.setup('config', 'remote.team.fetch', 'refs/heads/main:refs/heads/victim')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '-d', 'local', '@{p}')
    yield step('branch', '-D', 'local@{u}', '@{p}')
    yield step('branch', '-D', 'local@{u}-missing', '@{p}')
    yield step('branch', '-D', '@{p}', 'local@{u}', 'HEAD@{push}')
    yield step('branch', '-D', 'local', '@{p}', 'victim')
    yield step('show-ref')
    yield step('-c', 'remote.team.tagOpt', 'branch', '-D', 'local', '@{p}')
    yield step('show-ref')


def delete_push_guard(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'newer')
    r.setup('branch', 'topic')
    r.setup('branch', 'keep')
    r.setup('config', 'branch.topic.remote', '.')
    r.setup('config', 'branch.topic.merge', 'refs/heads/base')
    r.setup('config', 'branch.main.remote', '.')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    r.setup('config', 'push.default', 'upstream')
    yield step('branch', '-d', '@{p}')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('branch', '-D', 'keep', '@@{push}')
    yield step('branch', '-D', 'keep', 'missing@{p}')
    yield step('checkout', '-q', '--detach', 'main')
    yield step('branch', '-D', 'keep', '@{push}')
    yield step('branch', '-D', 'keep', 'HEAD@{P}')
    yield step('show-ref', '--verify', 'refs/heads/keep')
    yield step('branch', '-D', 'main@{push}')
    yield step('show-ref')


def delete_push_policy(r):
    seed(r)
    r.setup('branch', 'target')
    r.setup('branch', 'target-alt')
    r.setup('branch', 'keep')
    r.setup('config', 'remote.team.fetch', 'refs/heads/main:refs/heads/target')
    r.setup('config', 'branch.main.remote', 'team')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    for policy in ('nothing', 'simple', 'upstream', 'tracking', 'current', 'matching'):
        yield step('-c', 'push.default=' + policy, 'branch', '-D', 'target', '@{p}')
    for flag in ('remote.team.push=:', 'remote.team.push=refs/heads/keep:refs/heads/main',
                 'remote.team.fetch=^refs/heads/main', 'branch.main.pushRemote=missing',
                 'remote.team.mirror=bad', 'remote.unused.push=bad..name'):
        yield step('-c', flag, 'branch', '-D', 'keep', '@{p}')
    yield step('show-ref')
    yield step('tag', 'target')
    yield step('branch', '-D', '@{push}')
    yield step('show-ref', '--verify', 'refs/heads/target')
    yield step('tag', '-d', 'target')
    yield step('-c', 'remote.team.mirror=true', '-c', 'push.default=nothing', 'branch', '-D', '@{p}-alt')
    yield step('branch', '-D', '@{push}')
    yield step('show-ref')


def deletion_checkout(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('checkout', '-qb', 'previous', '--track', 'base')
    r.setup('checkout', '-q', 'main')
    r.setup('branch', 'previous-extra')
    r.setup('branch', 'base-extra')
    r.setup('branch', 'keep')
    for selector in ('@{-01}', '@{-+1}', '@{- 1}'):
        yield step('branch', '-D', selector, 'previous')
        yield step('branch', '-D', selector + '@{U}', 'base')
    yield step('branch', '-D', '@{-99}', '@{-99}@{u}', '@{-0}', '@{-1 }', '@{x}')
    yield step('branch', '-dr', '@{-1}', '@{-+1}', '@{x}')
    yield step('branch', '-D', ':previous@{u}', 'previous:bad@{upstream}')
    yield step('branch', '-D', 'keep', '@{-0}@{u}')
    yield step('branch', '-D', 'previous@{upstream}-extra', '@{-1}-extra')
    yield step('branch', '-D', '@{-1}@{u}', '@{-99}', '@{-+1}')
    yield step('show-ref')
    yield step('config', '--get-regexp', '^branch[.]previous[.]')


def deletion_operands(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', 'side')
    r.setup('tag', 'keep')
    r.setup('update-ref', 'refs/remotes/team/side', 'HEAD')
    invalid = ('', '.hidden', 'a//b', 'entry.lock', '../heads/main', 'trailing/')
    yield step('tag', '-v', *invalid, 'missing', 'side')
    yield step('tag', '-d', *invalid, 'bad..name', 'bad@{x}', 'side')
    yield step('branch', '-D', *invalid, '../tags/keep', 'side')
    yield step('branch', '-dr', *invalid, 'team/side')
    yield step('show-ref')
    yield step('tag', 'bad..name')
    yield step('branch', 'entry.lock')
    yield step('tag', '-d', '--', '-missing')


def batch_delete(r):
    seed(r)
    for name in ['x', 'y']:
        r.setup('branch', name)
        r.setup('tag', name)
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('branch', '-D', 'x', 'y')
    yield step('tag', '-d', 'x', 'y')


def gateway(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    yield step('update-ref', 'refs/heads/direct', 'HEAD')
    yield step('symbolic-ref', 'refs/heads/alias', 'refs/heads/direct')
    yield step('commit', '--allow-empty', '-qm', 'published')
    yield step('branch', 'local', 'HEAD')
    yield step('tag', 'release', 'local')
    yield step('fetch', '--porcelain', '--no-tags', '../source', 'main:refs/remotes/source/main')
    yield step('show-ref', '--head')


def quarantine(r):
    seed(r)
    r.write('.git/hooks/reference-transaction',
            b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    r.env['GIT_QUARANTINE_PATH'] = '.git/objects/incoming'
    yield step('update-ref', 'refs/heads/direct', 'HEAD')
    yield step('update-ref', '--stdin', data=b'create refs/heads/stream HEAD\n')
    yield step('branch', 'rejected')
    yield step('tag', 'rejected')
    r.env['GIT_QUARANTINE_PATH'] = ''
    yield step('update-ref', '-d', 'refs/heads/main')
    del r.env['GIT_QUARANTINE_PATH']
    yield step('show-ref', '--head')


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


def edit_notes(r):
    seed(r)
    blob = r.setup('hash-object', '-w', '--stdin', data=b'initial\n').strip().decode()
    r.write('edit-note', b'#!/bin/sh\nsed -i.bak "1s/^/edited: /" "$1" && rm "$1.bak"\n').chmod(0o755)
    r.env['GIT_EDITOR'] = './edit-note'
    yield step('notes', 'add', '-c', blob)
    yield step('notes', 'show')
    yield step('notes', 'append', '-m', 'second', '-e')
    yield step('notes', 'show')


def rewrite_notes(r):
    seed(r)
    r.setup('notes', 'add', '-m', 'first')
    r.setup('notes', '--ref=side', 'add', '-m', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('notes', 'add', '-m', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    copy = ('notes', 'copy', '--for-rewrite=rebase')
    yield step(*copy, data=b'invalid\n')
    r.setup('config', 'notes.rewriteRef', 'refs/notes/*')
    yield step('-c', 'notes.rewrite.rebase=false', *copy, data=b'invalid\n')
    yield step(*copy, data=b'HEAD~2 HEAD\nHEAD~ HEAD\n')
    yield step('notes', 'show')
    yield step('notes', '--ref=side', 'show')
    yield step('notes', 'remove', '--stdin', data=b'HEAD~2\nHEAD~\n')
    yield step('notes', 'list')


def notes(r):
    seed(r)
    yield step('notes', 'get-ref')
    yield step('notes', 'list')
    yield step('notes', 'show')
    yield step('notes', 'add', '-m', 'top', '-m', '#text')
    yield step('notes', 'add', '-m', 'duplicate')
    yield step('notes', 'show')
    yield step('notes', 'append', '-m', 'more')
    yield step('notes', 'list', 'HEAD')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    yield step('notes', 'copy', 'HEAD~')
    yield step('notes', '--ref', 'commits^{tree}', 'show')
    yield step('notes', '--ref', 'commits@{1}', 'show', 'HEAD~')
    yield step('notes', 'prune', '-n')
    yield step('notes')
    yield step('notes', 'add', '-f', '-m', 'new')
    yield step('notes', 'remove', 'HEAD~')
    yield step('notes', 'remove')
    yield step('notes', 'remove', '--ignore-missing')
    yield step('notes', 'add', '-ma note')
    yield step('notes', 'show')
    r.write('message', b'file note\n')
    yield step('notes', '--ref=other', 'add', '-F', 'message')
    yield step('notes', '--ref=notes/other', 'show')
    yield step('notes', '--ref=other', 'copy', '--stdin', data=b'HEAD HEAD~\n')
    yield step('notes', '--ref=other', 'show', 'HEAD~')
    yield step('notes', 'add', '-f', '-m', '\n', '-m', 'first', '-m', '\n\n', '-m', 'second', '-m', '\n')
    yield step('notes', 'show')


def head_target(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '../other')
    r.setup('-C', '../other', 'symbolic-ref', 'HEAD', 'refs/funny/place')
    yield step('fsck')
    r.setup('-C', '../other', 'symbolic-ref', 'HEAD', 'refs/heads/other')
    r.setup('symbolic-ref', 'HEAD', 'refs/funny/place')
    yield step('refs', 'verify')
    yield step('fsck')


def symbolic_options(r):
    seed(r)
    alias = 'refs/heads/alias'
    r.setup('symbolic-ref', 'refs/heads/mid', 'refs/heads/main')
    yield step('symbolic-ref', '-qmcreate', alias, 'refs/heads/mid')
    for args in [('--sh',), ('--no-rec',), ('--short', '--no-short'), ('--no-recurse', '--rec'),
                 ('--delete', '--no-delete'), ('-q', '--no-quiet'), ('-m', '', '-mvalid'),
                 ('-m', '--delete'), ('--end-of-options',), ('--',)]:
        yield step('symbolic-ref', *args, alias)
    yield step('symbolic-ref', '--q', 'refs/heads/main')
    yield step('symbolic-ref', '-q', '--no-q', 'refs/heads/main')
    yield step('symbolic-ref', alias, 'refs/heads/bad..name')
    yield step('symbolic-ref', '-qd', alias)
    yield step('symbolic-ref', '-q', alias)
    yield step('symbolic-ref', '-qd', 'HEAD')
    yield step('symbolic-ref', '-q', '--no-d', 'HEAD')
    yield step('show-ref', '--branches')


def update_options(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    name, alias = 'refs/heads/side', 'refs/heads/alias'
    yield step('update-ref', '-mfirst', '--cre', name, 'HEAD~')
    yield step('symbolic-ref', alias, name)
    yield step('update-ref', '--no-deref', '--deref', '-msecond', alias, 'HEAD', 'HEAD~')
    yield step('symbolic-ref', '--no-recurse', alias)
    yield step('update-ref', '--no-d', '--no-no-deref', alias, 'HEAD~')
    yield step('update-ref', '--no-d', '--no-no-de', alias, 'HEAD')
    yield step('symbolic-ref', '--no-recurse', alias)
    yield step('update-ref', '--no-d', '-m', '-d', alias, 'HEAD~')
    yield step('symbolic-ref', '-q', alias)
    yield step('reflog', 'show', '--format=%gs', name)
    yield step('update-ref', '-dmremove', alias)
    yield step('update-ref', '--st', '--no-stdin', '-m', '', '-mnext', name, 'HEAD')
    yield step('update-ref', '--end-of-options', name, 'HEAD~')
    yield step('update-ref', '--batch-updates', '--no-batch-updates', name, 'HEAD')
    yield step('update-ref', '--std', '-0z', data=b'create refs/heads/batch\0HEAD\0')
    yield step('update-ref', '-0', '--stdin', data=b'delete refs/heads/batch\n')
    yield step('update-ref', '--stdin', '--no-create-reflog', data=b'verify refs/heads/side HEAD\n')
    yield step('show-ref', '--branches')


def stream_fields(r):
    seed(r)
    r.setup('branch', 'keep')
    for line in (b'update bad..name "broken', b'delete "" "broken', b'update refs/heads/out missing "broken',
                 b'symref-delete "broken', b'symref-verify "broken', b'symref-update refs/heads/link bad..ref "broken',
                 b'create refs/heads/out HEAD "broken', b'create refs/heads/out HEAD  "late\\n"',
                 b'verify "refs/heads/keep" HEAD "extra value"', b'update "refs/heads/out"\tHEAD',
                 b'update refs/heads/out HEAD\r', b'create refs/heads/out "HEAD"\tmore',
                 b'update refs/heads/out "HEAD"junk', b'create refs/heads/out "HEAD\\a"',
                 b'symref-create refs/heads/link\trefs/heads/keep', b'symref-update refs/heads/link refs/heads/keep\toid HEAD'):
        yield step('update-ref', '--stdin', data=b'delete refs/heads/keep\n' + line + b'\n')
    yield step('update-ref', '--stdin', data=b'update refs/heads/out missing')
    yield step('update-ref', '--stdin', '-z', data=b'update refs/heads/out\0missing\0')
    yield step('update-ref', '--stdin', data=b'create "refs/heads/one" "ma\\151n"\ncommit\nstart\n'
               b'symref-update "refs/heads/link" "refs/heads/one"\ncommit\n')
    yield step('symbolic-ref', 'refs/heads/link')
    yield step('show-ref', '--branches')


def stream_controls(r):
    seed(r)
    r.setup('branch', 'keep')
    for phase in (b'start\nabort\n', b'start\ndelete refs/heads/keep\nprepare\n'):
        for tail in (b'\n', b' invalid\n', b'commit extra\n', b'bad command\n', b'create "broken\n', b'option unknown\n'):
            yield step('update-ref', '--stdin', data=phase + tail)
    yield step('update-ref', '--stdin', '-z', data=b'start\0prepare\0bad\0')
    yield step('update-ref', '--stdin', '-z', data=b'commit\0unknown\0')
    yield step('show-ref', '--verify', 'refs/heads/keep')


def transaction_recorder(r, configured=False):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'topic')
    r.setup('branch', 'other')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/topic')
    r.setup('symbolic-ref', 'refs/heads/deep', 'refs/heads/link')
    r.setup('symbolic-ref', 'refs/heads/short', 'refs/heads/other')
    path = '.git/hooks/reference-transaction'
    if configured:
        path = 'observe'
        r.setup('config', 'hook.observe.event', 'reference-transaction')
        r.setup('config', 'hook.observe.command', './observe')
    r.write(path, b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\ntest ! -f "veto-$1"\n').chmod(0o755)


def stream_destinations(r):
    transaction_recorder(r)
    zero = b'0' * len(r.setup('rev-parse', 'HEAD').strip())
    delete = b'delete refs/heads/topic HEAD\n'
    for flags in ((), ('--batch-updates',)):
        args = ('update-ref', '--stdin', *flags)
        for row in (b'verify lower', b'verify UPPER1', b'verify main-worktree/HEAD HEAD',
                    b'delete lower', b'update lower ' + zero, b'symref-create lower refs/heads/main',
                    b'symref-update lower refs/heads/main', b'option no-deref\nsymref-delete lower',
                    b'option no-deref\nsymref-verify lower', b'create FETCH_HEAD HEAD',
                    b'update MERGE_HEAD HEAD^{tree}', b'verify FETCH_HEAD', b'delete MERGE_HEAD'):
            yield step(*args, data=delete + row + b'\n')
        for row in (b'verify lower\nabort\n', b'update FETCH_HEAD HEAD\nprepare\ncommit\n',
                    b'update MERGE_HEAD absent\n', b'verify lower HEAD extra\n',
                    b'symref-create lower bad..name\n', b'update FETCH_HEAD HEAD missing\n'):
            yield step(*args, data=b'start\n' + delete + row)
        yield step(*args, '-z', data=b'delete refs/heads/topic\0HEAD\0verify lower\0\0commit\0')
        yield step(*args, '-z', data=b'create MERGE_HEAD\0HEAD\0abort\0')
    yield step('show-ref', '--verify', 'refs/heads/topic')
    yield step('update-ref', '--stdin', data=b'verify refs/heads/topic HEAD\nverify ORIG_HEAD\n')
    yield step('show-ref')


def update_destinations(r):
    transaction_recorder(r)
    size = len(r.setup('rev-parse', 'HEAD').strip())
    bad = 'refs/heads/bad..name'
    for args in [(bad, 'HEAD'), (bad, 'missing'), (bad, 'HEAD', 'missing'), (bad, '0' * size),
                 ('refs/heads/probe.lock', 'HEAD'), ('-d', 'bad..name'), ('-d', 'lower'),
                 ('lower', '0' * size), ('FETCH_HEAD', 'HEAD'), ('-d', 'MERGE_HEAD'),
                 ('MERGE_HEAD', 'HEAD^{tree}'), ('FETCH_HEAD', 'missing'),
                 ('refs/heads/new', 'f' * size), ('refs/heads/topic', 'HEAD^{tree}', 'HEAD~'),
                 ('HEAD', 'HEAD^{tree}'), ('refs/tags/missing', 'f' * size)]:
        yield step('update-ref', *args)
    for name in ('lower', 'ROOT1', 'FETCH_HEAD', 'MERGE_HEAD'):
        yield step('symbolic-ref', name, 'refs/heads/main')
    yield step('symbolic-ref', bad, bad)
    yield step('symbolic-ref', 'lower', bad)
    if not (r.cwd / '.git/reftable').is_dir():
        path = r.write('.git/' + bad, r.setup('rev-parse', 'HEAD'))
        yield step('update-ref', bad, '0' * size, 'HEAD~')
        assert path.read_bytes() == r.setup('rev-parse', 'HEAD')
        yield step('update-ref', bad, '0' * size, 'HEAD')
        assert not path.exists()
    yield step('update-ref', 'refs/tags/tree', 'HEAD^{tree}')
    yield step('symbolic-ref', 'refs/heads/lower', 'refs/heads/topic')
    yield step('symbolic-ref', '-d', 'refs/heads/lower')
    yield step('show-ref')


def update_typos(r):
    seed(r)
    for opt in ('-quiet', '-delete', '-del', '-short', '-recurse', '-no-quiet', '-sh'):
        yield step('symbolic-ref', opt, 'HEAD')
    for opt in ('-stdin', '-cre', '-create-reflog', '-batch-updates', '-no-deref', '-der', '-deref'):
        yield step('update-ref', opt, 'refs/heads/main')
    yield step('show-ref', '--verify', 'refs/heads/main')


def batch_hook_rows(r):
    transaction_recorder(r)
    args = ('update-ref', '--stdin', '--batch-updates')
    yield step(*args, data=b'')
    yield step(*args, data=b'create refs/heads/bad HEAD^{tree}\ncreate refs/heads/first HEAD\n')
    yield step(*args, data=b'create refs/heads/topic HEAD\ncreate refs/heads/second HEAD\n')
    yield step(*args, data=b'verify refs/heads/topic HEAD~\ndelete refs/heads/absent HEAD\n')
    yield step(*args, data=b'create refs/heads/topic/nested HEAD\ncreate refs/heads/third HEAD\n')
    yield step(*args, data=b'update refs/heads/topic/nested/deep HEAD HEAD~\ncreate refs/heads/kept HEAD\n')
    yield step(*args, '-z', data=b'verify refs/heads/topic\0HEAD~\0create refs/heads/fourth\0HEAD\0')
    yield step(*args, data=(b'option no-deref\nsymref-verify refs/heads/link refs/heads/other\n'
                            b'symref-create refs/heads/new-link refs/heads/other\n'))
    yield step(*args, data=b'start\ncreate refs/heads/topic HEAD\nabort\nstart\nverify refs/heads/first HEAD\ncommit\n')
    yield step('show-ref')


def stream_hook_order(r):
    transaction_recorder(r)
    edits = (b'update refs/heads/deep HEAD~\nupdate refs/heads/short HEAD~\n'
             b'create refs/heads/last HEAD\ncreate refs/heads/tail HEAD\n')
    yield step('update-ref', '--stdin', data=edits + b'prepare\nabort\n')
    yield step('update-ref', '--stdin', '--batch-updates', data=edits + b'prepare\ncommit\n')
    yield step('show-ref')


def stream_hook_close(r):
    transaction_recorder(r, configured=True)
    for options in ((), ('--batch-updates',)):
        args = ('update-ref', '--stdin', *options)
        for close in (b'unknown\n', b'commit', b'\n', b'start\n', b'prepare\n', b'option no-deref\n',
                      b'create refs/heads/later HEAD\n', b'abort\n', b''):
            yield step(*args, data=b'start\ncreate refs/heads/held HEAD\nprepare\n' + close)
        yield step(*args, '-z', data=b'create refs/heads/held\0HEAD\0prepare\0bad\0')
    yield step('show-ref')


def stream_hook_veto(r):
    transaction_recorder(r, configured=True)
    for phase in ('preparing', 'prepared'):
        veto = r.write('veto-' + phase, b'')
        for close in (b'prepare\ncommit\n', b'commit\n', b''):
            yield step('update-ref', '--stdin', data=b'create refs/heads/not-written HEAD\n' + close)
            yield step('update-ref', '--stdin', '--batch-updates', data=(
                b'create refs/heads/topic HEAD\ncreate refs/heads/not-written HEAD\n' + close))
        veto.unlink()
    yield step('show-ref')


def stream_rejected(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'topic')
    r.setup('symbolic-ref', 'refs/heads/link', 'refs/heads/topic')
    args = ('update-ref', '--stdin', '--batch-updates')
    for line in (b'verify refs/heads/topic HEAD~', b'verify refs/heads/missing HEAD', b'verify refs/heads/topic',
                 b'option no-deref\nverify HEAD HEAD~', b'option no-deref\nverify refs/heads/link HEAD~',
                 b'option no-deref\nsymref-verify refs/heads/topic refs/heads/main',
                 b'option no-deref\nsymref-verify refs/heads/link refs/heads/main', b'delete refs/heads/topic HEAD~'):
        yield step(*args, data=line + b'\n')
    yield step(*args, '-z', data=b'verify refs/heads/topic\0HEAD~\0create refs/heads/kept\0HEAD\0')
    prepared = b'start\nverify refs/heads/topic HEAD~\ncreate refs/heads/sibling HEAD\nprepare\n'
    for close in (b'abort\n', b'', b'unknown\n', b'commit\n'):
        yield step(*args, data=prepared + close)
    yield step(*args, data=b'start\ncreate refs/heads/topic HEAD^{tree}\nabort\n')
    yield step('update-ref', '--stdin', data=b'start\nverify refs/heads/topic HEAD~\nprepare\n')
    yield step('show-ref', '--branches')


def batch_namespace(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    for i, edits in enumerate((
            ('create x HEAD', 'create x/child HEAD~'),
            ('create x/child HEAD~', 'create x HEAD'),
            ('create x HEAD', 'create x/a HEAD', 'create x/b HEAD~'),
            ('create x HEAD', 'create x/a HEAD~', 'create x/a/deep HEAD'),
            ('symref-create x refs/heads/main', 'create x/child HEAD'),
            ('create x/child HEAD', 'symref-create x refs/heads/main'),
            ('create x HEAD', 'create x-other HEAD', 'create x.y HEAD', 'create x/z HEAD~'),
    )):
        body = ''.join(line.replace(' x', f' refs/heads/set{i}') + '\n' for line in edits)
        data = f'create refs/heads/first{i} HEAD\n{body}create refs/heads/last{i} HEAD~\n'.encode()
        yield step('update-ref', '--stdin', data=data)
        yield step('update-ref', '--stdin', '--batch-updates', '-m', 'partial', data=data)
    yield step('show-ref')


def namespace_existing(r):
    seed(r)
    r.setup('branch', 'victim')
    r.setup('branch', 'packed/child')
    r.setup('branch', 'mixed/b')
    r.setup('tag', 'parent')
    r.setup('pack-refs', '--all')
    r.setup('branch', 'loose/child')
    r.setup('branch', 'direct')
    r.setup('branch', 'mixed/z')
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\necho "$1" >>trace\ncat >>trace\n').chmod(0o755)
    for i, name in enumerate(('heads/packed', 'heads/loose', 'tags/parent/sub', 'heads/mixed', 'heads/direct/sub')):
        for action in ('verify', 'delete'):
            guard = f'{action} refs/{name}\n'
            yield step('update-ref', '--stdin', data=('delete refs/heads/victim HEAD\n' + guard).encode())
            yield step('update-ref', '--stdin', '--batch-updates',
                       data=(guard + f'create refs/heads/ok-{action}-{i} HEAD\n').encode())
        yield step('update-ref', '--stdin', data=f'verify refs/{name} HEAD\n'.encode())
    yield step('show-ref', '--verify', 'refs/heads/victim')
    yield step('update-ref', '--stdin', '--batch-updates',
               data=b'delete refs/heads/packed\ndelete refs/heads/victim HEAD\ncreate refs/heads/ok HEAD\n')
    yield step('show-ref')


def namespace_order(r):
    seed(r)
    r.setup('branch', 'present/c')
    r.setup('pack-refs', '--all')
    r.setup('branch', 'loose/c')
    for edits in (
            ('verify x/a/b', 'verify x/a', 'verify x'),
            ('verify x/b', 'verify x', 'verify x/a'),
            ('verify x/a/c', 'verify x/a', 'verify x', 'verify x/a/b'),
            ('verify present/b', 'verify present'),
            ('verify loose/b', 'verify loose'),
            ('verify present', 'verify missing HEAD'),
            ('verify x/a HEAD', 'verify x', 'verify x/b'),
            ('verify x/b', 'verify x', 'verify x/a HEAD')):
        data = ''.join(line.replace('verify ', 'verify refs/heads/') + '\n' for line in edits).encode()
        yield step('update-ref', '--stdin', data=data)
        yield step('update-ref', '--stdin', '--batch-updates', data=data)
    yield step('show-ref')


def batch_namespace_guards(r):
    seed(r)
    for i, edits in enumerate((
            ('verify x HEAD', 'create x/a HEAD'),
            ('verify x/a HEAD', 'create x HEAD'),
            ('create x HEAD', 'verify x/a HEAD'),
            ('create x/a HEAD', 'verify x HEAD'),
            ('verify x', 'create x/a HEAD'),
            ('create x/a HEAD', 'verify x'),
            ('create x HEAD', 'verify x/a'),
            ('verify x/a', 'create x HEAD'),
            ('delete x', 'create x/a HEAD'),
            ('create x HEAD', 'delete x/a'),
            ('verify x', 'verify x/a'),
            ('create x HEAD', 'verify x/a/one HEAD', 'verify x/b/two HEAD'),
    )):
        body = ''.join(line.replace(' x', f' refs/heads/set{i}') + '\n' for line in edits)
        data = f'start\ncreate refs/heads/first{i} HEAD\n{body}prepare\n'.encode()
        for close in (b'abort\n', b'commit\n'):
            yield step('update-ref', '--stdin', '--batch-updates', data=data + close)
    yield step('show-ref')


def stream_order(r):
    seed(r)
    r.setup('branch', 'keep')
    missing = b'1' * len(r.setup('rev-parse', 'HEAD').strip())
    for edit in (b'create refs/heads/out absent', b'update refs/heads/keep HEAD absent',
                 b'delete refs/heads/keep absent', b'verify refs/heads/keep absent',
                 b'create refs/heads/out ' + missing, b'update refs/heads/keep HEAD^{tree}',
                 b'symref-update refs/heads/out refs/heads/main oid absent',
                 b'symref-create refs/heads/out bad..name'):
        yield step('update-ref', '--stdin', data=edit + b'\nstart\nabort\n')
    for tail in (b'\n', b'bad command\n', b'option unknown\n', b'create "unfinished\n', b'start\nstart\n'):
        yield step('update-ref', '--stdin', data=b'delete refs/heads/keep\ncreate refs/heads/out absent\n' + tail)
    yield step('update-ref', '--stdin', '-z', data=b'create refs/heads/out\0absent\0start\0commit\0')
    yield step('update-ref', '--stdin', '-z', data=b'delete refs/heads/keep\0absent\0option invalid\0')
    for args in ((), ('--batch-updates',)):
        yield step('update-ref', '--stdin', *args, data=b'create refs/heads/out ' + missing + b'\nstart\nabort\n')
        yield step('update-ref', '--stdin', *args, data=b'update refs/heads/keep HEAD^{tree}\nstart\ncommit\n')
    yield step('update-ref', '--stdin', data=b'create refs/heads/one HEAD\nstart\ncommit\nstart\n'
               b'create refs/heads/two one\nprepare\ncommit\n')
    yield step('show-ref', '--branches')


def stream_option(r):
    seed(r)
    r.setup('branch', 'target')
    for n in range(6):
        r.setup('symbolic-ref', f'refs/heads/alias{n}', 'refs/heads/target')
    for n, close in enumerate((b'commit', b'abort', b'prepare\ncommit', b'prepare\nabort')):
        data = b'start\noption no-deref\n' + close + b'\nstart\ndelete refs/heads/alias' + str(n).encode()
        if n % 2:
            yield step('update-ref', '--stdin', '-z', data=data.replace(b'\n', b'\0') + b'\0\0commit\0')
        else:
            yield step('update-ref', '--stdin', data=data + b'\ncommit\n')
        yield step('show-ref', '--verify', 'refs/heads/target')
        yield step('symbolic-ref', '-q', f'refs/heads/alias{n}')
    # A verify consumes the option; the following ordinary edit must dereference again.
    verify = b'option no-deref\ncommit\nstart\nsymref-verify refs/heads/alias4 refs/heads/target\n'
    for phase in (b'prepare', b'commit'):
        yield step('update-ref', '--stdin', data=verify + b'delete refs/heads/alias4\n' + phase + b'\n')
    yield step('update-ref', '--stdin', data=verify + b'delete refs/heads/alias5\ncommit\n')
    yield step('symbolic-ref', 'refs/heads/alias5')
    yield step('show-ref', '--exists', 'refs/heads/target')
    yield step('symbolic-ref', '-d', 'refs/heads/alias4')
    yield step('symbolic-ref', '-d', 'refs/heads/alias5')


def stream_incomplete(r):
    seed(r)
    r.setup('branch', 'keep')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/keep')
    for data in (b'delete refs/heads/keep', b'delete refs/heads/keep HEAD', b'update refs/heads/keep HEAD',
                 b'update refs/heads/new', b'verify refs/heads/keep', b'create refs/heads/new HEAD',
                 b'create refs/heads/new HEAD\nverify refs/heads/keep HEAD',
                 b'symref-create refs/heads/link refs/heads/keep',
                 b'option no-deref\nsymref-delete refs/heads/alias',
                 b'start\ndelete refs/heads/keep\ncommit', b'start\ndelete refs/heads/keep\nprepare\ncommit',
                 b'option no-deref', b'option no-deref extra\n', b'option "no-deref"\n', b'start'):
        yield step('update-ref', '--stdin', data=data)
    yield step('symbolic-ref', 'refs/heads/alias')
    yield step('show-ref', '--branches')


def stream_symbolic(r):
    seed(r)
    r.setup('branch', 'keep')
    update = b'symref-update refs/heads/link refs/heads/keep'
    for suffix in (b' oid ', b' oid ""', b' ref', b' ref ""', b' ref bad..ref', b' unknown', b' unknown old',
                   b'  ', b' oid HEAD extra'):
        yield step('update-ref', '--stdin', data=b'delete refs/heads/keep\n' + update + suffix + b'\n')
    for line in (b'symref-create refs/heads/link', b'symref-update refs/heads/link ""',
                 b'symref-create refs/heads/link bad..name', b'symref-update bad..name',
                 b'symref-delete ', b'symref-verify ', b'option no-deref\nsymref-verify refs/heads/link bad..ref',
                 b'option no-deref\nsymref-delete refs/heads/link bad..ref'):
        yield step('update-ref', '--stdin', data=line + b'\n')
    binary = b'symref-update refs/heads/link\0refs/heads/keep\0'
    for suffix in (b'oid\0\0', b'ref\0', b'oid\0', b'ref\0bad..ref\0'):
        yield step('update-ref', '-z', '--stdin', data=b'delete refs/heads/keep\0\0' + binary + suffix)
    yield step('update-ref', '-z', '--stdin', data=binary + b'\0\0')
    yield step('symbolic-ref', 'refs/heads/link')
    yield step('update-ref', '--stdin', '--no-deref', data=update + b' ref refs/heads/keep\n')
    yield step('update-ref', '--stdin', '--no-deref', data=b'symref-delete refs/heads/link refs/heads/keep\n')
    yield step('update-ref', '--stdin', data=update + b' \n')
    yield step('show-ref', '--branches')


def ref_option_errors(r):
    seed(r)
    name = 'refs/heads/side'
    r.setup('branch', 'side')
    for command in ('update-ref', 'symbolic-ref'):
        for args in [(), ('-m',), ('-m', '', name), ('--unknown',), ('-x',), ('--no',), ('--no-',),
                     ('-dh',), ('-d', '--help-all'), ('-d', name, 'HEAD', 'HEAD')]:
            yield step(command, *args)
    for arg in ('--quiet=1', '--no-rec=1', '--del=x', '--no-short=x', '-qx'):
        yield step('symbolic-ref', arg, name)
    for arg in ('--deref=x', '--no-deref=x', '--no-no-deref=x', '--st=x', '--no-cre=x', '--delete', '-0', '-z'):
        yield step('update-ref', arg, name, 'HEAD')
    for args in [('-d',), (name,), (name, ''), (name, 'bad'), (name, 'HEAD', 'bad'), ('-d', name, 'bad')]:
        yield step('update-ref', *args)
    for args in [('-d',), (name,), ('-z0d',)]:
        yield step('update-ref', '--stdin', *args, data=b'delete refs/heads/side\n')
    yield step('show-ref', '--verify', name)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield step('symbolic-ref', '--sh', 'HEAD')
    yield step('update-ref', '--std', data=b'delete refs/heads/side\n')
    yield step('update-ref', '--no-no-d', '-d', name)
    yield step('show-ref', '--verify', name)


def symbolic_log_order(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for data in (
        b'create refs/heads/one HEAD\nsymref-update refs/heads/first refs/heads/one\n',
        b'symref-create refs/heads/reverse refs/heads/later\ncreate refs/heads/later HEAD~\n',
        b'symref-create refs/heads/bridge refs/heads/one\nsymref-create refs/heads/outer refs/heads/bridge\n',
        b'update refs/heads/one HEAD~\nsymref-create refs/heads/through refs/heads/bridge\n',
        b'symref-create refs/heads/early refs/heads/one\nupdate refs/heads/one HEAD\n',
        b'option no-deref\nsymref-update refs/heads/bridge refs/heads/later\n'
        b'symref-create refs/heads/redirect refs/heads/bridge\n',
    ):
        yield step('update-ref', '--stdin', '-m', 'ordered', data=data)
    for name in ('first', 'reverse', 'outer', 'through', 'early', 'redirect'):
        yield step('symbolic-ref', '--no-recurse', 'refs/heads/' + name)
        yield step('reflog', 'exists', 'refs/heads/' + name)
    yield step('for-each-ref', '--format=%(refname) %(symref) %(objectname)')


def symbolic_log_relocation(r):
    seed(r)
    r.setup('remote', 'add', 'old', '.')
    r.setup('update-ref', 'refs/remotes/old/a', 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/old/z', 'refs/remotes/old/a')
    yield step('remote', 'rename', 'old', 'new')
    yield step('symbolic-ref', 'refs/remotes/new/z')
    yield step('reflog', 'show', '--format=%H:%gs', 'refs/remotes/new/z')


def symbolic_log_hops(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'target', 'HEAD~')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/target')
    r.setup('pack-refs', '--all')
    yield step('update-ref', '--stdin', '-m', 'via alias', data=(
        b'update refs/heads/alias HEAD\nsymref-create refs/heads/before refs/heads/target\n'))
    yield step('update-ref', '--stdin', '-m', 'direct', data=(
        b'update refs/heads/target HEAD~\nsymref-create refs/heads/after refs/heads/alias\n'))
    yield step('update-ref', '--stdin', '--create-reflog', '-m', 'tag', data=(
        b'create refs/tags/point HEAD\nsymref-create refs/tags/link refs/tags/point\n'))
    yield step('update-ref', '--stdin', data=(
        b'start\ncreate refs/heads/discard HEAD\nsymref-create refs/heads/dropped refs/heads/discard\n'
        b'prepare\nabort\n'))
    for name in ('heads/before', 'heads/after', 'tags/link', 'heads/dropped'):
        yield step('reflog', 'exists', 'refs/' + name)
    yield step('show-ref')


def symref_conflicts(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'target')
    for name, dest in (('self', 'self'), ('dangling', 'absent'), ('alias', 'target')):
        r.setup('symbolic-ref', 'refs/heads/' + name, 'refs/heads/' + dest)
    yield step('symbolic-ref', 'refs/heads/self', 'refs/heads/self')
    yield step('update-ref', '--no-deref', '-d', 'refs/heads/self')
    yield step('update-ref', '--stdin', data=b'create refs/5/c HEAD\ncreate refs/5/c/x HEAD\n')
    yield step('update-ref', '--no-deref', '--stdin', data=b'create refs/heads/dangling HEAD\n')
    yield step('update-ref', '--stdin', data=b'update refs/heads/target HEAD~\nupdate refs/heads/alias HEAD\n')
    yield step('update-ref', '--stdin', data=b'update refs/heads/main HEAD~\noption no-deref\nupdate HEAD HEAD\n')
    yield step('symbolic-ref', 'HEAD')
    yield step('update-ref', '--create-reflog', 'refs/heads/main', 'HEAD~')
    yield step('rev-parse', 'HEAD@{1}')


def broken_tag_links(r):
    seed(r)
    blob = r.setup('hash-object', '-w', '--stdin', data=b'blob\n').strip()
    for target in (b'f' * len(blob), blob):
        data = (b'object ' + target + b'\ntype commit\ntag invalid\n'
                b'tagger Test <test@example.com> 1234567890 -0000\n\ninvalid\n')
        tag = r.setup('hash-object', '-t', 'tag', '-w', '--stdin', data=data).strip().decode()
        yield step('update-ref', 'refs/tags/invalid', tag)
        yield step('fsck', '--tags')
        r.setup('update-ref', '-d', 'refs/tags/invalid')
        (r.root / '.git/objects' / tag[:2] / tag[2:]).unlink()


def alternate_store(r, alternate):
    seed(r)
    target = 'files' if (r.root / '.git/reftable').is_dir() else 'reftable'
    r.setup('refs', 'migrate', '--dry-run', '--ref-storage-format=' + target)
    alternate.parent.mkdir(exist_ok=True)
    next((r.root / '.git').glob('ref_migration.*')).rename(alternate)
    return target


def config_diagnostics(r):
    for prefix in ('', '\n'):
        yield step('-c', 'core.commentChar=' + prefix, 'stripspace', '-s', data=b'one\n')
    yield step('var', '-z', 'GIT_AUTHOR_IDENT', 'GIT_EDITOR')
    yield step('var', 'UNKNOWN')


def ref_uri_init(r):
    target = 'reftable' if (r.root / '.git/reftable').is_dir() else 'files'
    r.env['GIT_REF_STORAGE_FORMAT'] = 'files' if target == 'reftable' else 'reftable'
    yield step('init', '-q', '--template=')
    del r.env['GIT_REF_STORAGE_FORMAT']
    option = '--ref-storage-format=' + target + '://alternate'
    yield step('init', '-q', '--template=', '-b', 'main', '--object-format=' + r.algo, option, '../new')
    yield step('-C', '../new', 'init', '-q', '--template=', option)
    yield step('-C', '../new', 'symbolic-ref', 'HEAD')
    yield step('-C', '../new', 'config', 'get', 'extensions.refstorage')
    yield step('-C', '../new', 'init', '-q', '--template=', '--ref-storage-format=' + target)
    r.env['GIT_DEFAULT_REF_STORAGE_FORMAT'] = target + '://other'
    yield step('init', '-q', '--template=', '-b', 'main', '--object-format=' + r.algo, '../default')
    yield step('-C', '../default', 'config', 'get', 'extensions.refstorage')


def ref_uri_clone(r):
    seed(r)
    target = 'reftable' if (r.root / '.git/reftable').is_dir() else 'files'
    r.env['GIT_REF_STORAGE_FORMAT'] = target + '://alternate'
    yield step('clone', '-q', '--template=', '.', '../copy')
    del r.env['GIT_REF_STORAGE_FORMAT']
    yield step('-C', '../copy', 'rev-parse', 'HEAD')
    yield step('-C', '../copy', 'refs', 'list')


def mktag_options(r):
    seed(r)
    head = r.setup('rev-parse', 'HEAD').strip()
    tag = b'object ' + head + b'\ntype commit\ntag mytag\ntagger T A Gger <tagger@example.com> 1206478233 -0500\n'
    yield step('mktag', '--end-of-options', data=tag)
    yield step('mktag', '--unknown-option', data=tag)
    yield step('mktag', '--strict', '--end-of-options', '--unknown-option', data=tag)
    yield step('mktag', '--no-str', '--', '-x', data=tag)
    yield step('mktag', '--str', data=tag)
    yield step('mktag', '-x', data=tag)
    yield step('mktag', '--no-strict=bad', data=tag)
    yield step('mktag', '-h')


def ref_uri_empty_clone(r):
    seed(r)
    target = 'reftable' if (r.root / '.git/reftable').is_dir() else 'files'
    # Use the metadata namespace so the snapshot decodes the external tables and logs.
    store = r.base / 'store/.git'
    store.mkdir(parents=True)
    identity = store.stat()
    r.env['GIT_REF_STORAGE_FORMAT'] = target + '://' + str(store)
    yield step('clone', '-q', '--template=', '.', '../copy')
    assert os.path.samestat(identity, store.stat())
    del r.env['GIT_REF_STORAGE_FORMAT']
    yield step('-C', '../copy', 'refs', 'list')


def ref_uri_stage(r):
    seed(r)
    target = 'reftable' if (r.root / '.git/reftable').is_dir() else 'files'
    store = r.base / 'store/.git'
    store.mkdir(parents=True)
    r.setup('init', '-q', '--object-format=' + r.algo, '--ref-storage-format=' + target + '://' + str(store), '../copy')
    for command in ('add', 'stage'):
        (r.base / 'copy/file').write_bytes(command.encode())
        yield step('-C', '../copy', command, '--', 'file')


def ref_uri_record(r):
    seed(r)
    target = 'reftable' if (r.root / '.git/reftable').is_dir() else 'files'
    r.env['GIT_REF_STORAGE_FORMAT'] = target + '://alternate'
    yield step('clone', '-q', '--template=', '.', '../copy')
    del r.env['GIT_REF_STORAGE_FORMAT']
    (r.base / 'copy/new').write_bytes(b'recorded\n')
    yield step('-C', '../copy', 'add', 'new')
    yield step('-C', '../copy', '-c', 'maintenance.auto=false', 'commit', '-qm', 'record')
    yield step('-C', '../copy', 'tag', 'saved')
    yield step('-C', '../copy', 'refs', 'list')


def ref_uri_linked(r):
    target = alternate_store(r, r.root / '.git/alternate')
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.refStorage', target + '://alternate')
    r.setup('tag', 'tip')
    yield step('worktree', 'add', '-q', '../linked', 'tip')
    yield step('-C', '../linked', 'update-ref', 'refs/worktree/private', 'HEAD')
    yield step('-C', '../linked', 'branch', 'shared', 'HEAD')
    if target == 'files':
        yield step('update-ref', 'worktrees/linked/refs/worktree/named', 'HEAD')
        yield step('-C', '../linked', 'show-ref', '--verify', 'refs/worktree/named')
    yield step('refs', 'list', '--include-root-refs')
    yield step('-C', '../linked', 'refs', 'list', '--include-root-refs')


def ref_uri_add(r):
    target = alternate_store(r, r.root / '.git/alternate')
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.refStorage', target + '://alternate')
    yield step('worktree', 'add', '-q', '-b', 'topic', '../topic')
    yield step('-C', '../topic', 'symbolic-ref', 'HEAD')
    yield step('worktree', 'add', '-q', '--orphan', '-b', 'blank', '../blank')
    yield step('-C', '../blank', 'symbolic-ref', 'HEAD')
    yield step('worktree', 'add', '-q', '--relative-paths', '--detach', '../relative', 'HEAD')
    yield step('-C', '../relative', 'rev-parse', 'HEAD')


def ref_uri_verify(r):
    target = alternate_store(r, r.base / 'other' / '.git')
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.refStorage', target + '://../../other/.git')
    r.setup('worktree', 'add', '-q', '--detach', '../peer')
    yield step('refs', 'verify')
    r.setup('symbolic-ref', 'HEAD', 'refs/funny/main')
    yield step('-C', '../peer', 'refs', 'verify')


def ref_uri_readers(r):
    target = alternate_store(r, r.base / 'other' / '.git')
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.refStorage', target + '://../../other/.git')
    r.setup('tag', 'release')
    yield step('config', 'get', '--local', '--show-origin', 'extensions.refStorage')
    yield step('config', 'set', '--local', 'demo.key', 'value')
    yield step('config', 'unset', '--local', 'demo.key')
    yield step('check-ref-format', '--branch', 'topic')
    yield step('worktree', 'list', '--porcelain')
    yield step('tag', '--list', 'rel*')
    yield step('branch', '-avv')
    yield step('symbolic-ref', '--short', '--quiet', 'HEAD')
    yield step('reflog', 'list')
    yield step('reflog', 'exists', 'HEAD')
    yield step('reflog', 'show', '--format=%H', 'HEAD')
    yield step('reflog', 'expire', '--dry-run', '--all')


def ref_spelling(r):
    seed(r)
    r.setup('config', 'core.precomposeunicode', 'true')
    yield step('tag', 'Alpha')
    yield step('show-ref', '--verify', '--quiet', 'refs/tags/alpha')
    yield step('tag', 'alpha')
    yield step('branch', 'cafe\u0301')
    yield step('check-ref-format', '--branch', 'cafe\u0301')
    yield step('rev-parse', '--verify', 'cafe\u0301')
    yield step('for-each-ref', '--format=%(refname)')


def ref_uri_writers(r):
    alternate = r.root / '.git/alternate'
    target = alternate_store(r, alternate)
    r.env['GIT_REF_STORAGE_FORMAT'] = target + '://' + str(alternate)
    yield step('update-ref', '--create-reflog', '-m', 'first', 'refs/heads/side', 'HEAD')
    yield step('branch', 'topic', 'side')
    yield step('tag', 'v1', 'topic')
    del r.env['GIT_REF_STORAGE_FORMAT']
    yield step('show-ref', '--verify', '--quiet', 'refs/heads/side')
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.refStorage', target + '://alternate')
    yield step('symbolic-ref', '-m', 'move', 'HEAD', 'refs/heads/topic')
    yield step('branch', '-m', 'renamed')
    yield step('reflog', 'delete', 'side@{0}')
    yield step('tag', '-d', 'v1')
    yield step('update-ref', '-d', 'refs/heads/side')
    yield step('show-ref', '--head')


def ref_uri(r):
    alternate = r.base / 'alternate' / '.git'
    target = alternate_store(r, alternate)
    r.env['GIT_REF_STORAGE_FORMAT'] = target + '://' + str(alternate)
    r.setup('branch', 'alternate')
    yield step('refs', 'list', '--format=%(refname)')
    yield step('rev-parse', '--show-ref-storage-format')
    yield step('rev-parse', '--verify', 'alternate')
    r.setup('worktree', 'add', '-q', '-b', 'linked', '../linked')
    yield step('-C', '../linked', 'symbolic-ref', 'HEAD')
    yield step('-C', '../linked', 'refs', 'list', '--include-root-refs', '--format=%(refname) %(symref)')
    del r.env['GIT_REF_STORAGE_FORMAT']
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.refStorage', target + '://../../alternate/.git')
    yield step('rev-parse', '--show-ref-format')
    yield step('for-each-ref', '--include-root-refs', '--format=%(refname) %(symref)')
    yield step('show-ref', '--head')


def migration(r):
    before, after = ('reftable', 'files') if (r.cwd / '.git/reftable').is_dir() else ('files', 'reftable')
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '-m', 'annotated', 'ann')
    r.setup('pack-refs', '--all')
    r.setup('commit', '-qm', 'second', '--allow-empty')
    yield step('refs', 'migrate', '--ref-format=' + before)
    yield step('refs', 'migrate', '--ref-format=' + after)
    yield step('refs', 'verify')
    yield step('show-ref', '--head')
    yield step('reflog', 'show', 'main')
    yield step('refs', 'migrate', '--ref-storage-format=' + before)
    yield step('refs', 'verify')
    yield step('refs', 'migrate', '--no-reflog', '--ref-format=' + after)
    yield step('reflog', 'list')


def expiry(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('commit', '--allow-empty', '-qm', 'two')
    r.setup('branch', '-f', 'side', 'HEAD')
    r.setup('branch', '-f', 'side', 'HEAD~')
    yield step('reflog', 'expire', '--dry-run', '--verbose', '--expire=never',
               '--expire-unreachable=all', 'side')
    yield step('reflog', 'expire', '--rewrite', '--expire=never',
               '--expire-unreachable=all', 'side')
    yield step('reflog', 'show', 'side')
    r.setup('config', 'gc.reflogExpire', 'never')
    r.setup('config', 'gc.refs/heads/*.reflogExpire', 'all')
    yield step('reflog', 'expire', '--all')
    yield step('reflog', 'list')
    yield step('reflog', 'show', 'main')
    yield step('reflog', 'show', 'HEAD')


def update_log(r):
    seed(r)
    r.setup('branch', 'side')
    for message in ['two', 'three']:
        r.setup('commit', '--allow-empty', '-qm', message)
        r.setup('branch', '-f', 'side', 'HEAD')
    yield step('reflog', 'delete', '--updateref', '--rewrite', 'side@{1}')
    yield step('reflog', 'delete', '--updateref', '--rewrite', 'side@{0}')
    yield step('show-ref', '--verify', 'refs/heads/side')
    yield step('reflog', 'show', 'side')
    yield step('reflog', 'delete', '--updateref', '--rewrite', 'side@{0}')
    yield step('show-ref', '--verify', 'refs/heads/side')


def orphan(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('checkout', '-q', '--orphan', 'empty')
    yield step('branch', '-d', 'side')
    yield step('branch', '-D', 'empty')
    yield step('branch', '--track', 'tracking', 'main')
    yield step('branch', '-d', 'tracking')
    yield step('branch', '-m', 'renamed')
    yield step('symbolic-ref', 'HEAD')


def linked_expiry(r):
    seed(r)
    r.setup('worktree', 'add', '-qb', 'linked', '../linked')
    yield step('reflog', 'expire', '--all', '--expire=all')
    yield step('reflog', 'show', 'HEAD')
    r.cwd = r.base / 'linked'
    yield step('reflog', 'show', 'HEAD')
    yield step('reflog', 'list')


def enumeration_errors(r):
    seed(r)
    if not (r.cwd / '.git/reftable').is_dir():
        bad = r.write('.git/refs/heads/bogus', b'')
        null = r.write('.git/refs/heads/zero', b'0' * (40 if r.algo == 'sha1' else 64) + b'\n')
        invalid = r.write('.git/refs/heads/bad..name', r.setup('rev-parse', 'HEAD'))
        yield step('for-each-ref')
        yield step('for-each-ref', 'refs/tags')
        for path in (bad, null, invalid):
            path.unlink()
    r.setup('tag', '-m', 'message', 'annotated')
    r.setup('tag', '-m', 'missing', 'missing')
    oid = r.setup('rev-parse', 'refs/tags/missing').strip().decode()
    path = r.cwd / '.git/objects' / oid[:2] / oid[2:]
    backup = r.base / 'displaced'
    path.rename(backup)
    yield step('for-each-ref')
    yield step('for-each-ref', '--format=%(objectname) %(refname)')
    yield step('for-each-ref', '--format=%(*objectname)', 'refs/tags/')
    backup.rename(path)


def repairs(r):
    seed(r)
    r.setup('update-ref', 'refs/heads/main-worktree/HEAD', 'HEAD')
    yield step('rev-parse', 'main-worktree/HEAD')
    yield step('-c', 'core.warnAmbiguousRefs=false', 'rev-parse', 'main-worktree/HEAD')
    r.setup('update-ref', '-d', 'refs/heads/main-worktree/HEAD')
    if not (r.cwd / '.git/reftable').is_dir():
        for end in (b'abort\n', b''):
            yield step('update-ref', '--stdin', data=b'create refs/heads/nested/something HEAD\nprepare\n' + end)
            assert not (r.cwd / '.git/refs/heads/nested').exists()
        yield step('update-ref', '--stdin', data=b'update refs/heads/main HEAD\noption no-deref\nupdate HEAD HEAD\n')
        r.setup('symbolic-ref', 'refs/heads/dangling', 'refs/heads/missing')
        yield step('update-ref', '--no-deref', '--stdin', data=b'create refs/heads/dangling HEAD\n')
        r.setup('symbolic-ref', '--delete', 'refs/heads/dangling')
        r.setup('branch', 'shadow')
        broken = r.write('.git/refs/tags/shadow', b'ref: refs/heads/broken...ref\n')
        yield step('rev-parse', '--verify', 'shadow')
        broken.unlink()
        bad = r.write('.git/refs/heads/bad', b'broken\n')
        yield step('show-ref')
        yield step('show-ref', 'main')
        yield step('symbolic-ref', 'refs/heads/ref-to-bad', 'refs/heads/bad')
        yield step('update-ref', '--no-deref', '-d', 'refs/heads/ref-to-bad')
        bad.unlink()
        r.write('.git/refs/heads/broken...ref', (r.cwd / '.git/refs/heads/main').read_bytes())
        r.write('.git/refs/heads/alias', b'ref: refs/heads/broken...ref\n')
        yield step('branch', '-d', 'alias')
        yield step('branch', '-d', 'broken...ref')
    r.setup('symbolic-ref', 'refs/heads/self', 'refs/heads/self')
    yield step('symbolic-ref', '-d', 'refs/heads/self')
    r.setup('symbolic-ref', 'refs/heads/self', 'refs/heads/self')
    yield step('update-ref', '-d', 'refs/heads/self')
    yield step('update-ref', '-d', '--no-deref', 'refs/heads/self')
    yield step('show-ref')


def symbolic_repair(r):
    seed(r)
    r.setup('symbolic-ref', 'refs/heads/self', 'refs/heads/self')
    yield step('symbolic-ref', 'refs/heads/self', 'refs/heads/main')
    yield step('symbolic-ref', 'refs/heads/self')


def rename_onto_unborn(r):
    seed(r)
    r.setup('branch', 'other')
    r.setup('update-ref', '-d', 'refs/heads/main')
    yield step('branch', '-M', 'other', 'main')
    yield step('symbolic-ref', 'HEAD')
    yield step('reflog', 'show', '--format=%H %gs', 'HEAD')
    assert b'Branch: renamed' not in r.setup('reflog', 'show', '--format=%gs', 'HEAD')


def forced_symbolic_destination(r):
    seed(r)
    r.setup('branch', 'source')
    r.setup('commit', '--allow-empty', '-qm', 'main advances')
    main = r.setup('rev-parse', 'main')
    source = r.setup('rev-parse', 'source')
    r.setup('symbolic-ref', 'refs/heads/copied', 'refs/heads/main')
    r.setup('symbolic-ref', 'refs/heads/renamed', 'refs/heads/main')
    yield step('branch', '-C', 'source', 'copied')
    yield step('branch', '-M', 'source', 'renamed')
    assert r.setup('rev-parse', 'main') == main
    assert r.setup('rev-parse', 'copied') == r.setup('rev-parse', 'renamed') == source


def packed_header(r):
    seed(r)
    r.setup('branch', 'extra')
    r.setup('pack-refs', '--all')
    path = r.cwd / '.git/packed-refs'
    if path.exists():
        path.write_bytes(path.read_bytes().replace(b'\n', b' t1409 \n', 1))
    yield step('update-ref', '-d', 'refs/heads/extra')


def table_options(r):
    seed(r)
    if (r.cwd / '.git/reftable').is_dir():
        r.setup('tag', 'v')
        yield step('-c', 'reftable.blockSize=16777216', 'pack-refs')
        yield step('-c', 'reftable.restartInterval=65536', 'pack-refs')
        yield step('-c', 'reftable.geometricFactor=256', 'pack-refs')
        yield step('-c', 'reftable.lockTimeout=-2', 'pack-refs')
        yield step('-c', 'reftable.blockSize=50', 'pack-refs')
        yield step('-c', 'reftable.restartInterval=1', 'pack-refs')
        yield step('-c', 'reftable.blockSize=512', 'pack-refs')
    yield step('show-ref')


def packing(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '-m', 'release', 'v1')
    yield step('pack-refs', '--auto')
    yield step('pack-refs', '--all', '--no-all', '--auto', '--no-auto', '--include', 'refs/heads/*',
               '--no-include', '--exclude=refs/tags/*', '--no-exclude', '--no-prune')
    yield step('pack-refs', '--no-prune')
    yield step('pack-refs', '--include=refs/heads/*', '--exclude', 'refs/heads/side')
    yield step('pack-refs')
    yield step('pack-refs', '--all', '--prune')
    yield step('refs', 'optimize', '--all')
    yield step('show-ref', '-d')
    if not (r.cwd / '.git/reftable').is_dir():
        r.setup('update-ref', 'refs/e-delete-0/foo', 'HEAD')
        r.setup('pack-refs', '--all')
        (r.cwd / '.git/refs/e-delete-0/foo/bar/baz').mkdir(parents=True)
        yield step('update-ref', '--stdin', data=b'delete refs/e-delete-0/foo\n')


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


cases = {'names.pickaxe-locale': pickaxe_locale,
         'names.head-target': head_target,
         'names.ref-uri': ref_uri,
         'names.ref-uri-writers': ref_uri_writers,
         'names.ref-uri-readers': ref_uri_readers,
         'names.ref-uri-verify': ref_uri_verify,
         'names.pack-missing-tip': pack_missing_tip,
         'names.pack-auto-tips': pack_auto_tips, 'names.pack-selection': pack_selection,
         'names.pack-option-errors': pack_option_errors,
         'names.expire-lock': expire_lock,
         'names.delete-lock': delete_lock,
         'names.maintenance-lock': maintenance_lock,
         'names.worktree-config-lock': worktree_config_lock,
         'names.ref-uri-add': ref_uri_add,
         'names.config-origins': config_origins,
         'names.ref-spelling': ref_spelling,
         'names.config-bytes': config_bytes,
         'names.config-diagnostics': config_diagnostics,
         'names.ref-uri-init': ref_uri_init,
         'names.ref-uri-clone': ref_uri_clone,
         'names.ref-uri-empty-clone': ref_uri_empty_clone,
         'names.mktag-options': mktag_options,
         'names.ref-uri-record': ref_uri_record,
         'names.ref-uri-stage': ref_uri_stage,
         'names.ref-uri-linked': ref_uri_linked,
         'names.broken-tag-links': broken_tag_links,
         'names.broken-main-head': broken_main_head,
         'names.symbolic-log-order': symbolic_log_order,
         'names.symbolic-log-hops': symbolic_log_hops,
         'names.symbolic-log-relocation': symbolic_log_relocation,
         'names.symref-conflicts': symref_conflicts,
         'names.symbolic-options': symbolic_options,
         'names.update-options': update_options,
         'names.stream-destinations': stream_destinations,
         'names.update-destinations': update_destinations,
         'names.update-typos': update_typos,
         'names.stream-fields': stream_fields, 'names.stream-controls': stream_controls,
         'names.batch-hook-rows': batch_hook_rows,
         'names.stream-hook-order': stream_hook_order,
         'names.stream-hook-close': stream_hook_close,
         'names.stream-hook-veto': stream_hook_veto,
         'names.batch-namespace': batch_namespace,
         'names.batch-namespace-guards': batch_namespace_guards,
         'names.namespace-existing': namespace_existing, 'names.namespace-order': namespace_order,
         'names.stream-rejected': stream_rejected, 'names.stream-order': stream_order,
         'names.stream-option': stream_option,
         'names.stream-incomplete': stream_incomplete,
         'names.stream-symbolic': stream_symbolic,
         'names.ref-option-errors': ref_option_errors,
         'names.show-links': show_links,
         'names.show-roots': show_roots,
         'names.exists-options': exists_options,
         'names.exists-paths': exists_paths,
         'names.exists-records': exists_records,
         'names.show-packed-points': show_packed_points,
         'names.show-suffixes': show_suffixes,
         'names.show-widths': show_widths,
         'names.show-options': show_options,
         'names.show-exclude': show_exclude,
         'names.display-flags': display_flags,
         'names.list-format-errors': list_format_errors,
         'names.list-counts': list_counts,
         'names.list-scan-order': list_scan_order,
         'names.list-scan-patterns': list_scan_patterns,
         'names.list-scan-collisions': list_scan_collisions,
         'names.list-scan-warnings': list_scan_warnings,
         'names.list-option-resets': list_option_resets,
         'names.format-conditions': format_conditions,
         'names.format-alignment': format_alignment,
         'names.display-referents': display_referents,
         'names.dangling-fields': dangling_fields, 'names.cyclic-fields': cyclic_fields,
         'names.multi-fields': multi_fields, 'names.multi-forks': multi_forks,
         'names.multi-delete': multi_delete, 'names.cyclic-delete': cyclic_delete,
         'names.dangling-forks': dangling_forks, 'names.dangling-precedence': dangling_precedence,
         'names.display-alias-depth': display_alias_depth,
         'names.display-worktree-alias': display_worktree_alias,
         'names.list-prefixes': list_prefixes,
         'names.list-targets': list_targets,
         'names.ref-fields': ref_fields,
         'names.reflog-bounds': reflog_bounds,
         'names.reflog-patch': reflog_patch,
         'names.refuse-metadata': refuse_metadata,
         'names.log-signature-fields': log_signature_fields, 'names.reflog-display': reflog_display,
         'names.log-only': log_only, 'names.refs-changes': refs_changes, 'names.startup-queries': startup_queries, 'names.config-types': config_types, 'names.lock-errors': lock_errors, 'names.nested-branch': nested_branch, 'names.gateway': gateway, 'names.quarantine': quarantine, 'names.same-branch': same_branch, 'names.config-inline': config_inline, 'names.enumeration-errors': enumeration_errors, 'names.linked-expiry': linked_expiry,
         'names.held-locks': held_locks, 'names.ssh-signatures': ssh_signatures, 'names.expiry': expiry, 'names.x509': x509, 'names.notes': notes, 'names.rewrite-notes': rewrite_notes, 'names.edit-notes': edit_notes, 'names.migration': migration, 'names.update-log': update_log,
         'names.orphan': orphan, 'names.repairs': repairs, 'names.packed-header': packed_header, 'names.table-options': table_options,
         'names.symbolic-repair': symbolic_repair, 'names.rename-onto-unborn': rename_onto_unborn,
         'names.forced-symbolic-destination': forced_symbolic_destination,
         'names.head-branch': head_branch,
         'names.head-merged': lambda r: head_branch(r, True),
         'names.head-owner': head_branch_owner,
         'names.tag-upstream': tag_upstream,
         'names.short-collisions': short_collisions,
         'names.nested-upstream': nested_upstream,
         'names.unicode-upstream': lambda r: literal_collision(r, 'résumé'),
         'names.unicode-directory': lambda r: literal_collision(r, '\u5730\u57df/base'),
         'names.dotted-directory': lambda r: literal_collision(r, 'area./base'),
         'names.at-directory': lambda r: literal_collision(r, '@/base'),
         'names.symbol-upstream': lambda r: literal_collision(r, '\U0001f332'),
         'names.literal-upstream': literal_upstream,
         'names.pack-configured': pack_configured,
         'names.pack-hooks': pack_hooks,
         'names.pack-preparing': lambda r: pack_hooks(r, b'pack-preparing'),
         'names.pack-prepared': lambda r: pack_hooks(r, b'pack-prepared'),
         'names.prune-preparing': lambda r: pack_hooks(r, b'prune-preparing'),
         'names.prune-prepared': lambda r: pack_hooks(r, b'prune-prepared'),
         'names.relocation-preparing': lambda r: relocation_veto(r, b'preparing'),
         'names.relocation-prepared': lambda r: relocation_veto(r, b'prepared'),
         'names.branch-config-guards': branch_config_guards, 'names.ref-config-guards': ref_config_guards,
         'names.ref-config-order': ref_config_order, 'names.ref-config-colours': ref_config_colours,
         'names.column-guards': column_guards, 'names.column-switches': column_switches,
         'names.column-records': column_records,
         'names.tag-filter-order': tag_filter_order, 'names.tag-sort-actions': tag_sort_actions,
         'names.tag-display-actions': tag_display_actions, 'names.strip-fields': strip_fields,
         'names.tag-sort-values': tag_sort_values,
         'names.tag-modes': tag_modes, 'names.tag-display-switches': tag_display_switches,
         'names.tag-option-errors': tag_option_errors,
         'names.tag-lines': tag_lines, 'names.relocation-hooks': relocation_hooks, 'names.invalid-tags': invalid_tags,
         'names.replacement-hooks': replacement_hooks,
         'names.relocate-destinations': relocate_destinations,
         'names.relocate': relocate, 'names.long-log': long_log, 'names.merge-start': merge_start,
         'names.mixed-verification': mixed_verification, 'names.verification-options': verification_options,
         'names.verified-tags': verified_tags, 'names.signatures': signatures, 'names.linked': linked, 'names.operations': operations, 'names.reflogs': reflogs, 'names.config-failures': config_failures, 'names.descriptions': descriptions, 'names.config-edits': config_edits, 'names.alternating': alternating,
         'names.tracking': tracking, 'names.auto-tracking': auto_tracking,
         'names.config-selectors': config_selectors, 'names.description-selectors': description_selectors,
         'names.upstream-hints': upstream_hints, 'names.config-missing': config_missing,
         'names.upstream-config': upstream_config,
         'names.inherit-multiple': inherit_multiple, 'names.inherit-order': inherit_order,
         'names.inherit-rebase': inherit_rebase, 'names.inherit-failures': inherit_failures,
         'names.inherit-children': inherit_children,
         'names.delete-upstream': delete_upstream,
         'names.local-merge-target': local_merge_target,
         'names.tracking-maps': tracking_maps,
         'names.tracking-status': tracking_status,
         'names.local-tracking-status': local_tracking_status,
         'names.first-local-upstream': first_local_upstream,
         'names.branch-mark': branch_mark,
         'names.remote-mark': remote_mark,
         'names.reset-hooks': reset_hooks,
         'names.short-metadata': short_metadata,
         'names.reset-alias': reset_alias,
         'names.push-fields': push_fields,
         'names.push-modifiers': push_modifiers,
         'names.push-mappings': push_mappings,
         'names.push-upstreams': push_upstreams,
         'names.fork-shorthand': fork_shorthand,
         'names.fork-push': fork_push,
         'names.fork-previous': fork_previous,
         'names.fork-push-policy': fork_push_policy,
         'names.fork-push-errors': fork_push_errors,
         'names.fork-push-order': fork_push_order,
         'names.fork-validation': fork_validation,
         'names.start-ambiguity': start_ambiguity, 'names.start-implicit': start_implicit,
         'names.start-unborn': start_unborn,
         'names.start-expressions': start_expressions, 'names.start-errors': start_errors,
         'names.branch-writer-scope': branch_writer_scope,
         'names.fork-patterns': fork_patterns,
         'names.fork-literal': fork_literal,
         'names.merged-local-remote': merged_local_remote,
         'names.mapped-merge-guard': mapped_merge_guard,
         'names.merged-publication': merged_publication,
         'names.merged-exclusions': merged_exclusions,
         'names.merged-config-guards': merged_config_guards,
         'names.merged-order': merged_order,
         'names.stacked-alias': stacked_alias, 'names.tracking-alias': tracking_alias,
         'names.tracking-collision': tracking_collision, 'names.tracking-nested': tracking_nested,
         'names.merged-stack': merged_stack,
         'names.check-branch-marks': check_branch_marks, 'names.check-branch-push': check_branch_push,
         'names.mark-namespace': mark_namespace, 'names.mark-aliases': mark_aliases,
         'names.mark-dangling': mark_dangling, 'names.create-marks': create_marks,
         'names.relocate-previous': relocate_previous, 'names.relocate-marks': relocate_marks,
         'names.relocate-errors': relocate_errors,
         'names.relocate-settings': relocate_settings,
         'names.create-push-mapping': create_push_mapping,
         'names.check-branch-config': check_branch_config, 'names.check-ref-usage': check_ref_usage,
         'names.rejected-branch-marks': rejected_branch_marks, 'names.check-branch-scope': check_branch_scope,
         'names.config-selection': config_selection, 'names.config-inputs': config_inputs, 'names.config': configuration, 'names.config-file': config_file, 'names.tags': tags, 'names.validation': validation, 'names.listing': listing, 'names.branches': branches,
         'names.ref-colours': ref_colours,
         'names.base-sort': base_sort,
         'names.sort-validation': sort_validation,
         'names.version-sort': version_sort,
         'names.numeric-sort': numeric_sort,
         'names.ref-formats': ref_formats, 'names.ref-expansions': ref_expansions,
         'names.ref-languages': ref_languages, 'names.branch-options': branch_options,
         'names.branch-display-options': branch_display_options,
         'names.branch-detached-only': branch_detached_only,
         'names.branch-filter-resets': branch_filter_resets,
         'names.branch-switch-values': branch_switch_values,
         'names.branch-prefixes': branch_prefixes, 'names.branch-ambiguous': branch_ambiguous,
         'names.branch-prefix-values': branch_prefix_values, 'names.branch-force-resets': branch_force_resets,
         'names.branch-action-resets': branch_action_resets, 'names.branch-display-actions': branch_display_actions,
         'names.branch-action-validation': branch_action_validation,
         'names.branch-tracking-switches': branch_tracking_switches,
         'names.branch-action-errors': branch_action_errors,
         'names.branch-option-boundaries': branch_option_boundaries,
         'names.inherit-sources': inherit_sources, 'names.tag-creation-order': tag_creation_order,
         'names.tag-origins': tag_origins,
         'names.tag-link-updates': tag_link_updates, 'names.tag-link-create': tag_link_create,
         'names.duplicate-deletes': duplicate_deletes, 'names.tag-links-delete': tag_links_delete,
         'names.deletion-operands': deletion_operands, 'names.deletion-checkout': deletion_checkout,
         'names.delete-push-local': delete_push_local, 'names.delete-push-remote': delete_push_remote,
         'names.delete-push-order': delete_push_order, 'names.delete-push-policy': delete_push_policy,
         'names.delete-push-guard': delete_push_guard,
         'names.packing': packing, 'names.batch-delete': batch_delete, 'names.veto': veto}
